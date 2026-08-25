use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Console::{CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegSetValueExW,
};
use windows_sys::core::GUID;

use crate::error::{AppError, AppResult};
use crate::model::{
    AgentInfo, AgentRequest, ExecutionRequest, ExecutionSource, FrameKind, ProcessExit, ResolvedVm,
    SERVICE_GUID_TEXT, VmSelector,
};

use super::config;
use super::transport::{HvSocket, Winsock};

const GUEST_COMMUNICATION_SERVICES: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices";
static SHELL_CANCEL_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn ping(target: VmSelector) -> AppResult<AgentInfo> {
    ensure_service_guid_registered()?;
    let resolved = resolve_target(target)?;
    let vm_id = parse_guid(&resolved.id)?;
    let _winsock = Winsock::start()?;
    ping_vm(vm_id)
}

pub fn wait_until_ready(target: VmSelector, timeout: Duration) -> AppResult<AgentInfo> {
    ensure_service_guid_registered()?;
    let resolved = resolve_target(target)?;
    let vm_id = parse_guid(&resolved.id)?;
    let _winsock = Winsock::start()?;
    let deadline = Instant::now() + timeout;
    loop {
        let error = match ping_vm(vm_id) {
            Ok(info) => return Ok(info),
            Err(error) => error,
        };

        if Instant::now() >= deadline {
            return Err(AppError::operation(
                "wait for guest agent",
                error.to_string(),
            ));
        }
        thread::sleep(Duration::from_secs(2));
    }
}

pub fn set_default_vm(name: String) -> AppResult<()> {
    let selector = VmSelector::try_from(Some(name)).map_err(AppError::invalid_input)?;
    let resolved = resolve_target(selector)?;
    let path = config::save_default_vm(&resolved)?;
    println!(
        "default VM: {} ({})\nconfiguration: {}",
        resolved.name,
        resolved.id,
        path.display()
    );
    Ok(())
}

pub fn execute(request: ExecutionRequest) -> AppResult<()> {
    let ExecutionRequest { target, source } = request;
    let (script, arguments) = match source {
        ExecutionSource::InteractiveShell => return interactive_shell(target),
        source => prepare_execution(source)?,
    };
    ensure_service_guid_registered()?;
    let resolved = resolve_target(target)?;
    let vm_id = parse_guid(&resolved.id)?;
    let _winsock = Winsock::start()?;
    let socket = HvSocket::connect_to_vm(vm_id)?;
    let request = AgentRequest::Execute { script, arguments };
    let payload = request.encode_payload()?;
    socket.send_frame(FrameKind::Execute, &payload)?;

    loop {
        let (header, payload) = socket.receive_frame()?;
        match header.kind {
            FrameKind::Stdout => {
                std::io::stdout()
                    .write_all(&payload)
                    .map_err(|error| AppError::io("write guest stdout", error))?;
                std::io::stdout()
                    .flush()
                    .map_err(|error| AppError::io("flush guest stdout", error))?;
            }
            FrameKind::Stderr => {
                std::io::stderr()
                    .write_all(&payload)
                    .map_err(|error| AppError::io("write guest stderr", error))?;
                std::io::stderr()
                    .flush()
                    .map_err(|error| AppError::io("flush guest stderr", error))?;
            }
            FrameKind::Exit => {
                let exit = ProcessExit::decode_payload(&payload)?;
                if exit.code == 0 {
                    return Ok(());
                }
                return Err(AppError::operation(
                    "guest PowerShell",
                    format!("process exited with code {}", exit.code),
                ));
            }
            FrameKind::Error => {
                return Err(AppError::operation(
                    "guest agent",
                    String::from_utf8_lossy(&payload),
                ));
            }
            kind => {
                return Err(AppError::operation(
                    "guest PowerShell",
                    format!("unexpected response {kind:?}"),
                ));
            }
        }
    }
}

