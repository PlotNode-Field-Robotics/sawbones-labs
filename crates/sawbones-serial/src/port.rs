//! The two port types: [`ListenPort`] (receive only) and [`Port`] (read and
//! write). Both are thin over the platform's `Tty`.

use std::io;
use std::path::Path;
use std::time::Duration;

use sawbones_instrument::{Link, ListenLink};
use sawbones_reading::{Ident, WorldText};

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
/// - **The kernel handle.** The port is opened `O_RDONLY`, so the kernel
///   refuses `write(2)` on it (`EBADF`).
///
/// The kernel does **not** refuse terminal ioctls on a read-only
/// descriptor: `tcflow` on one sends a START or STOP character, and the
/// break and modem-line ioctls work too. What keeps those from happening is
/// that this crate calls none of them on a `ListenPort` and never hands its
/// descriptor out: `ListenPort` has no `AsFd`, `AsRawFd` or `IntoRawFd` and
/// no `into_*` method. That is a property of this crate's code, not a
/// kernel guarantee.
///
/// Nor does it control what the open itself does (see the crate docs,
/// "Modem lines"): opening a real serial port can raise DTR and RTS before
/// any code of ours runs.
///
/// **The real guard for the solar ports is the wiring**: only RX and ground
/// are connected, through the isolated adapter. The software is a second
/// layer.
///
/// ```compile_fail
/// # use sawbones_instrument::Link;
/// # use sawbones_serial::{ListenPort, SerialSettings};
/// fn needs_a_link<L: Link>(_: L) {}
/// let settings = SerialSettings::new(9600).unwrap();
/// let port = ListenPort::open("/dev/ttyUSB0", &settings).unwrap();
/// needs_a_link(port); // ListenPort has no Link impl: this must not compile.
/// ```
///
/// The descriptor does not leave the type (#323):
///
/// ```compile_fail
/// # use sawbones_serial::{ListenPort, SerialSettings};
/// fn needs_a_descriptor<T: std::os::fd::AsFd>(_: &T) {}
/// let port = ListenPort::open("/dev/ttyUSB0", &SerialSettings::new(9600).unwrap()).unwrap();
/// needs_a_descriptor(&port); // no AsFd: this must not compile.
/// ```
///
/// ```compile_fail
/// # use sawbones_serial::{ListenPort, SerialSettings};
/// fn needs_a_raw_descriptor<T: std::os::fd::AsRawFd>(_: &T) {}
/// let port = ListenPort::open("/dev/ttyUSB0", &SerialSettings::new(9600).unwrap()).unwrap();
/// needs_a_raw_descriptor(&port); // no AsRawFd: this must not compile.
/// ```
///
/// ```compile_fail
/// # use sawbones_serial::{ListenPort, SerialSettings};
/// let port = ListenPort::open("/dev/ttyUSB0", &SerialSettings::new(9600).unwrap()).unwrap();
/// let _fd: std::os::fd::OwnedFd = port.into(); // no From/Into: must not compile.
/// ```
#[derive(Debug)]
pub struct ListenPort {
    pub(crate) tty: Tty,
}

impl ListenPort {
    /// Opens `path` read-only (`O_RDONLY | O_NOCTTY | O_NONBLOCK |
    /// O_CLOEXEC`), takes it for exclusive use, applies `settings` in raw
    /// mode, reads them back and discards anything received before. Refuses
    /// with [`OpenError::Busy`], before changing anything, a port another
    /// visible process has open (crate docs, "Exclusive use").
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

    /// The provenance endpoint: `<device>@<settings>`, for example
    /// `/dev/ttyUSB0@9600-8N1`. `<device>` is the resolved kernel name (all
    /// symbolic links followed), never a `/dev/serial/by-id` name, which
    /// carries the adapter's USB serial number. After
    /// [`with_label`](Self::with_label) it is `<label>@<settings>`.
    pub fn endpoint(&self) -> &str {
        self.tty.endpoint()
    }

    /// Names the port in the endpoint by an operator's label (for example
    /// `/dev/sawbones/meter`) instead of the resolved device name.
    #[must_use]
    pub fn with_label(mut self, label: &Ident) -> Self {
        self.tty.set_label(label);
        self
    }

    /// The resolved device name, for example `/dev/ttyUSB0`.
    pub fn device(&self) -> &str {
        self.tty.device()
    }

    /// The path as it was passed to `open`, as outside text: a by-id name
    /// is built from the device's own descriptor strings. For the host's own
    /// records; never put it into a reading.
    pub fn opened_as(&self) -> &WorldText {
        self.tty.opened_as()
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
    /// received before. Refuses a port another visible process has open,
    /// like [`ListenPort::open`].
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

    /// The provenance endpoint: `<device>@<settings>`, for example
    /// `/dev/ttyUSB0@9600-8N1`. `<device>` is the resolved kernel name (all
    /// symbolic links followed), never a `/dev/serial/by-id` name, which
    /// carries the adapter's USB serial number. After
    /// [`with_label`](Self::with_label) it is `<label>@<settings>`.
    pub fn endpoint(&self) -> &str {
        self.tty.endpoint()
    }

    /// Names the port in the endpoint by an operator's label (for example
    /// `/dev/sawbones/meter`) instead of the resolved device name.
    #[must_use]
    pub fn with_label(mut self, label: &Ident) -> Self {
        self.tty.set_label(label);
        self
    }

    /// The resolved device name, for example `/dev/ttyUSB0`.
    pub fn device(&self) -> &str {
        self.tty.device()
    }

    /// The path as it was passed to `open`, as outside text: a by-id name
    /// is built from the device's own descriptor strings. For the host's own
    /// records; never put it into a reading.
    pub fn opened_as(&self) -> &WorldText {
        self.tty.opened_as()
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
