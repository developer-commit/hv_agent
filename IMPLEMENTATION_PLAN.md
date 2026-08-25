# hv-agent 구현 계획서 — 단일 파일·무인 게스트 관리자 PowerShell

## 1. 요구사항

단일 Rust 실행 파일 `hv-agent.exe`를 사용한다.

1. `hv-agent.exe`를 Hyper-V 게스트에 복사한다.
2. 게스트에서 관리자 권한으로 한 번 실행하거나 Windows Setup의 SYSTEM 단계에서 무인 설치한다.
3. 프로그램은 자신을 `LocalSystem` Windows 서비스로 등록한다.
4. 게스트가 재부팅돼도 서비스가 자동 시작된다.
5. 이후 호스트에서는 게스트 계정, 암호, UAC, 페어링 없이 PowerShell을 실행한다.
6. 실행 가능한 PowerShell 명령에는 allowlist나 기능 제한을 두지 않는다.
7. Hyper-V 기능을 배포할 때 호스트 CLI와 Service GUID 등록도 같은 관리자 배포 단계에서 끝낼 수 있어야 한다.

목표 사용법은 다음과 같다.

```powershell
# 게스트: 최초 1회
.\hv-agent.exe install

# 호스트: 이후 반복 사용
.\hv-agent.exe shell --vm "TestVM"
.\hv-agent.exe exec  --vm "TestVM" "Get-Process"
.\hv-agent.exe run   --vm "TestVM" .\test.ps1
```

## 2. 전체 구조

```text
Hyper-V 호스트                              Windows 게스트

hv-agent.exe shell/exec/run
       │
       │ Hyper-V Socket (VMBus, 네트워크 불필요)
       ▼
HvGuestAgent Windows 서비스
       │
       └─ powershell.exe (LocalSystem)
             ├─ 명령 입력
             ├─ stdout
             ├─ stderr
             └─ exit code
```

통신은 `AF_HYPERV` Hyper-V Socket을 사용한다. TCP 포트, IP 주소, WinRM, 게스트 방화벽 설정은 사용하지 않는다.

호스트와 게스트가 함께 알고 있는 고정 Service GUID 하나를 바이너리에 컴파일한다. 권장 경로는 Hyper-V 기능 설치와 함께 `install-host`를 실행해 GUID를 미리 등록하는 것이다. 누락된 경우 첫 호스트 명령이 등록을 시도하는 호환 경로도 유지한다.

## 3. 의도적으로 넣지 않는 기능

내부 테스트 전용이고 간편성이 우선이므로 다음은 구현하지 않는다.

- 게스트 사용자 이름/암호 입력
- DPAPI credential 파일
- 인증서, PSK, Noise/TLS 암호화
- 호스트–게스트 페어링
- 명령 allowlist
- 명령별 승인 창
- 역할/사용자별 권한 분리
- TCP/HTTP 서버
- 중앙 관리 서버
- 복잡한 상태 머신, trait backend, DI

호스트에 접근할 수 있는 사용자는 해당 게스트에서 `LocalSystem` PowerShell을 실행할 수 있다는 전제로 사용한다. 운영/도메인 VM이 아니라 격리된 내부 테스트 VM만 대상으로 한다.

## 4. 단일 바이너리 실행 모드

하나의 `hv-agent.exe`가 다음 모드를 모두 담당한다.

| 명령 | 실행 위치 | 기능 |
|---|---|---|
| `install` | 게스트 | 자기 복사, Windows 서비스 등록 및 시작 |
| `install-host` | 호스트 | 호스트 CLI 복사와 Hyper-V Socket Service GUID 등록 |
| `uninstall` | 게스트 | 서비스와 설치 파일 제거 |
| `service` | 게스트/SCM | Hyper-V Socket listener와 PowerShell 실행 |
| `status` | 게스트 | 설치 및 서비스 상태 확인 |
| `shell --vm` | 호스트 | 대화형 관리자 PowerShell 연결 |
| `exec --vm` | 호스트 | 한 개 PowerShell 명령 실행 |
| `run --vm` | 호스트 | `.ps1` 파일 실행 |
| `ping --vm` | 호스트 | 에이전트 준비 상태 확인 |
| `wait --vm` | 호스트 | 재부팅 후 서비스가 준비될 때까지 대기 |

