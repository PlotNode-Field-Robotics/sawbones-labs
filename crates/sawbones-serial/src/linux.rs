//! The Linux implementation: rustix system calls, no `unsafe`, no libc
//! calls of ours.

use std::fmt;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{flock, fstat, open, stat, FileType, FlockOperation, Mode, OFlags, Stat};
use rustix::io::Errno;
use rustix::termios::{
    ioctl_tiocexcl, ioctl_tiocnxcl, tcflush, tcgetattr, tcsetattr, ControlModes, InputModes,
    LocalModes, OptionalActions, OutputModes, QueueSelector, SpecialCodeIndex, Termios,
};

use sawbones_reading::{Ident, WorldText};

use crate::settings::baud_within_tolerance;
use crate::{OpenError, Parity, SerialSettings, StopBits, HANG_UP_KIND, WRITE_TIMEOUT_KIND};

/// Where the kernel lists every process's open descriptors.
pub(crate) const PROC_ROOT: &str = "/proc";

/// Most bytes of the path as passed that are kept as outside text.
pub(crate) const OPENED_AS_MAX_BYTES: usize = 512;

/// An open, configured terminal device.
pub(crate) struct Tty {
    // Private to this crate. No type of ours hands it out (#323).
    pub(crate) fd: OwnedFd,
    settings: SerialSettings,
    applied_baud: u32,
    /// The resolved device name, for example `/dev/ttyUSB0`.
    device: String,
    /// `<device or label>@<settings>`.
    endpoint: String,
    /// The path as the caller passed it. A by-id link name carries the
    /// device's USB serial number, so it is outside text and never part of
    /// the endpoint.
    opened_as: WorldText,
    /// Whether this open set the terminal's exclusive mark, and so may
    /// clear it on drop (#323).
    owns_exclusive_mark: bool,
}

impl fmt::Debug for Tty {
    // The path as passed can be a by-id name, so it stays out of Debug
    // output. So does the endpoint, which may hold an operator's label.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tty")
            .field("fd", &self.fd)
            .field("settings", &self.settings.summary())
            .field("applied_baud", &self.applied_baud)
            .finish_non_exhaustive()
    }
}

/// What a holder check is asked: is anything other than `ours` holding the
/// device `node` (the `stat` of the resolved path `device`)?
pub(crate) struct Probe<'a> {
    /// The resolved device path.
    pub(crate) device: &'a Path,
    /// Its `stat`.
    pub(crate) node: &'a Stat,
    /// Our own descriptor, once we hold one: `(process id, descriptor)`.
    pub(crate) ours: Option<(u32, RawFd)>,
}

/// Whether `a` and `b` are the same character device node: same device
/// number, and the same inode on the same file system.
pub(crate) fn same_node(a: &Stat, b: &Stat) -> bool {
    FileType::from_raw_mode(a.st_mode) == FileType::CharacterDevice
        && FileType::from_raw_mode(b.st_mode) == FileType::CharacterDevice
        && a.st_rdev == b.st_rdev
        && a.st_dev == b.st_dev
        && a.st_ino == b.st_ino
}

