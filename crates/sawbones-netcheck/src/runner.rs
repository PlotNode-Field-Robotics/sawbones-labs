//! Running a fixed program with a typed argument list. No shell, ever.
//!
//! A [`CommandLine`] is a [`Program`] (a closed set) and arguments built only
//! inside this crate from validated types. A [`CommandRunner`] runs it and
//! hands back bounded output. [`ScriptedRunner`] is the test double;
//! [`ProcessRunner`] is the real one, on `std::process::Command`.
//!
//! This is **not** the sandboxed launcher of `docs/toolkit/README.md`
//! (issue #253). [`ProcessRunner`] gives the small part that is cheap and safe
//! to do here: an absolute-path allow-list, a cleared environment, an output
//! cap and a deadline. It has no seccomp filter, no cgroup, no binary hash
//! check and no private network namespace. The launcher replaces it behind the
//! same trait.

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use thiserror::Error;

/// The programs this crate can ask a runner to start. A closed set: there is
/// no way to name another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Program {
    /// `ethtool`: cable test and statistics.
    Ethtool,
    /// `iperf3`: throughput client.
    Iperf3,
    /// `iw`: Wi-Fi scan and capability list.
    Iw,
}

impl Program {
    /// The tool's name, used as the `endpoint` of an observation's provenance.
    pub fn name(self) -> &'static str {
        match self {
            Program::Ethtool => "ethtool",
            Program::Iperf3 => "iperf3",
            Program::Iw => "iw",
        }
    }
}

/// A program and its argument list. Only this crate builds one, from
/// validated types and fixed tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandLine {
    program: Program,
    args: Vec<String>,
}

impl CommandLine {
    pub(crate) fn new(program: Program, args: Vec<String>) -> Self {
        debug_assert!(args.iter().all(|a| !a.contains('\0')));
        Self { program, args }
    }

    /// The program.
    pub fn program(&self) -> Program {
        self.program
    }

    /// The arguments, one per argv entry.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// The arguments joined by single spaces, for provenance and logs. Never
    /// pass this to a shell.
    pub fn display_args(&self) -> String {
        self.args.join(" ")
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
    /// The process was ended by a signal it was not sent by us.
    Signalled,
    /// The deadline passed and the process was killed.
    DeadlineExceeded,
    /// The process wrote past the stdout cap and was killed.
    OutputCapExceeded,
}

/// What a run produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    /// How it ended.
    pub exit: Exit,
    /// Stdout, at most [`RunLimits::max_stdout_bytes`] bytes. Outside bytes.
    pub stdout: Vec<u8>,
    /// Stderr, at most [`RunLimits::STDERR_MAX_BYTES`] bytes. Outside bytes.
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

    /// A run that exited with `code`, printed nothing and wrote `stderr`.
    pub fn failed(code: i32, stderr: impl Into<Vec<u8>>) -> Self {
        Self {
            exit: Exit::Code(code),
            stdout: Vec::new(),
            stderr: stderr.into(),
        }
    }

    /// Whether the process exited with code 0.
    pub fn succeeded(&self) -> bool {
        self.exit == Exit::Code(0)
    }
}

/// Why a run could not be attempted or measured. Carries no outside text.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum RunError {
    /// No absolute path is configured for this program.
    #[error("no allowed path for {0}")]
    NotAllowed(&'static str),
    /// The process could not be started.
    #[error("could not start {program}: {kind:?}")]
    Spawn {
        /// The program.
        program: &'static str,
        /// What the operating system said.
        kind: std::io::ErrorKind,
    },
    /// Reading the process's output or waiting for it failed.
    #[error("could not read or wait for {program}: {kind:?}")]
    Io {
        /// The program.
        program: &'static str,
        /// What the operating system said.
        kind: std::io::ErrorKind,
    },
    /// A [`ScriptedRunner`] was asked for something it was not scripted for.
    #[error("command was not scripted")]
    Unscripted,
}

/// Runs a [`CommandLine`].
pub trait CommandRunner {
    /// Runs the command to completion, the deadline or the output cap,
    /// whichever comes first.
    fn run(&mut self, command: &CommandLine, limits: &RunLimits) -> Result<RunOutput, RunError>;
}

/// A runner that plays back scripted answers, for tests. Each call must match
/// the next scripted command exactly; anything else is
/// [`RunError::Unscripted`]. It also records every call.
#[derive(Debug, Default)]
pub struct ScriptedRunner {
    script: VecDeque<(CommandLine, Result<RunOutput, RunError>)>,
    calls: Vec<CommandLine>,
}

impl ScriptedRunner {
    /// An empty script.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the next expected command and its answer.
    pub fn expect(mut self, command: CommandLine, answer: Result<RunOutput, RunError>) -> Self {
        self.script.push_back((command, answer));
        self
    }