## 5. 게스트 설치

### 5.1 설치 명령

수동 경로는 게스트의 관리자 PowerShell에서 실행한다. UAC 무표시 배포는 16절처럼 Windows Setup의 SYSTEM 단계에서 같은 명령을 실행한다.

```powershell
.\hv-agent.exe install
```

`install` 처리 순서:

1. 관리자 권한인지 확인한다.
2. Hyper-V Windows 게스트인지 확인한다.
3. 설치 폴더를 만든다.
4. 현재 EXE를 고정 경로로 복사한다.
5. Windows 서비스를 등록한다.
6. 서비스 시작 유형을 `Automatic`으로 설정한다.
7. 서비스 계정을 `LocalSystem`으로 설정한다.
8. 서비스를 즉시 시작한다.
9. listener가 준비됐는지 로컬 상태를 확인한다.
10. `installed and ready`를 출력한다.

고정 경로:

```text
C:\Program Files\HvAgent\hv-agent.exe
```

서비스 설정:

```text
Service name : HvGuestAgent
Display name : Hyper-V Guest PowerShell Agent
Binary path  : "C:\Program Files\HvAgent\hv-agent.exe" service
Account      : LocalSystem
Start type   : Automatic
```

서비스가 비정상 종료되면 SCM이 5초 후 다시 시작하도록 단순 복구 정책 하나만 설정한다.

### 5.2 재설치/업데이트

같은 명령을 다시 실행하면 업데이트로 처리한다.

```powershell
.\hv-agent-new.exe install
```

순서:

1. 기존 서비스 중지
2. 설치된 EXE 교체
3. 서비스 설정 재확인
4. 서비스 시작
5. 새 버전 응답 확인

별도 updater나 버전 서버는 만들지 않는다.

### 5.3 제거

```powershell
"C:\Program Files\HvAgent\hv-agent.exe" uninstall
```

서비스 중지와 등록 해제 후 `C:\Program Files\HvAgent`만 제거한다. VM, VHDX, 체크포인트, Hyper-V 설정은 변경하지 않는다.

## 6. 게스트 서비스

### 6.1 시작 흐름

`service` 모드는 SCM이 실행한다.

1. SCM에 `START_PENDING` 보고
2. Winsock 초기화
3. `AF_HYPERV`, `SOCK_STREAM`, `HV_PROTOCOL_RAW` 소켓 생성
4. 고정 Service GUID와 wildcard VM ID에 bind
5. `listen`
6. SCM에 `RUNNING` 보고
7. 호스트 연결 accept
8. 요청에 따라 PowerShell 실행

소켓이 실제로 listen 상태가 된 뒤에만 서비스가 `RUNNING`이라고 보고한다.

### 6.2 권한

서비스는 `LocalSystem`으로 동작한다. 따라서 호스트가 실행한 PowerShell도 기본적으로 다음 권한을 가진다.

```text
NT AUTHORITY\SYSTEM
```

이는 로그인 중인 Administrator 사용자와 다르다. 사용자 바탕 화면, HKCU, 사용자별 네트워크 드라이브는 보이지 않을 수 있다. 이 도구의 목적은 시스템 관리와 테스트 자동화이며 GUI 프로그램 조작은 범위에서 제외한다.

### 6.3 동시 실행

구현을 단순하게 유지하기 위해 한 번에 PowerShell 세션 하나만 허용한다.

- 실행 중 새 연결이 오면 `busy` 반환
- 기존 세션이 끝나면 다음 연결 허용
- 별도 큐는 만들지 않음
- 동시에 여러 테스트가 필요해질 때만 확장

## 7. 호스트 사용

### 7.1 최초 호스트 실행

권장 설치는 Hyper-V 기능과 함께 한 번 실행하는 다음 스크립트다.

