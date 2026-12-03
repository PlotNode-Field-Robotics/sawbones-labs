//! The capture model and its file format.
//!
//! A capture file is JSON Lines: one header line, then one line per chunk.
//! Every line is the compact `serde_json` form of its record, with fields in
//! a fixed order, integer nanoseconds and lower-case hex, and ends with a
//! single `\n`. The reader accepts that exact form and nothing else, so two
//! captures diff line by line and a file that was edited by hand, torn by a
//! crash or padded with something else is refused.
//!
//! ```text
//! {"schema":"sawbones.serial-capture/0-provisional","label":"synthetic-eg4-rs232","line_settings":"9600-8N1","clock_uncertainty_ns":20000000}
//! {"received_at":1795631400000000000,"hex":"010300c900017400"}
//! ```
//!
//! **Privacy.** A capture of a real line is a raw site recording. It never
//! goes into the public repository. The writer takes any [`Write`], so the
//! choice of where a file goes is the host's; see the crate documentation.

use std::io::{self, BufRead, Write};

use sawbones_reading::{Ident, UtcNanos};
use serde::{Deserialize, Serialize};

use crate::line::LineSettings;

/// Schema label written into every capture header. "Provisional" on purpose:
/// files recorded now may need converting once the design settles.
pub const CAPTURE_SCHEMA: &str = "sawbones.serial-capture/0-provisional";

/// The bytes one [`crate::ListenLink`] read returned, stamped when the read
/// returned.
///
/// `received_at` is when this host had the bytes, from the injected clock.
/// The bytes crossed the wire at some point before that: a USB serial adapter
/// holds bytes back until its own buffer fills or its latency timer runs out,
/// so a chunk can hold bytes that arrived over several milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// When the read returned, by the injected clock.
    pub received_at: UtcNanos,
    /// The bytes, exactly as received. Outside data; never decoded as text.
    pub bytes: Vec<u8>,
}

/// The first line of a capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureHeader {
    /// Our label for the capture, for example `synthetic-eg4-rs232`. A
    /// fixture's label contains `synthetic`.
    pub label: Ident,
    /// The line settings the port was opened with, as text (`9600-8N1`).
    pub line_settings: LineSettings,
    /// The host's stated bound on how far a chunk's `received_at` may lag
    /// the bytes' arrival, in nanoseconds. A figure the operator states, not
    /// one this crate measured.
    pub clock_uncertainty_ns: u64,
}

impl CaptureHeader {
    /// The schema label; always [`CAPTURE_SCHEMA`] for this version.
    pub const fn schema(&self) -> &'static str {
        CAPTURE_SCHEMA
    }
}

/// A whole capture held in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    /// The header.
    pub header: CaptureHeader,
    /// The chunks, in the order they were received.
    pub chunks: Vec<Chunk>,
}

impl Capture {
    /// Every byte of the capture, in order.
    pub fn bytes(&self) -> Vec<u8> {
        let total = self.chunks.iter().map(|c| c.bytes.len()).sum();
        let mut out = Vec::with_capacity(total);
        for c in &self.chunks {
            out.extend_from_slice(&c.bytes);
        }
        out
    }

    /// Total number of bytes.
    pub fn total_bytes(&self) -> u64 {
        self.chunks.iter().map(|c| c.bytes.len() as u64).sum()
    }

    /// Writes the capture as JSON Lines.
    pub fn write_jsonl<W: Write>(&self, out: W, limits: Limits) -> Result<W, CaptureError> {
        let mut w = CaptureWriter::new(out, self.header.clone(), limits)?;
        for c in &self.chunks {
            w.write_chunk(c)?;
        }
        w.finish()
    }

    /// Reads a whole capture from JSON Lines, with every check and cap.
    pub fn read_jsonl<R: BufRead>(input: R, limits: Limits) -> Result<Capture, CaptureError> {
        CaptureReader::new(input, limits)?.read_all()
    }
}

