use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::error::{AppError, AppResult};
use crate::model::{OUTPUT_CHUNK_SIZE, OutputStream, ProcessExit};

const POWERSHELL_WRAPPER: &str = concat!(
    "$ErrorActionPreference='Stop';",
    "$ProgressPreference='SilentlyContinue';",
    "[Console]::InputEncoding=[Text.UTF8Encoding]::new($false);",
    "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);",
    "$reader=[IO.BinaryReader]::new([Console]::OpenStandardInput(),",
    "[Text.UTF8Encoding]::new($false),$false);",
    "$source=[Text.Encoding]::UTF8.GetString($reader.ReadBytes($reader.ReadUInt32()));",
    "$count=$reader.ReadUInt32();",
    "$rawArgs=@();",
    "for($i=0;$i -lt $count;$i++){",
    "$rawArgs += [Text.Encoding]::UTF8.GetString($reader.ReadBytes($reader.ReadUInt32()))",
    "};",
    "try {",
    "$scriptBlock=[ScriptBlock]::Create($source);",
    "$namedArgs=@{};",
    "$positionalArgs=@();",
    "$parameters=@();",
    "if($null -ne $scriptBlock.Ast.ParamBlock){",
    "$parameters=@($scriptBlock.Ast.ParamBlock.Parameters)",
    "};",
    "for($i=0;$i -lt $rawArgs.Count;$i++){",
    "$argument=$rawArgs[$i];",
    "$match=[regex]::Match($argument,'^-(?<name>[A-Za-z_][A-Za-z0-9_-]*)$');",
    "if($match.Success -and $parameters.Count -gt 0){",
    "$name=$match.Groups['name'].Value;",
    "$parameter=@($parameters | Where-Object {",
    "$_.Name.VariablePath.UserPath -ieq $name",
    "});",
    "if($parameter.Count -eq 0){",
    "$parameter=@($parameters | Where-Object {",
    "$_.Name.VariablePath.UserPath -ilike ($name + '*')",
    "})",
    "};",
    "if($parameter.Count -ne 1){",
    "throw \"unknown or ambiguous script parameter: $argument\"",
    "};",
    "$resolvedName=$parameter[0].Name.VariablePath.UserPath;",
    "if($namedArgs.ContainsKey($resolvedName)){",
    "throw \"script parameter specified more than once: -$resolvedName\"",
    "};",
    "if($parameter[0].StaticType -eq [Management.Automation.SwitchParameter]){",
    "$namedArgs[$resolvedName]=$true",
    "} else {",
    "if($i + 1 -ge $rawArgs.Count){",
    "throw \"script parameter requires a value: -$resolvedName\"",
    "};",
    "$i++;",
    "$namedArgs[$resolvedName]=$rawArgs[$i]",
    "};",
    "continue",
    "};",
    "$positionalArgs += $argument",
    "};",
    "& $scriptBlock @namedArgs @positionalArgs;",
    "exit 0",
    "} ",
    "catch { [Console]::Error.WriteLine(($_ | Out-String)); exit 1 }"
);

const SHELL_INITIALIZATION: &str = concat!(
    "$ErrorActionPreference='Stop';",
    "$ProgressPreference='SilentlyContinue';",
    "[Console]::InputEncoding=[Text.UTF8Encoding]::new($false);",
    "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);",
    "[Console]::Error.Write('');",
    "\r\n"
);

pub fn run(
    script: &[u8],
    arguments: &[String],
    mut on_output: impl FnMut(OutputStream, &[u8]) -> AppResult<()>,
) -> AppResult<ProcessExit> {
    use std::os::windows::process::CommandExt;

    let mut child = Command::new(powershell_path()?)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            POWERSHELL_WRAPPER,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| AppError::io("start guest PowerShell", error))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| AppError::operation("start guest PowerShell", "stdin pipe is missing"))?;
    let invocation = encode_invocation(script, arguments)?;
    stdin
        .write_all(&invocation)
        .map_err(|error| AppError::io("write guest PowerShell script", error))?;
    drop(stdin);

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::operation("start guest PowerShell", "stdout pipe is missing"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::operation("start guest PowerShell", "stderr pipe is missing"))?;

    let (sender, receiver) = mpsc::channel();
    let stdout_thread = read_stream(stdout, OutputStream::Stdout, sender.clone());
    let stderr_thread = read_stream(stderr, OutputStream::Stderr, sender);
    let mut output_error = None;

    for (stream, bytes) in receiver {
        if output_error.is_none() {
            if let Err(error) = on_output(stream, &bytes) {
                output_error = Some(error);
            }
        }
    }

    join_reader(stdout_thread, "read guest PowerShell stdout")?;
    join_reader(stderr_thread, "read guest PowerShell stderr")?;
    let status = child
        .wait()
        .map_err(|error| AppError::io("wait for guest PowerShell", error))?;

    if let Some(error) = output_error {
        return Err(error);
    }

    Ok(ProcessExit {
        code: status.code().unwrap_or(1),
    })
}

