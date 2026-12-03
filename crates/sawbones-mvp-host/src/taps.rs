//! The host's listen-only serial taps.
//!
//! A tap hears someone else's serial line (the inverter's RS232, the
//! battery's RS485) and records it to a file in the state directory. It
//! never transmits, and **what it heard never leaves that file**.
//!
//! ## What the agent can learn from a tap
//!
//! Only numbers about the capture, as readings of quantity `count` with no
//! unit (channel names are fixed, chosen here, and none comes from the line):
//!
//! | Channel | Meaning |
//! | --- | --- |
//! | `bytes` | bytes written to the capture |
//! | `chunks` | reads that heard something |
//! | `frames_crc_ok` | frames whose CRC-16 checked, by Modbus RTU or JBD shape |
//! | `quiet_reads` | reads in a row that heard nothing, up to now |
//! | `unframed_runs` | stretches of bytes that matched no CRC-valid frame (a frame with a bad checksum is one) |
//! | `file_bytes` | the capture file's size |
//! | `last_byte_unix_s` | whole seconds since the Unix epoch at the last read that heard a byte; absent until one |
//!
//! `unframed_runs` is not a count of bad checksums: a run of line noise is
//! one too, and a run is counted once the next good frame ends it. The tap
//! cannot tell a corrupted frame from noise.
//!
//! ## How bytes are kept in
//!
//! - The captured bytes go through [`sawbones_serial_tap::Tap`] into a
//!   [`CountingWriter`] over the capture file, and nowhere else. The only
//!   other reader of the bytes is a frame scanner on the link
//!   ([`TeeLink`]), which keeps counters.
//! - [`HostTap`] implements [`Instrument`] and nothing more: its
//!   observations are built here from integers; its identity is `None`
//!   (no model, serial or firmware text); the errors it returns carry fixed
//!   text only (the tap crate's errors carry an error kind, never bytes).
//! - The capture directory is `captures/` in the state directory, mode 0700,
//!   and each file is created new, mode 0600. A path inside a git work tree
//!   is refused, as the tap crate's privacy rules ask.

use std::cell::{Cell, RefCell};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use sawbones_instrument::{
    Clock, Health, HealthState, Identity, Instrument, InstrumentError, InstrumentKind, ListenLink,
};
use sawbones_reading::{DecimalValue, Ident, Observation, UtcNanos};
use sawbones_serial_tap::scan::{FrameScanner, Protocols, ScanEvent};
use sawbones_serial_tap::{
    CaptureHeader, CaptureWriter, Limits, LineSettings, Tap, TapConfig, TapCounters,
};

use vocab_names::{FILE_BYTES, LAST_BYTE_UNIX_S, UNFRAMED_RUNS};

/// The capture directory's name under the state directory.
pub const CAPTURE_DIR: &str = "captures";

/// The most capture files one tap makes in one run of the host. A fault or a
/// hang-up drops the reader and opens a fresh one, which starts a new file;
/// past this the tap stays withheld until the host restarts, so a flapping
/// adapter cannot fill the disk.
pub const MAX_CAPTURE_FILES: u32 = 64;

/// The most reads one poll makes while the line keeps delivering. A poll
/// catches up with what the adapter buffered since the last one and stops at
/// the first read that hears nothing.
pub const MAX_READS_PER_POLL: u32 = 32;

/// The stated bound on how far a chunk's time may lag its bytes, in
/// nanoseconds: a default of the host (USB serial adapters batch bytes),
/// not a measurement. To verify on arrival.
pub const CLOCK_UNCERTAINTY_NS: u64 = 20_000_000;

/// The longest run a tap is configured for, in seconds (one day).
pub const MAX_SECONDS_LIMIT: u64 = 86_400;
/// The default run, in seconds (the tap crate's ten minutes).
pub const DEFAULT_MAX_SECONDS: u64 = 600;
/// The most bytes a tap may be configured to capture (the capture format's
/// own cap).
pub const MAX_BYTES_LIMIT: u64 = 64 * 1024 * 1024;
/// The default byte cap (the tap crate's 1 MiB).
pub const DEFAULT_MAX_BYTES: u64 = 1024 * 1024;

/// Channel names. Fixed here; nothing from a line can reach one.
mod vocab_names {
    pub const FILE_BYTES: &str = "file_bytes";
    pub const LAST_BYTE_UNIX_S: &str = "last_byte_unix_s";
    pub const UNFRAMED_RUNS: &str = "unframed_runs";
}

