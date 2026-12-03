//! Reading lines from a socket a hostile peer controls.
//!
//! [`LineReader`] is the daemon's reader for one connection. It takes bytes
//! from any `Read`, hands back one message per newline and never holds more
//! than [`MAX_LINE`] bytes of a line plus one fixed chunk. It behaves as
//! `sawbones_mcp::read_message` does on the same bytes (a line over the cap
//! is refused whole and its bytes are dropped up to the newline; a last line
//! with no newline is a message), and adds what a socket needs and stdin did
//! not:
//!
//! - **time.** A read that times out is [`Event::Idle`], so the caller can
//!   look at its stop flag, and [`LineReader::partial_for`] says how long a
//!   half-received line has been waiting, so a peer that sends a byte a
//!   minute cannot hold a connection (and its thread) for ever.
//! - **pace.** [`Pacer`] spaces the messages of one connection, so a flood of
//!   small valid requests cannot keep the bench's single thread from
//!   everyone else.
//!
//! Nothing here looks inside a line.

use std::io::{self, Read};
use std::time::{Duration, Instant};

/// The longest line taken, in bytes: the MCP server's own cap.
pub const MAX_LINE: usize = sawbones_mcp::MAX_MESSAGE_BYTES;
/// How much is read from the socket at once.
pub const CHUNK: usize = 8192;
/// How long a line may stay half-received before the connection is closed.
pub const PARTIAL_LINE_LIMIT: Duration = Duration::from_secs(30);
/// The least time between two messages of one connection.
pub const MIN_MESSAGE_GAP: Duration = Duration::from_millis(10);

/// What the reader found.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// One line, without its newline.
    Line(Vec<u8>),
    /// A line over [`MAX_LINE`]; its bytes were dropped.
    TooLong,
    /// The read timed out with no complete line.
    Idle,
    /// The peer closed its side and everything it sent has been returned.
    Eof,
}

/// A bounded line reader.
#[derive(Debug)]
pub struct LineReader<R: Read> {
    inner: R,
    chunk: Box<[u8; CHUNK]>,
    pos: usize,
    len: usize,
    line: Vec<u8>,
    discarding: bool,
    ended: bool,
    partial_since: Option<Instant>,
}

impl<R: Read> LineReader<R> {
    /// A reader over `inner`.
    pub fn new(inner: R) -> Self {
        LineReader {
            inner,
            chunk: Box::new([0; CHUNK]),
            pos: 0,
            len: 0,
            line: Vec::new(),
            discarding: false,
            ended: false,
            partial_since: None,
        }
    }

    /// How long the current line has been half-received, if one has.
    #[must_use]
    pub fn partial_for(&self) -> Option<Duration> {
        self.partial_since.map(|t| t.elapsed())
    }

    /// The bytes held for the current line. Never more than [`MAX_LINE`].
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.line.len()
    }

    fn add(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.partial_since.is_none() {
            self.partial_since = Some(Instant::now());
        }
        if self.discarding {
            return;
        }
        if self.line.len() + bytes.len() > MAX_LINE {
            self.discarding = true;
            self.line = Vec::new();
        } else {
            self.line.extend_from_slice(bytes);
        }
    }

    fn deliver(&mut self) -> Event {
        self.partial_since = None;
        if std::mem::take(&mut self.discarding) {
            self.line = Vec::new();
            Event::TooLong
        } else {
            Event::Line(std::mem::take(&mut self.line))
        }
    }

    /// The next event.
    ///
    /// # Errors
    ///
    /// An I/O error other than a timeout or an interrupted read.
    pub fn read_event(&mut self) -> io::Result<Event> {
        loop {
            if self.pos < self.len {
                let (pos, len) = (self.pos, self.len);
                let found = self.chunk[pos..len].iter().position(|b| *b == b'\n');
                match found {
                    Some(i) => {
                        let piece = self.chunk[pos..pos + i].to_vec();
                        self.pos = pos + i + 1;
                        self.add(&piece);
                        return Ok(self.deliver());
                    }
                    None => {
                        let piece = self.chunk[pos..len].to_vec();
                        self.pos = len;
                        self.add(&piece);
                    }
                }
                continue;
            }
            if self.ended {
                return Ok(Event::Eof);
            }
            match self.inner.read(&mut self.chunk[..]) {
                Ok(0) => {
                    self.ended = true;
                    if self.partial_since.is_some() {
                        return Ok(self.deliver());
                    }
                    return Ok(Event::Eof);
                }
                Ok(n) => {
                    self.pos = 0;
                    self.len = n;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(Event::Idle);
                }
                Err(e) => return Err(e),
            }
        }
    }
}

/// Spaces the messages of one connection.
#[derive(Debug)]
pub struct Pacer {
    gap: Duration,
    last: Option<Instant>,
}

impl Pacer {
    /// A pacer allowing one message per `gap`.
    #[must_use]
    pub const fn new(gap: Duration) -> Self {
        Pacer { gap, last: None }
    }

