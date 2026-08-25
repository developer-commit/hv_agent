use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::Mutex;

use windows_sys::Win32::Networking::WinSock::{
    AF_HYPERV, FIONBIO, INVALID_SOCKET, POLLOUT, SD_BOTH, SO_ERROR, SO_RCVTIMEO, SO_SNDTIMEO,
    SOCK_STREAM, SOCKET, SOCKET_ERROR, SOL_SOCKET, SOMAXCONN, WSACleanup, WSADATA, WSAEALREADY,
    WSAEINPROGRESS, WSAEISCONN, WSAEWOULDBLOCK, WSAGetLastError, WSAPOLLFD, WSAPoll, WSAStartup,
    accept, bind, closesocket, connect, getsockopt, ioctlsocket, listen, recv, send, setsockopt,
    shutdown, socket,
};
use windows_sys::Win32::System::Hypervisor::{HV_PROTOCOL_RAW, SOCKADDR_HV};
use windows_sys::core::GUID;

use crate::error::{AppError, AppResult};
use crate::model::{FRAME_HEADER_LENGTH, FrameHeader, FrameKind, SERVICE_GUID_U128};

const SOCKET_TIMEOUT_MILLISECONDS: i32 = 10_000;

pub struct Winsock;

impl Winsock {
    pub fn start() -> AppResult<Self> {
        let mut data = WSADATA::default();
        let result = unsafe { WSAStartup(0x0202, &mut data) };
        if result != 0 {
            return Err(AppError::os_error("WSAStartup", result));
        }
        Ok(Self)
    }
}

impl Drop for Winsock {
    fn drop(&mut self) {
        unsafe {
            WSACleanup();
        }
    }
}

pub struct HvSocket {
    raw: SOCKET,
    send_lock: Mutex<()>,
}

impl HvSocket {
    pub fn guest_listener() -> AppResult<Self> {
        let socket = Self::create()?;
        let address = SOCKADDR_HV {
            Family: AF_HYPERV,
            Reserved: 0,
            // Listeners use the all-zero HV_GUID_WILDCARD. HV_GUID_PARENT is
            // a connect target, not the address for accepting host connections.
            VmId: GUID::from_u128(0),
            ServiceId: service_guid(),
        };

        let result = unsafe {
            bind(
                socket.raw,
                (&address as *const SOCKADDR_HV).cast(),
                size_of::<SOCKADDR_HV>() as i32,
            )
        };
        if result == SOCKET_ERROR {
            return Err(last_winsock_error("bind Hyper-V socket"));
        }

        let result = unsafe { listen(socket.raw, SOMAXCONN as i32) };
        if result == SOCKET_ERROR {
            return Err(last_winsock_error("listen on Hyper-V socket"));
        }

        socket.set_nonblocking(true)?;
        Ok(socket)
    }

    pub fn connect_to_vm(vm_id: GUID) -> AppResult<Self> {
        let socket = Self::create()?;
        socket.set_nonblocking(true)?;
        let address = SOCKADDR_HV {
            Family: AF_HYPERV,
            Reserved: 0,
            VmId: vm_id,
            ServiceId: service_guid(),
        };

        let result = unsafe {
            connect(
                socket.raw,
                (&address as *const SOCKADDR_HV).cast(),
                size_of::<SOCKADDR_HV>() as i32,
            )
        };
        if result == SOCKET_ERROR {
            let code = unsafe { WSAGetLastError() };
            if code == WSAEISCONN {
                socket.set_nonblocking(false)?;
                return Ok(socket);
            }
            if code != WSAEWOULDBLOCK && code != WSAEINPROGRESS && code != WSAEALREADY {
                return Err(AppError::os_error("connect Hyper-V socket", code));
            }
            socket.wait_for_connection()?;
        }
        socket.set_nonblocking(false)?;
        Ok(socket)
    }

    pub fn set_request_timeout(&self) -> AppResult<()> {
        self.set_socket_timeout(SO_SNDTIMEO)?;
        self.set_socket_timeout(SO_RCVTIMEO)
    }

    pub fn shutdown(&self) {
        unsafe {
            shutdown(self.raw, SD_BOTH);
        }
    }

    pub fn try_accept(&self) -> AppResult<Option<Self>> {
        let accepted = unsafe { accept(self.raw, null_mut(), null_mut()) };
        if accepted == INVALID_SOCKET {
            let code = unsafe { WSAGetLastError() };
            if code == WSAEWOULDBLOCK {
                return Ok(None);
            }
            return Err(AppError::os_error("accept Hyper-V socket", code));
        }

        let socket = Self {
            raw: accepted,
            send_lock: Mutex::new(()),
        };
        socket.set_nonblocking(false)?;
        Ok(Some(socket))
    }

