use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};

use crate::env::Env;

pub struct ProcessOptions {
    pub bin: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// The child's whole environment (nothing else is inherited).
    pub env: Env,
    pub stdin: String,
    pub timeout: Duration,
    /// How the process is named in errors.
    pub name: &'static str,
}

pub struct ProcessResult {
    pub stdout: String,
    /// Trimmed.
    pub stderr: String,
    /// None when the process was killed by a signal.
    pub exit_code: Option<i32>,
}

/// How long a process gets to exit after SIGTERM before it is killed.
const KILL_GRACE: Duration = Duration::from_secs(10);

/// Run a CLI with a hard timeout, feeding `stdin` and collecting its output.
pub fn run_process(options: &ProcessOptions) -> Result<ProcessResult> {
    let mut child = Command::new(&options.bin)
        .args(&options.args)
        .current_dir(&options.cwd)
        .env_clear()
        .envs(options.env.iter())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| anyhow!("failed to start \"{}\": {error}", options.bin))?;

    // Write from a thread so a child that never reads its input can't block us past the timeout.
    // EPIPE if the CLI exits early is ignored; the exit code tells the story.
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let input = options.stdin.clone().into_bytes();
    thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let stdout = read_in_background(child.stdout.take().expect("stdout is piped"));
    let stderr = read_in_background(child.stderr.take().expect("stderr is piped"));

    // None when the timeout is too large to represent: no deadline.
    let deadline = Instant::now().checked_add(options.timeout);
    let timed_out =
        || anyhow!("{} timed out after {} minutes", options.name, (options.timeout.as_secs_f64() / 60.0).round());
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            terminate(&mut child);
            return Err(timed_out());
        }
        thread::sleep(Duration::from_millis(50));
    };
    // The pipes close when the process exits, unless something it started still holds them.
    let remaining = || deadline.map_or(Duration::MAX, |deadline| deadline.saturating_duration_since(Instant::now()));
    let (Ok(stdout), Ok(stderr)) = (stdout.recv_timeout(remaining()), stderr.recv_timeout(remaining())) else {
        bail!(timed_out());
    };
    Ok(ProcessResult {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).trim().to_string(),
        exit_code: status.code(),
    })
}

fn read_in_background(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = pipe.read_to_end(&mut buffer);
        let _ = send.send(buffer);
    });
    receive
}

/// SIGTERM, then SIGKILL if the process is still running after a grace period.
fn terminate(child: &mut Child) {
    #[cfg(unix)]
    {
        if let Ok(pid) = libc::pid_t::try_from(child.id()) {
            // SAFETY: kill(2) with a pid we spawned and still own (it has not been reaped).
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
        let grace_end = Instant::now() + KILL_GRACE;
        while Instant::now() < grace_end {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str, stdin: &str, timeout: Duration) -> Result<ProcessResult> {
        run_process(&ProcessOptions {
            bin: "sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: std::env::temp_dir(),
            env: Env::from_process(),
            stdin: stdin.into(),
            timeout,
            name: "sh",
        })
    }

    #[test]
    fn feeds_stdin_and_collects_output_and_exit_code() {
        let result = sh("cat; echo ' oops ' >&2; exit 3", "hello", Duration::from_secs(10)).unwrap();
        assert_eq!(result.stdout, "hello");
        assert_eq!(result.stderr, "oops");
        assert_eq!(result.exit_code, Some(3));
    }

    #[test]
    fn passes_only_the_given_environment() {
        let result = run_process(&ProcessOptions {
            bin: "/usr/bin/env".into(),
            args: vec![],
            cwd: std::env::temp_dir(),
            env: [("ONLY", "this")].into_iter().collect(),
            stdin: String::new(),
            timeout: Duration::from_secs(10),
            name: "env",
        })
        .unwrap();
        assert_eq!(result.stdout, "ONLY=this\n");
    }

    #[test]
    fn kills_a_process_that_runs_too_long() {
        let started = Instant::now();
        let error = sh("sleep 30", "", Duration::from_millis(200)).err().unwrap();
        assert_eq!(error.to_string(), "sh timed out after 0 minutes");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn accepts_a_timeout_too_large_for_a_deadline() {
        let result = sh("echo ok", "", Duration::MAX).unwrap();
        assert_eq!(result.stdout, "ok\n");
    }

    #[test]
    fn reports_a_missing_binary() {
        let error = run_process(&ProcessOptions {
            bin: "/nonexistent/claude".into(),
            args: vec![],
            cwd: std::env::temp_dir(),
            env: Env::default(),
            stdin: String::new(),
            timeout: Duration::from_secs(1),
            name: "x",
        })
        .err()
        .unwrap();
        assert!(error.to_string().starts_with("failed to start \"/nonexistent/claude\""), "{error}");
    }
}