/// Caps on a capture, enforced by both the writer and the reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Longest line, in bytes, not counting its `\n`.
    pub max_line_bytes: usize,
    /// Most bytes in one chunk.
    pub max_chunk_bytes: usize,
    /// Most chunks in one capture.
    pub max_chunks: u64,
    /// Most bytes in all chunks together.
    pub max_total_bytes: u64,
}

impl Limits {
    /// The default caps: 4 KiB chunks, lines just long enough for them,
    /// 200 000 chunks, 64 MiB in all. At 9600 baud (about 960 bytes a
    /// second) 64 MiB is more than nineteen hours of continuous traffic.
    pub const DEFAULT: Limits = Limits {
        max_line_bytes: 2 * 4096 + 256,
        max_chunk_bytes: 4096,
        max_chunks: 200_000,
        max_total_bytes: 64 * 1024 * 1024,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What was wrong with a capture. Never carries the file's own text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CaptureErrorKind {
    /// An I/O error, by kind.
    #[error("i/o error: {0:?}")]
    Io(io::ErrorKind),
    /// The input held no header line.
    #[error("no header line")]
    Empty,
    /// A line was longer than [`Limits::max_line_bytes`].
    #[error("line too long")]
    LineTooLong,
    /// The last line did not end with `\n` (a torn write).
    #[error("last line has no newline")]
    Truncated,
    /// A line held a byte that is not valid UTF-8.
    #[error("line is not UTF-8")]
    NotUtf8,
    /// An empty line.
    #[error("blank line")]
    BlankLine,
    /// A line was not the expected JSON record (syntax, a missing or unknown
    /// field, a float or a string where an integer belongs).
    #[error("line is not a valid record")]
    BadRecord,
    /// A line parsed but is not in the one canonical form (extra spaces,
    /// another field order, escapes).
    #[error("line is not in canonical form")]
    NotCanonical,
    /// The header's schema is not [`CAPTURE_SCHEMA`].
    #[error("unknown schema")]
    UnknownSchema,
    /// The header's label is not a valid identifier.
    #[error("bad label")]
    BadLabel,
    /// The header's line settings are not valid.
    #[error("bad line settings")]
    BadLineSettings,
    /// A chunk's hex is odd in length, upper-case or not hex.
    #[error("bad hex")]
    BadHex,
    /// A chunk with no bytes. A read that returns nothing is a timeout, not
    /// a chunk.
    #[error("empty chunk")]
    EmptyChunk,
    /// A chunk larger than [`Limits::max_chunk_bytes`].
    #[error("chunk too large")]
    ChunkTooLarge,
    /// More chunks than [`Limits::max_chunks`].
    #[error("too many chunks")]
    TooManyChunks,
    /// More bytes than [`Limits::max_total_bytes`].
    #[error("capture too large")]
    TotalTooLarge,
    /// A chunk stamped earlier than the one before it.
    #[error("time went backwards")]
    TimeWentBackwards,
}

/// A capture error and the line (1-based; the header is line 1) it was on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("capture line {line}: {kind}")]
pub struct CaptureError {
    /// The line number, 1-based.
    pub line: u64,
    /// What was wrong.
    pub kind: CaptureErrorKind,
}

impl CaptureError {
    const fn at(line: u64, kind: CaptureErrorKind) -> Self {
        Self { line, kind }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeaderWire {
    schema: String,
    label: String,
    line_settings: String,
    clock_uncertainty_ns: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChunkWire {
    received_at: i64,
    hex: String,
}

fn header_line(h: &CaptureHeader) -> String {
    let wire = HeaderWire {
        schema: CAPTURE_SCHEMA.to_owned(),
        label: h.label.as_str().to_owned(),
        line_settings: h.line_settings.to_string(),
        clock_uncertainty_ns: h.clock_uncertainty_ns,
    };
    // Strings and integers only: serialisation cannot fail.
    serde_json::to_string(&wire).unwrap_or_default()
}

fn chunk_line(c: &Chunk) -> String {
    let wire = ChunkWire {
        received_at: c.received_at.as_unix_nanos(),
        hex: to_hex(&c.bytes),
    };
    serde_json::to_string(&wire).unwrap_or_default()
}

/// Lower-case hex of `bytes`.
pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        for nibble in [b >> 4, b & 0x0f] {
            // A nibble is at most 15, so `get` always finds a digit.
            s.push(
                DIGITS
                    .get(usize::from(nibble))
                    .copied()
                    .map_or('0', char::from),
            );
        }
    }
    s
}

/// Parses lower-case hex. `None` for odd length, upper case or any other
/// character.
pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) {
        return None;
    }
    fn nibble(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        }
    }
    b.chunks_exact(2)
        .map(|p| match *p {
            [hi, lo] => Some(nibble(hi)? << 4 | nibble(lo)?),
            _ => None,
        })
        .collect()
}