```powershell
.\scripts\install-with-hyperv.ps1 `
    -AgentPath .\target\release\hv-agent.exe `
    -AuthorizedPrincipal 'CONTOSO\HvTesters' `
    -Restart
```

스크립트는 Hyper-V와 관리 도구를 활성화하고 `-AuthorizedPrincipal`로 명시한 사용자/그룹을 로컬 `Hyper-V Administrators`에 추가한 뒤 `hv-agent.exe install-host`를 호출한다. `install-host`는 호스트 바이너리를 `C:\Program Files\HvAgent\hv-agent.exe`에 복사하고 고정 Service GUID를 HKLM에 등록한다. 이 단계를 이미 승격된 OS 배포 또는 SYSTEM 컨텍스트에서 실행하면 사용자가 UAC를 보지 않는다. 승인 계정 옵션을 생략하면 기존 권한은 그대로 유지되고 어떤 사용자도 자동 승격되지 않는다. 새 로컬 그룹 권한은 대상 사용자가 다시 로그인한 뒤 적용된다.

이후 일반 사용자 콘솔에서 다음과 같이 실행한다.

```powershell
& "$env:ProgramFiles\HvAgent\hv-agent.exe" ping --vm "TestVM"
```

호스트 명령은 내부에서 다음을 처리한다.

1. `Get-VM -Name "TestVM"`으로 VM ID 조회
2. 고정 Service GUID의 호스트 레지스트리 등록 여부 확인
3. 배포 누락 시 자동 등록 시도
4. 정확한 VM ID + Service GUID로 연결
5. 에이전트 버전과 `ready` 응답 표시

호스트 레지스트리에 Service GUID를 처음 등록할 때는 관리자 권한이 필요하다. 일반 사용자 첫 명령에서 누락이 발견되면 프로그램은 스스로 승격하거나 UAC를 띄우지 않고 `install-host`를 관리자 배포 단계에서 실행하라는 오류를 반환한다.

### 7.2 기본 VM 저장

반복 입력을 줄이기 위해 한 번 선택한 VM 이름을 저장할 수 있다.

```powershell
.\hv-agent.exe use "TestVM"
.\hv-agent.exe shell
.\hv-agent.exe exec "hostname"
```

설정에는 VM 이름과 VM ID만 저장한다. 암호나 키는 없다.

```text
%LOCALAPPDATA%\HvAgent\config.toml
```

### 7.3 한 줄 명령

```powershell
.\hv-agent.exe exec --vm "TestVM" "whoami; Get-Service"
```

동작:

1. 게스트 서비스 연결
2. `Exec` 요청과 UTF-8 스크립트 전송
3. 게스트에서 PowerShell 시작
4. stdout/stderr 실시간 표시
5. PowerShell 종료 코드로 호스트 프로세스 종료

명령 길이와 실행 시간에는 인위적인 제한을 두지 않는다. 출력은 메모리에 전부 모으지 않고 즉시 스트리밍한다.

### 7.4 스크립트 실행

```powershell
.\hv-agent.exe run --vm "TestVM" .\test.ps1
```

호스트가 `.ps1` 내용을 읽어 게스트로 전송한다. 게스트에 파일을 미리 복사하지 않는다. 스크립트 인수는 `--` 뒤에 전달한다.

```powershell
.\hv-agent.exe run .\test.ps1 -- -Mode Full -Count 10
```

### 7.5 대화형 셸

```powershell
.\hv-agent.exe shell --vm "TestVM"
```

게스트 서비스는 `powershell.exe -NoLogo -NoProfile`을 시작하고 stdin/stdout/stderr를 호스트에 연결한다.

지원 범위:

- 일반 PowerShell 명령
- 파이프라인
- 여러 줄 입력
- 장시간 실행
- Ctrl+C로 현재 PowerShell 종료
- `exit`로 세션 종료

GUI, UAC 창, 사용자 데스크톱 상호작용은 지원하지 않는다. 초기 버전은 파이프 기반 셸로 구현하고, 콘솔 호환성 문제가 실제로 확인될 때만 ConPTY를 추가한다.

### 7.6 게스트 재부팅

PowerShell에서 `Restart-Computer -Force`를 실행하면 연결은 끊어진다.

```powershell
.\hv-agent.exe exec "Restart-Computer -Force"
.\hv-agent.exe wait --vm "TestVM"
```

`wait`는 2초마다 Hyper-V Socket 연결을 시도하고 게스트 서비스의 `ready` 응답을 받으면 종료한다. VM이 단순히 `Running`인 상태는 준비 완료로 보지 않는다.

## 8. 단순 프로토콜

암호화와 인증은 없지만, 잘못된 데이터로 프로세스가 깨지지 않도록 최소 framing은 둔다.

```text
Header:
  magic   = "HVAG"
  version = 1
  type    = Ping | Exec | Shell | Stdin | Stdout | Stderr | Exit | Cancel
  length  = u32 little-endian

