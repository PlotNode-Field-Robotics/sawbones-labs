//! A serial fake on a real pseudo-terminal: the master side is ours, the
//! slave side (`/dev/pts/N`) is what the host opens through a stable
//! symbolic link. A thread plays the device on the master side.
//!
//! The fake never holds the slave side open: `sawbones-serial` refuses a
//! port another process has open (a `/proc` holder scan), and a real device
//! has no such descriptor either.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{fcntl_setfl, OFlags};
use rustix::io::Errno;
use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};

/// What the device does with bytes from the host and with time.
pub(crate) trait DeviceSide: Send {
    /// The host wrote `bytes`; returns what the device says in answer.
    fn host_wrote(&mut self, bytes: &[u8]) -> Vec<u8>;
    /// Called every loop; returns bytes the device says unasked.
    fn tick(&mut self, now: Instant, interval: Duration) -> Vec<u8>;
    /// Whether the device asks for its link to be dropped now (a write
    /// fault, after the bytes the host wrote were handled). Clears the ask.
    fn take_unplug(&mut self) -> bool {
        false
    }
    /// The device is powered on again: its state returns to the defaults.
    fn power_on(&mut self) {}
}

pub(crate) enum Cmd {
    Unplug,
    Replug,
    /// A power cycle: the link drops (if it is up), comes back on a new
    /// pseudo-terminal, and the device is in its power-on state.
    ReplugPowerOn,
}

#[derive(Default)]
pub(crate) struct Knobs {
    pub silent: bool,
    pub cut_next: bool,
    pub delay: Duration,
    /// Radar frame interval; `None` is the default.
    pub interval: Option<Duration>,
    pub garbage: VecDeque<Vec<u8>>,
    /// Bytes put in front of, and after, the next reply (same write).
    pub reply_prefix: Option<Vec<u8>>,
    pub reply_suffix: Option<Vec<u8>>,
    pub cmds: VecDeque<Cmd>,
}

pub(crate) struct Shared {
    pub knobs: Mutex<Knobs>,
    pub stop: AtomicBool,
    pub plugged: AtomicBool,
    /// Unasked (garbage) bytes the master accepted, and write attempts that
    /// failed or were short (diagnostics for #335 follow-up).
    pub garbage_written: std::sync::atomic::AtomicU64,
    pub garbage_lost: std::sync::atomic::AtomicU64,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running serial fake.
pub(crate) struct SerialFake {
    pub shared: Arc<Shared>,
    link: PathBuf,
    thread: Option<JoinHandle<()>>,
}

/// A new pseudo-terminal pair: the master, and the slave's path.
fn new_pty() -> io::Result<(OwnedFd, PathBuf)> {
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
        .map_err(io::Error::from)?;
    grantpt(&master).map_err(io::Error::from)?;
    unlockpt(&master).map_err(io::Error::from)?;
    let name = ptsname(&master, Vec::new()).map_err(io::Error::from)?;
    fcntl_setfl(&master, OFlags::NONBLOCK).map_err(io::Error::from)?;
    Ok((master, PathBuf::from(OsString::from_vec(name.into_bytes()))))
}

/// Points `link` at `target` atomically (a new link, then a rename).
fn point_link(link: &Path, target: &Path) -> io::Result<()> {
    let tmp = link.with_extension("tmp-link");
    let _ = fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp)?;
    fs::rename(&tmp, link)
}

fn plug(link: &Path, shared: &Shared) -> io::Result<OwnedFd> {
    let (master, slave) = new_pty()?;
    point_link(link, &slave)?;
    shared.plugged.store(true, Ordering::SeqCst);
    Ok(master)
}

fn unplug(link: &Path, shared: &Shared) {
    let _ = fs::remove_file(link);
    shared.plugged.store(false, Ordering::SeqCst);
}

impl SerialFake {
    /// Creates the pseudo-terminal, the link and the device thread.
    pub fn start(link: &Path, device: Box<dyn DeviceSide>) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            knobs: Mutex::new(Knobs::default()),
            stop: AtomicBool::new(false),
            plugged: AtomicBool::new(false),
            garbage_written: std::sync::atomic::AtomicU64::new(0),
            garbage_lost: std::sync::atomic::AtomicU64::new(0),
        });
        let master = plug(link, &shared)?;
        let thread = {
            let shared = Arc::clone(&shared);
            let link = link.to_owned();
            std::thread::Builder::new()
                .name("fake-serial".to_owned())
                .spawn(move || run(&link, &shared, device, Some(master)))?
        };
        Ok(Self {
            shared,
            link: link.to_owned(),
            thread: Some(thread),
        })
    }

    pub fn knobs(&self) -> MutexGuard<'_, Knobs> {
        lock(&self.shared.knobs)
    }
}