pub struct ShellProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    output: mpsc::Receiver<(OutputStream, Vec<u8>)>,
    stdout_thread: Option<thread::JoinHandle<io::Result<()>>>,
    stderr_thread: Option<thread::JoinHandle<io::Result<()>>>,
}

impl ShellProcess {
    pub fn start() -> AppResult<Self> {
        use std::os::windows::process::CommandExt;

        let mut child = Command::new(powershell_path()?)
            .args(["-NoLogo", "-NoProfile"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| AppError::io("start interactive guest PowerShell", error))?;

        let mut stdin = child.stdin.take().ok_or_else(|| {
            AppError::operation(
                "start interactive guest PowerShell",
                "stdin pipe is missing",
            )
        })?;
        if let Err(error) = stdin
            .write_all(SHELL_INITIALIZATION.as_bytes())
            .and_then(|()| stdin.flush())
        {
            let _ = child.kill();
            return Err(AppError::io(
                "initialize interactive guest PowerShell",
                error,
            ));
        }

        let stdout = child.stdout.take().ok_or_else(|| {
            AppError::operation(
                "start interactive guest PowerShell",
                "stdout pipe is missing",
            )
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            AppError::operation(
                "start interactive guest PowerShell",
                "stderr pipe is missing",
            )
        })?;
        let (sender, output) = mpsc::channel();
        let stdout_thread = read_stream(stdout, OutputStream::Stdout, sender.clone());
        let stderr_thread = read_stream(stderr, OutputStream::Stderr, sender);

        Ok(Self {
            child,
            stdin: Some(stdin),
            output,
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
        })
    }

    pub fn write_input(&mut self, bytes: &[u8]) -> AppResult<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| {
            AppError::operation("write interactive guest PowerShell", "stdin is closed")
        })?;
        stdin
            .write_all(bytes)
            .and_then(|()| stdin.flush())
            .map_err(|error| AppError::io("write interactive guest PowerShell", error))
    }

    pub fn terminate(&mut self) -> AppResult<()> {
        self.stdin.take();
        match self.child.kill() {
            Ok(()) => Ok(()),
            Err(_error) if self.child.try_wait().ok().flatten().is_some() => Ok(()),
            Err(error) => Err(AppError::io(
                "terminate interactive guest PowerShell",
                error,
            )),
        }
    }

    pub fn try_exit(&mut self) -> AppResult<Option<ProcessExit>> {
        self.child
            .try_wait()
            .map(|status| {
                status.map(|status| ProcessExit {
                    code: status.code().unwrap_or(1),
                })
            })
            .map_err(|error| AppError::io("query interactive guest PowerShell", error))
    }

    pub fn receive_output(&self, timeout: Duration) -> Option<(OutputStream, Vec<u8>)> {
        self.output.recv_timeout(timeout).ok()
    }

    pub fn finish_output(
        &mut self,
        mut on_output: impl FnMut(OutputStream, &[u8]) -> AppResult<()>,
    ) -> AppResult<()> {
        if let Some(thread) = self.stdout_thread.take() {
            join_reader(thread, "read interactive guest PowerShell stdout")?;
        }
        if let Some(thread) = self.stderr_thread.take() {
            join_reader(thread, "read interactive guest PowerShell stderr")?;
        }
        while let Ok((stream, bytes)) = self.output.try_recv() {
            on_output(stream, &bytes)?;
        }
        Ok(())
    }
}

impl Drop for ShellProcess {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
    }
}

fn encode_invocation(script: &[u8], arguments: &[String]) -> AppResult<Vec<u8>> {
    let mut payload = Vec::new();
    append_bytes(&mut payload, script)?;
    let argument_count = u32::try_from(arguments.len())
        .map_err(|_| AppError::invalid_input("too many PowerShell arguments"))?;
    payload.extend_from_slice(&argument_count.to_le_bytes());
    for argument in arguments {
        append_bytes(&mut payload, argument.as_bytes())?;
    }
    Ok(payload)
}