/// What bounds one tap and what it listens at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapSettings {
    /// The line settings the port is opened with.
    pub line: LineSettings,
    /// Stop capturing after this much time on the host clock.
    pub max_duration: Duration,
    /// Stop capturing after this many bytes.
    pub max_bytes: u64,
}

/// Counters the link keeps about the bytes that pass it. Numbers only.
#[derive(Debug, Default)]
struct LinkStats {
    unframed_runs: u64,
    last_byte_at: Option<UtcNanos>,
}

/// A [`ListenLink`] that passes every read through unchanged and keeps
/// counters on the side: a second frame scanner and the time of the last
/// byte. The bytes go no further than the scanner.
pub struct TeeLink<L: ListenLink> {
    inner: L,
    clock: Arc<dyn Clock>,
    scanner: FrameScanner,
    events: Vec<ScanEvent>,
    stats: Rc<RefCell<LinkStats>>,
}

impl<L: ListenLink> ListenLink for TeeLink<L> {
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let n = self.inner.read(buf, timeout)?;
        // The tap caps `n` at the buffer it gave, so do the same here.
        let n = n.min(buf.len());
        if let Some(heard) = buf.get(..n).filter(|h| !h.is_empty()) {
            self.scanner.push(heard, &mut self.events);
            let mut stats = self.stats.borrow_mut();
            stats.last_byte_at = Some(self.clock.now());
            let runs = self
                .events
                .drain(..)
                .filter(|e| matches!(e, ScanEvent::Unframed { .. }))
                .count();
            stats.unframed_runs = stats.unframed_runs.saturating_add(runs as u64);
        }
        Ok(n)
    }
}

/// A writer that counts the bytes written to it, for the capture file's
/// size without asking the file system.
#[derive(Debug)]
pub struct CountingWriter<W: Write> {
    inner: W,
    written: Rc<Cell<u64>>,
}

impl<W: Write> CountingWriter<W> {
    /// `inner`, counting into `written`.
    pub fn new(inner: W, written: Rc<Cell<u64>>) -> Self {
        CountingWriter { inner, written }
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written
            .set(self.written.get().saturating_add(n as u64));
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// A listen-only tap as the host's [`Instrument`]: a
/// [`sawbones_serial_tap::Tap`] over a [`TeeLink`], writing a capture, and
/// serving only numbers about it (see the module documentation).
pub struct HostTap<L: ListenLink, W: Write> {
    id: Ident,
    tap: Tap<TeeLink<L>, CountingWriter<W>>,
    link: Rc<RefCell<LinkStats>>,
    file_bytes: Rc<Cell<u64>>,
}

impl<L: ListenLink, W: Write> std::fmt::Debug for HostTap<L, W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Counters only: a tap's debug output never holds what it heard.
        f.debug_struct("HostTap")
            .field("id", &self.id)
            .field("counters", &self.tap.counters())
            .finish_non_exhaustive()
    }
}

impl<L: ListenLink, W: Write> HostTap<L, W> {
    /// A tap named `id` over `link`, recording to `out`.
    ///
    /// `label` is the operator's label for the capture header and
    /// `endpoint` is the provenance label (never a port path).
    ///
    /// # Errors
    ///
    /// [`InstrumentError::InvalidId`] for an id the readers refuse, and
    /// [`InstrumentError::Io`] if the capture header cannot be written.
    pub fn new(
        id: Ident,
        label: &Ident,
        endpoint: &str,
        settings: &TapSettings,
        link: L,
        out: W,
        clock: &Arc<dyn Clock>,
    ) -> Result<Self, InstrumentError> {
        let file_bytes = Rc::new(Cell::new(0));
        let writer = CaptureWriter::new(
            CountingWriter::new(out, Rc::clone(&file_bytes)),
            CaptureHeader {
                label: label.clone(),
                line_settings: settings.line,
                clock_uncertainty_ns: CLOCK_UNCERTAINTY_NS,
            },
            Limits::DEFAULT,
        )
        .map_err(|_| InstrumentError::Io("capture header".to_owned()))?;
        let stats = Rc::new(RefCell::new(LinkStats::default()));
        let tee = TeeLink {
            inner: link,
            clock: Arc::clone(clock),
            scanner: FrameScanner::new(Protocols::ALL),
            events: Vec::new(),
            stats: Rc::clone(&stats),
        };
        let mut config = TapConfig::new();
        config.max_duration = settings.max_duration;
        config.max_bytes = settings.max_bytes;
        let tap = Tap::new(id.clone(), endpoint, tee, writer, Arc::clone(clock), config)?;
        Ok(HostTap {
            id,
            tap,
            link: stats,
            file_bytes,
        })
    }

