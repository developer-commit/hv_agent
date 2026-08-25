use std::error::Error;
use std::fmt;

pub const PROTOCOL_MAGIC: [u8; 4] = *b"HVAG";
pub const PROTOCOL_VERSION: u8 = 1;
pub const FRAME_HEADER_LENGTH: usize = 10;
pub const MAX_FRAME_PAYLOAD: usize = 16 * 1024 * 1024;
pub const OUTPUT_CHUNK_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    Ping = 1,
    Execute = 2,
    StartShell = 3,
    Stdin = 4,
    Stdout = 5,
    Stderr = 6,
    Exit = 7,
    Cancel = 8,
    Ready = 9,
    Busy = 10,
    Error = 11,
}

impl TryFrom<u8> for FrameKind {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, ProtocolError> {
        match value {
            1 => Ok(Self::Ping),
            2 => Ok(Self::Execute),
            3 => Ok(Self::StartShell),
            4 => Ok(Self::Stdin),
            5 => Ok(Self::Stdout),
            6 => Ok(Self::Stderr),
            7 => Ok(Self::Exit),
            8 => Ok(Self::Cancel),
            9 => Ok(Self::Ready),
            10 => Ok(Self::Busy),
            11 => Ok(Self::Error),
            other => Err(ProtocolError::UnknownFrameKind(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub kind: FrameKind,
    pub payload_length: u32,
}

impl FrameHeader {
    pub fn new(kind: FrameKind, payload_length: usize) -> Result<Self, ProtocolError> {
        if payload_length > MAX_FRAME_PAYLOAD {
            return Err(ProtocolError::PayloadTooLarge(payload_length));
        }

        Ok(Self {
            kind,
            payload_length: payload_length as u32,
        })
    }

    pub fn encode(self) -> [u8; FRAME_HEADER_LENGTH] {
        let mut bytes = [0_u8; FRAME_HEADER_LENGTH];
        bytes[..4].copy_from_slice(&PROTOCOL_MAGIC);
        bytes[4] = PROTOCOL_VERSION;
        bytes[5] = self.kind as u8;
        bytes[6..].copy_from_slice(&self.payload_length.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() != FRAME_HEADER_LENGTH {
            return Err(ProtocolError::InvalidHeaderLength(bytes.len()));
        }
        if bytes[..4] != PROTOCOL_MAGIC {
            return Err(ProtocolError::InvalidMagic);
        }
        if bytes[4] != PROTOCOL_VERSION {
            return Err(ProtocolError::UnsupportedVersion(bytes[4]));
        }

        let kind = FrameKind::try_from(bytes[5])?;
        let payload_length = u32::from_le_bytes(bytes[6..10].try_into().unwrap());
        Self::new(kind, payload_length as usize)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentRequest {
    Ping,
    Execute {
        script: Vec<u8>,
        arguments: Vec<String>,
    },
    StartShell,
    Stdin(Vec<u8>),
    Cancel,
}

impl AgentRequest {
    pub fn encode_payload(&self) -> Result<Vec<u8>, ProtocolError> {
        match self {
            Self::Ping | Self::StartShell | Self::Cancel => Ok(Vec::new()),
            Self::Stdin(bytes) => Ok(bytes.clone()),
            Self::Execute { script, arguments } => {
                let mut payload = Vec::new();
                append_bytes(&mut payload, script)?;
                let argument_count =
                    u32::try_from(arguments.len()).map_err(|_| ProtocolError::MalformedPayload)?;
                payload.extend_from_slice(&argument_count.to_le_bytes());
                for argument in arguments {
                    append_bytes(&mut payload, argument.as_bytes())?;
                }
                if payload.len() > MAX_FRAME_PAYLOAD {
                    return Err(ProtocolError::PayloadTooLarge(payload.len()));
                }
                Ok(payload)
            }
        }
    }

    pub fn decode(kind: FrameKind, payload: &[u8]) -> Result<Self, ProtocolError> {
        match kind {
            FrameKind::Ping if payload.is_empty() => Ok(Self::Ping),
            FrameKind::StartShell if payload.is_empty() => Ok(Self::StartShell),
            FrameKind::Cancel if payload.is_empty() => Ok(Self::Cancel),
            FrameKind::Stdin => Ok(Self::Stdin(payload.to_vec())),
            FrameKind::Execute => {
                let mut cursor = PayloadCursor::new(payload);
                let script = cursor.read_bytes()?.to_vec();
                let argument_count = cursor.read_u32()? as usize;
                // Untrusted peers control this count. Grow only as entries are decoded so a
                // malformed frame cannot request a huge allocation before the payload is checked.
                let mut arguments = Vec::new();
                for _ in 0..argument_count {
                    let argument = std::str::from_utf8(cursor.read_bytes()?)
                        .map_err(|_| ProtocolError::InvalidUtf8)?;
                    arguments.push(argument.to_owned());
                }
                if !cursor.is_empty() {
                    return Err(ProtocolError::MalformedPayload);
                }
                Ok(Self::Execute { script, arguments })
            }
            _ => Err(ProtocolError::MalformedPayload),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentResponse {
    Ready(AgentInfo),
    Busy,
    Started {
        process_id: u32,
    },
    Output {
        stream: OutputStream,
        bytes: Vec<u8>,
    },
    Exited(ProcessExit),
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInfo {
    pub protocol_version: u8,
    pub agent_version: String,
    pub identity: String,
}

impl AgentInfo {
    pub fn current(identity: impl Into<String>) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            agent_version: env!("CARGO_PKG_VERSION").to_owned(),
            identity: identity.into(),
        }
    }

    pub fn encode_payload(&self) -> Vec<u8> {
        let mut payload = Vec::with_capacity(self.agent_version.len() + self.identity.len() + 1);
        payload.extend_from_slice(self.agent_version.as_bytes());
        payload.push(0);
        payload.extend_from_slice(self.identity.as_bytes());
        payload
    }

    pub fn decode_payload(payload: &[u8]) -> Result<Self, ProtocolError> {
        let separator = payload
            .iter()
            .position(|byte| *byte == 0)
            .ok_or(ProtocolError::InvalidAgentInfo)?;
        let agent_version =
            std::str::from_utf8(&payload[..separator]).map_err(|_| ProtocolError::InvalidUtf8)?;
        let identity = std::str::from_utf8(&payload[separator + 1..])
            .map_err(|_| ProtocolError::InvalidUtf8)?;

        if agent_version.is_empty() || identity.is_empty() {
            return Err(ProtocolError::InvalidAgentInfo);
        }

        Ok(Self {
            protocol_version: PROTOCOL_VERSION,
            agent_version: agent_version.to_owned(),
            identity: identity.to_owned(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessExit {
    pub code: i32,
}

impl ProcessExit {
    pub fn encode_payload(self) -> [u8; 4] {
        self.code.to_le_bytes()
    }

    pub fn decode_payload(payload: &[u8]) -> Result<Self, ProtocolError> {
        let bytes: [u8; 4] = payload
            .try_into()
            .map_err(|_| ProtocolError::MalformedPayload)?;
        Ok(Self {
            code: i32::from_le_bytes(bytes),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    PayloadTooLarge(usize),
    InvalidHeaderLength(usize),
    InvalidMagic,
    UnsupportedVersion(u8),
    UnknownFrameKind(u8),
    InvalidAgentInfo,
    InvalidUtf8,
    MalformedPayload,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge(size) => write!(
                formatter,
                "frame payload is {size} bytes; maximum is {MAX_FRAME_PAYLOAD} bytes"
            ),
            Self::InvalidHeaderLength(length) => {
                write!(
                    formatter,
                    "frame header length is {length}, expected {FRAME_HEADER_LENGTH}"
                )
            }
            Self::InvalidMagic => formatter.write_str("invalid frame magic"),
            Self::UnsupportedVersion(version) => {
                write!(formatter, "unsupported protocol version {version}")
            }
            Self::UnknownFrameKind(kind) => write!(formatter, "unknown frame kind {kind}"),
            Self::InvalidAgentInfo => formatter.write_str("invalid ready payload"),
            Self::InvalidUtf8 => formatter.write_str("payload is not valid UTF-8"),
            Self::MalformedPayload => formatter.write_str("malformed frame payload"),
        }
    }
}

impl Error for ProtocolError {}

fn append_bytes(payload: &mut Vec<u8>, bytes: &[u8]) -> Result<(), ProtocolError> {
    let length =
        u32::try_from(bytes.len()).map_err(|_| ProtocolError::PayloadTooLarge(bytes.len()))?;
    payload.extend_from_slice(&length.to_le_bytes());
    payload.extend_from_slice(bytes);
    Ok(())
}

struct PayloadCursor<'a> {
    remaining: &'a [u8],
}

impl<'a> PayloadCursor<'a> {
    fn new(payload: &'a [u8]) -> Self {
        Self { remaining: payload }
    }

    fn read_u32(&mut self) -> Result<u32, ProtocolError> {
        if self.remaining.len() < 4 {
            return Err(ProtocolError::MalformedPayload);
        }
        let (value, remaining) = self.remaining.split_at(4);
        self.remaining = remaining;
        Ok(u32::from_le_bytes(value.try_into().unwrap()))
    }

    fn read_bytes(&mut self) -> Result<&'a [u8], ProtocolError> {
        let length = self.read_u32()? as usize;
        if self.remaining.len() < length {
            return Err(ProtocolError::MalformedPayload);
        }
        let (value, remaining) = self.remaining.split_at(length);
        self.remaining = remaining;
        Ok(value)
    }

    fn is_empty(&self) -> bool {
        self.remaining.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_header_at_payload_limit() {
        let header = FrameHeader::new(FrameKind::Execute, MAX_FRAME_PAYLOAD).unwrap();
        assert_eq!(header.payload_length as usize, MAX_FRAME_PAYLOAD);
    }

    #[test]
    fn rejects_oversized_payload() {
        assert!(FrameHeader::new(FrameKind::Execute, MAX_FRAME_PAYLOAD + 1).is_err());
    }

    #[test]
    fn frame_header_round_trips() {
        let expected = FrameHeader::new(FrameKind::Ping, 0).unwrap();
        assert_eq!(FrameHeader::decode(&expected.encode()).unwrap(), expected);
    }

    #[test]
    fn agent_info_round_trips() {
        let expected = AgentInfo::current(r"NT AUTHORITY\SYSTEM");
        assert_eq!(
            AgentInfo::decode_payload(&expected.encode_payload()).unwrap(),
            expected
        );
    }

    #[test]
    fn execute_request_round_trips() {
        let expected = AgentRequest::Execute {
            script: b"Get-Process".to_vec(),
            arguments: vec!["-Name".to_owned(), "explorer".to_owned()],
        };
        let payload = expected.encode_payload().unwrap();
        assert_eq!(
            AgentRequest::decode(FrameKind::Execute, &payload).unwrap(),
            expected
        );
    }

    #[test]
    fn exit_code_round_trips() {
        let expected = ProcessExit { code: -1 };
        assert_eq!(
            ProcessExit::decode_payload(&expected.encode_payload()).unwrap(),
            expected
        );
    }
}
