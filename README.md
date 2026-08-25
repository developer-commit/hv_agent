# hv-agent

Hyper-V 호스트에서 격리된 테스트 게스트의 `LocalSystem` PowerShell을 실행하는 단일 바이너리 도구입니다. 통신에는 네트워크가 아닌 Hyper-V Socket(VMBus)을 사용합니다.

현재 구현된 경로:

- 게스트 `install`, 안전한 재설치/업데이트, `uninstall`, `status`
- SCM 자동 시작 및 5초 재시작 복구 정책을 쓰는 `HvGuestAgent` 서비스
- 호스트 `install-host`, `ping`, `wait`, `use`
- `exec`, 로컬 `.ps1` 전송용 `run`, 대화형 `shell`
- stdout/stderr 스트리밍, 종료 코드 반환, `shell`의 Ctrl+C 취소
- Hyper-V 기능과 호스트 구성 요소를 한 관리자 배포 단계에서 설치하는 스크립트

이 도구는 인증이나 명령 제한이 없는 내부 테스트 도구입니다. 신뢰할 수 있는 사용자가 관리하는 격리 VM에만 사용하십시오. 프로그램은 기존 VM, VHDX, 체크포인트를 만들거나 수정하거나 삭제하지 않습니다.

## 일반 사용

게스트 서비스는 최초 한 번 설치합니다.

```powershell
# 게스트의 관리자 또는 SYSTEM 배포 단계
.\hv-agent.exe install
```

호스트에서는 VM을 한 번 저장한 뒤 반복 사용합니다.

```powershell
$HvAgent = "$env:ProgramFiles\HvAgent\hv-agent.exe"
& $HvAgent use "TestVM"
& $HvAgent ping
& $HvAgent exec "whoami; hostname"
& $HvAgent run .\test.ps1 -- -Mode Full
& $HvAgent shell
```

`use`는 VM 이름과 당시 VM ID를 `%LOCALAPPDATA%\HvAgent\config.toml`에 저장합니다. 저장한 ID가 사라지고 같은 이름의 다른 VM이 나타나면 자동으로 연결하지 않고 다시 `use`하라는 오류를 냅니다.

## Hyper-V와 호스트 구성 요소 동시 설치

릴리스 바이너리를 만든 다음, 이미 승격된 PowerShell 또는 SYSTEM 배포 컨텍스트에서 실행합니다.

```powershell
cargo build --release
.\scripts\install-with-hyperv.ps1 `
    -AgentPath .\target\release\hv-agent.exe `
    -AuthorizedPrincipal 'CONTOSO\HvTesters' `
    -Restart
```

스크립트는 한 순서로 다음을 수행합니다.

1. Windows Server에서는 `Install-WindowsFeature Hyper-V -IncludeManagementTools`, 클라이언트 Windows에서는 `Enable-WindowsOptionalFeature Microsoft-Hyper-V -All`을 실행합니다.
2. `hv-agent.exe install-host`로 바이너리를 `C:\Program Files\HvAgent`에 복사합니다.
3. `-AuthorizedPrincipal`로 명시한 사용자/그룹만 로컬 `Hyper-V Administrators`에 추가합니다.
4. Hyper-V Socket Service GUID를 호스트 HKLM에 미리 등록합니다.
5. 필요한 경우 마지막에 한 번 재부팅합니다.

스크립트는 스스로 UAC 승격을 요청하지 않습니다. 일반 사용자가 직접 실행하면 관리자 권한 오류로 중단합니다. 사용자가 UAC를 전혀 보지 않게 하려면 OS 배포, 장치 관리, 이미지 빌드처럼 이미 SYSTEM인 단계에서 실행해야 합니다. UAC를 끄거나 `EnableLUA=0`으로 바꾸는 방식은 사용하지 않습니다. `-AuthorizedPrincipal`을 생략하면 어떤 계정도 추가 권한을 받지 않으며, 기존 관리자 또는 기존 `Hyper-V Administrators` 구성원만 호스트 명령을 사용할 수 있습니다. 새 그룹 권한은 대상 사용자가 다시 로그인한 뒤 적용됩니다.

게스트까지 무인 설치하는 정확한 배포 플랜은 [구현 계획서의 “UAC 무표시 배포 플랜”](./IMPLEMENTATION_PLAN.md#16-uac-무표시-배포-플랜)을 따르십시오. Hyper-V 호스트 설치만으로 기존 또는 미래의 모든 게스트 안에 서비스를 넣을 수는 없으므로, 게스트 기준 이미지의 Windows Setup 단계에서 별도로 설치합니다.

## 코드 구조

```text
src/
  main.rs                 # CLI 파싱 후 service 함수로 직접 전달
  error.rs                # 짧은 공통 오류
  service/
    config.rs             # 기본 VM 이름/ID 저장
    installation.rs       # 게스트 서비스 및 호스트 CLI 설치
    guest.rs              # SCM 게스트 에이전트 런타임
    host.rs               # VM 선택, ping/wait, exec/run/shell
    powershell.rs         # PowerShell 프로세스와 파이프
    transport.rs          # AF_HYPERV socket과 frame 송수신
  model/                  # VM, 실행 요청, 프로토콜, 서비스 상태
scripts/
  install-with-hyperv.ps1 # Hyper-V + 호스트 구성 요소 동시 설치
```

`main.rs → service 함수 → model`의 직접 흐름만 사용합니다. 실제 필요가 생기기 전에는 repository, manager, factory, backend trait 계층을 추가하지 않습니다.

## 개발 확인

```powershell
cargo fmt --all -- --check
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo build --release
```

MSVC 대상은 `.cargo/config.toml`에서 CRT를 정적으로 링크하므로 별도 Visual C++ 런타임 설치가 필요하지 않습니다. 실제 SCM/Hyper-V Socket 통합 시험은 기존 기준 VM이 아닌 전용 테스트 VM 또는 복구 가능한 체크포인트에서 수행하십시오.
