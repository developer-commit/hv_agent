use std::error::Error;
use std::fmt;
use std::io;

use crate::model::ProtocolError;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug)]
pub enum AppError {
    InvalidInput(String),
    Operation {
        operation: &'static str,
        message: String,
    },
    Os {
        operation: &'static str,
        source: io::Error,
    },
    Protocol(ProtocolError),
}

impl AppError {
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::InvalidInput(message.into())
    }

    pub fn operation(operation: &'static str, message: impl Into<String>) -> Self {
        Self::Operation {
            operation,
            message: message.into(),
        }
    }

    pub fn last_os_error(operation: &'static str) -> Self {
        Self::Os {
            operation,
            source: io::Error::last_os_error(),
        }
    }

    pub fn os_error(operation: &'static str, code: i32) -> Self {
        Self::Os {
            operation,
            source: io::Error::from_raw_os_error(code),
        }
    }

    pub fn io(operation: &'static str, source: io::Error) -> Self {
        Self::Os { operation, source }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => write!(formatter, "invalid input: {message}"),
            Self::Operation { operation, message } => {
                write!(formatter, "{operation} failed: {message}")
            }
            Self::Os { operation, source } => write!(formatter, "{operation} failed: {source}"),
            Self::Protocol(source) => write!(formatter, "protocol error: {source}"),
        }
    }
}

impl Error for AppError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Os { source, .. } => Some(source),
            Self::Protocol(source) => Some(source),
            _ => None,
        }
    }
}

impl From<ProtocolError> for AppError {
    fn from(value: ProtocolError) -> Self {
        Self::Protocol(value)
    }
}