Payload:
  UTF-8 bytes
```

규칙:

- magic/version이 다르면 연결 종료
- 프레임은 최대 16 MiB
- 큰 stdout/stderr는 64 KiB 이하 프레임으로 나눠 스트리밍
- PowerShell 스크립트가 16 MiB보다 크면 여러 `Stdin` 프레임으로 전송
- 인증/nonce/replay cache/키 교환 없음
- 연결 하나가 세션 하나

## 9. PowerShell 실행

게스트 서비스는 고정 경로를 사용한다.

```text
%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe
```

`exec/run`:

```text
powershell.exe -NoLogo -NoProfile -NonInteractive -Command -
```

`shell`:

```text
powershell.exe -NoLogo -NoProfile
```

기본 환경:

```powershell
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding  = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
```

실행 정책은 기본 Windows 설정을 따른다. `-ExecutionPolicy Bypass`는 기본으로 넣지 않는다.

PowerShell stdin/stdout/stderr는 익명 파이프로 연결한다. stdout와 stderr는 별도 스레드가 읽어 파이프 교착을 막는다.

## 10. Rust 프로젝트 구조

하나의 Cargo 패키지와 하나의 바이너리만 사용한다.

```text
Cargo.toml
Cargo.lock
src/
  main.rs                 # CLI와 실행 모드 분기
  error.rs                # 짧은 사용자 오류
  model/
    execution.rs          # 실행 요청
    guest_service.rs      # 서비스 상수와 상태
    protocol.rs           # frame과 payload
    vm.rs                 # VM 선택과 해석 결과
  service/
    config.rs             # 기본 VM 이름/ID
    guest.rs              # SCM 진입점, listener, stop 처리
    host.rs               # Get-VM, GUID 등록, 연결과 호스트 명령
    installation.rs       # 호스트/게스트 설치와 업데이트
    powershell.rs         # 프로세스와 파이프 연결
    transport.rs          # AF_HYPERV connect/bind/listen/accept
scripts/
  install-with-hyperv.ps1 # Hyper-V + 호스트 구성 요소 설치
```

예상 의존성:

- `clap`: CLI
- `windows` 또는 `windows-sys`: SCM, Winsock, 레지스트리, 프로세스 API
- 기본 VM 설정은 작은 고정 형식만 직접 읽고 써서 추가 직렬화 의존성을 두지 않음
- 공통 오류도 표준 라이브러리만 사용

async runtime, 웹 서버, 데이터베이스, 로깅 프레임워크는 넣지 않는다. blocking socket과 필요한 stdout/stderr 리더 스레드만 사용한다.

## 11. 구현 단계

### 단계 1 — 게스트 서비스

구현 상태: 코드와 단위 빌드 완료. 실제 테스트 VM의 SCM/Hyper-V Socket 통합 시험은 남아 있다.

- Cargo 프로젝트 생성
- `install`, `service`, `status`, `uninstall`
- LocalSystem 자동 시작 서비스
- Hyper-V Socket listener
- `ping` 응답

완료 기준:

```powershell
# 게스트
.\hv-agent.exe install