/// Best effort: whether any open descriptor listed under `proc_root`
/// (normally `/proc`) other than `probe.ours` refers to `probe.device`.
///
/// For each `<pid>/fd/<n>` link: a link whose text is the device path is a
/// holder. A link whose text is under `/dev/` is also followed with `stat`
/// and compared by device number, so a holder that opened another name for
/// the same device is found. Other links are not followed, so a hung
/// network or user-space file system cannot stall the open.
///
/// Anything that cannot be read is skipped: a process we may not inspect
/// (another user's, when we are not root, or any under `hidepid`) is
/// invisible to this check, as is a process in another PID namespace.
pub(crate) fn proc_holder(proc_root: &Path, probe: &Probe<'_>) -> bool {
    let Ok(processes) = fs::read_dir(proc_root) else {
        return false;
    };
    let device = probe.device.as_os_str().as_bytes();
    for process in processes.flatten() {
        let Some(pid) = number::<u32>(&process.file_name()) else {
            continue;
        };
        let Ok(fds) = fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Some(n) = number::<RawFd>(&fd.file_name()) else {
                continue;
            };
            if probe.ours == Some((pid, n)) {
                continue;
            }
            let link = fd.path();
            let Ok(target) = fs::read_link(&link) else {
                continue;
            };
            let target = target.as_os_str().as_bytes();
            if target == device {
                return true;
            }
            if target.starts_with(b"/dev/") {
                if let Ok(held) = stat(&link) {
                    if FileType::from_raw_mode(held.st_mode) == FileType::CharacterDevice
                        && held.st_rdev == probe.node.st_rdev
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn number<T: std::str::FromStr>(name: &std::ffi::OsStr) -> Option<T> {
    let name = name.to_str()?;
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    name.parse().ok()
}

fn io_open_error(err: io::Error) -> OpenError {
    match Errno::from_io_error(&err) {
        Some(errno) => open_errno(errno),
        None => OpenError::Io(err),
    }
}

#[cfg(test)]
thread_local! {
    /// How many times this thread cleared an exclusive mark on drop.
    pub(crate) static MARKS_CLEARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn hang_up() -> io::Error {
    io::Error::new(HANG_UP_KIND, "serial line hung up")
}

fn open_errno(err: Errno) -> OpenError {
    match err {
        Errno::NOENT | Errno::NODEV | Errno::NXIO | Errno::NOTDIR => OpenError::NotFound,
        Errno::ACCESS | Errno::PERM => OpenError::PermissionDenied,
        // A port another process marked exclusive (TIOCEXCL) refuses open
        // with EBUSY; a held flock gives EWOULDBLOCK.
        Errno::BUSY | Errno::WOULDBLOCK => OpenError::Busy,
        Errno::NOTTY => OpenError::NotATerminal,
        other => OpenError::Io(other.into()),
    }
}

/// Raw mode plus `settings`, starting from the port's current termios.
pub(crate) fn raw_termios(mut t: Termios, settings: &SerialSettings) -> io::Result<Termios> {
    t.make_raw();
    t.input_modes -= InputModes::IXON
        | InputModes::IXOFF
        | InputModes::IXANY
        | InputModes::INPCK
        | InputModes::IGNPAR
        | InputModes::PARMRK
        | InputModes::ISTRIP
        | InputModes::BRKINT
        | InputModes::INLCR
        | InputModes::IGNCR
        | InputModes::ICRNL
        | InputModes::IUCLC
        | InputModes::IMAXBEL;
    // A break condition would otherwise read as a 0x00 byte that was never
    // sent. Ignore it.
    t.input_modes |= InputModes::IGNBRK;
    t.output_modes -= OutputModes::OPOST;
    t.local_modes -= LocalModes::ECHO
        | LocalModes::ECHOE
        | LocalModes::ECHOK
        | LocalModes::ECHONL
        | LocalModes::ECHOCTL
        | LocalModes::ECHOKE
        | LocalModes::ICANON
        | LocalModes::ISIG
        | LocalModes::IEXTEN;
    // HUPCL off: closing the port does not drop DTR and RTS, so our close
    // makes no line transition. Opening can still raise them (crate docs).
    t.control_modes -= ControlModes::CSIZE
        | ControlModes::PARENB
        | ControlModes::PARODD
        | ControlModes::CMSPAR
        | ControlModes::CSTOPB
        | ControlModes::CRTSCTS
        | ControlModes::HUPCL;
    t.control_modes |= ControlModes::CS8 | ControlModes::CREAD | ControlModes::CLOCAL;
    match settings.parity() {
        Parity::None => {}
        Parity::Even => t.control_modes |= ControlModes::PARENB,
        Parity::Odd => t.control_modes |= ControlModes::PARENB | ControlModes::PARODD,
    }
    if settings.parity() != Parity::None {
        // Check parity and drop a byte that fails it, rather than pass a
        // corrupted byte on as data.
        t.input_modes |= InputModes::INPCK | InputModes::IGNPAR;
    }
    if settings.stop_bits() == StopBits::Two {
        t.control_modes |= ControlModes::CSTOPB;
    }
    // Reads are driven by poll on a non-blocking descriptor.
    t.special_codes[SpecialCodeIndex::VMIN] = 0;
    t.special_codes[SpecialCodeIndex::VTIME] = 0;
    // rustix sets a rate with no `Bnnn` constant as BOTHER plus the integer
    // rate, and writes it with TCSETS2:
    // https://docs.rs/rustix/1.1.6/rustix/termios/struct.Termios.html#method.set_speed
    t.set_speed(settings.baud())?;
    Ok(t)
}

/// Checks the termios the driver kept against what was asked. Returns the
/// applied baud rate.
pub(crate) fn check_applied(t: &Termios, settings: &SerialSettings) -> Result<u32, OpenError> {
    let asked = settings.baud();
    let out = t.output_speed();
    // An input speed of zero means "same as output".
    let input = match t.input_speed() {
        0 => out,
        rate => rate,
    };
    for applied in [out, input] {
        if !baud_within_tolerance(asked, applied) {
            return Err(OpenError::BaudNotApplied { asked, applied });
        }
    }
    let c = t.control_modes;
    if c & ControlModes::CSIZE != ControlModes::CS8 {
        return Err(OpenError::NotApplied {
            setting: "data_bits",
        });
    }
    let parity_ok = match settings.parity() {
        Parity::None => !c.contains(ControlModes::PARENB),
        Parity::Even => {
            c.contains(ControlModes::PARENB)
                && !c.intersects(ControlModes::PARODD | ControlModes::CMSPAR)
        }
        Parity::Odd => {
            c.contains(ControlModes::PARENB | ControlModes::PARODD)
                && !c.contains(ControlModes::CMSPAR)
        }
    };
    if !parity_ok {
        return Err(OpenError::NotApplied { setting: "parity" });
    }
    if c.contains(ControlModes::CSTOPB) != (settings.stop_bits() == StopBits::Two) {
        return Err(OpenError::NotApplied {
            setting: "stop_bits",
        });
    }
    if c.contains(ControlModes::CRTSCTS)
        || t.input_modes
            .intersects(InputModes::IXON | InputModes::IXOFF)
    {
        return Err(OpenError::NotApplied {
            setting: "flow_control",
        });
    }
    let raw = !c.contains(ControlModes::CREAD | ControlModes::CLOCAL)
        || t.local_modes.intersects(
            LocalModes::ICANON | LocalModes::ECHO | LocalModes::ISIG | LocalModes::IEXTEN,
        )
        || t.output_modes.contains(OutputModes::OPOST)
        || t.input_modes.intersects(
            InputModes::ICRNL | InputModes::INLCR | InputModes::IGNCR | InputModes::ISTRIP,
        );
    if raw {
        return Err(OpenError::NotApplied {
            setting: "raw_mode",
        });
    }
    Ok(out)
}

/// The time left until `deadline`, as a poll timeout. `None` (wait for
/// ever) only when the deadline itself overflowed.
fn poll_timeout(deadline: Option<Instant>) -> io::Result<Option<Timespec>> {
    match deadline {
        None => Ok(None),
        Some(deadline) => {
            let left = deadline.saturating_duration_since(Instant::now());
            Timespec::try_from(left)
                .map(Some)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
        }
    }
}

impl Tty {
    pub(crate) fn open(
        path: &Path,
        settings: &SerialSettings,
        write: bool,
    ) -> Result<Self, OpenError> {
        Self::open_with(path, settings, write, &mut |probe| {
            proc_holder(Path::new(PROC_ROOT), probe)
        })
    }

    /// [`Tty::open`] with the holder check passed in, so tests can use a
    /// made-up process tree.
    pub(crate) fn open_with(
        path: &Path,
        settings: &SerialSettings,
        write: bool,
        holder: &mut dyn FnMut(&Probe<'_>) -> bool,
    ) -> Result<Self, OpenError> {
        let opened_as =
            WorldText::from_bytes_lossy(path.as_os_str().as_bytes(), OPENED_AS_MAX_BYTES);
        // Resolve every symbolic link first. The endpoint names the kernel's
        // device (/dev/ttyUSB0), never a by-id link built from the device's
        // serial number, and the open below uses the resolved path.
        let device: PathBuf = fs::canonicalize(path).map_err(io_open_error)?;
        // Refuse a path that is not a character device before opening it,
        // so a pipe or a file is never opened at all.
        let before = stat(&device).map_err(open_errno)?;
        if FileType::from_raw_mode(before.st_mode) != FileType::CharacterDevice {
            return Err(OpenError::NotCharacterDevice);
        }
        // Another program holding the port without a lock would have its
        // settings changed and its unread input flushed by us. Look for one
        // before opening (#323).
        let probe = Probe {
            device: &device,
            node: &before,
            ours: None,
        };
        if holder(&probe) {
            return Err(OpenError::Busy);
        }
        let access = if write { OFlags::RDWR } else { OFlags::RDONLY };
        let flags = access | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC;
        // The open itself can have effects nothing here prevents (a
        // watchdog arms, DTR and RTS rise): the host passes only ports it
        // configured.
        let fd = open(&device, flags, Mode::empty()).map_err(open_errno)?;
        // The descriptor must be the very node `stat` checked: the path
        // could have been swapped between the two calls (#323).
        let after = fstat(&fd).map_err(open_errno)?;
        if FileType::from_raw_mode(after.st_mode) != FileType::CharacterDevice {
            return Err(OpenError::NotCharacterDevice);
        }
        if !same_node(&before, &after) {
            return Err(OpenError::DeviceChanged);
        }
        // A terminal, before any setting is touched.
        let current = tcgetattr(&fd).map_err(|err| match err {
            Errno::NOTTY | Errno::INVAL => OpenError::NotATerminal,
            other => open_errno(other),
        })?;
        // Advisory lock first: a second open of ours fails here even as
        // root. Then TIOCEXCL, which makes the kernel refuse any later open
        // of this terminal by a process without CAP_SYS_ADMIN:
        // https://github.com/torvalds/linux/blob/master/drivers/tty/tty_io.c
        // (tty_reopen: TTY_EXCLUSIVE). It does nothing about a program that
        // already has the port open.
        flock(&fd, FlockOperation::NonBlockingLockExclusive).map_err(|err| match err {
            Errno::WOULDBLOCK => OpenError::Busy,
            other => open_errno(other),
        })?;
        ioctl_tiocexcl(&fd).map_err(open_errno)?;
        let device_name = device.display().to_string();
        let mut tty = Self {
            fd,
            settings: *settings,
            applied_baud: 0,
            endpoint: format!("{device_name}@{}", settings.summary()),
            device: device_name,
            opened_as,
            // Not yet known to be ours: see below.
            owns_exclusive_mark: false,
        };
        // Look again, now that later opens are refused, for a holder that
        // came in between. If one is there, the mark may be theirs (root
        // gets through TIOCEXCL, and rustix offers no TIOCGEXCL to ask), so
        // it is left alone.
        let probe = Probe {
            device: &device,
            node: &before,
            ours: Some((std::process::id(), tty.fd.as_raw_fd())),
        };
        if holder(&probe) {
            return Err(OpenError::Busy);
        }
        // No one else has the port: the mark is ours. From here any failure
        // drops `tty`, and `Drop` clears the mark (#322). The mark belongs
        // to the terminal, not to this descriptor, so closing alone does not
        // always clear it.
        tty.owns_exclusive_mark = true;
        let wanted = raw_termios(current, settings)?;
        tcsetattr(&tty.fd, OptionalActions::Now, &wanted).map_err(open_errno)?;
        let kept = tcgetattr(&tty.fd).map_err(open_errno)?;
        tty.applied_baud = check_applied(&kept, settings)?;
        // Drop whatever arrived before the settings were in place.
        tcflush(&tty.fd, QueueSelector::IFlush).map_err(open_errno)?;
        Ok(tty)
    }

    pub(crate) fn set_label(&mut self, label: &Ident) {
        self.endpoint = format!("{}@{}", label.as_str(), self.settings.summary());
    }

    pub(crate) fn device(&self) -> &str {
        &self.device
    }

    pub(crate) fn opened_as(&self) -> &WorldText {
        &self.opened_as
    }

    pub(crate) fn settings(&self) -> SerialSettings {
        self.settings
    }

    pub(crate) fn applied_baud(&self) -> u32 {
        self.applied_baud
    }

    pub(crate) fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub(crate) fn read(&self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        // A monotonic deadline for the link only. Observation time still
        // comes from the injected Clock.
        let deadline = Instant::now().checked_add(timeout);
        loop {
            let wait = poll_timeout(deadline)?;
            let mut fds = [PollFd::new(&self.fd, PollFlags::IN)];
            match poll(&mut fds, wait.as_ref()) {
                Ok(0) => return Ok(0),
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(err) => return Err(err.into()),
            }
            let events = fds[0].revents();
            if events.contains(PollFlags::NVAL) {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            let hung = events.intersects(PollFlags::HUP | PollFlags::ERR);
            if events.contains(PollFlags::IN) {
                match rustix::io::read(&self.fd, &mut *buf) {
                    // Readable and then nothing: end of file on a terminal
                    // means it hung up.
                    Ok(0) => return Err(hang_up()),
                    Ok(n) => return Ok(n),
                    Err(Errno::AGAIN | Errno::INTR) if !hung => continue,
                    Err(Errno::AGAIN | Errno::INTR | Errno::IO) => return Err(hang_up()),
                    Err(err) => return Err(err.into()),
                }
            }
            if hung {
                return Err(hang_up());
            }
        }
    }

    pub(crate) fn write_all(&self, mut bytes: &[u8], timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now().checked_add(timeout);
        while !bytes.is_empty() {
            match rustix::io::write(&self.fd, bytes) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
                Ok(n) => {
                    bytes = &bytes[n..];
                    continue;
                }
                Err(Errno::INTR) => continue,
                Err(Errno::AGAIN) => {}
                Err(Errno::IO) => return Err(hang_up()),
                Err(err) => return Err(err.into()),
            }
            let wait = poll_timeout(deadline)?;
            let mut fds = [PollFd::new(&self.fd, PollFlags::OUT)];
            match poll(&mut fds, wait.as_ref()) {
                Ok(0) => {
                    return Err(io::Error::new(
                        WRITE_TIMEOUT_KIND,
                        "serial line did not take the bytes in time",
                    ))
                }
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(err) => return Err(err.into()),
            }
            let events = fds[0].revents();
            if events.contains(PollFlags::NVAL) {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            if events.intersects(PollFlags::HUP | PollFlags::ERR) {
                return Err(hang_up());
            }
        }
        Ok(())
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        // Clear the exclusive mark so the next opener is not refused, but
        // only if this open set it: another holder's mark stays (#323). The
        // flock goes with the descriptor. Best effort: nothing to do on
        // failure.
        if self.owns_exclusive_mark {
            let _ = ioctl_tiocnxcl(&self.fd);
            #[cfg(test)]
            MARKS_CLEARED.with(|n| n.set(n.get() + 1));
        }
    }
}
