//! The root spawner's logic (#534, step 2a; contract section 7, item 6).
//!
//! The daemon runs with `NoNewPrivileges`, so it cannot switch users. This
//! small service runs as root, listens on a Unix socket that only the
//! daemon's user can reach, takes a sealed executable descriptor plus limits,
//! and starts it as the fixed user `saw-driver` and nothing else. It does so
//! through `saw-driver-launch`, which drops the user and groups and applies
//! stage 1 of the sandbox, and it hands back the pipes.
//!
//! Defences, in the order a request meets them:
//!
//! 1. The peer's user id (`SO_PEERCRED`) must be the daemon's. Anyone else
//!    is dropped without a word.
//! 2. One `spawn` message with exactly one descriptor, which must be a sealed
//!    memory file (no write, grow or shrink) of regular-file kind and bounded
//!    size. Names and arguments are checked; limits over the ceiling are
//!    refused.
//! 3. The user to run as is fixed in the service's own arguments, never
//!    taken from a request. It must not be root or the daemon's user.
//! 4. A bounded number of processes at once.
//!
//! One connection serves one process. When the connection closes, or the
//! daemon sends `kill`, the process is killed and reaped.
//!
//! Not provable in CI (needs root, a delegated cgroup and the real user):
//! the user switch and the cgroup limits. See the PR description.

use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use rustix::fs::{fcntl_get_seals, fstat, FileType, SealFlags};

use crate::admit::MAX_EXECUTABLE_BYTES;
use crate::spawn_wire::{
    borrow_all, recv_msg, send_msg, valid_arg, ClientMsg, ProcLimits, ServerMsg,
};

/// The most a daemon may ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ceiling {
    /// Largest `memory.max`.
    pub memory_max_bytes: u64,
    /// Smallest `memory.max` (a driver needs room to start).
    pub memory_min_bytes: u64,
    /// Largest `pids.max`.
    pub pids_max: u32,
    /// Largest `cpu.max`, as a percentage of one core.
    pub cpu_percent: u32,
}

impl Default for Ceiling {
    fn default() -> Self {
        Self {
            memory_max_bytes: 512 * 1024 * 1024,
            memory_min_bytes: 8 * 1024 * 1024,
            pids_max: 64,
            cpu_percent: 400,
        }
    }
}

/// The user and group a driver runs as. No supplementary groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunAs {
    /// The user id.
    pub uid: u32,
    /// The primary group id.
    pub gid: u32,
}

/// What the spawner was started with.
#[derive(Debug, Clone)]
pub struct SpawnerConfig {
    /// The only user id allowed to connect: the daemon's.
    pub allowed_uid: u32,
    /// The user to run drivers as. `None` is for tests only (the same user,
    /// no cgroup): the binary refuses it when it runs as root.
    pub run_as: Option<RunAs>,
    /// The `saw-driver-launch` binary.
    pub launcher: PathBuf,
    /// The driver's working directory: an empty directory root owns.
    pub work_dir: PathBuf,
    /// A cgroup directory (cgroup v2) to make one child group in for each
    /// process. `None` is for tests only.
    pub cgroup_root: Option<PathBuf>,
    /// The ceiling for limits.
    pub ceiling: Ceiling,
    /// Most processes at once.
    pub max_children: usize,
}

impl SpawnerConfig {
    /// Checks what the service refuses to start without.
    ///
    /// # Errors
    ///
    /// Why the configuration is unsafe.
    pub fn validate(&self) -> Result<(), String> {
        if self.allowed_uid == 0 {
            return Err("the daemon's user must not be root".into());
        }
        if let Some(r) = self.run_as {
            if r.uid == 0 || r.gid == 0 {
                return Err("the driver user must not be root".into());
            }
            if r.uid == self.allowed_uid {
                return Err("the driver user must not be the daemon's user".into());
            }
            if self.cgroup_root.is_none() {
                return Err("a driver user needs a cgroup to hold its limits".into());
            }
        }
        for p in [&self.launcher, &self.work_dir] {
            if !p.is_absolute() {
                return Err("paths must be absolute".into());
            }
        }
        if self.max_children == 0 || self.max_children > 256 {
            return Err("max_children must be 1 to 256".into());
        }
        Ok(())
    }
}

/// Why a peer was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PeerRefusal {
    /// The kernel could not say who is on the other end.
    #[error("the peer's credentials could not be read")]
    Unknown,
    /// Another user.
    #[error("the peer is not the daemon's user")]
    WrongUser,
}