# 호스트
.\hv-agent.exe ping --vm "TestVM"
```

### 단계 2 — 명령 실행

구현 상태: 프로토콜, `exec`, `run`, 출력 스트리밍과 종료 코드 처리를 구현했다. 실제 호스트-게스트 통합 시험은 남아 있다.

- 단순 프로토콜
- `exec`
- stdout/stderr/exit code
- UTF-8/한글 출력

완료 기준:

```powershell
.\hv-agent.exe exec --vm "TestVM" "whoami; hostname"
```

출력에 `nt authority\system`과 정확한 게스트 이름이 나온다.

### 단계 3 — 반복 사용 편의

구현 상태: `use`, `run`, `shell`, `wait`, 안전한 재설치 흐름을 구현했다. `shell` 파이프는 로컬 프로세스 시험을 통과했으며 Hyper-V Socket 종단 간 시험은 남아 있다.

- `use`
- `run`
- `shell`
- `wait`
- 재설치 방식 업데이트

완료 기준: 최초 설치 후 게스트 로그인이나 credential 입력 없이 모든 명령을 반복 실행한다.

### 단계 4 — 안정화

구현 상태: 5초 서비스 복구, frame 크기/형식 검사, 출력 스트리밍, `shell` Ctrl+C 취소와 release 빌드 경로를 구현했다. 서비스 강제 종료, 게스트 재부팅, 연결 단절의 테스트 VM 검증은 남아 있다.

- 서비스 강제 종료 후 자동 복구
- 게스트 재부팅 후 재접속
- 큰 출력 스트리밍
- Ctrl+C 취소
- 잘린/잘못된 프레임 처리
- release 빌드

## 12. 시험 계획

### 빌드

```powershell
cargo fmt --all -- --check
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo build --release
```

### 통합 시험

| 시험 | 기대 결과 |
|---|---|
| SYSTEM 컨텍스트 `install-with-hyperv.ps1` | Hyper-V/관리 도구와 호스트 CLI/GUID가 설치되고 UAC UI 없음 |
| 일반 사용자 호스트 명령 | 사전 등록된 GUID를 사용하며 승격/UAC 없음 |
| 게스트 관리자 `install` | 서비스 Automatic/LocalSystem/Running |
| 같은 파일 `install` 재실행 | 기존 서비스 업데이트 후 정상 연결 |
| 사전 설치 후 호스트 최초 `ping` | 레지스트리 쓰기나 승격 없이 ready |
| 두 번째 `ping` | 추가 설정 없이 즉시 성공 |
| `exec "whoami"` | `nt authority\system` |
| 게스트 NIC 비활성화 | 계속 연결 성공 |
| `run test.ps1` | 파일 사전 복사 없이 실행 |
| `shell` | 명령 입력, 출력, `exit` 정상 |
| 무한/장시간 명령 | 인위적 timeout 없이 계속 실행 |
| Ctrl+C | 현재 PowerShell 종료 및 연결 정리 |
| 게스트 재부팅 | 로그인 전 서비스 자동 시작 |
| `wait` | 실제 agent ready 이후 성공 |
| 서비스 프로세스 강제 종료 | SCM이 5초 후 재시작 |
| 잘못된 VM 이름 | 다른 VM에 실행하지 않고 오류 |
| 동명 VM ID 변경 | 저장 ID와 불일치 경고 |
| 한글 stdout/stderr | 깨짐 없이 스트리밍 |
| `uninstall` | 서비스와 설치 폴더만 제거 |

시험은 기존 기준 VM/VHDX를 변경하지 않고 테스트용 VM 또는 복구 가능한 체크포인트에서 진행한다. 프로그램 자체는 VM, VHDX, 체크포인트를 생성하거나 삭제하지 않는다.

## 13. 최종 인수 기준

1. 사용자가 EXE 하나만 게스트에 복사하면 된다.
2. 게스트에서 관리자 권한 `install` 한 번 또는 Windows Setup의 SYSTEM 설치로 설정이 끝난다.
3. 게스트 재부팅 뒤 사용자 로그인 없이 서비스가 다시 실행된다.
4. 호스트에서 게스트 사용자 이름과 암호를 요구하지 않는다.
5. 호스트에서 `exec`, `run`, `shell`로 제한 없는 PowerShell을 실행한다.
6. 게스트 UAC 창이 표시되지 않는다.
7. 네트워크/IP/WinRM 설정이 필요 없다.
8. Hyper-V 설치 단계에서 호스트 Service GUID가 미리 등록되며, 누락 시에만 첫 명령이 호환 등록을 시도한다.
9. 출력이 실시간으로 전달되고 PowerShell 종료 코드가 보존된다.
10. 기존 Hyper-V VM/VHDX/체크포인트를 자동 변경하거나 삭제하지 않는다.

## 14. 공식 기술 근거

- [Microsoft: Make your own integration services](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/make-integration-service) — Hyper-V Socket, `AF_HYPERV`, VM ID와 Service GUID, 호스트 GUID 등록
- [Microsoft: CreateServiceW](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-createservicew) — LocalSystem Windows 서비스와 자동 시작
- [Microsoft: LocalSystem account](https://learn.microsoft.com/en-us/windows/win32/services/localsystem-account) — SYSTEM 권한과 사용자 세션 차이
- [Microsoft: windows-rs](https://github.com/microsoft/windows-rs) — Rust에서 Windows API 사용
- [Microsoft: Install Hyper-V in Windows and Windows Server](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/get-started/install-hyper-v) — 서버/클라이언트 Hyper-V PowerShell 설치 명령
- [Microsoft: RunSynchronousCommand](https://learn.microsoft.com/en-us/windows-hardware/customize/desktop/unattend/microsoft-windows-deployment-runsynchronous-runsynchronouscommand) — `specialize` 단계 SYSTEM 컨텍스트
- [Microsoft: Add a Custom Script to Windows Setup](https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/add-a-custom-script-to-windows-setup?view=windows-11) — `SetupComplete.cmd` 실행 권한과 적용 제한

## 15. 고정 기본값

- 단일 파일: `hv-agent.exe`
- 서비스: `HvGuestAgent`
- 설치 경로: `C:\Program Files\HvAgent\hv-agent.exe`
- 실행 계정: `LocalSystem`
- 시작 유형: `Automatic`
- 통신: Hyper-V Socket 한 종류
- Service GUID: 소스에 고정된 제품 GUID 하나
- 인증/암호화: 없음
- 동시 세션: 1개
- 명령 timeout: 없음
- 출력: 실시간 스트리밍
- PowerShell: 64비트 Windows PowerShell 5.1
- 대상: Windows 10/Server 2016 이상 x64 Hyper-V 게스트

## 16. UAC 무표시 배포 플랜

### 16.1 보안 경계

표준 사용자가 HKLM, Windows 기능, SCM을 변경하면서 동시에 Windows의 승격 경계를 건너뛰는 정상적인 방법은 없다. 따라서 “UAC를 전혀 겪지 않음”은 UAC를 비활성화하거나 우회한다는 뜻이 아니라, 권한이 필요한 작업을 사용자가 로그인하기 전의 SYSTEM 배포 단계에서 완료한다는 뜻으로 정의한다.

다음은 하지 않는다.

- `EnableLUA=0` 또는 UAC 알림 수준 하향
- 저장된 관리자 암호, 자동 승인 도구, 임의의 예약 작업으로 승격 우회
- 기존 VM/VHDX를 자동 마운트해 에이전트를 주입
- `hv-agent` 실행 때마다 `runas` 또는 자기 승격 요청

### 16.2 호스트: Hyper-V와 동시 설치

OS 이미지 빌드, Windows Autopilot/장치 관리, 구성 관리 에이전트, 또는 그 밖의 승인된 SYSTEM 배포 단계에서 다음을 실행한다.

```powershell
powershell.exe -NoLogo -NoProfile -ExecutionPolicy RemoteSigned `
  -File .\scripts\install-with-hyperv.ps1 `
  -AgentPath .\hv-agent.exe `
  -AuthorizedPrincipal 'CONTOSO\HvTesters' `
  -Restart
