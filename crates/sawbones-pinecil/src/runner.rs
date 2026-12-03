//! Running `busctl` with a typed argument list. No shell, ever.
//!
//! This follows the house pattern of the network-check crate's runner: a
//! fixed argument vector, an absolute-path allow-list (here a single path), a
//! cleared environment, no stdin, an output cap and a deadline. It is kept
//! private to this crate on purpose (see the crate notes on whether a shared
//! runner crate is worth extracting).
//!
//! A [`BusCommand`] can only be one of three D-Bus method calls, built inside
//! this crate from validated parts. There is no constructor for `WriteValue`,
//! `StartNotify`, pairing or `RemoveDevice`, so this backend cannot issue
//! them whatever a caller does.
//!
//! Not a sandbox: no seccomp, cgroup or binary hash check. The sandboxed
//! launcher (issue #253) replaces it behind the same trait.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// The three D-Bus method calls this crate can make. A closed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BusMethod {
    /// `org.freedesktop.DBus.ObjectManager.GetManagedObjects` on `/`.
    /// Read only.
    GetManagedObjects,
    /// `org.bluez.GattCharacteristic1.ReadValue` with an empty options
    /// dictionary. Read only.
    ReadValue,
    /// `org.bluez.Device1.Connect`. The one state-changing call.
    Connect,
}

/// One `busctl` invocation: its method and argument vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusCommand {
    method: BusMethod,
    args: Vec<String>,
}

/// Whole seconds for `--timeout=`, rounded up, at least one.
fn timeout_secs(timeout: Duration) -> u64 {
    timeout.as_secs() + u64::from(timeout.subsec_nanos() > 0).max(u64::from(timeout.is_zero()))
}

fn base_args(timeout: Duration) -> Vec<String> {
    vec![
        "--system".to_owned(),
        "--json=short".to_owned(),
        "--no-pager".to_owned(),
        format!("--timeout={}", timeout_secs(timeout)),
        "call".to_owned(),
        "org.bluez".to_owned(),
    ]
}

impl BusCommand {
    /// `GetManagedObjects` on the root object.
    pub(crate) fn get_managed_objects(timeout: Duration) -> Self {
        let mut args = base_args(timeout);
        args.extend(
            [
                "/",
                "org.freedesktop.DBus.ObjectManager",
                "GetManagedObjects",
            ]
            .map(str::to_owned),
        );
        Self {
            method: BusMethod::GetManagedObjects,
            args,
        }
    }

    /// `ReadValue` with an empty `a{sv}` options argument on a
    /// characteristic path the caller has already validated.
    pub(crate) fn read_value(characteristic_path: &str, timeout: Duration) -> Self {
        let mut args = base_args(timeout);
        args.push(characteristic_path.to_owned());
        args.extend(
            ["org.bluez.GattCharacteristic1", "ReadValue", "a{sv}", "0"].map(str::to_owned),
        );
        Self {
            method: BusMethod::ReadValue,
            args,
        }
    }

    /// `Connect` on a device path built from a validated address.
    pub(crate) fn connect(device_path: &str, timeout: Duration) -> Self {
        let mut args = base_args(timeout);
        args.push(device_path.to_owned());
        args.extend(["org.bluez.Device1", "Connect"].map(str::to_owned));
        Self {
            method: BusMethod::Connect,
            args,
        }
    }

    /// Which method this is.
    pub fn method(&self) -> BusMethod {
        self.method
    }

    /// The arguments, one per argv entry.
    pub fn args(&self) -> &[String] {
        &self.args
    }
}

/// Limits for one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunLimits {
    /// Most stdout bytes kept. The process is killed when it writes more.
    pub max_stdout_bytes: usize,
    /// Wall-clock deadline. The process is killed when it passes.
    pub deadline: Duration,
}

impl RunLimits {
    /// Most stderr bytes kept, whatever the limits say.
    pub const STDERR_MAX_BYTES: usize = 4096;
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The process exited with this code.
    Code(i32),
    /// The process was ended by a signal we did not send.
    Signalled,
    /// The deadline passed and the process was killed.
    DeadlineExceeded,
    /// The process wrote past the stdout cap and was killed.
    OutputCapExceeded,
}

/// What a run produced. Stdout and stderr are outside bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    /// How it ended.
    pub exit: Exit,
    /// At most [`RunLimits::max_stdout_bytes`] bytes.
    pub stdout: Vec<u8>,
    /// At most [`RunLimits::STDERR_MAX_BYTES`] bytes.
    pub stderr: Vec<u8>,
}

