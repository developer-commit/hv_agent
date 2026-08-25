use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

mod error;
pub mod model;
mod service;

use error::{AppError, AppResult};
use model::{ExecutionRequest, VmSelector};
use service::{guest, host, installation};

#[derive(Debug, Parser)]
#[command(
    name = "hv-agent",
    version,
    about = "Control an unrestricted PowerShell in a local Hyper-V guest",
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Install and start the guest Windows service.
    Install,

    /// Install the host CLI and register its Hyper-V Socket service GUID.
    InstallHost,

    /// Stop and remove the guest Windows service.
    Uninstall,

    /// Run as the guest Windows service. Called by SCM.
    #[command(hide = true)]
    Service,

    /// Show the guest service installation state.
    Status,

    /// Check whether the guest agent is ready.
    Ping(TargetArgs),

    /// Wait until the guest agent is ready after a reboot.
    Wait(WaitArgs),

    /// Save a VM as the default target.
    Use {
        /// Hyper-V VM name.
        vm: String,
    },

    /// Execute a PowerShell command in the guest.
    Exec(ExecArgs),

    /// Execute a local PowerShell script in the guest.
    Run(RunArgs),

    /// Open an interactive PowerShell in the guest.
    Shell(TargetArgs),
}

#[derive(Debug, Args)]
struct TargetArgs {
    /// Hyper-V VM name. Uses the saved default when omitted.
    #[arg(long, value_name = "NAME")]
    vm: Option<String>,
}

#[derive(Debug, Args)]
struct WaitArgs {
    #[command(flatten)]
    target: TargetArgs,

    /// Maximum wait time in seconds.
    #[arg(long, default_value_t = 300)]
    timeout_seconds: u64,
}

#[derive(Debug, Args)]
struct ExecArgs {
    #[command(flatten)]
    target: TargetArgs,

    /// PowerShell command. Quote it when it contains spaces.
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<OsString>,
}

#[derive(Debug, Args)]
struct RunArgs {
    #[command(flatten)]
    target: TargetArgs,

    /// Local .ps1 file to send to the guest.
    #[arg(value_name = "SCRIPT")]
    script: PathBuf,

    /// Arguments passed to the script after `--`.
    #[arg(last = true, allow_hyphen_values = true)]
    script_args: Vec<OsString>,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> AppResult<()> {
    match cli.command {
        Command::Install => installation::install(),
        Command::InstallHost => installation::install_host(),
        Command::Uninstall => installation::uninstall(),
        Command::Service => guest::run(),
        Command::Status => {
            println!("{}", installation::status()?);
            Ok(())
        }
        Command::Ping(target) => {
            let info = host::ping(vm_selector(target.vm)?)?;
            println!(
                "ready: agent={} protocol={} identity={}",
                info.agent_version, info.protocol_version, info.identity
            );
            Ok(())
        }
        Command::Wait(args) => {
            let info = host::wait_until_ready(
                vm_selector(args.target.vm)?,
                Duration::from_secs(args.timeout_seconds),
            )?;
            println!("ready: agent={}", info.agent_version);
            Ok(())
        }
        Command::Use { vm } => host::set_default_vm(vm),
        Command::Exec(args) => {
            let request = ExecutionRequest::command(vm_selector(args.target.vm)?, args.command)
                .map_err(AppError::invalid_input)?;
            host::execute(request)
        }
        Command::Run(args) => {
            let request = ExecutionRequest::script(
                vm_selector(args.target.vm)?,
                args.script,
                args.script_args,
            )
            .map_err(AppError::invalid_input)?;
            host::execute(request)
        }
        Command::Shell(target) => host::execute(ExecutionRequest::shell(vm_selector(target.vm)?)),
    }
}

fn vm_selector(name: Option<String>) -> AppResult<VmSelector> {
    VmSelector::try_from(name).map_err(AppError::invalid_input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exec_with_explicit_vm() {
        let cli = Cli::try_parse_from(["hv-agent", "exec", "--vm", "TestVM", "Get-Process"])
            .expect("exec command should parse");

        let Command::Exec(args) = cli.command else {
            panic!("expected exec command");
        };

        assert_eq!(args.target.vm.as_deref(), Some("TestVM"));
        assert_eq!(args.command, [OsString::from("Get-Process")]);
    }

    #[test]
    fn parses_run_arguments_after_separator() {
        let cli = Cli::try_parse_from(["hv-agent", "run", "test.ps1", "--", "-Mode", "Full"])
            .expect("run command should parse");

        let Command::Run(args) = cli.command else {
            panic!("expected run command");
        };

        assert_eq!(args.script, PathBuf::from("test.ps1"));
        assert_eq!(
            args.script_args,
            [OsString::from("-Mode"), OsString::from("Full")]
        );
    }

    #[test]
    fn wait_uses_five_minute_default() {
        let cli =
            Cli::try_parse_from(["hv-agent", "wait"]).expect("wait command should use defaults");

        let Command::Wait(args) = cli.command else {
            panic!("expected wait command");
        };

        assert_eq!(args.timeout_seconds, 300);
    }

    #[test]
    fn parses_host_install_command() {
        let cli = Cli::try_parse_from(["hv-agent", "install-host"])
            .expect("install-host command should parse");
        assert!(matches!(cli.command, Command::InstallHost));
    }

    #[test]
    fn parses_default_vm_selection() {
        let cli =
            Cli::try_parse_from(["hv-agent", "use", "TestVM"]).expect("use command should parse");
        assert!(matches!(cli.command, Command::Use { vm } if vm == "TestVM"));
    }
}