```

이 한 단계가 수행하는 변경은 Hyper-V 기능과 관리 도구 활성화, 명시된 계정의 `Hyper-V Administrators` 가입, 호스트 바이너리 복사, 고정 Service GUID의 HKLM 등록, 필요 시 재부팅뿐이다. VM, VHDX, 체크포인트는 건드리지 않는다. 스크립트에는 `#Requires -RunAsAdministrator`가 있지만 자기 승격 코드는 없으므로 SYSTEM 배포에서는 UAC UI가 생기지 않고 일반 사용자 실행은 실패 폐쇄된다. 이 로컬 그룹은 Hyper-V 호스트 관리 권한을 주므로 개별 사용자보다 전용 관리 그룹을 지정하고 구성원 범위를 좁게 유지한다.

수동 설치만 가능한 PC에서는 관리자가 승격된 PowerShell을 한 번 열어 같은 스크립트를 실행할 수 있다. 이 경우에는 최초 UAC 한 번이 필요하므로 “무표시 배포”가 아니라 수동 대체 경로다.

### 16.3 게스트: Windows Setup 중 설치

Hyper-V 호스트 기능 설치는 게스트 파일 시스템 내부를 바꾸지 않는다. 게스트 UAC도 보이지 않게 하려면 테스트 VM 기준 이미지 생성 시 `hv-agent.exe`를 Windows Setup payload에 포함하고 unattend의 `specialize` 단계 `Microsoft-Windows-Deployment/RunSynchronousCommand`에서 다음 명령을 실행한다. Microsoft 문서상 이 단계는 SYSTEM 컨텍스트다.