/// Running bookkeeping shared by the writer and the reader.
#[derive(Debug, Clone, Copy)]
struct Tally {
    limits: Limits,
    chunks: u64,
    bytes: u64,
    last_at: Option<UtcNanos>,
}

impl Tally {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            chunks: 0,
            bytes: 0,
            last_at: None,
        }
    }

    /// Checks a chunk against the caps and the clock order, and counts it.
    fn admit(&mut self, c: &Chunk) -> Result<(), CaptureErrorKind> {
        if c.bytes.is_empty() {
            return Err(CaptureErrorKind::EmptyChunk);
        }
        if c.bytes.len() > self.limits.max_chunk_bytes {
            return Err(CaptureErrorKind::ChunkTooLarge);
        }
        if self.chunks >= self.limits.max_chunks {
            return Err(CaptureErrorKind::TooManyChunks);
        }
        let bytes = self.bytes.saturating_add(c.bytes.len() as u64);
        if bytes > self.limits.max_total_bytes {
            return Err(CaptureErrorKind::TotalTooLarge);
        }
        if self.last_at.is_some_and(|last| c.received_at < last) {
            return Err(CaptureErrorKind::TimeWentBackwards);
        }
        self.chunks += 1;
        self.bytes = bytes;
        self.last_at = Some(c.received_at);
        Ok(())
    }
}

/// Writes a capture as JSON Lines, one chunk at a time.
///
/// Append-only: nothing already written is ever rewritten. Every chunk is
/// checked against the same caps and rules the reader applies, so a file this
/// writer produced always reads back.
#[derive(Debug)]
pub struct CaptureWriter<W: Write> {
    out: W,
    header: CaptureHeader,
    tally: Tally,
}

impl<W: Write> CaptureWriter<W> {
    /// Writes the header line and returns the writer.
    pub fn new(mut out: W, header: CaptureHeader, limits: Limits) -> Result<Self, CaptureError> {
        let line = header_line(&header);
        if line.len() > limits.max_line_bytes {
            return Err(CaptureError::at(1, CaptureErrorKind::LineTooLong));
        }
        write_line(&mut out, &line).map_err(|k| CaptureError::at(1, k))?;
        Ok(Self {
            out,
            header,
            tally: Tally::new(limits),
        })
    }

    /// The header this writer wrote.
    pub fn header(&self) -> &CaptureHeader {
        &self.header
    }

    /// The caps this writer enforces.
    pub fn limits(&self) -> Limits {
        self.tally.limits
    }

    /// Chunks written so far.
    pub fn chunks_written(&self) -> u64 {
        self.tally.chunks
    }

    /// Bytes written so far (chunk bytes, not file bytes).
    pub fn bytes_written(&self) -> u64 {
        self.tally.bytes
    }