fn interactive_shell(target: VmSelector) -> AppResult<()> {
    ensure_service_guid_registered()?;
    let resolved = resolve_target(target)?;
    let vm_id = parse_guid(&resolved.id)?;
    let _winsock = Winsock::start()?;
    let socket = Arc::new(HvSocket::connect_to_vm(vm_id)?);
    socket.send_frame(FrameKind::StartShell, &[])?;

    let _console_handler = ConsoleControlHandler::install()?;
    let input_socket = Arc::clone(&socket);
    let _input_thread = thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut stdin = stdin.lock();
        let mut buffer = [0_u8; 4096];
        loop {
            match stdin.read(&mut buffer) {
                Ok(0) => {
                    let _ = input_socket.send_frame(FrameKind::Cancel, &[]);
                    return;
                }
                Ok(read) => {
                    if input_socket
                        .send_frame(FrameKind::Stdin, &buffer[..read])
                        .is_err()
                    {
                        return;
                    }
                }
                Err(_) => {
                    let _ = input_socket.send_frame(FrameKind::Cancel, &[]);
                    return;
                }
            }
        }
    });

    let cancel_thread_stop = Arc::new(AtomicBool::new(false));
    let cancel_socket = Arc::clone(&socket);
    let cancel_stop = Arc::clone(&cancel_thread_stop);
    let cancel_thread = thread::spawn(move || {
        while !cancel_stop.load(Ordering::Acquire) {
            if SHELL_CANCEL_REQUESTED.swap(false, Ordering::AcqRel) {
                let _ = cancel_socket.send_frame(FrameKind::Cancel, &[]);
            }
            thread::sleep(Duration::from_millis(25));
        }
    });

    let result = (|| -> AppResult<()> {
        loop {
            let (header, payload) = socket.receive_frame()?;
            match header.kind {
                FrameKind::Stdout => {
                    std::io::stdout()
                        .write_all(&payload)
                        .and_then(|()| std::io::stdout().flush())
                        .map_err(|error| AppError::io("write interactive guest stdout", error))?;
                }
                FrameKind::Stderr => {
                    std::io::stderr()
                        .write_all(&payload)
                        .and_then(|()| std::io::stderr().flush())
                        .map_err(|error| AppError::io("write interactive guest stderr", error))?;
                }
                FrameKind::Exit => {
                    let exit = ProcessExit::decode_payload(&payload)?;
                    if exit.code == 0 {
                        return Ok(());
                    }
                    return Err(AppError::operation(
                        "interactive guest PowerShell",
                        format!("process exited with code {}", exit.code),
                    ));
                }
                FrameKind::Error => {
                    return Err(AppError::operation(
                        "guest agent",
                        String::from_utf8_lossy(&payload),
                    ));
                }
                kind => {
                    return Err(AppError::operation(
                        "interactive guest PowerShell",
                        format!("unexpected response {kind:?}"),
                    ));
                }
            }
        }
    })();

    cancel_thread_stop.store(true, Ordering::Release);
    socket.shutdown();
    let _ = cancel_thread.join();
    result
}

fn prepare_execution(source: ExecutionSource) -> AppResult<(Vec<u8>, Vec<String>)> {
    match source {
        ExecutionSource::Command(parts) => {
            let command = os_strings_to_strings(parts)?.join(" ");
            if command.trim().is_empty() {
                return Err(AppError::invalid_input(
                    "PowerShell command cannot be empty",
                ));
            }
            Ok((command.into_bytes(), Vec::new()))
        }
        ExecutionSource::ScriptFile { path, arguments } => {
            let script = fs::read(&path)
                .map_err(|error| AppError::io("read local PowerShell script", error))?;
            std::str::from_utf8(&script)
                .map_err(|_| AppError::invalid_input("PowerShell script must be UTF-8 encoded"))?;
            Ok((script, os_strings_to_strings(arguments)?))
        }
        ExecutionSource::InteractiveShell => {
            unreachable!("interactive shells use interactive_shell")
        }
    }
}

