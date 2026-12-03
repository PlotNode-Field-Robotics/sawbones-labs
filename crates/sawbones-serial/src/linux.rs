//! The Linux implementation: rustix system calls, no `unsafe`, no libc
//! calls of ours.

use std::fmt;
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{flock, fstat, open, stat, FileType, FlockOperation, Mode, OFlags};
use rustix::io::Errno;
use rustix::termios::{
    ioctl_tiocexcl, ioctl_tiocnxcl, tcflush, tcgetattr, tcsetattr, ControlModes, InputModes,
    LocalModes, OptionalActions, OutputModes, QueueSelector, SpecialCodeIndex, Termios,
};

use crate::settings::baud_within_tolerance;
use crate::{OpenError, Parity, SerialSettings, StopBits, HANG_UP_KIND, WRITE_TIMEOUT_KIND};

/// An open, configured terminal device.
pub(crate) struct Tty {
    pub(crate) fd: OwnedFd,
    settings: SerialSettings,
    applied_baud: u32,
    endpoint: String,
}

impl fmt::Debug for Tty {
    // The endpoint holds the path, which for a by-id link is built from the
    // device's own descriptor strings, so it stays out of Debug output.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tty")
            .field("fd", &self.fd)
            .field("settings", &self.settings.summary())
            .field("applied_baud", &self.applied_baud)
            .finish_non_exhaustive()
    }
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
        // Refuse a path that is not a character device before opening it,
        // so a pipe or a file is never opened at all.
        let before = stat(path).map_err(open_errno)?;
        if FileType::from_raw_mode(before.st_mode) != FileType::CharacterDevice {
            return Err(OpenError::NotCharacterDevice);
        }
        let access = if write { OFlags::RDWR } else { OFlags::RDONLY };
        let flags = access | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = open(path, flags, Mode::empty()).map_err(open_errno)?;
        // Again on the open descriptor: the path could have been swapped.
        let after = fstat(&fd).map_err(open_errno)?;
        if FileType::from_raw_mode(after.st_mode) != FileType::CharacterDevice {
            return Err(OpenError::NotCharacterDevice);
        }
        let current = tcgetattr(&fd).map_err(|err| match err {
            Errno::NOTTY | Errno::INVAL => OpenError::NotATerminal,
            other => open_errno(other),
        })?;
        // Advisory lock first: a second open of ours fails here even as
        // root. Then TIOCEXCL, which makes the kernel refuse any later open
        // of this terminal by a process without CAP_SYS_ADMIN:
        // https://github.com/torvalds/linux/blob/master/drivers/tty/tty_io.c
        // (tty_reopen: TTY_EXCLUSIVE).
        flock(&fd, FlockOperation::NonBlockingLockExclusive).map_err(|err| match err {
            Errno::WOULDBLOCK => OpenError::Busy,
            other => open_errno(other),
        })?;
        ioctl_tiocexcl(&fd).map_err(open_errno)?;
        // From here the terminal is marked exclusive, and that mark belongs
        // to the terminal, not to this descriptor: closing the descriptor
        // does not always clear it. Build the value now, so any failure
        // below drops it and `Drop` clears the mark (#322).
        let mut tty = Self {
            fd,
            settings: *settings,
            applied_baud: 0,
            endpoint: format!("{}@{}", path.display(), settings.summary()),
        };
        let wanted = raw_termios(current, settings)?;
        tcsetattr(&tty.fd, OptionalActions::Now, &wanted).map_err(open_errno)?;
        let kept = tcgetattr(&tty.fd).map_err(open_errno)?;
        tty.applied_baud = check_applied(&kept, settings)?;
        // Drop whatever arrived before the settings were in place.
        tcflush(&tty.fd, QueueSelector::IFlush).map_err(open_errno)?;
        Ok(tty)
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
        // Clear the exclusive flag so the next opener is not refused. The
        // flock goes with the descriptor. Best effort: nothing to do on
        // failure.
        let _ = ioctl_tiocnxcl(&self.fd);
    }
}