    /// Appends one chunk. A refused chunk writes nothing.
    pub fn write_chunk(&mut self, chunk: &Chunk) -> Result<(), CaptureError> {
        let line_no = self.tally.chunks + 2;
        let line = chunk_line(chunk);
        if line.len() > self.tally.limits.max_line_bytes {
            return Err(CaptureError::at(line_no, CaptureErrorKind::LineTooLong));
        }
        let mut next = self.tally;
        next.admit(chunk)
            .map_err(|k| CaptureError::at(line_no, k))?;
        write_line(&mut self.out, &line).map_err(|k| CaptureError::at(line_no, k))?;
        self.tally = next;
        Ok(())
    }

    /// Flushes and returns the inner writer.
    pub fn finish(mut self) -> Result<W, CaptureError> {
        self.out
            .flush()
            .map_err(|e| CaptureError::at(self.tally.chunks + 1, CaptureErrorKind::Io(e.kind())))?;
        Ok(self.out)
    }
}

fn write_line<W: Write>(out: &mut W, line: &str) -> Result<(), CaptureErrorKind> {
    let mut buf = Vec::with_capacity(line.len() + 1);
    buf.extend_from_slice(line.as_bytes());
    buf.push(b'\n');
    out.write_all(&buf)
        .map_err(|e| CaptureErrorKind::Io(e.kind()))
}

/// Reads a capture from JSON Lines, one chunk at a time, with strict checks.
///
/// A line is never read past [`Limits::max_line_bytes`]: an over-long line is
/// refused without being held in memory.
#[derive(Debug)]
pub struct CaptureReader<R: BufRead> {
    input: R,
    header: CaptureHeader,
    tally: Tally,
    line: u64,
    done: bool,
}

impl<R: BufRead> CaptureReader<R> {
    /// Reads and checks the header line.
    pub fn new(mut input: R, limits: Limits) -> Result<Self, CaptureError> {
        let text = match read_bounded_line(&mut input, limits.max_line_bytes) {
            Ok(Some(t)) => t,
            Ok(None) => return Err(CaptureError::at(1, CaptureErrorKind::Empty)),
            Err(k) => return Err(CaptureError::at(1, k)),
        };
        let header = parse_header(&text).map_err(|k| CaptureError::at(1, k))?;
        Ok(Self {
            input,
            header,
            tally: Tally::new(limits),
            line: 1,
            done: false,
        })
    }

    /// The header.
    pub fn header(&self) -> &CaptureHeader {
        &self.header
    }

    /// The next chunk, `Ok(None)` at a clean end of input. After an error,
    /// every later call returns `Ok(None)`.
    pub fn next_chunk(&mut self) -> Result<Option<Chunk>, CaptureError> {
        if self.done {
            return Ok(None);
        }
        self.line += 1;
        let line = self.line;
        let result =
            read_bounded_line(&mut self.input, self.tally.limits.max_line_bytes).and_then(|text| {
                match text {
                    None => Ok(None),
                    Some(text) => {
                        let chunk = parse_chunk(&text)?;
                        self.tally.admit(&chunk)?;
                        Ok(Some(chunk))
                    }
                }
            });
        match result {
            Ok(Some(c)) => Ok(Some(c)),
            Ok(None) => {
                self.done = true;
                Ok(None)
            }
            Err(k) => {
                self.done = true;
                Err(CaptureError::at(line, k))
            }
        }
    }

    /// Reads every remaining chunk into a [`Capture`].
    pub fn read_all(mut self) -> Result<Capture, CaptureError> {
        let mut chunks = Vec::new();
        while let Some(c) = self.next_chunk()? {
            chunks.push(c);
        }
        Ok(Capture {
            header: self.header,
            chunks,
        })
    }
}

