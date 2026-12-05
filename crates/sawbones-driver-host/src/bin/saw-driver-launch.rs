//! The launcher: applies stage 1 of the driver sandbox to itself, then
//! executes the driver from the sealed copy the daemon made.
//!
//! `saw-driver-launch --exec /proc/<daemon pid>/fd/<n> --name <argv0> [-- args]`
//!
//! The daemon cannot run code between `fork` and `exec` (the workspace
//! forbids `unsafe`, so no `pre_exec`), so the sandbox is applied by this
//! small program, which then replaces itself with the driver. The driver is
//! opened through the daemon's memory file, never by a path on disk.

use std::ffi::OsString;
use std::os::fd::AsRawFd;
use std::process::ExitCode;

/// Exit code for a launcher failure (EX_SOFTWARE).
const FAIL: u8 = 70;

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    use std::os::unix::process::CommandExt;

    use rustix::fs::{Mode, OFlags};

    let mut args = std::env::args_os().skip(1);
    let mut exec: Option<OsString> = None;
    let mut name: Option<OsString> = None;
    let mut rest: Vec<OsString> = Vec::new();
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("--exec") => exec = args.next(),
            Some("--name") => name = args.next(),
            Some("--") => {
                rest.extend(args.by_ref());
            }
            _ => {
                eprintln!("saw-driver-launch: unexpected argument");
                return ExitCode::from(FAIL);
            }
        }
    }
    let (Some(exec), Some(name)) = (exec, name) else {
        eprintln!("saw-driver-launch: --exec and --name are required");
        return ExitCode::from(FAIL);
    };
    // Only the daemon's sealed memory file, never a file on disk.
    let Some(path) = exec.to_str().filter(|p| p.starts_with("/proc/")) else {
        eprintln!("saw-driver-launch: --exec must be a /proc/<pid>/fd/<n> path");
        return ExitCode::from(FAIL);
    };
    // Stage 1 first; the executable is opened after it, so it is not among
    // the descriptors it reports.
    match sawbones_driver_host::sandbox::apply_stage1() {
        Ok(leaked) if leaked.is_empty() => {}
        Ok(leaked) => eprintln!("saw-driver-launch: descriptors {leaked:?} are open and inherited"),
        Err(e) => {
            eprintln!("saw-driver-launch: sandbox: {e}");
            return ExitCode::from(FAIL);
        }
    }
    let fd = match rustix::fs::open(path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) => {
            eprintln!("saw-driver-launch: cannot open the executable: {e}");
            return ExitCode::from(FAIL);
        }
    };
    let target = format!("/proc/self/fd/{}", fd.as_raw_fd());
    let error = std::process::Command::new(target)
        .arg0(name)
        .args(rest)
        .exec();
    eprintln!("saw-driver-launch: exec failed: {error}");
    ExitCode::from(FAIL)
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("saw-driver-launch: drivers run on Linux only");
    ExitCode::from(FAIL)
}
