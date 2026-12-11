use crate::error::TimeLoopError;
use crate::redact::Redactor;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub command: Vec<String>,
    pub use_shell: bool,
    pub cwd: PathBuf,
    pub max_output_bytes: usize,
    pub redact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunResult {
    pub display_command: String,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

fn quote_arg_if_needed(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_string();
    }
    let is_safe = arg.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '_' | '-' | '.' | '/' | ':' | '=' | '+' | ',' | '@' | '%')
    });
    if is_safe {
        arg.to_string()
    } else {
        let escaped = arg.replace('\'', "'\\''");
        format!("'{escaped}'")
    }
}

pub fn format_display_command(command: &[String], use_shell: bool) -> String {
    if command.is_empty() {
        return String::new();
    }
    if use_shell {
        command.join(" ")
    } else {
        command
            .iter()
            .map(|arg| quote_arg_if_needed(arg))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn spawn_stream_reader<R, W>(
    mut reader: R,
    max_bytes: usize,
    sink_fn: fn() -> W,
) -> JoinHandle<(Vec<u8>, bool)>
where
    R: Read + Send + 'static,
    W: Write + 'static,
{
    std::thread::spawn(move || {
        let mut captured = Vec::new();
        let mut truncated = false;
        let mut buf = [0u8; 8192];

        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let chunk = &buf[..n];
                    let mut sink = sink_fn();
                    let _ = sink.write_all(chunk);
                    let _ = sink.flush();

                    if captured.len() < max_bytes {
                        let remaining = max_bytes - captured.len();
                        let take = n.min(remaining);
                        captured.extend_from_slice(&chunk[..take]);
                        if take < n {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }

        (captured, truncated)
    })
}

pub fn run_command(opts: &RunOptions) -> crate::Result<RunResult> {
    if opts.command.is_empty() {
        return Err(TimeLoopError::CommandFailed(
            "No command specified".to_string(),
        ));
    }

    let display_command = format_display_command(&opts.command, opts.use_shell);

    let mut cmd = if opts.use_shell {
        let joined = opts.command.join(" ");
        #[cfg(windows)]
        let c = {
            let mut cmd_exe = Command::new("cmd");
            cmd_exe.arg("/C").arg(&joined);
            cmd_exe
        };
        #[cfg(not(windows))]
        let c = {
            let mut sh = Command::new("sh");
            sh.arg("-c").arg(&joined);
            sh
        };
        c
    } else {
        let mut c = Command::new(&opts.command[0]);
        c.args(&opts.command[1..]);
        c
    };

    cmd.current_dir(&opts.cwd)
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let start = Instant::now();
    let mut child = cmd.spawn().map_err(|e| {
        TimeLoopError::CommandFailed(format!("Failed to execute `{display_command}`: {e}"))
    })?;

    let child_stdout = child
        .stdout
        .take()
        .ok_or_else(|| TimeLoopError::CommandFailed("Failed to capture stdout".to_string()))?;
    let child_stderr = child
        .stderr
        .take()
        .ok_or_else(|| TimeLoopError::CommandFailed("Failed to capture stderr".to_string()))?;

    let stdout_handle = spawn_stream_reader(child_stdout, opts.max_output_bytes, std::io::stdout);
    let stderr_handle = spawn_stream_reader(child_stderr, opts.max_output_bytes, std::io::stderr);

    let (raw_stdout, stdout_truncated) = stdout_handle
        .join()
        .map_err(|_| TimeLoopError::CommandFailed("stdout reader thread panicked".to_string()))?;
    let (raw_stderr, stderr_truncated) = stderr_handle
        .join()
        .map_err(|_| TimeLoopError::CommandFailed("stderr reader thread panicked".to_string()))?;

    let status = child.wait()?;
    let duration_ms = start.elapsed().as_millis() as u64;
    let exit_code = status.code().unwrap_or(1);

    let redactor = Redactor::new(opts.redact);
    let stdout = redactor.redact(&String::from_utf8_lossy(&raw_stdout));
    let stderr = redactor.redact(&String::from_utf8_lossy(&raw_stderr));

    Ok(RunResult {
        display_command,
        exit_code,
        duration_ms,
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    fn shell_opts(cmd: &str, max_output_bytes: usize, redact: bool) -> RunOptions {
        RunOptions {
            command: vec![cmd.to_string()],
            use_shell: true,
            cwd: env::current_dir().expect("cwd"),
            max_output_bytes,
            redact,
        }
    }

    #[test]
    fn empty_command_returns_command_failed() {
        let opts = RunOptions {
            command: Vec::new(),
            use_shell: false,
            cwd: env::current_dir().expect("cwd"),
            max_output_bytes: 1024,
            redact: true,
        };
        let err = run_command(&opts).unwrap_err();
        assert!(matches!(err, TimeLoopError::CommandFailed(_)));
    }

    #[test]
    fn format_display_command_handles_shell_and_exec() {
        assert_eq!(format_display_command(&[], false), "");
        assert_eq!(
            format_display_command(&["echo hello && pwd".to_string()], true),
            "echo hello && pwd"
        );
        assert_eq!(
            format_display_command(
                &[
                    "git".to_string(),
                    "commit".to_string(),
                    "-m".to_string(),
                    "fix bug".to_string()
                ],
                false
            ),
            "git commit -m 'fix bug'"
        );
    }

    #[test]
    fn captures_stdout_and_stderr() {
        let opts = shell_opts("echo out-line; echo err-line 1>&2", 4096, true);
        let res = run_command(&opts).expect("command runs");
        assert_eq!(res.exit_code, 0);
        assert!(res.stdout.contains("out-line"));
        assert!(res.stderr.contains("err-line"));
        assert!(!res.stdout_truncated);
        assert!(!res.stderr_truncated);
    }

    #[test]
    fn propagates_nonzero_exit_code() {
        let opts = shell_opts("exit 42", 4096, true);
        let res = run_command(&opts).expect("command runs");
        assert_eq!(res.exit_code, 42);
    }

    #[test]
    fn enforces_max_output_bytes_truncation_cap() {
        let opts = shell_opts(
            "printf '0123456789abcdefghij'; printf 'ERR0123456789' 1>&2",
            8,
            false,
        );
        let res = run_command(&opts).expect("command runs");
        assert_eq!(res.exit_code, 0);
        assert!(res.stdout_truncated);
        assert!(res.stderr_truncated);
        assert_eq!(res.stdout.len(), 8);
        assert_eq!(res.stderr.len(), 8);
        assert_eq!(res.stdout, "01234567");
        assert_eq!(res.stderr, "ERR01234");
    }

    #[test]
    fn redacts_secrets_in_captured_output_when_enabled() {
        let cmd = "echo \"token=ghp_1234567890abcdef1234567890abcdef1234\"; echo \"password=supersecret\" 1>&2";
        let redacted = run_command(&shell_opts(cmd, 4096, true)).expect("redacted run");
        assert!(!redacted.stdout.contains("ghp_1234567890abcdef"));
        assert!(redacted.stdout.contains("token=[REDACTED]"));
        assert!(!redacted.stderr.contains("supersecret"));
        assert!(redacted.stderr.contains("password=[REDACTED]"));

        let raw = run_command(&shell_opts(cmd, 4096, false)).expect("unredacted run");
        assert!(raw
            .stdout
            .contains("ghp_1234567890abcdef1234567890abcdef1234"));
        assert!(raw.stderr.contains("supersecret"));
    }

    #[test]
    fn executes_direct_command_in_cwd() {
        let dir = tempfile::tempdir().expect("tempdir");
        let opts = RunOptions {
            command: vec!["pwd".to_string()],
            use_shell: false,
            cwd: dir.path().to_path_buf(),
            max_output_bytes: 4096,
            redact: false,
        };
        let res = run_command(&opts).expect("pwd succeeds");
        assert_eq!(res.exit_code, 0);
        assert_eq!(res.display_command, "pwd");
        let canonical = dir.path().canonicalize().expect("canonical tempdir");
        assert!(res
            .stdout
            .trim()
            .ends_with(&canonical.to_string_lossy().to_string()));
    }
}
