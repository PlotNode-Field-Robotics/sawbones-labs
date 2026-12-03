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
//! | `capturing` | flag: 1 while the tap is reading the line, 0 once it has stopped (cap or fault) |
//! | `file_bytes` | the capture file's size |
//! | `last_byte_unix_s` | whole seconds since the Unix epoch at the last read that heard a byte; absent until one |
//!
//! A tap that has stopped at its byte, time or read cap stops answering: its
//! last readings keep their old times, its final answer says `capturing` 0
//! and leaves out `quiet_reads` (no reads happen any more), and the host
//! reports a host-written [`CaptureState`] in `inventory` and `bench_status`.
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
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use sawbones_instrument::vocab::quantity;
use sawbones_instrument::{
    Clock, Health, HealthState, Identity, Instrument, InstrumentError, InstrumentKind, ListenLink,
};
use sawbones_reading::{DecimalValue, Ident, Observation, UtcNanos};
use sawbones_serial_tap::scan::{FrameScanner, Protocols, ScanEvent};
use sawbones_serial_tap::{
    CaptureHeader, CaptureWriter, Limits, LineSettings, StopReason, Tap, TapConfig, TapCounters,
};

use crate::host::TapReader;

use vocab_names::{CAPTURING, FILE_BYTES, LAST_BYTE_UNIX_S, QUIET_READS, UNFRAMED_RUNS};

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
    pub const CAPTURING: &str = "capturing";
    pub const QUIET_READS: &str = sawbones_serial_tap::channel::QUIET_READS;
    pub const FILE_BYTES: &str = "file_bytes";
    pub const LAST_BYTE_UNIX_S: &str = "last_byte_unix_s";
    pub const UNFRAMED_RUNS: &str = "unframed_runs";
}

/// Where a tap is in its capture, written by the host (never from the line).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureState {
    /// The port is open and nothing has been heard yet. An unplugged pair,
    /// a dead inverter and a wrong port all look like this; so does a quiet
    /// line.
    NothingHeardYet,
    /// Reading the line and writing the capture.
    Capturing,
    /// Stopped: the byte cap was reached.
    StoppedAtByteCap,
    /// Stopped: the time cap was reached.
    StoppedAtTimeCap,
    /// Stopped: the read cap was reached.
    StoppedAtReadCap,
    /// Stopped: the capture could not be written, or the reader was dropped
    /// after a fault.
    StoppedAtFault,
    /// Never opened: a check refused it, for the stated reason. Latched
    /// until the host restarts.
    Refused(RefusalReason),
}

/// Why a tap was refused, from a fixed host-written list. It is picked by
/// matching the fixed texts below, never from anything a device sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefusalReason {
    /// The tap reached its limit on capture files.
    FileCap,
    /// The captures directory failed a check (a symlink or not a directory,
    /// loose permissions, or not owned by the service user).
    CapturesDirectory,
    /// The directory is inside a git work tree, or that check could not be
    /// completed (it then counts as inside).
    GitWorkTree,
    /// Some other check refused it.
    Other,
}

impl RefusalReason {
    /// Which reason a refusal from [`prepare_capture_dir`] or
    /// [`create_capture_file_in`] was.
    #[must_use]
    pub fn of(error: &InstrumentError) -> Self {
        let InstrumentError::Unsupported(what) = error else {
            return Self::Other;
        };
        let what: &str = what;
        if what == msg::FILE_CAP || what == msg::TOO_MANY_FILES {
            Self::FileCap
        } else if what == msg::STATE_IN_GIT || what == msg::CAPTURES_IN_GIT {
            Self::GitWorkTree
        } else if what == msg::SYMLINK || what == msg::LOOSE || what == msg::OWNER {
            Self::CapturesDirectory
        } else {
            Self::Other
        }
    }

    /// A host-written sentence for the tools.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::FileCap => "the tap had reached its limit on capture files",
            Self::CapturesDirectory => "the captures directory failed a check (a symlink or not a directory, writable by group or others, or not owned by the user saw-bench runs as)",
            Self::GitWorkTree => "the state or captures directory is inside a git work tree, or the check for that could not be completed",
            Self::Other => "a safety or configuration check",
        }
    }
}

/// The fixed texts of the refusals in [`prepare_capture_dir`].
mod msg {
    pub const FILE_CAP: &str =
        "this tap has made its most capture files for this run; restart saw-bench";
    pub const TOO_MANY_FILES: &str = "too many capture files in the capture directory";
    pub const STATE_IN_GIT: &str = "the state directory is inside a git work tree (or could not be checked); captures are never written there";
    pub const CAPTURES_IN_GIT: &str =
        "the capture directory is inside a git work tree; captures are never written there";
    pub const SYMLINK: &str = "the capture directory is a symlink or not a directory";
    pub const LOOSE: &str = "the capture directory is writable by group or others";
    pub const OWNER: &str = "the capture directory is not owned by the user saw-bench runs as";
}