fn append_bytes(payload: &mut Vec<u8>, bytes: &[u8]) -> AppResult<()> {
    let length = u32::try_from(bytes.len())
        .map_err(|_| AppError::invalid_input("PowerShell input is too large"))?;
    payload.extend_from_slice(&length.to_le_bytes());
    payload.extend_from_slice(bytes);
    Ok(())
}

fn powershell_path() -> AppResult<PathBuf> {
    let system_root = std::env::var_os("SystemRoot")
        .ok_or_else(|| AppError::operation("resolve PowerShell path", "SystemRoot is not set"))?;
    let path = PathBuf::from(system_root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    if !path.is_file() {
        return Err(AppError::operation(
            "resolve PowerShell path",
            format!("{} does not exist", path.display()),
        ));
    }
    Ok(path)
}

fn read_stream(
    mut reader: impl Read + Send + 'static,
    stream: OutputStream,
    sender: mpsc::Sender<(OutputStream, Vec<u8>)>,
) -> thread::JoinHandle<io::Result<()>> {
    thread::spawn(move || {
        loop {
            let mut buffer = vec![0_u8; OUTPUT_CHUNK_SIZE];
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                return Ok(());
            }
            buffer.truncate(read);
            if sender.send((stream, buffer)).is_err() {
                return Ok(());
            }
        }
    })
}

fn join_reader(
    reader: thread::JoinHandle<io::Result<()>>,
    operation: &'static str,
) -> AppResult<()> {
    reader
        .join()
        .map_err(|_| AppError::operation(operation, "reader thread panicked"))?
        .map_err(|error| AppError::io(operation, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_receives_arguments_without_command_line_quoting() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let arguments = vec!["alpha beta".to_owned(), "quote'value".to_owned()];
        let exit = run(
            b"[Console]::Out.Write(($args | ConvertTo-Json -Compress))",
            &arguments,
            |stream, bytes| {
                match stream {
                    OutputStream::Stdout => stdout.extend_from_slice(bytes),
                    OutputStream::Stderr => stderr.extend_from_slice(bytes),
                }
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(exit.code, 0, "{}", String::from_utf8_lossy(&stderr));
        assert_eq!(
            String::from_utf8(stdout).unwrap(),
            r#"["alpha beta","quote\u0027value"]"#
        );
    }

    #[test]
    fn powershell_binds_named_and_switch_arguments() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let arguments = vec![
            "-Marker".to_owned(),
            "full".to_owned(),
            "-Count".to_owned(),
            "3".to_owned(),
            "-Force".to_owned(),
        ];
        let exit = run(
            concat!(
                "param([string]$Marker,[int]$Count,[switch]$Force);",
                "[Console]::Out.Write(\"$Marker|$Count|$Force\")"
            )
            .as_bytes(),
            &arguments,
            |stream, bytes| {
                match stream {
                    OutputStream::Stdout => stdout.extend_from_slice(bytes),
                    OutputStream::Stderr => stderr.extend_from_slice(bytes),
                }
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(exit.code, 0, "{}", String::from_utf8_lossy(&stderr));
        assert_eq!(String::from_utf8(stdout).unwrap(), "full|3|True");
    }

    #[test]
    fn interactive_powershell_accepts_input_and_exits() {
        use std::time::Instant;

        let mut shell = ShellProcess::start().unwrap();
        shell
            .write_input(b"[Console]::Out.Write('shell-ready'); exit 0\r\n")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut output = Vec::new();

        loop {
            if let Some((stream, bytes)) = shell.receive_output(Duration::from_millis(25)) {
                if stream == OutputStream::Stdout {
                    output.extend_from_slice(&bytes);
                }
            }
            if shell.try_exit().unwrap().is_some() {
                shell
                    .finish_output(|stream, bytes| {
                        if stream == OutputStream::Stdout {
                            output.extend_from_slice(bytes);
                        }
                        Ok(())
                    })
                    .unwrap();
                break;
            }
            assert!(
                Instant::now() < deadline,
                "interactive PowerShell did not exit"
            );
        }

        assert!(String::from_utf8_lossy(&output).contains("shell-ready"));
    }
}