/// Whether `peer_uid` may use the spawner. Pure, for tests.
pub fn peer_allowed(peer_uid: u32, allowed_uid: u32) -> bool {
    peer_uid == allowed_uid
}

/// Checks the user id of the process on the other end of `stream`, as the
/// kernel recorded it when the socket was connected.
///
/// # Errors
///
/// [`PeerRefusal`].
pub fn check_peer(stream: &UnixStream, allowed_uid: u32) -> Result<(), PeerRefusal> {
    let cred = rustix::net::sockopt::socket_peercred(stream).map_err(|_| PeerRefusal::Unknown)?;
    if peer_allowed(cred.uid.as_raw(), allowed_uid) {
        Ok(())
    } else {
        Err(PeerRefusal::WrongUser)
    }
}

/// Checks a request's name, arguments and limits. The text is ours, never
/// the daemon's words back.
///
/// # Errors
///
/// A fixed refusal reason.
pub fn validate_request(
    name: &str,
    args: &[String],
    limits: &ProcLimits,
    ceiling: &Ceiling,
) -> Result<(), &'static str> {
    if !sawbones_driver_protocol::valid_name(name) {
        return Err("the name is not [a-z0-9_.]{1,32}");
    }
    if args.len() > 16 || !args.iter().all(|a| valid_arg(a)) {
        return Err("the arguments are too many or not plain words");
    }
    if limits.memory_max_bytes < ceiling.memory_min_bytes
        || limits.memory_max_bytes > ceiling.memory_max_bytes
    {
        return Err("memory limit is outside what the spawner allows");
    }
    if limits.pids_max == 0 || limits.pids_max > ceiling.pids_max {
        return Err("process limit is outside what the spawner allows");
    }
    if limits.cpu_percent == 0 || limits.cpu_percent > ceiling.cpu_percent {
        return Err("cpu limit is outside what the spawner allows");
    }
    Ok(())
}

/// Checks that `fd` is a sealed memory file: a regular file of bounded size
/// with the seals that stop any later write, growth or shrinking, so what is
/// run is what the daemon hashed.
///
/// # Errors
///
/// A fixed refusal reason.
pub fn check_sealed(fd: &OwnedFd) -> Result<(), &'static str> {
    let st = fstat(fd).map_err(|_| "the descriptor cannot be examined")?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err("the descriptor is not a regular file");
    }
    if st.st_size < 0 || st.st_size as u64 > MAX_EXECUTABLE_BYTES {
        return Err("the executable is empty-sized or over the limit");
    }
    let want = SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE;
    match fcntl_get_seals(fd) {
        Ok(have) if have.contains(want) => Ok(()),
        _ => Err("the descriptor is not a sealed memory file"),
    }
}

/// Counts the processes running, so the cap holds.
#[derive(Debug, Default)]
pub struct Live(AtomicUsize);

impl Live {
    fn try_take(&self, max: usize) -> Option<LiveGuard<'_>> {
        let mut cur = self.0.load(Ordering::SeqCst);
        loop {
            if cur >= max {
                return None;
            }
            match self
                .0
                .compare_exchange(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Some(LiveGuard(&self.0)),
                Err(now) => cur = now,
            }
        }
    }

    /// How many are running.
    pub fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

struct LiveGuard<'a>(&'a AtomicUsize);

impl Drop for LiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A cgroup for one process, removed when dropped.
struct Cgroup {
    dir: PathBuf,
    leaf: String,
}

static NEXT_GROUP: AtomicU64 = AtomicU64::new(0);

impl Cgroup {
    fn create(root: &Path, limits: &ProcLimits) -> std::io::Result<Self> {
        let leaf = format!(
            "driver-{}-{}",
            std::process::id(),
            NEXT_GROUP.fetch_add(1, Ordering::Relaxed)
        );
        let dir = root.join(&leaf);
        std::fs::create_dir(&dir)?;
        let made = Cgroup { dir, leaf };
        let put = |file: &str, text: String| std::fs::write(made.dir.join(file), text);
        put("memory.max", limits.memory_max_bytes.to_string())?;
        // No swap: a driver over its memory is killed, not slowed.
        put("memory.swap.max", "0".into())?;
        put("memory.oom.group", "1".into())?;
        put("pids.max", limits.pids_max.to_string())?;
        // cpu.max is "quota period" in microseconds.
        put(
            "cpu.max",
            format!("{} 100000", u64::from(limits.cpu_percent) * 1000),
        )?;
        Ok(made)
    }

