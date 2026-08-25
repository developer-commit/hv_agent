use std::fmt;

pub const SERVICE_NAME: &str = "HvGuestAgent";
pub const DISPLAY_NAME: &str = "Hyper-V Guest PowerShell Agent";
pub const INSTALL_DIRECTORY: &str = r"C:\Program Files\HvAgent";
pub const INSTALL_PATH: &str = r"C:\Program Files\HvAgent\hv-agent.exe";
pub const SERVICE_GUID_TEXT: &str = "f2e73c1b-4a5d-4af7-a856-c9eb8c7443aa";
pub const SERVICE_GUID_U128: u128 = 0xf2e73c1b_4a5d_4af7_a856_c9eb8c7443aa;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestServiceState {
    NotInstalled,
    Stopped,
    Starting,
    Running,
    Stopping,
    Paused,
    Unknown(u32),
}

impl fmt::Display for GuestServiceState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = match self {
            Self::NotInstalled => "not-installed",
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Paused => "paused",
            Self::Unknown(state) => return write!(formatter, "unknown-{state}"),
        };
        formatter.write_str(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestServiceStatus {
    pub state: GuestServiceState,
    pub version: Option<String>,
}

impl GuestServiceStatus {
    pub fn not_installed() -> Self {
        Self {
            state: GuestServiceState::NotInstalled,
            version: None,
        }
    }
}

impl fmt::Display for GuestServiceStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.version {
            Some(version) => write!(formatter, "{} ({version})", self.state),
            None => self.state.fmt(formatter),
        }
    }
}