fn os_strings_to_strings(values: Vec<OsString>) -> AppResult<Vec<String>> {
    values
        .into_iter()
        .map(|value| {
            value.into_string().map_err(|_| {
                AppError::invalid_input("PowerShell command and arguments must be valid Unicode")
            })
        })
        .collect()
}

fn ping_vm(vm_id: GUID) -> AppResult<AgentInfo> {
    let socket = HvSocket::connect_to_vm(vm_id)?;
    socket.set_request_timeout()?;
    socket.send_frame(FrameKind::Ping, &[])?;
    let (header, payload) = socket.receive_frame()?;

    match header.kind {
        FrameKind::Ready => AgentInfo::decode_payload(&payload).map_err(Into::into),
        FrameKind::Error => Err(AppError::operation(
            "ping guest agent",
            String::from_utf8_lossy(&payload),
        )),
        kind => Err(AppError::operation(
            "ping guest agent",
            format!("unexpected response {kind:?}"),
        )),
    }
}

fn resolve_target(target: VmSelector) -> AppResult<ResolvedVm> {
    match target {
        VmSelector::Named(name) => resolve_named_vm(name),
        VmSelector::Default => resolve_default_vm(),
    }
}

fn resolve_named_vm(name: String) -> AppResult<ResolvedVm> {
    let id = query_vm_id("HV_AGENT_VM_NAME", &name, "$env:HV_AGENT_VM_NAME", "name")?;
    ResolvedVm::new(name, id.trim()).map_err(AppError::invalid_input)
}

fn resolve_default_vm() -> AppResult<ResolvedVm> {
    let saved = config::load_default_vm().map_err(|error| {
        AppError::operation(
            "resolve default Hyper-V VM",
            format!("{error}; run `hv-agent use <VM>` first"),
        )
    })?;
    parse_guid(&saved.id)?;

    match query_vm_id(
        "HV_AGENT_VM_ID",
        &saved.id,
        "([guid]$env:HV_AGENT_VM_ID)",
        "ID",
    ) {
        Ok(current_id) => {
            ResolvedVm::new(saved.name, current_id.trim()).map_err(AppError::invalid_input)
        }
        Err(id_error) => match resolve_named_vm(saved.name.clone()) {
            Ok(current) => Err(AppError::operation(
                "resolve default Hyper-V VM",
                format!(
                    "saved VM `{}` had ID {}, but the current VM with that name has ID {}; run `hv-agent use \"{}\"` to accept the replacement",
                    saved.name, saved.id, current.id, saved.name
                ),
            )),
            Err(_) => Err(AppError::operation(
                "resolve default Hyper-V VM",
                format!(
                    "saved VM `{}` ({}) is unavailable: {id_error}",
                    saved.name, saved.id
                ),
            )),
        },
    }
}

fn query_vm_id(
    environment_name: &str,
    environment_value: &str,
    selector: &str,
    selector_description: &'static str,
) -> AppResult<String> {
    let system_root = std::env::var_os("SystemRoot")
        .ok_or_else(|| AppError::operation("resolve PowerShell path", "SystemRoot is not set"))?;
    let powershell = PathBuf::from(system_root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let script = format!(
        concat!(
            "$ErrorActionPreference='Stop';",
            "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);",
            "$vm=Get-VM -{selector_description} {selector} -ErrorAction Stop;",
            "[Console]::Out.Write($vm.Id.Guid)"
        ),
        selector_description = selector_description,
        selector = selector,
    );
    let output = Command::new(powershell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ])
        .env(environment_name, environment_value)
        .output()
        .map_err(|error| AppError::io("run Get-VM", error))?;

    if !output.status.success() {
        return Err(AppError::operation(
            "resolve Hyper-V VM",
            String::from_utf8_lossy(&output.stderr).trim(),
        ));
    }

    String::from_utf8(output.stdout)
        .map_err(|_| AppError::operation("resolve Hyper-V VM", "Get-VM returned invalid UTF-8"))
}