impl RunOutput {
    /// A run that exited with code 0 and printed `stdout`.
    pub fn ok(stdout: impl Into<Vec<u8>>) -> Self {
        Self {
            exit: Exit::Code(0),
            stdout: stdout.into(),
            stderr: Vec::new(),
        }
    }

    /// A run that exited with code 1 (what `busctl` uses when a call fails),
    /// printed nothing and wrote `stderr`.
    pub fn failed(stderr: impl Into<Vec<u8>>) -> Self {
        Self {
            exit: Exit::Code(1),
            stdout: Vec::new(),
            stderr: stderr.into(),
        }
    }
}

/// Why a run could not be attempted or measured. Carries no outside text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RunError {
    /// The process could not be started.
    #[error("could not start busctl: {0:?}")]
    Spawn(std::io::ErrorKind),
    /// Reading the process's output or waiting for it failed.
    #[error("could not read or wait for busctl: {0:?}")]
    Io(std::io::ErrorKind),
    /// A [`ScriptedRunner`] was asked for something it was not scripted for.
    #[error("command was not scripted")]
    Unscripted,
}

/// Runs a [`BusCommand`].
pub trait CommandRunner {
    /// Runs the command to completion, the deadline or the output cap,
    /// whichever comes first.
    fn run(&mut self, command: &BusCommand, limits: &RunLimits) -> Result<RunOutput, RunError>;
}

/// A runner that plays back scripted answers, for tests. Each call must be
/// the next scripted method; anything else is [`RunError::Unscripted`]. It
/// records every command received, so a test can check the exact argument
/// vector and that no other method was ever asked for.
#[derive(Debug, Default)]
pub struct ScriptedRunner {
    script: VecDeque<(BusMethod, Result<RunOutput, RunError>)>,
    calls: Vec<BusCommand>,
}

impl ScriptedRunner {
    /// An empty script.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the next expected method and its answer.
    pub fn expect(mut self, method: BusMethod, answer: Result<RunOutput, RunError>) -> Self {
        self.script.push_back((method, answer));
        self
    }

    /// Every command received so far, in order, matched or not.
    pub fn calls(&self) -> &[BusCommand] {
        &self.calls
    }

    /// Whether every scripted step was used.
    pub fn is_finished(&self) -> bool {
        self.script.is_empty()
    }
}

impl CommandRunner for ScriptedRunner {
    fn run(&mut self, command: &BusCommand, limits: &RunLimits) -> Result<RunOutput, RunError> {
        self.calls.push(command.clone());
        match self.script.front() {
            Some((want, _)) if *want == command.method() => {}
            _ => return Err(RunError::Unscripted),
        }
        let (_, answer) = self.script.pop_front().ok_or(RunError::Unscripted)?;
        // Honour the caps like the real runner, so a test of an oversized
        // answer sees what production would see.
        answer.map(|mut out| {
            if out.stdout.len() > limits.max_stdout_bytes {
                out.stdout.truncate(limits.max_stdout_bytes);
                out.exit = Exit::OutputCapExceeded;
            }
            out.stderr.truncate(RunLimits::STDERR_MAX_BYTES);
            out
        })
    }
}

/// The real runner: `std::process::Command` with no shell, one allowed
/// absolute path, a cleared environment (only `LC_ALL=C`), no stdin, an
/// output cap and a deadline. Not a sandbox.
#[derive(Debug, Clone)]
pub struct ProcessRunner {
    path: PathBuf,
}

/// The path given to [`ProcessRunner::new`] was not absolute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("allowed program path must be absolute")]
pub struct PathNotAbsolute;

impl ProcessRunner {
    /// A runner that starts the program at this absolute path.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, PathNotAbsolute> {
        let path = path.into();
        if path.is_absolute() {
            Ok(Self { path })
        } else {
            Err(PathNotAbsolute)
        }
    }

    /// `/usr/bin/busctl`, the Debian and Raspberry Pi OS location (to verify
    /// on the bench computer).
    pub fn debian() -> Self {
        Self {
            path: PathBuf::from("/usr/bin/busctl"),
        }
    }

    /// The allowed path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn read_capped(
    mut pipe: impl Read + Send + 'static,
    cap: usize,
    capped: Option<Arc<AtomicBool>>,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = cap.saturating_sub(kept.len());
                    kept.extend_from_slice(&chunk[..n.min(room)]);
                    if n > room {
                        if let Some(flag) = &capped {
                            flag.store(true, Ordering::SeqCst);
                            // The supervisor kills the process.
                            break;
                        }
                    }
                }
            }
        }
        kept
    })
}