    /// Every command received so far, in order, matched or not.
    pub fn calls(&self) -> &[CommandLine] {
        &self.calls
    }

    /// Whether every scripted step was used.
    pub fn is_finished(&self) -> bool {
        self.script.is_empty()
    }
}

impl CommandRunner for ScriptedRunner {
    fn run(&mut self, command: &CommandLine, limits: &RunLimits) -> Result<RunOutput, RunError> {
        self.calls.push(command.clone());
        match self.script.front() {
            Some((want, _)) if want == command => {}
            _ => return Err(RunError::Unscripted),
        }
        let (_, answer) = self.script.pop_front().ok_or(RunError::Unscripted)?;
        // Honour the cap like the real runner, so a test of an oversized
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

/// The real runner: `std::process::Command` with no shell, an absolute-path
/// allow-list, a cleared environment (only `LC_ALL=C`, so the tools' text is
/// in English), no stdin, an output cap and a deadline.
///
/// Not a sandbox. See the module documentation.
#[derive(Debug, Clone, Default)]
pub struct ProcessRunner {
    paths: HashMap<Program, PathBuf>,
}

/// Why a path was refused by [`ProcessRunner::allow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("allowed program path must be absolute")]
pub struct PathNotAbsolute;

impl ProcessRunner {
    /// A runner that allows nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Allows `program`, run from this absolute path.
    pub fn allow(
        mut self,
        program: Program,
        path: impl Into<PathBuf>,
    ) -> Result<Self, PathNotAbsolute> {
        let path = path.into();
        if !path.is_absolute() {
            return Err(PathNotAbsolute);
        }
        self.paths.insert(program, path);
        Ok(self)
    }

    /// The conventional Debian and Raspberry Pi OS paths. Whether they match
    /// the real bench computer is to verify.
    pub fn with_debian_paths() -> Self {
        Self::new()
            .allow(Program::Ethtool, "/usr/sbin/ethtool")
            .and_then(|r| r.allow(Program::Iperf3, "/usr/bin/iperf3"))
            .and_then(|r| r.allow(Program::Iw, "/usr/sbin/iw"))
            .unwrap_or_default()
    }

    /// The path allowed for a program, if any.
    pub fn path_for(&self, program: Program) -> Option<&Path> {
        self.paths.get(&program).map(PathBuf::as_path)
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
                        }
                        // Stop reading stdout; the supervisor kills the
                        // process. Stderr keeps draining and discards.
                        if capped.is_some() {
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
    fn run(&mut self, command: &CommandLine, limits: &RunLimits) -> Result<RunOutput, RunError> {
        let name = command.program().name();
        let path = self
            .paths
            .get(&command.program())
            .ok_or(RunError::NotAllowed(name))?;
        let mut child = Command::new(path)
            .args(command.args())
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| RunError::Spawn {
                program: name,
                kind: e.kind(),
            })?;
        let io_err = |e: std::io::Error| RunError::Io {
            program: name,
            kind: e.kind(),
        };
        let capped = Arc::new(AtomicBool::new(false));
        let (Some(out_pipe), Some(err_pipe)) = (child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(RunError::Io {
                program: name,
                kind: std::io::ErrorKind::BrokenPipe,
            });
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
                    return Err(io_err(e));
                }
            }
            if capped.load(Ordering::SeqCst) {
                forced = Some(Exit::OutputCapExceeded);
            } else if started.elapsed() >= limits.deadline {
                forced = Some(Exit::DeadlineExceeded);
            }
            if forced.is_some() {
                let _ = child.kill();
                break child.wait().map_err(io_err)?;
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
        // A process that wrote exactly past the cap just before exiting.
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
        deadline: Duration::from_secs(5),
    };

    fn cl(args: &[&str]) -> CommandLine {
        CommandLine::new(
            Program::Ethtool,
            args.iter().map(|s| (*s).to_owned()).collect(),
        )
    }

    #[test]
    fn scripted_runner_plays_in_order_and_records() {
        let mut r = ScriptedRunner::new()
            .expect(cl(&["a"]), Ok(RunOutput::ok("one")))
            .expect(cl(&["b"]), Ok(RunOutput::failed(2, "bad")));
        assert_eq!(r.run(&cl(&["a"]), &LIMITS).unwrap().stdout, b"one");
        let second = r.run(&cl(&["b"]), &LIMITS).unwrap();
        assert_eq!(second.exit, Exit::Code(2));
        assert_eq!(second.stderr, b"bad");
        assert!(r.is_finished());
        assert_eq!(r.calls().len(), 2);
    }

    #[test]
    fn scripted_runner_refuses_anything_unscripted() {
        let mut r = ScriptedRunner::new().expect(cl(&["a"]), Ok(RunOutput::ok("x")));
        assert_eq!(r.run(&cl(&["z"]), &LIMITS), Err(RunError::Unscripted));
        assert!(!r.is_finished(), "a mismatch must not consume the step");
        assert_eq!(r.run(&cl(&["a"]), &LIMITS).unwrap().stdout, b"x");
        assert_eq!(r.run(&cl(&["a"]), &LIMITS), Err(RunError::Unscripted));
        assert_eq!(r.calls().len(), 3);
    }

    #[test]
    fn scripted_runner_applies_the_output_cap() {
        let mut r = ScriptedRunner::new().expect(cl(&["a"]), Ok(RunOutput::ok(vec![b'x'; 2000])));
        let out = r.run(&cl(&["a"]), &LIMITS).unwrap();
        assert_eq!(out.stdout.len(), 1024);
        assert_eq!(out.exit, Exit::OutputCapExceeded);
    }

    #[test]
    fn a_relative_path_is_refused() {
        assert_eq!(
            ProcessRunner::new().allow(Program::Iw, "iw").unwrap_err(),
            PathNotAbsolute
        );
        assert_eq!(
            ProcessRunner::new().allow(Program::Iw, "./iw").unwrap_err(),
            PathNotAbsolute
        );
    }

    #[test]
    fn an_unlisted_program_is_not_allowed() {
        let mut r = ProcessRunner::new();
        assert_eq!(
            r.run(&cl(&["a"]), &LIMITS),
            Err(RunError::NotAllowed("ethtool"))
        );
    }

    #[test]
    fn a_missing_binary_is_a_spawn_error() {
        let mut r = ProcessRunner::new()
            .allow(Program::Ethtool, "/nonexistent-dir/ethtool")
            .unwrap();
        assert!(matches!(
            r.run(&cl(&["a"]), &LIMITS),
            Err(RunError::Spawn {
                program: "ethtool",
                ..
            })
        ));
    }

    #[test]
    fn debian_paths_are_absolute_and_complete() {
        let r = ProcessRunner::with_debian_paths();
        for p in [Program::Ethtool, Program::Iperf3, Program::Iw] {
            assert!(r.path_for(p).unwrap().is_absolute());
        }
    }

    // The tests below run /bin/echo and friends through the real runner.
    // They are skipped, not failed, where the binary is not at that path.
    fn bin(path: &str) -> Option<PathBuf> {
        Path::new(path).is_file().then(|| PathBuf::from(path))
    }

    #[test]
    fn arguments_are_passed_without_a_shell() {
        let Some(echo) = bin("/bin/echo") else { return };
        let mut r = ProcessRunner::new().allow(Program::Ethtool, echo).unwrap();
        let out = r
            .run(&cl(&["a;id", "$HOME", "b c", "--flag"]), &LIMITS)
            .unwrap();
        assert!(out.succeeded());
        assert_eq!(out.stdout, b"a;id $HOME b c --flag\n");
    }

    #[test]
    fn the_environment_is_cleared() {
        let Some(env) = bin("/usr/bin/env") else {
            return;
        };
        let mut r = ProcessRunner::new().allow(Program::Ethtool, env).unwrap();
        let out = r.run(&cl(&[]), &LIMITS).unwrap();
        assert_eq!(out.stdout, b"LC_ALL=C\n");
    }

    #[test]
    fn the_exit_code_is_reported() {
        let Some(f) = bin("/bin/false") else { return };
        let mut r = ProcessRunner::new().allow(Program::Ethtool, f).unwrap();
        assert_eq!(r.run(&cl(&[]), &LIMITS).unwrap().exit, Exit::Code(1));
    }

    #[test]
    fn a_runaway_writer_is_killed_at_the_cap() {
        let Some(yes) = bin("/usr/bin/yes") else {
            return;
        };
        let mut r = ProcessRunner::new().allow(Program::Ethtool, yes).unwrap();
        let limits = RunLimits {
            max_stdout_bytes: 100,
            deadline: Duration::from_secs(20),
        };
        let out = r.run(&cl(&[]), &limits).unwrap();
        assert_eq!(out.exit, Exit::OutputCapExceeded);
        assert_eq!(out.stdout.len(), 100);
    }

    #[test]
    fn a_slow_process_is_killed_at_the_deadline() {
        let Some(sleep) = bin("/bin/sleep") else {
            return;
        };
        let mut r = ProcessRunner::new().allow(Program::Ethtool, sleep).unwrap();
        let limits = RunLimits {
            max_stdout_bytes: 100,
            deadline: Duration::from_millis(150),
        };
        let started = Instant::now();
        let out = r.run(&cl(&["30"]), &limits).unwrap();
        assert_eq!(out.exit, Exit::DeadlineExceeded);
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
