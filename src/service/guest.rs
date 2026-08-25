use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, NO_ERROR};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW,
    SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
};
use windows_sys::core::PWSTR;

use crate::error::{AppError, AppResult};
use crate::model::{AgentInfo, AgentRequest, FrameKind, SERVICE_NAME};

use super::powershell;
use super::transport::{HvSocket, Winsock};

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static STATUS_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Entry point invoked by the Windows Service Control Manager.
pub fn run() -> AppResult<()> {
    let mut service_name = wide(SERVICE_NAME);
    let entries = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: service_name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];

    let result = unsafe { StartServiceCtrlDispatcherW(entries.as_ptr()) };
    if result == 0 {
        return Err(AppError::last_os_error("start service control dispatcher"));
    }
    Ok(())
}

unsafe extern "system" fn service_main(_argument_count: u32, _arguments: *mut PWSTR) {
    STOP_REQUESTED.store(false, Ordering::Release);

    let service_name = wide(SERVICE_NAME);
    let handle = unsafe {
        RegisterServiceCtrlHandlerExW(service_name.as_ptr(), Some(control_handler), null())
    };
    if handle.is_null() {
        return;
    }
    STATUS_HANDLE.store(handle, Ordering::Release);
    report_status(SERVICE_START_PENDING, 0, NO_ERROR);

    let exit_code = match serve() {
        Ok(()) => NO_ERROR,
        Err(_) => 1,
    };

    report_status(SERVICE_STOPPED, 0, exit_code);
    STATUS_HANDLE.store(null_mut(), Ordering::Release);
}

unsafe extern "system" fn control_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP => {
            STOP_REQUESTED.store(true, Ordering::Release);
            report_status(SERVICE_STOP_PENDING, 0, NO_ERROR);
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

fn serve() -> AppResult<()> {
    let _winsock = Winsock::start()?;
    let listener = HvSocket::guest_listener()?;
    report_status(SERVICE_RUNNING, SERVICE_ACCEPT_STOP, NO_ERROR);

    while !STOP_REQUESTED.load(Ordering::Acquire) {
        if let Some(client) = listener.try_accept()? {
            handle_client(client);
        } else {
            thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

fn handle_client(client: HvSocket) {
    let client = Arc::new(client);
    if let Err(error) = handle_request(&client) {
        let _ = client.send_frame(FrameKind::Error, error.to_string().as_bytes());
    }
}

fn handle_request(client: &Arc<HvSocket>) -> AppResult<()> {
    let (header, payload) = client.receive_frame()?;
    match AgentRequest::decode(header.kind, &payload)? {
        AgentRequest::Ping => {
            let info = AgentInfo::current(r"NT AUTHORITY\SYSTEM");
            client.send_frame(FrameKind::Ready, &info.encode_payload())
        }
        AgentRequest::Execute { script, arguments } => {
            let exit = powershell::run(&script, &arguments, |stream, bytes| {
                let kind = match stream {
                    crate::model::OutputStream::Stdout => FrameKind::Stdout,
                    crate::model::OutputStream::Stderr => FrameKind::Stderr,
                };
                client.send_frame(kind, bytes)
            })?;
            client.send_frame(FrameKind::Exit, &exit.encode_payload())
        }
        AgentRequest::StartShell => run_shell(client),
        _ => client.send_frame(FrameKind::Error, b"request is not implemented"),
    }
}

fn run_shell(client: &Arc<HvSocket>) -> AppResult<()> {
    let mut process = powershell::ShellProcess::start()?;
    let (input_sender, input_receiver) = mpsc::channel();
    let input_client = Arc::clone(client);
    let input_thread = thread::spawn(move || {
        loop {
            let input = input_client.receive_frame().and_then(|(header, payload)| {
                AgentRequest::decode(header.kind, &payload).map_err(Into::into)
            });
            let failed = input.is_err();
            if input_sender.send(input).is_err() || failed {
                return;
            }
        }
    });

    let result = (|| -> AppResult<()> {
        loop {
            while let Ok(input) = input_receiver.try_recv() {
                match input {
                    Ok(AgentRequest::Stdin(bytes)) => process.write_input(&bytes)?,
                    Ok(AgentRequest::Cancel) => process.terminate()?,
                    Ok(_) => {
                        return Err(AppError::operation(
                            "interactive guest PowerShell",
                            "unexpected request during shell session",
                        ));
                    }
                    Err(error) => {
                        let _ = process.terminate();
                        return Err(error);
                    }
                }
            }

            if STOP_REQUESTED.load(Ordering::Acquire) {
                process.terminate()?;
            }

            if let Some((stream, bytes)) = process.receive_output(Duration::from_millis(25)) {
                send_output(client, stream, &bytes)?;
            }

            if let Some(exit) = process.try_exit()? {
                process.finish_output(|stream, bytes| send_output(client, stream, bytes))?;
                client.send_frame(FrameKind::Exit, &exit.encode_payload())?;
                return Ok(());
            }
        }
    })();

    client.shutdown();
    let _ = input_thread.join();
    result
}

fn send_output(
    client: &HvSocket,
    stream: crate::model::OutputStream,
    bytes: &[u8],
) -> AppResult<()> {
    let kind = match stream {
        crate::model::OutputStream::Stdout => FrameKind::Stdout,
        crate::model::OutputStream::Stderr => FrameKind::Stderr,
    };
    client.send_frame(kind, bytes)
}

fn report_status(state: u32, accepted_controls: u32, exit_code: u32) {
    let handle: SERVICE_STATUS_HANDLE = STATUS_HANDLE.load(Ordering::Acquire);
    if handle.is_null() {
        return;
    }

    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted_controls,
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 0,
    };
    unsafe {
        SetServiceStatus(handle, &status);
    }
}

fn wide(value: &str) -> Vec<u16> {
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(Some(0))
        .collect()
}