    fn add(&self, pid: u32) -> std::io::Result<()> {
        std::fs::write(self.dir.join("cgroup.procs"), pid.to_string())
    }
}

impl Drop for Cgroup {
    fn drop(&mut self) {
        // Empty by now: the process was killed and reaped.
        let _ = std::fs::remove_dir(&self.dir);
    }
}

fn refuse(stream: &UnixStream, reason: &str) {
    let _ = send_msg(
        stream,
        &ServerMsg::Refused {
            reason: reason.to_owned(),
        },
        &[],
    );
}

fn exit_info(status: std::process::ExitStatus) -> ServerMsg {
    use std::os::unix::process::ExitStatusExt;
    ServerMsg::Exited {
        code: status.code(),
        signal: status.signal(),
    }
}

/// Serves one connection: checks the peer, takes one spawn request, starts
/// the process, hands back the pipes and watches until the process ends or
/// the daemon goes. Returns when the connection is done.
pub fn serve_connection(stream: UnixStream, config: &SpawnerConfig, live: &Live) {
    if check_peer(&stream, config.allowed_uid).is_err() {
        // Nothing is said to another user.
        return;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let (msg, mut fds) = match recv_msg::<ClientMsg>(&stream, 1) {
        Ok(Some(x)) => x,
        Ok(None) => return,
        Err(_) => return refuse(&stream, "the request is not valid"),
    };
    let ClientMsg::Spawn { name, args, limits } = msg else {
        return refuse(&stream, "the first message must be a spawn request");
    };
    let Some(sealed) = (fds.len() == 1).then(|| fds.remove(0)) else {
        return refuse(&stream, "a spawn request carries exactly one descriptor");
    };
    if let Err(why) = validate_request(&name, &args, &limits, &config.ceiling) {
        return refuse(&stream, why);
    }
    if let Err(why) = check_sealed(&sealed) {
        return refuse(&stream, why);
    }
    let Some(_slot) = live.try_take(config.max_children) else {
        return refuse(&stream, "too many drivers are running");
    };
    let cgroup = match &config.cgroup_root {
        Some(root) => match Cgroup::create(root, &limits) {
            Ok(c) => Some(c),
            Err(_) => return refuse(&stream, "the cgroup could not be made"),
        },
        None => None,
    };
    let Ok((child_in, daemon_in)) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
    else {
        return refuse(&stream, "pipes could not be made");
    };
    let Ok((daemon_out, child_out)) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
    else {
        return refuse(&stream, "pipes could not be made");
    };
    let Ok((daemon_err, child_err)) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
    else {
        return refuse(&stream, "pipes could not be made");
    };
    let mut cmd = Command::new(&config.launcher);
    cmd.arg("--exec")
        .arg(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            sealed.as_raw_fd()
        ))
        .arg("--name")
        .arg(&name);
    if let Some(r) = config.run_as {
        cmd.arg("--uid")
            .arg(r.uid.to_string())
            .arg("--gid")
            .arg(r.gid.to_string());
    }
    if let Some(c) = &cgroup {
        cmd.arg("--cgroup-leaf").arg(&c.leaf);
    }
    cmd.arg("--")
        .args(&args)
        .env_clear()
        .current_dir(&config.work_dir)
        .stdin(Stdio::from(child_in))
        .stdout(Stdio::from(child_out))
        .stderr(Stdio::from(child_err));
    // Spawned from this thread, which lives as long as the process: the
    // launcher's parent-death signal follows it.
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return refuse(&stream, "the driver could not be started"),
    };
    // `cmd` holds the pipe ends the child has; drop it so the daemon sees
    // end-of-file when the child goes.
    drop(cmd);
    if let Some(c) = &cgroup {
        if c.add(child.id()).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return refuse(&stream, "the process could not be put in its cgroup");
        }
    }
    let handed = [daemon_in, daemon_out, daemon_err];
    if send_msg(
        &stream,
        &ServerMsg::Started { pid: child.id() },
        &borrow_all(&handed),
    )
    .is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return;
    }
    drop(handed);
    drop(sealed);
    watch(stream, child);
    drop(cgroup);
}

enum FromDaemon {
    Kill,
    Gone,
}

