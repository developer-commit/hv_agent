use std::ffi::OsString;
use std::path::PathBuf;

use super::VmSelector;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionRequest {
    pub target: VmSelector,
    pub source: ExecutionSource,
}

impl ExecutionRequest {
    pub fn command(target: VmSelector, command: Vec<OsString>) -> Result<Self, &'static str> {
        if command.is_empty() {
            return Err("PowerShell command cannot be empty");
        }

        Ok(Self {
            target,
            source: ExecutionSource::Command(command),
        })
    }

    pub fn script(
        target: VmSelector,
        path: PathBuf,
        arguments: Vec<OsString>,
    ) -> Result<Self, &'static str> {
        if path.as_os_str().is_empty() {
            return Err("script path cannot be empty");
        }

        Ok(Self {
            target,
            source: ExecutionSource::ScriptFile { path, arguments },
        })
    }

    pub fn shell(target: VmSelector) -> Self {
        Self {
            target,
            source: ExecutionSource::InteractiveShell,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionSource {
    Command(Vec<OsString>),
    ScriptFile {
        path: PathBuf,
        arguments: Vec<OsString>,
    },
    InteractiveShell,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_script_request_without_losing_arguments() {
        let request = ExecutionRequest::script(
            VmSelector::Named("TestVM".to_owned()),
            PathBuf::from("test.ps1"),
            vec![OsString::from("-Mode"), OsString::from("Full")],
        )
        .unwrap();

        let ExecutionSource::ScriptFile { path, arguments } = request.source else {
            panic!("expected a script request");
        };

        assert_eq!(path, PathBuf::from("test.ps1"));
        assert_eq!(arguments.len(), 2);
    }
}
