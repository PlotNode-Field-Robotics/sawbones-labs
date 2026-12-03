//! The two port types: [`ListenPort`] (receive only) and [`Port`] (read and
//! write). Both are thin over the platform's `Tty`.

use std::io;
use std::path::Path;
use std::time::Duration;

use sawbones_instrument::{Link, ListenLink};

use crate::sys::Tty;
use crate::{OpenError, SerialSettings};

/// How long [`Port`]'s `write_all` waits for the line to take bytes unless
/// [`Port::set_write_timeout`] says otherwise.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(1);

/// A receive-only serial port, for listen-only taps (the solar RS232 and
/// RS485 links).
///
/// Receive only, twice over:
///
/// - **The type.** `ListenPort` implements [`ListenLink`] and not [`Link`],
///   so code holding one has no write method to call.
/// - **The kernel handle.** The port is opened `O_RDONLY`. The open file
///   description has no write access, so the kernel refuses a write on it
///   (`EBADF`) even from code that got hold of the raw descriptor.
///
/// What this does **not** control (see the crate docs, "Modem lines"):
/// opening a real serial port can raise DTR and RTS before any code of ours
/// runs. That is line state, not data. The physical rule stays in force:
/// only RX and ground are wired, through an isolated adapter.
///
/// ```compile_fail
/// # use sawbones_instrument::Link;
/// # use sawbones_serial::{ListenPort, SerialSettings};
/// fn needs_a_link<L: Link>(_: L) {}
/// let settings = SerialSettings::new(9600).unwrap();
/// let port = ListenPort::open("/dev/ttyUSB0", &settings).unwrap();
/// needs_a_link(port); // ListenPort has no Link impl: this must not compile.
/// ```
#[derive(Debug)]
pub struct ListenPort {
    pub(crate) tty: Tty,
}

impl ListenPort {
    /// Opens `path` read-only (`O_RDONLY | O_NOCTTY | O_NONBLOCK |
    /// O_CLOEXEC`), takes it for exclusive use, applies `settings` in raw
    /// mode, reads them back and discards anything received before.
    pub fn open(path: impl AsRef<Path>, settings: &SerialSettings) -> Result<Self, OpenError> {
        Ok(Self {
            tty: Tty::open(path.as_ref(), settings, false)?,
        })
    }

    /// The settings asked for.
    pub fn settings(&self) -> SerialSettings {
        self.tty.settings()
    }

    /// The baud rate the driver reported back (within 2 % of the one asked
    /// for, or the open would have failed).
    pub fn applied_baud(&self) -> u32 {
        self.tty.applied_baud()
    }

    /// `<path>@<summary>`, for example `/dev/ttyUSB0@9600-8N1`, for a
    /// provenance endpoint. The path is the one the operator passed to
    /// `open`.
    pub fn endpoint(&self) -> &str {
        self.tty.endpoint()
    }
}

impl ListenLink for ListenPort {
    /// Waits up to `timeout` for bytes. `Ok(0)` on timeout. A hung-up line
    /// is an error of kind [`crate::HANG_UP_KIND`].
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.tty.read(buf, timeout)
    }
}

/// A read-write serial port, for an instrument that must be asked (the
/// XDM1241 meter over SCPI).
///
/// Opened `O_RDWR | O_NOCTTY | O_NONBLOCK | O_CLOEXEC`, otherwise set up
/// exactly like [`ListenPort`].
///
/// ```no_run
/// # use sawbones_instrument::Link;
/// # use sawbones_serial::{Port, SerialSettings};
/// fn needs_a_link<L: Link>(_: L) {}
/// let settings = SerialSettings::new(115_200).unwrap();
/// let port = Port::open("/dev/ttyUSB0", &settings).unwrap();
/// needs_a_link(port);
/// ```
#[derive(Debug)]
pub struct Port {
    pub(crate) tty: Tty,
    write_timeout: Duration,
}

impl Port {
    /// Opens `path` read-write, takes it for exclusive use, applies
    /// `settings` in raw mode, reads them back and discards anything
    /// received before.
    pub fn open(path: impl AsRef<Path>, settings: &SerialSettings) -> Result<Self, OpenError> {
        Ok(Self {
            tty: Tty::open(path.as_ref(), settings, true)?,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
        })
    }

    /// The settings asked for.
    pub fn settings(&self) -> SerialSettings {
        self.tty.settings()
    }

    /// The baud rate the driver reported back.
    pub fn applied_baud(&self) -> u32 {
        self.tty.applied_baud()
    }

    /// `<path>@<summary>`, for a provenance endpoint.
    pub fn endpoint(&self) -> &str {
        self.tty.endpoint()
    }

    /// How long `write_all` waits for the line to take bytes.
    pub fn write_timeout(&self) -> Duration {
        self.write_timeout
    }

    /// Sets how long `write_all` waits for the line to take bytes.
    pub fn set_write_timeout(&mut self, timeout: Duration) {
        self.write_timeout = timeout;
    }
}

impl ListenLink for Port {
    /// Waits up to `timeout` for bytes. `Ok(0)` on timeout. A hung-up line
    /// is an error of kind [`crate::HANG_UP_KIND`].
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.tty.read(buf, timeout)
    }
}

impl Link for Port {
    /// Writes all of `bytes`, waiting at most the write timeout in total.
    /// Times out with [`crate::WRITE_TIMEOUT_KIND`]; some bytes may already
    /// have gone.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.tty.write_all(bytes, self.write_timeout)
    }
}
