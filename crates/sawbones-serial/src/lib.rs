//! # sawbones-serial: PROVISIONAL
//!
//! The one place in the bench MVP that opens real serial ports. Readers
//! never open a device themselves: they take a
//! [`sawbones_instrument::ListenLink`] or [`sawbones_instrument::Link`], and
//! this crate supplies the real ones on Linux.
//!
//! **Status.** Tested only against Linux pseudo-terminals. **Not yet run
//! against a real serial adapter**; the hardware arrives in December 2026.
//! Everything below about real adapters is *to verify*.
//!
//! ## What is here
//!
//! - [`ListenPort`]: receive only. Implements `ListenLink` and not `Link`,
//!   and the descriptor is opened `O_RDONLY`, so the kernel refuses
//!   `write(2)` on it. The kernel does not refuse terminal ioctls on a
//!   read-only descriptor (a `tcflow` sends a START or STOP character;
//!   break and modem-line ioctls work): this crate calls none of them on a
//!   `ListenPort` and never hands its descriptor out. For the solar RS232
//!   and RS485 taps, whose real guard is the wiring: receive and ground
//!   only, through the isolated adapter.
//! - [`Port`]: read and write (`O_RDWR`). Implements `Link`. For the
//!   XDM1241's SCPI.
//! - [`SerialSettings`]: baud (standard and arbitrary, such as the
//!   LD2410C's 256000), 8 data bits, parity none, even or odd, 1 or 2 stop
//!   bits. The short form `115200-8N1` goes into provenance endpoints as
//!   `<device>@115200-8N1` ([`ListenPort::endpoint`]).
//! - [`discover`]: the links udev makes under `/dev/serial/by-id`, with the
//!   device-provided link names kept as `WorldText`.
//!
//! ## How a port is opened (Linux)
//!
//! 1. Resolve every symbolic link. The resolved kernel name
//!    (`/dev/ttyUSB0`) is what is opened and what the endpoint names; a
//!    `/dev/serial/by-id` name carries the adapter's USB serial number, so
//!    it is kept only as outside text ([`ListenPort::opened_as`]). The host
//!    can name the port by its own label instead
//!    ([`ListenPort::with_label`], for example `/dev/sawbones/meter`).
//! 2. `stat` the device; refuse anything that is not a character device, so
//!    a pipe or a file is never opened.
//! 3. Look for another holder under `/proc` (see "Exclusive use") and
//!    refuse with [`OpenError::Busy`] before opening.
//! 4. `open` with `O_NOCTTY | O_NONBLOCK | O_CLOEXEC` and `O_RDONLY`
//!    ([`ListenPort`]) or `O_RDWR` ([`Port`]). **The open itself can have
//!    effects nothing here prevents**: opening `/dev/watchdog` arms it, and
//!    opening a serial port raises DTR and RTS. The host must pass only
//!    ports it configured.
//! 5. `fstat` the descriptor and refuse one that is not the very node
//!    `stat` saw (same device number, file system and inode:
//!    [`OpenError::DeviceChanged`]); `tcgetattr` and refuse a non-terminal
//!    ([`OpenError::NotATerminal`]). Both before any setting is touched.
//! 6. Exclusive use: a non-blocking exclusive `flock`, then `TIOCEXCL`,
//!    then a second look under `/proc` for a holder that came in between.
//! 7. Raw mode: no echo, no canonical mode, no signal characters, no CR/LF
//!    translation, no XON/XOFF, no RTS/CTS, `CLOCAL | CREAD`, breaks
//!    ignored, `VMIN = VTIME = 0`. With parity on, a byte that fails parity
//!    is dropped (`INPCK | IGNPAR`), not passed on.
//! 8. Baud: rustix's `Termios::set_speed` writes a rate with no `Bnnn`
//!    constant as `BOTHER` plus the integer rate through `TCSETS2`
//!    (<https://docs.rs/rustix/1.1.6/rustix/termios/struct.Termios.html#method.set_speed>).
//! 9. Read every setting back. A driver that did not keep one fails the
//!    open ([`OpenError::NotApplied`]); a baud rate more than 2 % away from
//!    the one asked for is [`OpenError::BaudNotApplied`]. Then flush input
//!    received before the settings were in place.
//!
//! ## Exclusive use: what it does and does not cover
//!
//! | Guard | Stops |
//! | --- | --- |
//! | `flock` (exclusive, non-blocking) | a later open by anyone who also takes the lock, root included |
//! | `TIOCEXCL` | a later `open` by a process without `CAP_SYS_ADMIN`; root gets through |
//! | `/proc/*/fd` scan, before opening and again after `TIOCEXCL` | a process that already has the port open, if we may inspect it |
//!
//! - `TIOCEXCL` stops **later** opens only. A program that already has the
//!   port open, without a lock, would be reconfigured by our `tcsetattr`
//!   and lose its unread input to our `tcflush`. The `/proc` scan is what
//!   refuses that case, and it is best effort: it cannot see a process we
//!   may not inspect (another user's when we are not root, any process
//!   under `hidepid`, another PID namespace), and a program can still open
//!   the port, as root, after the second look.
//! - The exclusive mark belongs to the terminal. It is cleared on drop only
//!   if this open set it: when the second look finds another holder, the
//!   mark may be theirs (root gets through `TIOCEXCL`, and rustix has no
//!   `TIOCGEXCL` to ask), so it is left set and the open fails with
//!   [`OpenError::Busy`].
//! - So: exclusive against later opens by processes without
//!   `CAP_SYS_ADMIN`, and against earlier holders this process can see.
//!   Not more.
//!
//! Reads wait with `poll` up to the caller's timeout and return `Ok(0)` when
//! it runs out. `EINTR` and `EAGAIN` are retried within the same deadline. A
//! hang-up (`POLLHUP`, `POLLERR`, `EIO`, or a zero-length read after the
//! descriptor said it was readable) is an error of kind [`HANG_UP_KIND`], so
//! a reader reports a link error instead of spinning. The deadline uses the
//! monotonic `Instant`; observation time still comes from the injected
//! `Clock`.
//!
//! ## Modem lines (DTR, RTS): what is and is not controlled
//!
//! - **Opening can raise DTR and RTS, before any code of ours runs.** On
//!   Linux, opening a serial port whose configured speed is not zero raises
//!   both, also with `O_NONBLOCK`: `tty_port_block_til_ready` in
//!   <https://github.com/torvalds/linux/blob/master/drivers/tty/tty_port.c>.
//!   Nothing this crate does can prevent it; rustix 1.1 has no modem-line
//!   ioctls (`TIOCMBIC`) and this crate makes no libc calls of its own.
//! - **Closing does not lower them.** `HUPCL` is cleared, so our close makes
//!   no line transition (`tty_port_shutdown` lowers DTR and RTS only with
//!   `HUPCL`, same file). The setting stays on the port after close, as all
//!   termios settings do on a real UART.
//! - This is line state, not data: no byte is sent. **The physical rule
//!   stays in force for every receive-only tap: only RX and ground are
//!   wired, through the isolated adapter.** The software rule is a second
//!   layer, not a replacement.
//!
//! ## Pseudo-terminals (what the tests use)
//!
//! A Linux pseudo-terminal keeps any baud rate it is given (including
//! arbitrary ones such as 256000) and the stop-bit setting, but always forces
//! 8 bits with no parity (`pty_set_termios` in
//! <https://github.com/torvalds/linux/blob/master/drivers/tty/pty.c>). So
//! asking a pseudo-terminal for even or odd parity fails the read-back with
//! [`OpenError::NotApplied`], which the tests rely on.
//!
//! ## To verify on real hardware
//!
//! - Each adapter (the isolated RS232/RS485 adapter, the meter's USB
//!   serial chip, ESP32 boards) accepts 8N1 at the rates used, and keeps
//!   parity and two stop bits if a capture shows they are needed.
//! - Which rate each adapter reports back for 256000 (it must be within 2 %).
//! - Whether opening an ESP32's port with DTR and RTS raised resets the
//!   board through its auto-reset circuit.
//! - That unplugging an adapter mid-read gives a hang-up error and not a
//!   silent stream of timeouts.
//! - That each adapter's `/dev/serial/by-id` link resolves to its
//!   `/dev/ttyUSBn` or `/dev/ttyACMn` node, so the endpoint never carries
//!   the by-id name.
//! - That the bench service (not root, in the `dialout` group) can read its
//!   own `/proc/<pid>/fd`, and that a second program holding a port is
//!   refused as `Busy`.
//!
//! ## Not here
//!
//! No protocol decoding, no `Reading`s or `Observation`s (readers and the
//! host do that), no modem-line control, no hardware flow control, no 5, 6
//! or 7 data bits, no mark or space parity. Off Linux every open fails with
//! [`OpenError::Unsupported`].

#![forbid(unsafe_code)]

#[cfg(unix)]
pub mod discover;
mod error;
mod port;
mod settings;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod sys;
#[cfg(not(target_os = "linux"))]
#[path = "stub.rs"]
mod sys;

#[cfg(all(test, target_os = "linux"))]
mod linux_tests;

pub use error::{OpenError, HANG_UP_KIND, WRITE_TIMEOUT_KIND};
pub use port::{ListenPort, Port, DEFAULT_WRITE_TIMEOUT};
pub use settings::{
    Parity, SerialSettings, SettingsError, StopBits, MAX_BAUD, MIN_BAUD, STANDARD_BAUDS,
};
