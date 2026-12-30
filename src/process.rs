//! Bounded subprocess I/O for Git, project checks, and service clients.

pub(crate) mod monitor;
use anyhow::{Context, Result, bail, ensure};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) fn text(bytes: &[u8]) -> String {
    crate::redact(String::from_utf8_lossy(bytes).trim())
}

pub(crate) fn diagnostic(output: &Output) -> String {
    let error = text(&output.stderr);
    if error.is_empty() {
        text(&output.stdout)
    } else {
        error
    }
}

/// Owns a child and cleans up its process group on drop.
pub(crate) struct ChildGroup(Child);

impl ChildGroup {
    pub(crate) fn spawn(cmd: &mut Command, stdin: Stdio) -> io::Result<Self> {
        cmd.process_group(0)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map(Self)
    }

    pub(crate) fn child(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for ChildGroup {
    fn drop(&mut self) {
        // A descendant can still own a pipe after the group leader has exited.
        let pid = self.0.id() as libc::pid_t;
        // SAFETY: process_group(0) set the group ID to the spawned child's positive PID.
        if unsafe { libc::kill(-pid, libc::SIGKILL) } == 0 || self.0.kill().is_ok() {
            let _ = self.0.wait();
        } else {
            let _ = self.0.try_wait();
        }
    }
}

pub(crate) fn nonblocking(pipe: &impl AsRawFd) -> io::Result<()> {
    // SAFETY: the borrowed pipe keeps its descriptor open for both fcntl calls.
    let fd = pipe.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn poll(fds: &mut [libc::pollfd], wait: Duration) -> io::Result<()> {
    let millis = wait.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
    // SAFETY: the slice holds exactly fds.len() writable pollfd entries for this call.
    if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
        for fd in fds {
            fd.revents = 0;
        }
    }
    Ok(())
}

pub(crate) const PIPE_CHUNK: usize = 32 * 1024;

pub(crate) fn poll_fd(pipe: Option<&impl AsRawFd>, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd: pipe.map_or(-1, AsRawFd::as_raw_fd),
        events,
        revents: 0,
    }
}

pub(crate) fn retry_io(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    )
}

/// A byte limit shared by both output pipes. EOF closes the corresponding reader.
pub(crate) struct Capture {
    buffer: [u8; PIPE_CHUNK],
    remaining: usize,
    source: &'static str,
}

impl Capture {
    pub(crate) fn new(limit: usize, source: &'static str) -> Self {
        Self {
            buffer: [0; PIPE_CHUNK],
            remaining: limit,
            source,
        }
    }