impl CaptureState {
    /// A host-written sentence for the tools.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            CaptureState::NothingHeardYet => "port open, NOTHING HEARD YET (an unplugged line, a silent device or the wrong port look the same)",
            CaptureState::Capturing => "capturing",
            CaptureState::StoppedAtByteCap => "STOPPED at its byte cap: the capture file no longer grows and the counters are final; restart saw-bench to capture again",
            CaptureState::StoppedAtTimeCap => "STOPPED at its time cap: the capture file no longer grows and the counters are final; restart saw-bench to capture again",
            CaptureState::StoppedAtReadCap => "STOPPED at its read cap: the capture file no longer grows and the counters are final; restart saw-bench to capture again",
            CaptureState::StoppedAtFault => "STOPPED after a fault (the capture could not be written or the reader was dropped); a fresh capture file starts if the reader reopens",
            CaptureState::Refused(why) => match why {
                RefusalReason::FileCap => "REFUSED: the tap had reached its limit on capture files, so the port was not opened; it stays refused until saw-bench restarts",
                RefusalReason::CapturesDirectory => "REFUSED: the captures directory failed a check (a symlink or not a directory, writable by group or others, or not owned by the user saw-bench runs as), so the port was not opened; it stays refused until saw-bench restarts",
                RefusalReason::GitWorkTree => "REFUSED: the state or captures directory is inside a git work tree, or the check for that could not be completed, so the port was not opened; it stays refused until saw-bench restarts",
                RefusalReason::Other => "REFUSED: a safety or configuration check stopped it from opening, so the port was not opened; it stays refused until saw-bench restarts",
            },
        }
    }

    /// Whether the tap is still reading (or waiting to).
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(
            self,
            CaptureState::NothingHeardYet | CaptureState::Capturing
        )
    }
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
    write_failed: bool,
    final_answer_given: bool,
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
            write_failed: false,
            final_answer_given: false,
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
    quantity_name: &str,
) -> Result<Observation, InstrumentError> {
    let mut o = template.clone();
    o.quantity = Ident::new(quantity_name).map_err(|_| InstrumentError::InvalidId)?;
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
    /// After the tap has stopped and given its final answer it returns
    /// nothing, so its readings stop moving.
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        if self.final_answer_given {
            return Ok(Vec::new());
        }
        let mut observations = match self.tap.poll() {
            Ok(o) => o,
            Err(e) => return Err(self.note_failure(e)),
        };
        for _ in 1..MAX_READS_PER_POLL {
            if self.tap.counters().quiet_reads > 0 || self.tap.stopped().is_some() {
                break;
            }
            observations = match self.tap.poll() {
                Ok(o) => o,
                Err(e) => return Err(self.note_failure(e)),
            };
        }
        let stopped = self.tap.stopped().is_some();
        if stopped {
            self.final_answer_given = true;
            // No reads happen any more: a frozen "quiet reads" would claim
            // a busy line.
            observations.retain(|o| !o.source_id.as_str().ends_with(&format!("/{QUIET_READS}")));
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
            observations.push(counted(
                &template,
                &self.id,
                channel,
                value,
                quantity::COUNT,
            )?);
        }
        observations.push(counted(
            &template,
            &self.id,
            CAPTURING,
            u64::from(!stopped),
            quantity::FLAG,
        )?);
        Ok(observations)
    }

    /// The tap's health, except that a line that has only ever been quiet
    /// is not `Absent`: the port opened, nothing has been said. A link
    /// error still counts, and a port that went away still reads as absent,
    /// so the host does not drop the tap (and start a new capture file)
    /// because an inverter was silent. It is `Degraded`, not `Ok`, while
    /// nothing has been heard and once the tap has stopped capturing: a tap
    /// that is not capturing is never plainly healthy.
    fn health(&self) -> Health {
        let mut h = self.tap.health();
        if h.state == HealthState::Absent && h.link_errors == 0 {
            h.state = HealthState::Degraded;
        }
        if h.state == HealthState::Ok && !self.capture_state().is_live_and_heard() {
            h.state = HealthState::Degraded;
        }
        h
    }
}

impl CaptureState {
    const fn is_live_and_heard(self) -> bool {
        matches!(self, CaptureState::Capturing)
    }
}

impl<L: ListenLink, W: Write> HostTap<L, W> {
    /// Notes a failed poll and turns the tap's error into the contract's.
    fn note_failure(&mut self, e: InstrumentError) -> InstrumentError {
        if matches!(&e, InstrumentError::Io(what) if what == "capture write") {
            self.write_failed = true;
        }
        e
    }
}