impl CommandRunner for ProcessRunner {
    fn run(&mut self, command: &BusCommand, limits: &RunLimits) -> Result<RunOutput, RunError> {
        let mut child = Command::new(&self.path)
            .args(command.args())
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| RunError::Spawn(e.kind()))?;
        let capped = Arc::new(AtomicBool::new(false));
        let (Some(out_pipe), Some(err_pipe)) = (child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(RunError::Io(std::io::ErrorKind::BrokenPipe));
        };
        let out_reader = read_capped(out_pipe, limits.max_stdout_bytes, Some(capped.clone()));
        let err_reader = read_capped(err_pipe, RunLimits::STDERR_MAX_BYTES, None);

        let started = Instant::now();
        let mut forced: Option<Exit> = None;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(RunError::Io(e.kind()));
                }
            }
            if capped.load(Ordering::SeqCst) {
                forced = Some(Exit::OutputCapExceeded);
            } else if started.elapsed() >= limits.deadline {
                forced = Some(Exit::DeadlineExceeded);
            }
            if forced.is_some() {
                let _ = child.kill();
                break child.wait().map_err(|e| RunError::Io(e.kind()))?;
            }
            thread::sleep(Duration::from_millis(5));
        };
        let stdout = out_reader.join().unwrap_or_default();
        let stderr = err_reader.join().unwrap_or_default();
        let exit = match (forced, status.code()) {
            (Some(f), _) => f,
            (None, Some(code)) => Exit::Code(code),
            (None, None) => Exit::Signalled,
        };
        // A process that wrote past the cap just before exiting.
        let exit = if forced.is_none() && capped.load(Ordering::SeqCst) {
            Exit::OutputCapExceeded
        } else {
            exit
        };
        Ok(RunOutput {
            exit,
            stdout,
            stderr,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: RunLimits = RunLimits {
        max_stdout_bytes: 1024,
        deadline: Duration::from_secs(10),
    };
    const T: Duration = Duration::from_secs(3);

    #[test]
    fn timeouts_round_up_to_whole_seconds_with_a_floor_of_one() {
        assert_eq!(timeout_secs(Duration::from_millis(0)), 1);
        assert_eq!(timeout_secs(Duration::from_millis(1)), 1);
        assert_eq!(timeout_secs(Duration::from_millis(1000)), 1);
        assert_eq!(timeout_secs(Duration::from_millis(1001)), 2);
        assert_eq!(timeout_secs(Duration::from_secs(20)), 20);
    }

    #[test]
    fn the_three_commands_have_exactly_the_documented_argv() {
        let m = BusCommand::get_managed_objects(T);
        assert_eq!(m.method(), BusMethod::GetManagedObjects);
        assert_eq!(
            m.args(),
            [
                "--system",
                "--json=short",
                "--no-pager",
                "--timeout=3",
                "call",
                "org.bluez",
                "/",
                "org.freedesktop.DBus.ObjectManager",
                "GetManagedObjects"
            ]
        );
        let r = BusCommand::read_value("/org/bluez/hci0/dev_X/service0010/char0011", T);
        assert_eq!(r.method(), BusMethod::ReadValue);
        assert_eq!(
            r.args(),
            [
                "--system",
                "--json=short",
                "--no-pager",
                "--timeout=3",
                "call",
                "org.bluez",
                "/org/bluez/hci0/dev_X/service0010/char0011",
                "org.bluez.GattCharacteristic1",
                "ReadValue",
                "a{sv}",
                "0"
            ]
        );
        let c = BusCommand::connect("/org/bluez/hci0/dev_X", Duration::from_secs(20));
        assert_eq!(c.method(), BusMethod::Connect);
        assert_eq!(
            c.args(),
            [
                "--system",
                "--json=short",
                "--no-pager",
                "--timeout=20",
                "call",
                "org.bluez",
                "/org/bluez/hci0/dev_X",
                "org.bluez.Device1",
                "Connect"
            ]
        );
    }

    #[test]
    fn scripted_runner_plays_in_order_records_and_applies_caps() {
        let mut r = ScriptedRunner::new()
            .expect(BusMethod::GetManagedObjects, Ok(RunOutput::ok("one")))
            .expect(BusMethod::ReadValue, Ok(RunOutput::ok(vec![b'x'; 2000])))
            .expect(BusMethod::Connect, Ok(RunOutput::failed(vec![b'e'; 9000])));
        let a = r.run(&BusCommand::get_managed_objects(T), &LIMITS).unwrap();
        assert_eq!(a.stdout, b"one");
        let b = r.run(&BusCommand::read_value("/p", T), &LIMITS).unwrap();
        assert_eq!(b.exit, Exit::OutputCapExceeded);
        assert_eq!(b.stdout.len(), 1024);
        let c = r.run(&BusCommand::connect("/d", T), &LIMITS).unwrap();
        assert_eq!(c.exit, Exit::Code(1));
        assert_eq!(c.stderr.len(), RunLimits::STDERR_MAX_BYTES);
        assert!(r.is_finished());
        assert_eq!(r.calls().len(), 3);
        // Out of script.
        assert_eq!(
            r.run(&BusCommand::connect("/d", T), &LIMITS),
            Err(RunError::Unscripted)
        );
        assert_eq!(r.calls().len(), 4);
    }

    #[test]
    fn scripted_runner_refuses_the_wrong_method() {
        let mut r = ScriptedRunner::new().expect(BusMethod::ReadValue, Ok(RunOutput::ok("x")));
        assert_eq!(
            r.run(&BusCommand::connect("/d", T), &LIMITS),
            Err(RunError::Unscripted)
        );
        assert!(!r.is_finished());
    }

    #[test]
    fn process_runner_needs_an_absolute_path() {
        assert_eq!(ProcessRunner::new("busctl").unwrap_err(), PathNotAbsolute);
        assert_eq!(ProcessRunner::debian().path(), Path::new("/usr/bin/busctl"));
    }

    #[test]
    fn process_runner_runs_without_a_shell_and_captures_output() {
        // `echo` prints our argument vector: proves argv passes one entry per
        // argument and that nothing is interpreted. The path to the echo
        // program exists on every Linux runner.
        let mut r = ProcessRunner::new("/bin/echo").unwrap();
        let out = r
            .run(&BusCommand::read_value("/a;b $(c)", T), &LIMITS)
            .unwrap();
        assert_eq!(out.exit, Exit::Code(0));
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("/a;b $(c) org.bluez.GattCharacteristic1"));
    }

    #[test]
    fn process_runner_reports_exit_codes_spawn_failures_and_the_output_cap() {
        let mut f = ProcessRunner::new("/bin/false").unwrap();
        assert_eq!(
            f.run(&BusCommand::get_managed_objects(T), &LIMITS)
                .unwrap()
                .exit,
            Exit::Code(1)
        );
        let mut missing = ProcessRunner::new("/nonexistent/busctl").unwrap();
        assert_eq!(
            missing.run(&BusCommand::get_managed_objects(T), &LIMITS),
            Err(RunError::Spawn(std::io::ErrorKind::NotFound))
        );
    }

    #[cfg(unix)]
    #[test]
    fn process_runner_clears_the_environment_and_enforces_the_deadline() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("sawbones-pinecil-runner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write_script = |name: &str, body: &str| {
            let path = dir.join(name);
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(body.as_bytes()).unwrap();
            f.sync_all().unwrap();
            drop(f);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        // Another test thread may fork while the script is open for writing,
        // which makes the first exec fail with "text file busy". Retry.
        let run = |path: &Path, limits: &RunLimits| {
            let mut r = ProcessRunner::new(path).unwrap();
            for _ in 0..200 {
                match r.run(&BusCommand::get_managed_objects(T), limits) {
                    Err(RunError::Spawn(std::io::ErrorKind::ExecutableFileBusy)) => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    other => return other,
                }
            }
            Err(RunError::Spawn(std::io::ErrorKind::ExecutableFileBusy))
        };

        let env_script = write_script("env.sh", "#!/bin/sh\n/usr/bin/env\n");
        let out = run(&env_script, &LIMITS).unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("LC_ALL=C"));
        assert!(!text.contains("HOME="), "{text}");

        // A program that writes forever: the cap must stop it.
        let flood = write_script("flood.sh", "#!/bin/sh\nexec /usr/bin/yes x\n");
        let out = run(&flood, &LIMITS).unwrap();
        assert_eq!(out.exit, Exit::OutputCapExceeded);
        assert_eq!(out.stdout.len(), 1024);

        let hang = write_script("hang.sh", "#!/bin/sh\nexec /usr/bin/sleep 30\n");
        let started = Instant::now();
        let out = run(
            &hang,
            &RunLimits {
                max_stdout_bytes: 1024,
                deadline: Duration::from_millis(150),
            },
        )
        .unwrap();
        assert_eq!(out.exit, Exit::DeadlineExceeded);
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