impl Drop for SerialFake {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = fs::remove_file(&self.link);
    }
}

fn write_all(master: &OwnedFd, mut bytes: &[u8]) {
    // Best effort: with nobody on the slave side, or a full buffer, bytes
    // are simply lost, as on a real line.
    while !bytes.is_empty() {
        match rustix::io::write(master, bytes) {
            Ok(0) | Err(_) => return,
            Ok(n) => bytes = &bytes[n..],
        }
    }
}

struct Out {
    delayed: VecDeque<(Instant, Vec<u8>)>,
}

impl Out {
    /// Applies the knobs to a chunk the device wants to say.
    fn say(&mut self, master: Option<&OwnedFd>, knobs: &mut Knobs, chunk: Vec<u8>, now: Instant) {
        if chunk.is_empty() || knobs.silent {
            return;
        }
        let mut chunk = chunk;
        if let Some(prefix) = knobs.reply_prefix.take() {
            chunk.splice(0..0, prefix);
        }
        if let Some(suffix) = knobs.reply_suffix.take() {
            chunk.extend_from_slice(&suffix);
        }
        if knobs.cut_next {
            knobs.cut_next = false;
            knobs.silent = true;
            let keep = (chunk.len() / 2).max(1);
            if let Some(m) = master {
                write_all(m, &chunk[..keep]);
            }
            return;
        }
        if knobs.delay > Duration::ZERO {
            self.delayed.push_back((now + knobs.delay, chunk));
        } else if let Some(m) = master {
            write_all(m, &chunk);
        }
    }
}

fn run(link: &Path, shared: &Shared, mut device: Box<dyn DeviceSide>, first: Option<OwnedFd>) {
    let mut master = first;
    let mut out = Out {
        delayed: VecDeque::new(),
    };
    let mut buf = [0u8; 256];
    while !shared.stop.load(Ordering::SeqCst) {
        let now = Instant::now();
        let mut drop_link = false;
        // Commands and unasked bytes, under one short lock.
        let (cmds, garbage, interval) = {
            let mut k = lock(&shared.knobs);
            let cmds: Vec<Cmd> = k.cmds.drain(..).collect();
            let garbage: Vec<Vec<u8>> = k.garbage.drain(..).collect();
            (cmds, garbage, k.interval)
        };
        for c in cmds {
            match c {
                Cmd::Unplug => {
                    master = None;
                    out.delayed.clear();
                    unplug(link, shared);
                }
                Cmd::Replug => {
                    if master.is_none() {
                        master = plug(link, shared).ok();
                    }
                }
                Cmd::ReplugPowerOn => {
                    // Closing the old master (the drop) hangs up the slave
                    // before the new pseudo-terminal is made.
                    if let Some(old) = master.take() {
                        drop(old);
                        out.delayed.clear();
                        unplug(link, shared);
                    }
                    master = plug(link, shared).ok();
                    device.power_on();
                }
            }
        }
        if let Some(m) = &master {
            for g in garbage {
                match rustix::io::write(m, &g) {
                    Ok(n) if n == g.len() => {
                        shared.garbage_written.fetch_add(n as u64, Ordering::SeqCst);
                    }
                    Ok(n) => {
                        shared.garbage_written.fetch_add(n as u64, Ordering::SeqCst);
                        shared.garbage_lost.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(_) => {
                        shared.garbage_lost.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
            let mut fds = [PollFd::new(m, PollFlags::IN)];
            let ts = Timespec {
                tv_sec: 0,
                tv_nsec: 10_000_000,
            };
            let ready = poll(&mut fds, Some(&ts)).unwrap_or(0) > 0;
            if ready {
                match rustix::io::read(m, &mut buf[..]) {
                    Ok(n) if n > 0 => {
                        let reply = device.host_wrote(&buf[..n]);
                        drop_link = device.take_unplug();
                        let mut k = lock(&shared.knobs);
                        out.say(Some(m), &mut k, reply, now);
                    }
                    // No one has the slave side open (EIO), or a spurious
                    // wake-up: nothing to do but wait.
                    Ok(_) | Err(Errno::IO | Errno::AGAIN) => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
            let unasked = device.tick(now, interval.unwrap_or(Duration::ZERO));
            {
                let mut k = lock(&shared.knobs);
                out.say(Some(m), &mut k, unasked, now);
            }
            while out.delayed.front().is_some_and(|(due, _)| *due <= now) {
                if let Some((_, chunk)) = out.delayed.pop_front() {
                    write_all(m, &chunk);
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
        if drop_link {
            // As Unplug: before any reply was written, the master closes.
            master = None;
            out.delayed.clear();
            unplug(link, shared);
        }
    }
}
