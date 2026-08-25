mod execution;
mod guest_service;
mod protocol;
mod vm;

pub use execution::{ExecutionRequest, ExecutionSource};
pub use guest_service::{
    DISPLAY_NAME, GuestServiceState, GuestServiceStatus, INSTALL_DIRECTORY, INSTALL_PATH,
    SERVICE_GUID_TEXT, SERVICE_GUID_U128, SERVICE_NAME,
};
pub use protocol::{
    AgentInfo, AgentRequest, AgentResponse, FRAME_HEADER_LENGTH, FrameHeader, FrameKind,
    MAX_FRAME_PAYLOAD, OUTPUT_CHUNK_SIZE, OutputStream, PROTOCOL_MAGIC, PROTOCOL_VERSION,
    ProcessExit, ProtocolError,
};
pub use vm::{ResolvedVm, VmSelector};