impl<L: ListenLink, W: Write> TapReader for HostTap<L, W> {
    fn capture_state(&self) -> CaptureState {
        if self.write_failed {
            return CaptureState::StoppedAtFault;
        }
        match self.tap.stopped() {
            Some(StopReason::ByteCap) => CaptureState::StoppedAtByteCap,
            Some(StopReason::Duration) => CaptureState::StoppedAtTimeCap,
            Some(StopReason::ReadCap) => CaptureState::StoppedAtReadCap,
            None if self.tap.counters().bytes == 0 => CaptureState::NothingHeardYet,
            None => CaptureState::Capturing,
        }
    }
}

/// Why a capture file could not be made. Fixed text.
fn capture_error(what: &'static str) -> InstrumentError {
    InstrumentError::Unsupported(what)
}

/// Whether `dir` or any directory above it holds a `.git` entry. Fails
/// closed: a path that cannot be resolved, or an entry that cannot be
/// looked at, counts as inside.
fn inside_git_work_tree(dir: &Path) -> bool {
    let Ok(start) = std::fs::canonicalize(dir) else {
        return true;
    };
    start
        .ancestors()
        .any(|a| a.join(".git").try_exists().unwrap_or(true))
}

/// The user id this process runs as, from the owner of `/proc/self`.
/// `None` where that cannot be read (not Linux): the owner check is then
/// skipped and the mode and symlink checks stand.
fn current_uid() -> Option<u32> {
    std::fs::metadata("/proc/self").ok().map(|m| m.uid())
}

/// Every check that can refuse a capture, made **before the port is
/// opened**, and the capture directory's creation. Returns the directory.
///
/// Refuses (fixed text, [`InstrumentError::Unsupported`]): this tap having
/// made [`MAX_CAPTURE_FILES`] files already; a state directory or capture
/// directory inside a git work tree (any error looking counts as inside);
/// a `captures` entry that is a symlink or not a directory, is not owned
/// by the user this process runs as, or is writable by group or others.
///
/// # Errors
///
/// As above, and [`InstrumentError::Io`] for a file system error.
pub fn prepare_capture_dir(state_dir: &Path, made_so_far: u32) -> Result<PathBuf, InstrumentError> {
    if made_so_far >= MAX_CAPTURE_FILES {
        return Err(capture_error(msg::FILE_CAP));
    }
    if inside_git_work_tree(state_dir) {
        return Err(capture_error(msg::STATE_IN_GIT));
    }
    let state = std::fs::canonicalize(state_dir)
        .map_err(|_| InstrumentError::Io("state directory".to_owned()))?;
    let dir = state.join(CAPTURE_DIR);
    match std::fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|_| InstrumentError::Io("capture directory".to_owned()))?;
        }
        Err(_) => return Err(InstrumentError::Io("capture directory".to_owned())),
        Ok(_) => {}
    }
    let md = std::fs::symlink_metadata(&dir)
        .map_err(|_| InstrumentError::Io("capture directory".to_owned()))?;
    if md.file_type().is_symlink() || !md.is_dir() {
        return Err(capture_error(msg::SYMLINK));
    }
    if md.permissions().mode() & 0o022 != 0 {
        return Err(capture_error(msg::LOOSE));
    }
    if current_uid().is_some_and(|uid| uid != md.uid()) {
        return Err(capture_error(msg::OWNER));
    }
    if inside_git_work_tree(&dir) {
        return Err(capture_error(msg::CAPTURES_IN_GIT));
    }
    Ok(dir)
}

/// Makes the first `<id>-<n>.jsonl` in `dir` that does not exist yet,
/// created new with mode 0600. `dir` is from [`prepare_capture_dir`].
///
/// # Errors
///
/// [`InstrumentError::Io`] for a file system error and
/// [`InstrumentError::Unsupported`] when every name is taken.
pub fn create_capture_file_in(dir: &Path, id: &Ident) -> Result<(File, PathBuf), InstrumentError> {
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
    Err(capture_error(msg::TOO_MANY_FILES))
}

/// [`prepare_capture_dir`] and then [`create_capture_file_in`]: for callers
/// that have no port to open in between (the simulated bench, tests).
///
/// # Errors
///
/// As the two functions.
pub fn create_capture_file(
    state_dir: &Path,
    id: &Ident,
    made_so_far: u32,
) -> Result<(File, PathBuf), InstrumentError> {
    let dir = prepare_capture_dir(state_dir, made_so_far)?;
    create_capture_file_in(&dir, id)
}