    /// The tap's running counts.
    #[must_use]
    pub fn counters(&self) -> TapCounters {
        self.tap.counters()
    }
}

/// `value` as an observation on `template`'s pattern: the same time,
/// quantity, provenance and uncertainty, a new fixed channel and an integer.
fn counted(
    template: &Observation,
    id: &Ident,
    channel: &str,
    value: u64,
) -> Result<Observation, InstrumentError> {
    let mut o = template.clone();
    o.source_id = sawbones_instrument::vocab::source_id(id, channel)?;
    o.value = DecimalValue::parse(&value.to_string())
        .map_err(|_| InstrumentError::Unsupported("counter is not a decimal"))?;
    Ok(o)
}

impl<L: ListenLink, W: Write> Instrument for HostTap<L, W> {
    fn id(&self) -> &Ident {
        &self.id
    }

    fn kind(&self) -> InstrumentKind {
        InstrumentKind::SerialTap
    }

    /// A tap cannot ask the line who is on it: no model, serial or firmware.
    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        self.tap.identify()
    }

    /// Reads until the line goes quiet (at most [`MAX_READS_PER_POLL`]
    /// reads) and returns the counters in the module table. Never a byte.
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        let mut observations = self.tap.poll()?;
        for _ in 1..MAX_READS_PER_POLL {
            if self.tap.counters().quiet_reads > 0 || self.tap.stopped().is_some() {
                break;
            }
            observations = self.tap.poll()?;
        }
        let Some(template) = observations.first().cloned() else {
            return Ok(observations);
        };
        let stats = self.link.borrow();
        let mut extra = vec![
            (UNFRAMED_RUNS, stats.unframed_runs),
            (FILE_BYTES, self.file_bytes.get()),
        ];
        if let Some(at) = stats.last_byte_at {
            let seconds = at.as_unix_nanos().max(0) / 1_000_000_000;
            extra.push((LAST_BYTE_UNIX_S, u64::try_from(seconds).unwrap_or(0)));
        }
        for (channel, value) in extra {
            observations.push(counted(&template, &self.id, channel, value)?);
        }
        Ok(observations)
    }

    /// The tap's health, except that a line that has only ever been quiet
    /// is serving, not absent: the port opened, nothing has been said. A
    /// link error still counts, and a port that went away still reads as
    /// absent, so the host does not drop the tap (and start a new capture
    /// file) because an inverter was silent.
    fn health(&self) -> Health {
        let mut h = self.tap.health();
        if h.state == HealthState::Absent && h.link_errors == 0 {
            h.state = HealthState::Ok;
        }
        h
    }
}

/// Why a capture file could not be made. Fixed text.
fn capture_error(what: &'static str) -> InstrumentError {
    InstrumentError::Unsupported(what)
}

/// Whether `dir` or any directory above it holds a `.git` entry.
fn inside_git_work_tree(dir: &Path) -> bool {
    let start = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    start.ancestors().any(|a| a.join(".git").exists())
}

/// Makes the next capture file for tap `id` under `state_dir`: the
/// directory `captures/` (mode 0700, made if missing), then the first
/// `<id>-<n>.jsonl` that does not exist yet, created new with mode 0600.
/// Returns the open file and its path.
///
/// # Errors
///
/// [`InstrumentError::Unsupported`] (fixed text) for a state directory
/// inside a git work tree or after [`MAX_CAPTURE_FILES`] files, and
/// [`InstrumentError::Io`] for a file system error.
pub fn create_capture_file(
    state_dir: &Path,
    id: &Ident,
    made_so_far: u32,
) -> Result<(File, PathBuf), InstrumentError> {
    if made_so_far >= MAX_CAPTURE_FILES {
        return Err(capture_error(
            "this tap has made its most capture files for this run; restart saw-bench",
        ));
    }
    if inside_git_work_tree(state_dir) {
        return Err(capture_error(
            "the state directory is inside a git work tree; captures are never written there",
        ));
    }
    let dir = state_dir.join(CAPTURE_DIR);
    match DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(InstrumentError::Io("capture directory".to_owned())),
    }
    for n in 1..=u32::from(u16::MAX) {
        let path = dir.join(format!("{id}-{n}.jsonl"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(InstrumentError::Io("capture file".to_owned())),
        }
    }
    Err(capture_error(
        "too many capture files in the capture directory",
    ))
}
