//! Byte links. Readers speak a protocol over these traits and never open a
//! device themselves, so every reader is tested against a scripted link and
//! the code that opens real ports lives in one place.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

/// The receive half of a byte link.
///
/// A listen-only tap is built on this trait alone. Code that holds only a
/// `ListenLink` has no way to transmit: there is no write method to call.
pub trait ListenLink {
    /// Reads into `buf`, waiting at most `timeout`. `Ok(0)` means the time
    /// ran out with nothing received; it is not end of file.
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
}

/// A byte link that can also transmit. Only readers that must ask the
/// instrument a question (a SCPI meter) take this.
pub trait Link: ListenLink {
    /// Writes all of `bytes`.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
}

/// One step of a [`ScriptedLink`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The reader must write exactly these bytes next.
    Expect(Vec<u8>),
    /// The next reads return these bytes (in as many reads as the buffer
    /// size needs).
    Reply(Vec<u8>),
    /// The next read times out (`Ok(0)`).
    Silence,
    /// The next read or write fails with this error kind.
    Fail(io::ErrorKind),
}

/// A link that follows a script, for tests. A write that does not match the
/// next [`Step::Expect`] fails with `InvalidInput`, so a reader that sends
/// anything unscripted is caught. Once the script runs out, reads time out.
#[derive(Debug, Clone, Default)]
pub struct ScriptedLink {
    steps: VecDeque<Step>,
    written: Vec<u8>,
}

impl ScriptedLink {
    /// A link that plays `steps` in order.
    pub fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            written: Vec::new(),
        }
    }

    /// Every byte the reader wrote, in order.
    pub fn written(&self) -> &[u8] {
        &self.written
    }

    /// Whether every step was consumed.
    pub fn is_finished(&self) -> bool {
        self.steps.is_empty()
    }
}

impl ListenLink for ScriptedLink {
    fn read(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        match self.steps.pop_front() {
            Some(Step::Reply(mut bytes)) => {
                let n = bytes.len().min(buf.len());
                buf[..n].copy_from_slice(&bytes[..n]);
                if n < bytes.len() {
                    self.steps.push_front(Step::Reply(bytes.split_off(n)));
                }
                Ok(n)
            }
            Some(Step::Silence) | None => Ok(0),
            Some(Step::Fail(kind)) => Err(kind.into()),
            Some(expect @ Step::Expect(_)) => {
                // The reader read before writing what the script expects:
                // nothing has arrived yet.
                self.steps.push_front(expect);
                Ok(0)
            }
        }
    }
}

impl Link for ScriptedLink {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.written.extend_from_slice(bytes);
        match self.steps.pop_front() {
            Some(Step::Expect(want)) if want == bytes => Ok(()),
            Some(Step::Fail(kind)) => Err(kind.into()),
            other => {
                if let Some(step) = other {
                    self.steps.push_front(step);
                }
                Err(io::ErrorKind::InvalidInput.into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_millis(1);

    #[test]
    fn a_scripted_exchange_plays_in_order() {
        let mut link = ScriptedLink::new([
            Step::Expect(b"*IDN?\n".to_vec()),
            Step::Reply(b"OWON,XDM1241\r\n".to_vec()),
        ]);
        link.write_all(b"*IDN?\n").unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(link.read(&mut buf, WAIT).unwrap(), 8);
        assert_eq!(&buf, b"OWON,XDM");
        assert_eq!(link.read(&mut buf, WAIT).unwrap(), 6);
        assert_eq!(link.read(&mut buf, WAIT).unwrap(), 0);
        assert!(link.is_finished());
        assert_eq!(link.written(), b"*IDN?\n");
    }

    #[test]
    fn an_unscripted_write_is_refused_and_recorded() {
        let mut link = ScriptedLink::new([Step::Reply(b"x".to_vec())]);
        let err = link.write_all(b"CONF:VOLT\n").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(link.written(), b"CONF:VOLT\n");
        assert!(!link.is_finished());
    }

    #[test]
    fn silence_and_failure_steps() {
        let mut link = ScriptedLink::new([Step::Silence, Step::Fail(io::ErrorKind::BrokenPipe)]);
        let mut buf = [0u8; 4];
        assert_eq!(link.read(&mut buf, WAIT).unwrap(), 0);
        assert_eq!(
            link.read(&mut buf, WAIT).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn reading_before_the_expected_write_times_out_and_keeps_the_script() {
        let mut link = ScriptedLink::new([Step::Expect(b"a".to_vec()), Step::Reply(b"b".to_vec())]);
        let mut buf = [0u8; 4];
        assert_eq!(link.read(&mut buf, WAIT).unwrap(), 0);
        link.write_all(b"a").unwrap();
        assert_eq!(link.read(&mut buf, WAIT).unwrap(), 1);
    }
}