pub(super) fn register_service_guid() -> AppResult<()> {
    ensure_service_guid_registered()
}

fn ensure_service_guid_registered() -> AppResult<()> {
    let path = format!(r"{GUEST_COMMUNICATION_SERVICES}\{SERVICE_GUID_TEXT}");
    let path_wide = wide(&path);
    let mut existing = null_mut();
    let open_result = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            path_wide.as_ptr(),
            0,
            KEY_READ,
            &mut existing,
        )
    };
    if open_result == ERROR_SUCCESS {
        unsafe {
            RegCloseKey(existing);
        }
        return Ok(());
    }
    if open_result != ERROR_FILE_NOT_FOUND && open_result != ERROR_PATH_NOT_FOUND {
        return Err(AppError::os_error(
            "open Hyper-V service GUID registry key",
            open_result as i32,
        ));
    }

    let mut key = null_mut();
    let mut disposition = 0;
    let create_result = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            path_wide.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut key,
            &mut disposition,
        )
    };
    if create_result != ERROR_SUCCESS {
        return Err(AppError::os_error(
            "register Hyper-V service GUID (run install-host from an elevated deployment step)",
            create_result as i32,
        ));
    }
    let key = RegistryKey(key);

    let value_name = wide("ElementName");
    let value = wide("HvAgent Guest PowerShell");
    let value_result = unsafe {
        RegSetValueExW(
            key.0,
            value_name.as_ptr(),
            0,
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * size_of::<u16>()) as u32,
        )
    };
    if value_result != ERROR_SUCCESS {
        return Err(AppError::os_error(
            "write Hyper-V service GUID name",
            value_result as i32,
        ));
    }
    Ok(())
}

struct RegistryKey(HKEY);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
}

struct ConsoleControlHandler;

impl ConsoleControlHandler {
    fn install() -> AppResult<Self> {
        SHELL_CANCEL_REQUESTED.store(false, Ordering::Release);
        let installed = unsafe { SetConsoleCtrlHandler(Some(console_control_handler), 1) };
        if installed == 0 {
            return Err(AppError::last_os_error("install Ctrl+C handler"));
        }
        Ok(Self)
    }
}

impl Drop for ConsoleControlHandler {
    fn drop(&mut self) {
        unsafe {
            SetConsoleCtrlHandler(Some(console_control_handler), 0);
        }
        SHELL_CANCEL_REQUESTED.store(false, Ordering::Release);
    }
}

unsafe extern "system" fn console_control_handler(control: u32) -> i32 {
    if control == CTRL_C_EVENT {
        SHELL_CANCEL_REQUESTED.store(true, Ordering::Release);
        1
    } else {
        0
    }
}

fn parse_guid(value: &str) -> AppResult<GUID> {
    let normalized: String = value
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .chars()
        .filter(|character| *character != '-')
        .collect();
    if normalized.len() != 32 {
        return Err(AppError::invalid_input("VM ID is not a GUID"));
    }
    let value = u128::from_str_radix(&normalized, 16)
        .map_err(|_| AppError::invalid_input("VM ID is not a GUID"))?;
    Ok(GUID::from_u128(value))
}

fn wide(value: &str) -> Vec<u16> {
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(Some(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hyphenated_vm_guid() {
        let parsed = parse_guid("f2e73c1b-4a5d-4af7-a856-c9eb8c7443aa").unwrap();
        let expected = GUID::from_u128(0xf2e73c1b_4a5d_4af7_a856_c9eb8c7443aa);
        assert_eq!(parsed.data1, expected.data1);
        assert_eq!(parsed.data2, expected.data2);
        assert_eq!(parsed.data3, expected.data3);
        assert_eq!(parsed.data4, expected.data4);
    }

    #[test]
    fn rejects_non_guid_vm_id() {
        assert!(parse_guid("not-a-guid").is_err());
    }
}