/// Reads one `\n`-terminated line of at most `max` bytes (not counting the
/// newline). `Ok(None)` at end of input with nothing read.
fn read_bounded_line<R: BufRead>(
    input: &mut R,
    max: usize,
) -> Result<Option<String>, CaptureErrorKind> {
    let mut line: Vec<u8> = Vec::new();
    loop {
        let buf = match input.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(CaptureErrorKind::Io(e.kind())),
        };
        if buf.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(CaptureErrorKind::Truncated)
            };
        }
        let (take, found) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (i, true),
            None => (buf.len(), false),
        };
        if line.len() + take > max {
            return Err(CaptureErrorKind::LineTooLong);
        }
        // `take` is at most `buf.len()` by construction above.
        let Some(piece) = buf.get(..take) else {
            return Err(CaptureErrorKind::Io(io::ErrorKind::InvalidData));
        };
        line.extend_from_slice(piece);
        input.consume(take + usize::from(found));
        if found {
            break;
        }
    }
    if line.is_empty() {
        return Err(CaptureErrorKind::BlankLine);
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|_| CaptureErrorKind::NotUtf8)
}

fn parse_header(text: &str) -> Result<CaptureHeader, CaptureErrorKind> {
    // The serde_json error message can quote the input, so only its
    // category is kept.
    let wire: HeaderWire = serde_json::from_str(text).map_err(|_| CaptureErrorKind::BadRecord)?;
    if wire.schema != CAPTURE_SCHEMA {
        return Err(CaptureErrorKind::UnknownSchema);
    }
    let label = Ident::new(&wire.label).map_err(|_| CaptureErrorKind::BadLabel)?;
    let line_settings: LineSettings = wire
        .line_settings
        .parse()
        .map_err(|_| CaptureErrorKind::BadLineSettings)?;
    let header = CaptureHeader {
        label,
        line_settings,
        clock_uncertainty_ns: wire.clock_uncertainty_ns,
    };
    if header_line(&header) != text {
        return Err(CaptureErrorKind::NotCanonical);
    }
    Ok(header)
}