    /// How long to wait before the next message is handled, and notes that
    /// it is.
    pub fn delay(&mut self) -> Duration {
        let now = Instant::now();
        let wait = match self.last {
            Some(t) => (t + self.gap).saturating_duration_since(now),
            None => Duration::ZERO,
        };
        self.last = Some(now + wait);
        wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A reader that returns its bytes in pieces of the given sizes.
    struct Pieces {
        data: Vec<u8>,
        at: usize,
        sizes: Vec<usize>,
        n: usize,
    }

    impl Read for Pieces {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.at >= self.data.len() {
                return Ok(0);
            }
            let want = self.sizes[self.n % self.sizes.len()].max(1);
            self.n += 1;
            let k = want.min(out.len()).min(self.data.len() - self.at);
            out[..k].copy_from_slice(&self.data[self.at..self.at + k]);
            self.at += k;
            Ok(k)
        }
    }

    fn all(mut r: LineReader<impl Read>) -> Vec<Event> {
        let mut v = Vec::new();
        loop {
            match r.read_event().unwrap() {
                Event::Eof => return v,
                Event::Idle => panic!("idle"),
                e => v.push(e),
            }
        }
    }

    /// What `sawbones_mcp::read_message` returns on the same bytes.
    fn like_mcp(data: &[u8]) -> Vec<Event> {
        let mut input = io::BufReader::new(Cursor::new(data.to_vec()));
        let mut buf = Vec::new();
        let mut out = Vec::new();
        while let Some(too_long) = sawbones_mcp::read_message(&mut input, &mut buf).unwrap() {
            out.push(if too_long {
                Event::TooLong
            } else {
                Event::Line(buf.clone())
            });
        }
        out
    }

    #[test]
    fn it_reads_what_the_mcp_reader_reads_whatever_the_pieces() {
        let mut big = vec![b'x'; MAX_LINE + 5];
        big.extend_from_slice(b"\n{\"a\":1}\n\n   \nlast");
        let mut exact = vec![b' '; MAX_LINE];
        exact.extend_from_slice(b"\nz\n");
        for data in [
            b"".to_vec(),
            b"\n".to_vec(),
            b"a\nb\n".to_vec(),
            b"no newline".to_vec(),
            b"a\r\nb\n".to_vec(),
            big,
            exact,
            vec![b'y'; MAX_LINE * 3],
        ] {
            let want = like_mcp(&data);
            for sizes in [vec![1], vec![3, 7], vec![CHUNK], vec![100_000]] {
                let r = LineReader::new(Pieces {
                    data: data.clone(),
                    at: 0,
                    sizes,
                    n: 0,
                });
                assert_eq!(all(r), want, "{} bytes", data.len());
            }
        }
    }

    #[test]
    fn a_flood_without_a_newline_holds_no_more_than_the_cap() {
        let mut r = LineReader::new(Cursor::new(vec![b'q'; 10 * 1024 * 1024]));
        let mut held = 0;
        loop {
            match r.read_event().unwrap() {
                Event::Eof => break,
                Event::TooLong => {}
                other => panic!("{other:?}"),
            }
            held = held.max(r.buffered());
        }
        assert!(held <= MAX_LINE);
    }

    #[test]
    fn a_half_line_is_timed_and_a_timeout_is_idle() {
        struct Stall(bool);
        impl Read for Stall {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if self.0 {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                self.0 = true;
                out[..3].copy_from_slice(b"abc");
                Ok(3)
            }
        }
        let mut r = LineReader::new(Stall(false));
        assert_eq!(r.partial_for(), None);
        assert_eq!(r.read_event().unwrap(), Event::Idle);
        assert!(r.partial_for().is_some());
        assert_eq!(r.buffered(), 3);
    }

    #[test]
    fn a_hard_error_is_returned_and_an_interrupt_is_retried() {
        struct Flaky(u8);
        impl Read for Flaky {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                self.0 += 1;
                match self.0 {
                    1 => Err(io::ErrorKind::Interrupted.into()),
                    2 => {
                        out[..2].copy_from_slice(b"a\n");
                        Ok(2)
                    }
                    _ => Err(io::ErrorKind::ConnectionReset.into()),
                }
            }
        }
        let mut r = LineReader::new(Flaky(0));
        assert_eq!(r.read_event().unwrap(), Event::Line(b"a".to_vec()));
        assert!(r.read_event().is_err());
    }

    #[test]
    fn the_pacer_spaces_messages() {
        let mut p = Pacer::new(Duration::from_millis(50));
        assert_eq!(p.delay(), Duration::ZERO);
        let d = p.delay();
        assert!(
            d > Duration::from_millis(30) && d <= Duration::from_millis(50),
            "{d:?}"
        );
        let d2 = p.delay();
        assert!(d2 > Duration::from_millis(80), "{d2:?}");
    }
}