```text
%WINDIR%\Setup\Scripts\hv-agent.exe install
```

단순 기준 이미지에서는 `%WINDIR%\Setup\Scripts\SetupComplete.cmd`를 사용할 수도 있다. 이 스크립트도 LocalSystem 권한으로 실행된다.

```bat
@echo off
"%WINDIR%\Setup\Scripts\hv-agent.exe" install
if errorlevel 1 exit /b %errorlevel%
```

단, Microsoft 문서에 따르면 OEM 제품 키를 쓰는 일부 에디션에서는 `SetupComplete.cmd`가 비활성화된다(Enterprise와 Windows Server는 예외). 따라서 재사용 가능한 기본안은 `specialize/RunSynchronousCommand`이고, `SetupComplete.cmd`는 대상 에디션과 라이선스가 확인된 경우에만 사용한다. Windows Setup은 `SetupComplete.cmd`의 종료 코드를 검증하지 않으므로, 별도 배포 로그와 첫 부팅 서비스 검증도 필수다.

설치 완료 후 기준 이미지를 종료하고 승인된 이미지/템플릿 절차로 복제한다. 이 프로젝트의 스크립트가 기준 VHDX나 기존 VM을 직접 수정하지는 않는다. 이미 존재하는 게스트는 해당 게스트 안의 승인된 관리자/SYSTEM 배포 채널로 한 번 설치해야 하며, 호스트 설치만으로 이를 생략할 수 없다.

### 16.4 검증 게이트

배포 파이프라인은 다음을 확인한 뒤 이미지를 배포 가능 상태로 표시한다.

```powershell
# 호스트
Get-WindowsOptionalFeature -Online -FeatureName Microsoft-Hyper-V
Test-Path "$env:ProgramFiles\HvAgent\hv-agent.exe"
Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices\{f2e73c1b-4a5d-4af7-a856-c9eb8c7443aa}'
Get-LocalGroupMember -Group (Get-LocalGroup -SID 'S-1-5-32-578').Name

# 게스트 이미지의 첫 부팅 후
Get-CimInstance Win32_Service -Filter "Name='HvGuestAgent'" |
  Select-Object Name, StartMode, State, StartName
```

최종 종단 간 게이트는 일반 사용자 호스트 콘솔에서 `ping`, `exec "whoami"`, `shell`을 실행했을 때 UAC가 나타나지 않고 게스트 응답이 `NT AUTHORITY\SYSTEM`인지 확인하는 것이다. 단순히 VM이 `Running`인 것은 준비 증거로 사용하지 않고 `ping/ready`를 사용한다.