    pub(crate) fn read(&mut self, pipe: &mut Option<impl Read>, fd: libc::pollfd) -> Result<&[u8]> {
        if let Some(reader) = pipe.as_mut().filter(|_| fd.revents != 0) {
            match reader.read(&mut self.buffer) {
                Ok(0) => *pipe = None,
                Ok(n) => {
                    ensure!(
                        n <= self.remaining,
                        "{} output exceeded its capture limit.",
                        self.source
                    );
                    self.remaining -= n;
                    return Ok(&self.buffer[..n]);
                }
                Err(error) if retry_io(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(&[])
    }
}

pub(crate) struct Deadline<'a> {
    started: Instant,
    timeout: Duration,
    stop: Option<&'a AtomicBool>,
    source: &'static str,
}

impl<'a> Deadline<'a> {
    pub(crate) fn new(
        timeout: Duration,
        stop: Option<&'a AtomicBool>,
        source: &'static str,
    ) -> Self {
        Self {
            started: Instant::now(),
            timeout,
            stop,
            source,
        }
    }

    pub(crate) fn check_stop(&self) -> Result<()> {
        ensure!(
            !self.stop.is_some_and(|flag| flag.load(Ordering::Relaxed)),
            "Execution was interrupted."
        );
        Ok(())
    }

    pub(crate) fn remaining(&self) -> Result<Duration> {
        self.check_stop()?;
        // Unconfigured action/discussion budgets only observe cancellation.
        // Propagate the same unlimited allowance to every nested RPC.
        if self.timeout.is_zero() || self.timeout == Duration::MAX {
            return Ok(Duration::MAX);
        }
        let left = self.timeout.saturating_sub(self.started.elapsed());
        ensure!(
            !left.is_zero(),
            "{} exceeded its {}s deadline.",
            self.source,
            self.timeout.as_secs_f64()
        );
        Ok(left)
    }
}

pub fn run(
    cmd: &mut Command,
    input: Option<&[u8]>,
    timeout: Duration,
    limit: usize,
    stop: Option<&AtomicBool>,
) -> Result<Output> {
    ensure!(!timeout.is_zero(), "Process exceeded its 0s deadline.");
    let deadline = Deadline::new(timeout, stop, "Process");
    deadline.remaining()?;
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    cmd.env_remove("ORBITA_TELEGRAM_TOKEN")
        .env_remove("PI_LOOP_TELEGRAM_TOKEN");
    let mut group = ChildGroup::spawn(cmd, stdin)
        .with_context(|| format!("Could not start {:?}", cmd.get_program()))?;
    let mut input = input.unwrap_or_default();
    let mut writer = group.0.stdin.take().filter(|_| !input.is_empty());
    let mut stdout = group.0.stdout.take();
    let mut stderr = group.0.stderr.take();
    nonblocking(stdout.as_ref().unwrap())?;
    nonblocking(stderr.as_ref().unwrap())?;
    if let Some(pipe) = &writer {
        nonblocking(pipe)?;
    }

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut capture = Capture::new(limit, "Process");
    loop {
        let mut wait = deadline.remaining()?;
        if stdout.is_none() && stderr.is_none() && writer.is_none() {
            if let Some(status) = group.0.try_wait()? {
                return Ok(Output {
                    status,
                    stdout: out,
                    stderr: err,
                });
            }
            // There is no longer a descriptor to wake poll when the leader exits.
            wait = wait.min(Duration::from_millis(10));
        } else if stop.is_some() {
            wait = wait.min(Duration::from_millis(100));
        }
        let mut fds = [
            poll_fd(stdout.as_ref(), libc::POLLIN),
            poll_fd(stderr.as_ref(), libc::POLLIN),
            poll_fd(writer.as_ref(), libc::POLLOUT),
        ];
        poll(&mut fds, wait)?;
        out.extend_from_slice(capture.read(&mut stdout, fds[0])?);
        err.extend_from_slice(capture.read(&mut stderr, fds[1])?);
        if let Some(pipe) = writer.as_mut().filter(|_| fds[2].revents != 0) {
            match pipe.write(&input[..input.len().min(PIPE_CHUNK)]) {
                Ok(0) => bail!("Could not write to child stdin."),
                Ok(n) => input = &input[n..],
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => input = &[],
                Err(e) if retry_io(&e) => {}
                Err(e) => return Err(e.into()),
            }
            if input.is_empty() {
                writer = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, thread};

    fn shell(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[test]
    fn simultaneous_stdin_stdout_and_stderr() -> Result<()> {
        let large: Vec<u8> = (0..=255).cycle().take(1_048_576).collect();
        for payload in [&[][..], b"abc", &large] {
            let mut cmd = shell("dd if=/dev/zero bs=32768 count=8 >&2 2>/dev/null; cat; exit 7");
            let result = run(
                &mut cmd,
                Some(payload),
                Duration::from_secs(5),
                2_000_000,
                None,
            )?;
            assert_eq!(result.status.code(), Some(7));
            assert_eq!(result.stdout, payload);
            assert_eq!(result.stderr, vec![0; 8 * 32768]);
        }
        let result = run(
            &mut shell("exec 0<&-; exit 9"),
            Some(&large),
            Duration::from_secs(3),
            10,
            None,
        )?;
        assert_eq!(result.status.code(), Some(9));
        Ok(())
    }

    #[test]
    fn bounds_combined_output_and_removes_private_token() -> Result<()> {
        let mut cmd = shell(
            "test -z \"${ORBITA_TELEGRAM_TOKEN+x}${PI_LOOP_TELEGRAM_TOKEN+x}\" || exit 2; printf abcd; printf efgh >&2",
        );
        cmd.env("ORBITA_TELEGRAM_TOKEN", "fixture")
            .env("PI_LOOP_TELEGRAM_TOKEN", "legacy");
        let output = run(&mut cmd, None, Duration::from_secs(2), 8, None)?;
        assert!(output.status.success());
        assert_eq!(
            (output.stdout, output.stderr),
            (b"abcd".to_vec(), b"efgh".to_vec())
        );
        let error = run(&mut cmd, None, Duration::from_secs(2), 7, None).unwrap_err();
        assert!(error.to_string().contains("capture limit"));
        Ok(())
    }

    #[test]
    fn cancellation_after_output_closes() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let ready = directory.path().join("ready");
        let stop = AtomicBool::new(false);
        let mut cmd = shell("exec >&- 2>&-; touch ready; exec sleep 4");
        cmd.current_dir(directory.path());
        thread::scope(|scope| {
            scope.spawn(|| {
                let start = Instant::now();
                while !ready.exists() && start.elapsed() < Duration::from_secs(2) {
                    thread::sleep(Duration::from_millis(10));
                }
                stop.store(true, Ordering::Relaxed);
            });
            let error = run(&mut cmd, None, Duration::from_secs(3), 100, Some(&stop)).unwrap_err();
            assert!(error.to_string().contains("interrupted"));
            assert!(ready.exists());
        });
        Ok(())
    }

    #[test]
    fn deadline_and_overflow_release_descendant_pipes() -> Result<()> {
        for (script, reason) in [
            ("sleep 5 & echo $! > descendant; exit 0", "deadline"),
            (
                "sleep 5 & echo $! > descendant; printf x; exit 0",
                "capture limit",
            ),
        ] {
            let directory = tempfile::tempdir()?;
            let mut cmd = shell(script);
            cmd.current_dir(directory.path());
            let error = run(&mut cmd, None, Duration::from_millis(500), 0, None).unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
            let pid = fs::read_to_string(directory.path().join("descendant"))?;
            let start = Instant::now();
            loop {
                let status = Command::new("ps")
                    .args(["-o", "stat=", "-p", pid.trim()])
                    .output()?;
                if !status.status.success()
                    || String::from_utf8_lossy(&status.stdout)
                        .trim_start()
                        .starts_with('Z')
                {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(1),
                    "descendant survived cleanup"
                );
                thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(())
    }
}
