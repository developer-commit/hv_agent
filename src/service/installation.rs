use std::fs;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS,
    ERROR_SERVICE_NOT_ACTIVE, GetLastError,
};
use windows_sys::Win32::Storage::FileSystem::{DELETE, MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows_sys::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
    CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_ACTION,
    SC_ACTION_RESTART, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE,
    SC_STATUS_PROCESS_INFO, SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_FAILURE_ACTIONS,
    SERVICE_CONTINUE_PENDING, SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW,
    SERVICE_NO_CHANGE, SERVICE_PAUSE_PENDING, SERVICE_PAUSED, SERVICE_QUERY_STATUS,
    SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_PROCESS, SERVICE_STOP,
    SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS, StartServiceW,
};

use crate::error::{AppError, AppResult};
use crate::model::{
    DISPLAY_NAME, GuestServiceState, GuestServiceStatus, INSTALL_DIRECTORY, INSTALL_PATH,
    SERVICE_NAME,
};

pub fn install() -> AppResult<()> {
    let manager = open_manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?;
    let existing = match open_service(&manager, SERVICE_ALL_ACCESS) {
        Ok(service) => Some(service),
        Err(AppError::Os { source, .. })
            if source.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) =>
        {
            None
        }
        Err(error) => return Err(error),
    };

    if let Some(service) = &existing {
        stop_service(service)?;
    }
    copy_current_executable()?;

    let service_name = wide(SERVICE_NAME);
    let display_name = wide(DISPLAY_NAME);
    let binary_path = wide(&format!(r#""{INSTALL_PATH}" service"#));

    let service = if let Some(service) = existing {
        configure_service(&service, &binary_path)?;
        service
    } else {
        let raw_service = unsafe {
            CreateServiceW(
                manager.0,
                service_name.as_ptr(),
                display_name.as_ptr(),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                binary_path.as_ptr(),
                null(),
                null_mut(),
                null(),
                null(),
                null(),
            )
        };
        if raw_service.is_null() {
            let code = last_error_code();
            if code == ERROR_SERVICE_EXISTS {
                return Err(AppError::operation(
                    "create guest service",
                    "service appeared concurrently; retry installation",
                ));
            }
            return Err(AppError::os_error("create guest service", code as i32));
        }
        ScHandle(raw_service)
    };
    configure_recovery(&service)?;

    let started = unsafe { StartServiceW(service.0, 0, null()) };
    if started == 0 {
        let code = last_error_code();
        if code != ERROR_SERVICE_ALREADY_RUNNING {
            return Err(AppError::os_error("start guest service", code as i32));
        }
    }

    wait_for_state(&service, SERVICE_RUNNING, Duration::from_secs(15))?;
    println!("guest service installed and ready: {INSTALL_PATH}");
    Ok(())
}

pub fn install_host() -> AppResult<()> {
    super::host::register_service_guid()?;
    copy_current_executable()?;
    println!("host CLI installed: {INSTALL_PATH}");
    println!(
        "Hyper-V Socket service GUID registered: {}",
        crate::model::SERVICE_GUID_TEXT
    );
    Ok(())
}

pub fn uninstall() -> AppResult<()> {
    let manager = open_manager(SC_MANAGER_CONNECT)?;
    let service = match open_service(&manager, SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE) {
        Ok(service) => Some(service),
        Err(AppError::Os { source, .. })
            if source.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) =>
        {
            None
        }
        Err(error) => return Err(error),
    };

    if let Some(service) = service {
        stop_service(&service)?;

        let deleted = unsafe { DeleteService(service.0) };
        if deleted == 0 {
            return Err(AppError::last_os_error("delete guest service"));
        }
    }

    remove_installed_executable()
}

pub fn status() -> AppResult<GuestServiceStatus> {
    let manager = open_manager(SC_MANAGER_CONNECT)?;
    let service = match open_service(&manager, SERVICE_QUERY_STATUS) {
        Ok(service) => service,
        Err(AppError::Os { source, .. })
            if source.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) =>
        {
            return Ok(GuestServiceStatus::not_installed());
        }
        Err(error) => return Err(error),
    };
    let status = query_status(&service)?;

    Ok(GuestServiceStatus {
        state: map_state(status.dwCurrentState),
        version: Some(env!("CARGO_PKG_VERSION").to_owned()),
    })
}

struct ScHandle(SC_HANDLE);

impl Drop for ScHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseServiceHandle(self.0);
            }
        }
    }
}

fn open_manager(access: u32) -> AppResult<ScHandle> {
    let handle = unsafe { OpenSCManagerW(null(), null(), access) };
    if handle.is_null() {
        return Err(AppError::last_os_error("open service control manager"));
    }
    Ok(ScHandle(handle))
}

fn open_service(manager: &ScHandle, access: u32) -> AppResult<ScHandle> {
    let service_name = wide(SERVICE_NAME);
    let handle = unsafe { OpenServiceW(manager.0, service_name.as_ptr(), access) };
    if handle.is_null() {
        return Err(AppError::last_os_error("open guest service"));
    }
    Ok(ScHandle(handle))
}