/// Waits for the process to end or the daemon to say kill or go.
fn watch(stream: UnixStream, mut child: std::process::Child) {
    let _ = stream.set_read_timeout(None);
    let (tx, rx) = mpsc::channel();
    if let Ok(reader) = stream.try_clone() {
        let spawned = std::thread::Builder::new()
            .name("saw-spawn-conn".into())
            .spawn(move || loop {
                match recv_msg::<ClientMsg>(&reader, 0) {
                    Ok(Some((ClientMsg::Kill {}, _))) => {
                        let _ = tx.send(FromDaemon::Kill);
                        return;
                    }
                    // Anything else after the start is a protocol fault.
                    Ok(Some(_)) | Ok(None) | Err(_) => {
                        let _ = tx.send(FromDaemon::Gone);
                        return;
                    }
                }
            });
        if spawned.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
    } else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    }
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let _ = send_msg(&stream, &exit_info(status), &[]);
                return;
            }
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(FromDaemon::Kill | FromDaemon::Gone) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = child.kill();
                let status = child.wait();
                if let Ok(status) = status {
                    let _ = send_msg(&stream, &exit_info(status), &[]);
                }
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Finds a user's `(uid, gid)` in `/etc/passwd` text. Safe Rust has no
/// `getpwnam`, and the service reads the file once at start.
pub fn lookup_user(passwd: &str, name: &str) -> Option<(u32, u32)> {
    passwd.lines().find_map(|line| {
        let mut f = line.split(':');
        if f.next()? != name {
            return None;
        }
        let _password = f.next()?;
        let uid = f.next()?.parse().ok()?;
        let gid = f.next()?.parse().ok()?;
        Some((uid, gid))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::os::fd::AsFd;

    fn config() -> SpawnerConfig {
        SpawnerConfig {
            allowed_uid: 1000,
            run_as: Some(RunAs { uid: 990, gid: 990 }),
            launcher: "/usr/local/bin/saw-driver-launch".into(),
            work_dir: "/var/empty".into(),
            cgroup_root: Some("/sys/fs/cgroup/x".into()),
            ceiling: Ceiling::default(),
            max_children: 8,
        }
    }

    #[test]
    fn the_configuration_refuses_root_and_the_daemons_own_user() {
        assert!(config().validate().is_ok());
        let mut c = config();
        c.allowed_uid = 0;
        assert!(c.validate().is_err());
        let mut c = config();
        c.run_as = Some(RunAs { uid: 0, gid: 990 });
        assert!(c.validate().is_err());
        let mut c = config();
        c.run_as = Some(RunAs { uid: 990, gid: 0 });
        assert!(c.validate().is_err());
        let mut c = config();
        c.run_as = Some(RunAs {
            uid: 1000,
            gid: 990,
        });
        assert!(c.validate().is_err());
        let mut c = config();
        c.cgroup_root = None;
        assert!(c.validate().is_err(), "a driver user without limits");
        let mut c = config();
        c.launcher = "saw-driver-launch".into();
        assert!(c.validate().is_err());
        let mut c = config();
        c.max_children = 0;
        assert!(c.validate().is_err());
    }

    #[test]
    fn only_the_daemons_user_is_let_in() {
        assert!(peer_allowed(1000, 1000));
        assert!(!peer_allowed(0, 1000), "not even root");
        assert!(!peer_allowed(999, 1000));
        // The real check, against this very process.
        let (a, _b) = UnixStream::pair().unwrap();
        let me = rustix::process::getuid().as_raw();
        assert_eq!(check_peer(&a, me), Ok(()));
        assert_eq!(
            check_peer(&a, me.wrapping_add(1)),
            Err(PeerRefusal::WrongUser)
        );
    }

    #[test]
    fn requests_are_checked_against_the_ceiling() {
        let c = Ceiling::default();
        let ok = ProcLimits::default();
        let args = vec!["--sim".to_owned()];
        assert_eq!(validate_request("owon.xdm", &args, &ok, &c), Ok(()));
        assert!(validate_request("../etc", &args, &ok, &c).is_err());
        assert!(validate_request("Owon", &args, &ok, &c).is_err());
        assert!(validate_request("owon.xdm", &["a b".into()], &ok, &c).is_err());
        assert!(validate_request("owon.xdm", &vec!["a".to_owned(); 17], &ok, &c).is_err());
        for bad in [
            ProcLimits {
                memory_max_bytes: c.memory_max_bytes + 1,
                ..ok
            },
            ProcLimits {
                memory_max_bytes: 1,
                ..ok
            },
            ProcLimits { pids_max: 0, ..ok },
            ProcLimits {
                pids_max: c.pids_max + 1,
                ..ok
            },
            ProcLimits {
                cpu_percent: 0,
                ..ok
            },
            ProcLimits {
                cpu_percent: c.cpu_percent + 1,
                ..ok
            },
        ] {
            assert!(
                validate_request("owon.xdm", &args, &bad, &c).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn only_a_sealed_memory_file_is_taken() {
        use rustix::fs::{fcntl_add_seals, memfd_create, MemfdFlags};
        use std::io::Write;
        // A plain pipe end, a plain file and an unsealed memory file.
        let (r, _w) = rustix::pipe::pipe().unwrap();
        assert!(check_sealed(&r).is_err());
        let tmp = std::env::temp_dir().join(format!("saw-spawn-seal-{}", std::process::id()));
        std::fs::write(&tmp, b"x").unwrap();
        let plain = OwnedFd::from(File::open(&tmp).unwrap());
        assert!(check_sealed(&plain).is_err());
        let _ = std::fs::remove_file(&tmp);
        let fd = memfd_create("t", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING).unwrap();
        let mut f = File::from(fd);
        f.write_all(b"abc").unwrap();
        let fd = OwnedFd::from(f);
        assert!(check_sealed(&fd).is_err(), "not sealed yet");
        // Only some seals: still refused.
        fcntl_add_seals(&fd, SealFlags::WRITE).unwrap();
        assert!(check_sealed(&fd).is_err());
        fcntl_add_seals(&fd, SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW).unwrap();
        assert_eq!(check_sealed(&fd), Ok(()));
    }

    #[test]
    fn the_process_cap_holds() {
        let live = Live::default();
        let a = live.try_take(2).unwrap();
        let _b = live.try_take(2).unwrap();
        assert!(live.try_take(2).is_none());
        drop(a);
        assert_eq!(live.count(), 1);
        assert!(live.try_take(2).is_some());
    }

    #[test]
    fn users_are_found_by_name() {
        let text = "root:x:0:0:root:/root:/bin/bash\nsaw-driver:x:990:989::/nonexistent:/usr/sbin/nologin\nsawbones:x:991:988::/:/usr/sbin/nologin\n# c\nbroken\n";
        assert_eq!(lookup_user(text, "saw-driver"), Some((990, 989)));
        assert_eq!(lookup_user(text, "sawbones"), Some((991, 988)));
        assert_eq!(lookup_user(text, "saw"), None);
        assert_eq!(lookup_user(text, "broken"), None);
    }

    #[test]
    fn a_stranger_gets_no_answer_and_a_bad_first_message_is_refused() {
        let me = rustix::process::getuid().as_raw();
        let live = Live::default();
        // A peer that is not the allowed user: the connection just ends.
        let mut c = config();
        c.allowed_uid = me.wrapping_add(1);
        let (a, b) = UnixStream::pair().unwrap();
        serve_connection(b, &c, &live);
        assert!(recv_msg::<ServerMsg>(&a, 0).unwrap().is_none());
        // Allowed user, but the first message is a kill: refused.
        let mut c = config();
        c.allowed_uid = me;
        let (a, b) = UnixStream::pair().unwrap();
        send_msg(&a, &ClientMsg::Kill {}, &[]).unwrap();
        serve_connection(b, &c, &live);
        let (m, _): (ServerMsg, _) = recv_msg(&a, 0).unwrap().unwrap();
        assert!(matches!(m, ServerMsg::Refused { .. }));
        // A spawn with no descriptor: refused.
        let (a, b) = UnixStream::pair().unwrap();
        send_msg(
            &a,
            &ClientMsg::Spawn {
                name: "owon.xdm".into(),
                args: vec![],
                limits: ProcLimits::default(),
            },
            &[],
        )
        .unwrap();
        serve_connection(b, &c, &live);
        let (m, _): (ServerMsg, _) = recv_msg(&a, 0).unwrap().unwrap();
        assert!(matches!(m, ServerMsg::Refused { .. }));
        // A spawn whose descriptor is not a sealed memory file: refused, and
        // nothing was started.
        let (a, b) = UnixStream::pair().unwrap();
        let (r, _w) = rustix::pipe::pipe().unwrap();
        send_msg(
            &a,
            &ClientMsg::Spawn {
                name: "owon.xdm".into(),
                args: vec![],
                limits: ProcLimits::default(),
            },
            &[r.as_fd()],
        )
        .unwrap();
        serve_connection(b, &c, &live);
        let (m, _): (ServerMsg, _) = recv_msg(&a, 0).unwrap().unwrap();
        assert!(matches!(m, ServerMsg::Refused { .. }));
        assert_eq!(live.count(), 0);
    }
}