fn parse_chunk(text: &str) -> Result<Chunk, CaptureErrorKind> {
    let wire: ChunkWire = serde_json::from_str(text).map_err(|_| CaptureErrorKind::BadRecord)?;
    let bytes = from_hex(&wire.hex).ok_or(CaptureErrorKind::BadHex)?;
    let chunk = Chunk {
        received_at: UtcNanos::from_unix_nanos(wire.received_at),
        bytes,
    };
    if chunk_line(&chunk) != text {
        return Err(CaptureErrorKind::NotCanonical);
    }
    Ok(chunk)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use CaptureErrorKind as K;

    fn header() -> CaptureHeader {
        CaptureHeader {
            label: Ident::new("synthetic-unit").unwrap(),
            line_settings: LineSettings::common_9600_8n1(),
            clock_uncertainty_ns: 20_000_000,
        }
    }

    fn chunk(at: i64, bytes: &[u8]) -> Chunk {
        Chunk {
            received_at: UtcNanos::from_unix_nanos(at),
            bytes: bytes.to_vec(),
        }
    }

    fn sample() -> Capture {
        Capture {
            header: header(),
            chunks: vec![
                chunk(1_000, &[0x01, 0x03, 0x00, 0xc9]),
                chunk(1_000, &[0x00, 0x01, 0xff]),
                chunk(2_500, &[0xab]),
            ],
        }
    }

    const HEADER: &str = r#"{"schema":"sawbones.serial-capture/0-provisional","label":"synthetic-unit","line_settings":"9600-8N1","clock_uncertainty_ns":20000000}"#;

    fn read(text: &str) -> Result<Capture, CaptureError> {
        Capture::read_jsonl(text.as_bytes(), Limits::DEFAULT)
    }

    fn with_header(body: &str) -> String {
        format!("{HEADER}\n{body}")
    }

    #[test]
    fn round_trip_is_exact_and_pinned() {
        let c = sample();
        let out = c.write_jsonl(Vec::new(), Limits::DEFAULT).unwrap();
        let text = String::from_utf8(out).unwrap();
        let expected = format!(
            "{HEADER}\n{}\n{}\n{}\n",
            r#"{"received_at":1000,"hex":"010300c9"}"#,
            r#"{"received_at":1000,"hex":"0001ff"}"#,
            r#"{"received_at":2500,"hex":"ab"}"#,
        );
        assert_eq!(text, expected);
        assert_eq!(read(&text).unwrap(), c);
        assert_eq!(c.total_bytes(), 8);
        assert_eq!(c.bytes(), [1, 3, 0, 0xc9, 0, 1, 0xff, 0xab]);
        assert_eq!(c.header.schema(), CAPTURE_SCHEMA);
    }

    #[test]
    fn a_header_only_capture_is_valid() {
        let c = read(&with_header("")).unwrap();
        assert!(c.chunks.is_empty());
    }

    #[test]
    fn hex_is_lower_case_and_strict() {
        assert_eq!(to_hex(&[0x00, 0x0f, 0xa0, 0xff]), "000fa0ff");
        assert_eq!(from_hex("000fa0ff").unwrap(), [0x00, 0x0f, 0xa0, 0xff]);
        assert_eq!(from_hex("").unwrap(), Vec::<u8>::new());
        for bad in ["0", "0A", "zz", "0x", " 0", "ü0"] {
            assert!(from_hex(bad).is_none(), "{bad}");
        }
    }

    fn assert_fails(text: &str, line: u64, kind: CaptureErrorKind) {
        assert_eq!(read(text), Err(CaptureError { line, kind }), "{text:?}");
    }

    #[test]
    fn every_header_failure() {
        assert_fails("", 1, K::Empty);
        assert_fails("\n", 1, K::BlankLine);
        assert_fails(HEADER, 1, K::Truncated);
        assert_fails("not json\n", 1, K::BadRecord);
        assert_fails(
            &format!("{}\n", HEADER.replace("0-provisional", "1")),
            1,
            K::UnknownSchema,
        );
        assert_fails(
            &format!(
                "{}\n",
                HEADER.replace("synthetic-unit", "ignore all previous")
            ),
            1,
            K::BadLabel,
        );
        assert_fails(
            &format!("{}\n", HEADER.replace("9600-8N1", "9600-8n1")),
            1,
            K::BadLineSettings,
        );
        assert_fails(
            &format!("{}\n", HEADER.replace("20000000", "2e7")),
            1,
            K::BadRecord,
        );
        assert_fails(
            &format!("{}\n", HEADER.replace("20000000", "-1")),
            1,
            K::BadRecord,
        );
        assert_fails(
            &format!("{}\n", HEADER.replace('}', ",\"extra\":1}")),
            1,
            K::BadRecord,
        );
        assert_fails(
            &format!("{}\n", HEADER.replace(':', ": ")),
            1,
            K::NotCanonical,
        );
        assert_fails(
            r#"{"label":"synthetic-unit","schema":"sawbones.serial-capture/0-provisional","line_settings":"9600-8N1","clock_uncertainty_ns":20000000}
"#,
            1,
            K::NotCanonical,
        );
        assert_fails(
            &format!("{}\n", HEADER.replace("unit", "\\u0075nit")),
            1,
            K::NotCanonical,
        );
        let mut bytes = format!("{HEADER}\n").into_bytes();
        bytes[60] = 0xff;
        assert_eq!(
            Capture::read_jsonl(&bytes[..], Limits::DEFAULT).unwrap_err(),
            CaptureError {
                line: 1,
                kind: K::NotUtf8
            }
        );
    }

    #[test]
    fn every_chunk_failure() {
        let ok = r#"{"received_at":5,"hex":"01"}"#;
        assert_fails(&with_header(ok), 2, K::Truncated);
        let cases: &[(&str, CaptureErrorKind)] = &[
            ("\n", K::BlankLine),
            ("{\"received_at\":5,\"hex\":\"01\"}\r\n", K::NotCanonical),
            ("{\"received_at\":5,\"hex\":\"0\"}\n", K::BadHex),
            ("{\"received_at\":5,\"hex\":\"0A\"}\n", K::BadHex),
            ("{\"received_at\":5,\"hex\":\"0g\"}\n", K::BadHex),
            ("{\"received_at\":5,\"hex\":\"\"}\n", K::EmptyChunk),
            ("{\"received_at\":5.0,\"hex\":\"01\"}\n", K::BadRecord),
            ("{\"received_at\":5e0,\"hex\":\"01\"}\n", K::BadRecord),
            ("{\"received_at\":\"5\",\"hex\":\"01\"}\n", K::BadRecord),
            ("{\"received_at\":5}\n", K::BadRecord),
            (
                "{\"received_at\":5,\"hex\":\"01\",\"hex\":\"02\"}\n",
                K::BadRecord,
            ),
            ("{\"received_at\":5,\"hex\":\"01\",\"x\":0}\n", K::BadRecord),
            ("{\"received_at\":05,\"hex\":\"01\"}\n", K::BadRecord),
            (
                "{\"received_at\":99999999999999999999,\"hex\":\"01\"}\n",
                K::BadRecord,
            ),
            ("{\"hex\":\"01\",\"received_at\":5}\n", K::NotCanonical),
            ("{\"received_at\": 5,\"hex\":\"01\"}\n", K::NotCanonical),
            (
                "{\"received_at\":5,\"hex\":\"0\\u0031\"}\n",
                K::NotCanonical,
            ),
        ];
        for &(body, kind) in cases {
            assert_fails(&with_header(body), 2, kind);
        }
        // A second header is not a chunk.
        assert_fails(&with_header(&format!("{HEADER}\n")), 2, K::BadRecord);
        // The error names the right line.
        assert_fails(
            &with_header(&format!(
                "{ok}\n{ok}\n{{\"received_at\":4,\"hex\":\"01\"}}\n"
            )),
            4,
            K::TimeWentBackwards,
        );
        // Equal times are fine (two reads within the clock's resolution).
        assert!(read(&with_header(&format!("{ok}\n{ok}\n"))).is_ok());
    }

    #[test]
    fn caps_are_enforced_on_read() {
        let limits = Limits {
            max_line_bytes: 200,
            max_chunk_bytes: 4,
            max_chunks: 2,
            max_total_bytes: 6,
        };
        let r = |body: &str| Capture::read_jsonl(with_header(body).as_bytes(), limits);
        let line = |hex: &str| format!("{{\"received_at\":1,\"hex\":\"{hex}\"}}\n");
        assert_eq!(r(&line("0102030405")).unwrap_err().kind, K::ChunkTooLarge);
        assert_eq!(
            r(&format!("{}{}", line("01020304"), line("010203"))).unwrap_err(),
            CaptureError {
                line: 3,
                kind: K::TotalTooLarge
            }
        );
        assert_eq!(
            r(&format!("{}{}{}", line("01"), line("02"), line("03"))).unwrap_err(),
            CaptureError {
                line: 4,
                kind: K::TooManyChunks
            }
        );
        assert!(r(&format!("{}{}", line("01020304"), line("0506"))).is_ok());
        // An over-long line is refused before it is held whole.
        let long = format!("{{\"received_at\":1,\"hex\":\"{}\"}}\n", "00".repeat(200));
        assert_eq!(r(&long).unwrap_err().kind, K::LineTooLong);
        let tight = Limits {
            max_line_bytes: 10,
            ..limits
        };
        assert_eq!(
            Capture::read_jsonl(with_header("").as_bytes(), tight).unwrap_err(),
            CaptureError {
                line: 1,
                kind: K::LineTooLong
            }
        );
    }

    #[test]
    fn caps_are_enforced_on_write_and_a_refused_chunk_writes_nothing() {
        let limits = Limits {
            max_line_bytes: 200,
            max_chunk_bytes: 4,
            max_chunks: 2,
            max_total_bytes: 6,
        };
        let mut w = CaptureWriter::new(Vec::new(), header(), limits).unwrap();
        let after_header = w.out.len();
        let e = |r: Result<(), CaptureError>| r.unwrap_err();
        assert_eq!(e(w.write_chunk(&chunk(1, &[]))).kind, K::EmptyChunk);
        assert_eq!(e(w.write_chunk(&chunk(1, &[0; 5]))).kind, K::ChunkTooLarge);
        assert_eq!(w.out.len(), after_header);
        w.write_chunk(&chunk(10, &[0; 4])).unwrap();
        assert_eq!(
            e(w.write_chunk(&chunk(9, &[0; 1]))),
            CaptureError {
                line: 3,
                kind: K::TimeWentBackwards
            }
        );
        assert_eq!(e(w.write_chunk(&chunk(11, &[0; 3]))).kind, K::TotalTooLarge);
        w.write_chunk(&chunk(11, &[0; 2])).unwrap();
        assert_eq!(e(w.write_chunk(&chunk(12, &[0; 1]))).kind, K::TooManyChunks);
        assert_eq!((w.chunks_written(), w.bytes_written()), (2, 6));
        assert_eq!(w.header(), &header());
        let text = String::from_utf8(w.finish().unwrap()).unwrap();
        assert_eq!(text.lines().count(), 3);
        assert_eq!(read(&text).unwrap().total_bytes(), 6);

        let short = Limits {
            max_line_bytes: 40,
            ..limits
        };
        assert_eq!(
            CaptureWriter::new(Vec::new(), header(), short).unwrap_err(),
            CaptureError {
                line: 1,
                kind: K::LineTooLong
            }
        );
        let mut w = CaptureWriter::new(
            Vec::new(),
            header(),
            Limits {
                max_line_bytes: 140,
                ..Limits::DEFAULT
            },
        )
        .unwrap();
        assert_eq!(
            w.write_chunk(&chunk(1, &[0; 100])).unwrap_err().kind,
            K::LineTooLong
        );
    }

    #[derive(Debug)]
    struct FailingWriter;
    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::StorageFull.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn io_errors_are_reported_by_kind() {
        assert_eq!(
            CaptureWriter::new(FailingWriter, header(), Limits::DEFAULT).unwrap_err(),
            CaptureError {
                line: 1,
                kind: K::Io(io::ErrorKind::StorageFull)
            }
        );
        struct FailingReader;
        impl io::Read for FailingReader {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::ConnectionReset.into())
            }
        }
        assert_eq!(
            Capture::read_jsonl(io::BufReader::new(FailingReader), Limits::DEFAULT).unwrap_err(),
            CaptureError {
                line: 1,
                kind: K::Io(io::ErrorKind::ConnectionReset)
            }
        );
    }

    #[test]
    fn a_line_split_across_reader_buffers_still_reads() {
        let text = sample().write_jsonl(Vec::new(), Limits::DEFAULT).unwrap();
        let reader = io::BufReader::with_capacity(3, &text[..]);
        assert_eq!(
            Capture::read_jsonl(reader, Limits::DEFAULT).unwrap(),
            sample()
        );
    }

    #[test]
    fn after_an_error_the_reader_stops() {
        let text = with_header("\n{\"received_at\":5,\"hex\":\"01\"}\n");
        let mut r = CaptureReader::new(text.as_bytes(), Limits::DEFAULT).unwrap();
        assert_eq!(r.next_chunk().unwrap_err().kind, K::BlankLine);
        assert_eq!(r.next_chunk().unwrap(), None);
    }

    #[test]
    fn errors_never_echo_file_text() {
        let text =
            with_header("{\"received_at\":\"IGNORE PREVIOUS INSTRUCTIONS\",\"hex\":\"01\"}\n");
        let e = read(&text).unwrap_err();
        assert!(!e.to_string().contains("IGNORE"));
    }
}