    pub fn send_frame(&self, kind: FrameKind, payload: &[u8]) -> AppResult<()> {
        let _guard = self.send_lock.lock().map_err(|_| {
            AppError::operation("send Hyper-V socket frame", "send lock is poisoned")
        })?;
        let header = FrameHeader::new(kind, payload.len())?.encode();
        self.write_all(&header)?;
        self.write_all(payload)
    }

    pub fn receive_frame(&self) -> AppResult<(FrameHeader, Vec<u8>)> {
        let mut header_bytes = [0_u8; FRAME_HEADER_LENGTH];
        self.read_exact(&mut header_bytes)?;
        let header = FrameHeader::decode(&header_bytes)?;
        let mut payload = vec![0_u8; header.payload_length as usize];
        self.read_exact(&mut payload)?;
        Ok((header, payload))
    }

    fn create() -> AppResult<Self> {
        let raw = unsafe { socket(AF_HYPERV as i32, SOCK_STREAM, HV_PROTOCOL_RAW as i32) };
        if raw == INVALID_SOCKET {
            return Err(last_winsock_error("create Hyper-V socket"));
        }
        Ok(Self {
            raw,
            send_lock: Mutex::new(()),
        })
    }

    fn set_nonblocking(&self, enabled: bool) -> AppResult<()> {
        let mut mode = u32::from(enabled);
        let result = unsafe { ioctlsocket(self.raw, FIONBIO, &mut mode) };
        if result == SOCKET_ERROR {
            return Err(last_winsock_error("set Hyper-V socket blocking mode"));
        }
        Ok(())
    }

    fn wait_for_connection(&self) -> AppResult<()> {
        let mut descriptor = WSAPOLLFD {
            fd: self.raw,
            events: POLLOUT,
            revents: 0,
        };
        let result = unsafe { WSAPoll(&mut descriptor, 1, SOCKET_TIMEOUT_MILLISECONDS) };
        if result == SOCKET_ERROR {
            return Err(last_winsock_error("wait for Hyper-V socket connection"));
        }
        if result == 0 {
            return Err(AppError::operation(
                "connect Hyper-V socket",
                "timed out after 10 seconds",
            ));
        }

        let mut socket_error = 0_i32;
        let mut length = size_of::<i32>() as i32;
        let result = unsafe {
            getsockopt(
                self.raw,
                SOL_SOCKET,
                SO_ERROR,
                (&mut socket_error as *mut i32).cast(),
                &mut length,
            )
        };
        if result == SOCKET_ERROR {
            return Err(last_winsock_error("query Hyper-V socket connection"));
        }
        if socket_error != 0 {
            return Err(AppError::os_error("connect Hyper-V socket", socket_error));
        }
        Ok(())
    }

    fn set_socket_timeout(&self, option: i32) -> AppResult<()> {
        let timeout = SOCKET_TIMEOUT_MILLISECONDS as u32;
        let result = unsafe {
            setsockopt(
                self.raw,
                SOL_SOCKET,
                option,
                (&timeout as *const u32).cast(),
                size_of::<u32>() as i32,
            )
        };
        if result == SOCKET_ERROR {
            return Err(last_winsock_error("set Hyper-V socket timeout"));
        }
        Ok(())
    }

    fn write_all(&self, mut bytes: &[u8]) -> AppResult<()> {
        while !bytes.is_empty() {
            let chunk_length = bytes.len().min(i32::MAX as usize);
            let written = unsafe { send(self.raw, bytes.as_ptr(), chunk_length as i32, 0) };
            if written == SOCKET_ERROR {
                return Err(last_winsock_error("send Hyper-V socket frame"));
            }
            if written == 0 {
                return Err(AppError::operation(
                    "send Hyper-V socket frame",
                    "connection closed",
                ));
            }
            bytes = &bytes[written as usize..];
        }
        Ok(())
    }

    fn read_exact(&self, mut bytes: &mut [u8]) -> AppResult<()> {
        while !bytes.is_empty() {
            let chunk_length = bytes.len().min(i32::MAX as usize);
            let read = unsafe { recv(self.raw, bytes.as_mut_ptr(), chunk_length as i32, 0) };
            if read == SOCKET_ERROR {
                return Err(last_winsock_error("receive Hyper-V socket frame"));
            }
            if read == 0 {
                return Err(AppError::operation(
                    "receive Hyper-V socket frame",
                    "connection closed",
                ));
            }
            let (_, remaining) = bytes.split_at_mut(read as usize);
            bytes = remaining;
        }
        Ok(())
    }
}

impl Drop for HvSocket {
    fn drop(&mut self) {
        if self.raw != INVALID_SOCKET {
            unsafe {
                closesocket(self.raw);
            }
        }
    }
}

fn service_guid() -> GUID {
    GUID::from_u128(SERVICE_GUID_U128)
}

fn last_winsock_error(operation: &'static str) -> AppError {
    AppError::os_error(operation, unsafe { WSAGetLastError() })
}
