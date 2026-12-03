//! Why a port could not be opened, and the error kinds a read reports.

use std::io;

use sawbones_instrument::InstrumentError;

/// The [`io::ErrorKind`] a read or write reports when the line has hung up:
/// the device was unplugged, the other end of a pseudo-terminal closed, or
/// the kernel reported `POLLHUP` or `POLLERR`. A reader sees an error, not an
/// endless run of empty reads.
pub const HANG_UP_KIND: io::ErrorKind = io::ErrorKind::BrokenPipe;

/// The [`io::ErrorKind`] [`crate::Port`]'s `write_all` reports when the
/// line would not take the bytes within the write timeout.
pub const WRITE_TIMEOUT_KIND: io::ErrorKind = io::ErrorKind::TimedOut;

/// Why a port could not be opened.
///
/// No variant carries the path: a `/dev/serial/by-id` name is built from
/// the device's own USB descriptor strings, which are outside text. The
/// caller knows which path it asked for.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OpenError {
    /// Nothing is at the path.
    #[error("no serial port at the given path")]
    NotFound,
    /// The operating system refused access (device permissions or group).
    #[error("permission denied opening the serial port")]
    PermissionDenied,
    /// The path is not a character device (a regular file, a directory, a
    /// pipe or a socket). Checked before opening, and again on the open
    /// descriptor.
    #[error("the path is not a character device")]
    NotCharacterDevice,
    /// The path is a character device but not a terminal (for example
    /// `/dev/null`).
    #[error("the character device is not a terminal")]
    NotATerminal,
    /// The device node opened is not the one checked just before: the path
    /// was swapped between the check and the open. Nothing was configured.
    #[error("the device changed between the check and the open")]
    DeviceChanged,
    /// Another process (or another port in this one) holds the port: a
    /// lock, an exclusive mark, or an open descriptor found under `/proc`.
    /// Nothing was configured.
    #[error("the serial port is already in use")]
    Busy,
    /// The driver did not keep a setting. `setting` names which one
    /// (`baud`, `data_bits`, `parity`, `stop_bits`, `flow_control`,
    /// `raw_mode`). A pseudo-terminal, for example, always forces 8 bits and
    /// no parity, so asking one for even parity ends here.
    #[error("the driver did not apply the {setting} setting")]
    NotApplied {
        /// Which setting did not stick.
        setting: &'static str,
    },
    /// The driver applied a baud rate more than 2 % away from the one asked
    /// for.
    #[error("asked for {asked} baud, the driver applied {applied}")]
    BaudNotApplied {
        /// The rate asked for.
        asked: u32,
        /// The rate the driver reported back.
        applied: u32,
    },
    /// This build has no serial support (not Linux).
    #[error("serial ports are only supported on Linux")]
    Unsupported,
    /// Any other operating-system error.
    #[error("serial port error: {0}")]
    Io(#[from] io::Error),
}

impl From<OpenError> for InstrumentError {
    fn from(err: OpenError) -> Self {
        match err {
            OpenError::NotFound => InstrumentError::Absent(err.to_string()),
            OpenError::Unsupported => InstrumentError::Unsupported("serial ports off Linux"),
            other => InstrumentError::Io(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_errors_map_onto_instrument_errors() {
        assert!(matches!(
            InstrumentError::from(OpenError::NotFound),
            InstrumentError::Absent(_)
        ));
        assert!(matches!(
            InstrumentError::from(OpenError::Unsupported),
            InstrumentError::Unsupported(_)
        ));
        assert_eq!(
            InstrumentError::from(OpenError::Busy),
            InstrumentError::Io("the serial port is already in use".to_owned())
        );
        assert_eq!(
            InstrumentError::from(OpenError::BaudNotApplied {
                asked: 256_000,
                applied: 250_000
            }),
            InstrumentError::Io("asked for 256000 baud, the driver applied 250000".to_owned())
        );
        assert_eq!(
            OpenError::NotApplied { setting: "parity" }.to_string(),
            "the driver did not apply the parity setting"
        );
    }
}