fn query_status(service: &ScHandle) -> AppResult<SERVICE_STATUS_PROCESS> {
    let mut status = SERVICE_STATUS_PROCESS::default();
    let mut needed = 0;
    let result = unsafe {
        QueryServiceStatusEx(
            service.0,
            SC_STATUS_PROCESS_INFO,
            (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
            size_of::<SERVICE_STATUS_PROCESS>() as u32,
            &mut needed,
        )
    };
    if result == 0 {
        return Err(AppError::last_os_error("query guest service status"));
    }
    Ok(status)
}

fn wait_for_state(service: &ScHandle, expected: u32, timeout: Duration) -> AppResult<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let status = query_status(service)?;
        if status.dwCurrentState == expected {
            return Ok(());
        }
        if status.dwCurrentState == SERVICE_STOPPED && expected != SERVICE_STOPPED {
            return Err(AppError::operation(
                "wait for guest service",
                format!("service stopped with exit code {}", status.dwWin32ExitCode),
            ));
        }
        if Instant::now() >= deadline {
            return Err(AppError::operation(
                "wait for guest service",
                format!("timed out waiting for state {expected}"),
            ));
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn stop_service(service: &ScHandle) -> AppResult<()> {
    let current = query_status(service)?;
    if current.dwCurrentState == SERVICE_STOPPED {
        return Ok(());
    }
    if current.dwCurrentState != SERVICE_STOP_PENDING {
        let mut status = SERVICE_STATUS::default();
        let stopped = unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) };
        if stopped == 0 {
            let code = last_error_code();
            if code != ERROR_SERVICE_NOT_ACTIVE {
                return Err(AppError::os_error("stop guest service", code as i32));
            }
        }
    }
    wait_for_state(service, SERVICE_STOPPED, Duration::from_secs(15))
}

fn configure_service(service: &ScHandle, binary_path: &[u16]) -> AppResult<()> {
    let local_system = wide("LocalSystem");
    let changed = unsafe {
        ChangeServiceConfigW(
            service.0,
            SERVICE_NO_CHANGE,
            SERVICE_AUTO_START,
            SERVICE_NO_CHANGE,
            binary_path.as_ptr(),
            null(),
            null_mut(),
            null(),
            local_system.as_ptr(),
            null(),
            null(),
        )
    };
    if changed == 0 {
        return Err(AppError::last_os_error(
            "update guest service configuration",
        ));
    }
    Ok(())
}

fn configure_recovery(service: &ScHandle) -> AppResult<()> {
    let mut action = SC_ACTION {
        Type: SC_ACTION_RESTART,
        Delay: 5_000,
    };
    let actions = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: 86_400,
        lpRebootMsg: null_mut(),
        lpCommand: null_mut(),
        cActions: 1,
        lpsaActions: &mut action,
    };
    let changed = unsafe {
        ChangeServiceConfig2W(
            service.0,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            (&actions as *const SERVICE_FAILURE_ACTIONSW).cast(),
        )
    };
    if changed == 0 {
        return Err(AppError::last_os_error("configure guest service recovery"));
    }
    Ok(())
}

fn copy_current_executable() -> AppResult<()> {
    let source = std::env::current_exe()
        .map_err(|error| AppError::io("locate current executable", error))?;
    let destination = PathBuf::from(INSTALL_PATH);
    if source == destination {
        return Ok(());
    }

    fs::create_dir_all(INSTALL_DIRECTORY)
        .map_err(|error| AppError::io("create install directory", error))?;
    fs::copy(&source, &destination)
        .map_err(|error| AppError::io("copy guest service executable", error))?;
    Ok(())
}

fn remove_installed_executable() -> AppResult<()> {
    let destination = Path::new(INSTALL_PATH);
    if !destination.exists() {
        return Ok(());
    }

    let current = std::env::current_exe()
        .map_err(|error| AppError::io("locate current executable", error))?;
    if current == destination {
        let destination_wide = wide(INSTALL_PATH);
        let scheduled = unsafe {
            MoveFileExW(
                destination_wide.as_ptr(),
                null(),
                MOVEFILE_DELAY_UNTIL_REBOOT,
            )
        };
        if scheduled == 0 {
            return Err(AppError::last_os_error("schedule executable removal"));
        }
        return Ok(());
    }

    fs::remove_file(destination)
        .map_err(|error| AppError::io("remove guest service executable", error))?;
    let _ = fs::remove_dir(INSTALL_DIRECTORY);
    Ok(())
}

fn map_state(state: u32) -> GuestServiceState {
    match state {
        SERVICE_STOPPED => GuestServiceState::Stopped,
        SERVICE_START_PENDING | SERVICE_CONTINUE_PENDING => GuestServiceState::Starting,
        SERVICE_RUNNING => GuestServiceState::Running,
        SERVICE_STOP_PENDING | SERVICE_PAUSE_PENDING => GuestServiceState::Stopping,
        SERVICE_PAUSED => GuestServiceState::Paused,
        other => GuestServiceState::Unknown(other),
    }
}

fn wide(value: &str) -> Vec<u16> {
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(Some(0))
        .collect()
}

fn last_error_code() -> u32 {
    unsafe { GetLastError() }
}
