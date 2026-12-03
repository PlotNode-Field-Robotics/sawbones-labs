//! The persistent store for readings (phase A of the triage design).
//!
//! Every reading the host releases is appended here, with its instrument, its
//! corroboration tier, its freshness at the moment it was recorded, the host
//! clock's time, a fingerprint of the identity the instrument had, and a
//! **version number per series** that only ever goes up, so a later tool can
//! say "as of version N". The store is owned by the daemon's bench thread
//! alone: there is no lock, and nothing in it is shared.
//!
//! See `README.md` in this directory for the format, the fence, the budget and
//! what is and is not verified.
//!
//! ## What the store never returns
//!
//! Numbers, enums, host-validated names ([`Ident`], [`Unit`]) and a
//! fingerprint. Never device text: the identity's model, serial and firmware,
//! a reading's raw payload and its provenance topic are not stored at all.
//!
//! ## Where and how
//!
//! `<state dir>/readings/rs-<first record number, 20 digits>.seg`, the newest
//! segment appended to, older ones never changed, the oldest deleted first
//! when the byte budget (or the optional age budget) is passed. Every frame
//! carries a CRC. The directory is 0700 and every file 0600, both the
//! daemon's, with no link anywhere in the tree; [`ReadingStore::open`] checks that
//! with the daemon's own [`check_state_tree`] and refuses otherwise.

mod format;
mod recorder;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sawbones_reading::{DecimalValue, Ident, Reading, TimestampQuality, Trust, Unit, UtcNanos};

use crate::peer::{check_state_tree, PathProblem};
use format::{
    decode, encode_data, encode_header, encode_series, push_frame, take_frame, DataRec, FrameStop,
    Header, Record, SeriesDef, FRAME_OVERHEAD, MAX_FRAME,
};

pub use recorder::{identity_fingerprint, StoreRecorder};

/// The store's directory under the state directory.
pub const STORE_DIR: &str = "readings";

/// The most rows one [`ReadingStore::range`] call returns.
pub const MAX_ROWS: usize = 10_000;
/// The most buckets one [`ReadingStore::downsample`] call may span.
pub const MAX_BUCKETS: usize = 4_096;

const SEGMENT_PREFIX: &str = "rs-";
const SEGMENT_SUFFIX: &str = ".seg";
/// Fewest bytes a segment may be told to hold: a header, a definition and a
/// data record always fit.
const MIN_SEGMENT_BYTES: u64 = 4_096;
/// Most segments the budget may allow (the daemon's tree check looks at 200
/// thousand entries at most).
const MAX_SEGMENTS: u64 = 4_096;

/// How fresh a reading was when the store recorded it, judged on the host's
/// clock against the instrument's stated stale bound.
///
/// This is the freshness *at recording*. How old a stored reading is when a
/// tool serves it is `now - received_at`, which the tool works out itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Freshness {
    /// Received no longer ago than the instrument's stale bound.
    Fresh,
    /// Received longer ago than the stale bound (a reading held for a long
    /// pair check, or a slow clock).
    Stale,
    /// Stamped after the host clock's time now: the clock stepped back.
    Future,
}

impl Freshness {
    pub(crate) const fn code(self) -> u8 {
        match self {
            Freshness::Fresh => 0,
            Freshness::Stale => 1,
            Freshness::Future => 2,
        }
    }

    pub(crate) const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Freshness::Fresh),
            1 => Some(Freshness::Stale),
            2 => Some(Freshness::Future),
            _ => None,
        }
    }
}

/// How a reading's `received_at` was arrived at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TimeQuality {
    /// The host stamped the time it received the value.
    HostReceive,
    /// A retained message replayed by the source.
    Retained,
    /// The source's own clock.
    SourceClock,
}

impl TimeQuality {
    pub(crate) const fn code(self) -> u8 {
        match self {
            TimeQuality::HostReceive => 0,
            TimeQuality::Retained => 1,
            TimeQuality::SourceClock => 2,
        }
    }

    pub(crate) const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(TimeQuality::HostReceive),
            1 => Some(TimeQuality::Retained),
            2 => Some(TimeQuality::SourceClock),
            _ => None,
        }
    }

    pub(crate) const fn of(q: TimestampQuality) -> Self {
        match q {
            TimestampQuality::HostReceive { .. } => TimeQuality::HostReceive,
            TimestampQuality::HostReceiveRetained => TimeQuality::Retained,
            TimestampQuality::SourceClock { .. } => TimeQuality::SourceClock,
        }
    }
}

/// What names a series: one channel of one instrument, with its quantity and
/// unit. All four are host-validated names; none is device text.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SeriesKey {
    /// The instrument's id in the configuration.
    pub instrument: Ident,
    /// The reading's `source_id` (`<instrument>/<channel>`).
    pub source: Ident,
    /// What was measured.
    pub quantity: Ident,
    /// The unit, if one was known.
    pub unit: Option<Unit>,
}

/// One reading as the store keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    /// The series' version after this reading: 1 for the first, then one
    /// more each time. Never reused, across restarts and rollover.
    pub version: u64,
    /// The host clock when the store recorded it.
    pub recorded_at: UtcNanos,
    /// When the host received it, as the reading says.
    pub received_at: UtcNanos,
    /// The exact decimal text of the value.
    pub value: DecimalValue,
    /// The corroboration tier the host gave it (`Measured` or `Unverified`
    /// for what the host releases today).
    pub trust: Trust,
    /// Its freshness when recorded.
    pub freshness: Freshness,
    /// How its time was arrived at.
    pub time_quality: TimeQuality,
    /// A fingerprint (the first 8 bytes of a SHA-256) of the model, serial
    /// and firmware the instrument had when it gave this reading; 0 when it
    /// had none pinned. Two readings with different fingerprints came from
    /// different instruments, or firmware.
    pub identity: u64,
}

impl Stored {
    fn from_rec(d: &DataRec) -> Self {
        Stored {
            version: d.seq,
            recorded_at: d.recorded_at,
            received_at: d.received_at,
            value: d.value.clone(),
            trust: d.trust,
            freshness: d.freshness,
            time_quality: d.time_quality,
            identity: d.identity,
        }
    }
}

/// What the host hands the store for each reading.
#[derive(Debug, Clone, Copy)]
pub struct Entry<'a> {
    /// The instrument's id in the configuration.
    pub instrument: &'a Ident,
    /// The identity fingerprint (see [`Stored::identity`]).
    pub identity: u64,
    /// The freshness at recording.
    pub freshness: Freshness,
    /// The host clock now.
    pub now: UtcNanos,
    /// The reading, as the host stamped it.
    pub reading: &'a Reading,
}

/// The store's budgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreConfig {
    /// The most bytes all segments may hold together. The oldest segment goes
    /// first. Default 64 MiB.
    pub max_bytes: u64,
    /// A segment is closed when the next record would pass this. Default 1
    /// MiB; at least 4096.
    pub segment_bytes: u64,
    /// If set, a closed segment whose newest record was recorded longer ago
    /// than this is deleted. Default none: a clock that jumps forward would
    /// otherwise delete history (see the README).
    pub max_age: Option<Duration>,
    /// The most time between syncs of the active segment to disk. A power cut
    /// can lose what was recorded since, and nothing else. Default one second.
    pub sync_every: Duration,
}

impl Default for StoreConfig {
    fn default() -> Self {
        StoreConfig {
            max_bytes: 64 * 1024 * 1024,
            segment_bytes: 1024 * 1024,
            max_age: None,
            sync_every: Duration::from_secs(1),
        }
    }
}

impl StoreConfig {
    fn valid(&self) -> bool {
        self.segment_bytes >= MIN_SEGMENT_BYTES
            && self.max_bytes >= self.segment_bytes.saturating_mul(2)
            && self.max_bytes / self.segment_bytes <= MAX_SEGMENTS
    }
}

/// Why the store was refused or a call failed. Host-written: no path and no
/// file content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The budgets are not usable.
    #[error("the store's budgets are not usable")]
    Config,
    /// The state directory is not the daemon's, or reachable by others.
    #[error("the state directory is not private to this user")]
    StateDir,
    /// The store directory is a link, a file, not this user's, or reachable
    /// by group or others.
    #[error("the store directory is not a private directory of this user")]
    StoreDir,
    /// Something in the store's tree is reachable, a link or a special file.
    #[error("the store's files are not private to this user: {0}")]
    Tree(PathProblem),
    /// A file operation failed.
    #[error("the store could not {0}")]
    Io(&'static str),
    /// The query is not acceptable.
    #[error("the query is not acceptable: {0}")]
    BadQuery(&'static str),
}

/// Counters, for the host's own status. Nothing here is file content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StoreStats {
    /// Readings appended since this process opened the store.
    pub appended: u64,
    /// Readings found on disk when it opened.
    pub recovered: u64,
    /// Torn tails cut off the newest segment (on open or after a failed
    /// write).
    pub torn_tails: u64,
    /// Bytes those tails held.
    pub torn_bytes: u64,
    /// Bytes skipped because they sit behind damage that a torn write cannot
    /// explain (a bad frame inside a segment, or a segment without a good
    /// header). They are never read, and never repaired.
    pub damaged_bytes: u64,
    /// Segments deleted by the budget, oldest first.
    pub rolled_segments: u64,
    /// Segments on disk now.
    pub segments: u64,
    /// Bytes on disk now.
    pub bytes: u64,
    /// Appends that failed. A failure never stops readings being served.
    pub write_failures: u64,
    /// Syncs that failed.
    pub sync_failures: u64,
    /// Files in the store directory that are not segments (left alone).
    pub foreign_files: u64,
}

/// A range of one series, by receive time, `from` included and `to` not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeQuery {
    /// The series.
    pub series: SeriesKey,
    /// The first receive time wanted.
    pub from: UtcNanos,
    /// The receive time the range stops before.
    pub to: UtcNanos,
    /// Only readings whose version is at most this ("as of version N").
    pub as_of_version: Option<u64>,
    /// Only readings whose version is above this: the cursor of the previous
    /// page (`Rows::next_after`).
    pub after_version: Option<u64>,
    /// At most this many rows, at most [`MAX_ROWS`]; at least one.
    pub limit: usize,
}

/// The answer to a [`RangeQuery`]: rows in version order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rows {
    /// Which store this is. A new store (a wiped state directory) has a new
    /// id, so a version from the old one is never taken for one of this.
    pub store_id: u64,
    /// The version the answer is complete as of: the as-of version if one was
    /// asked for and the series has got that far, else the series' version.
    pub version: u64,
    /// The rows.
    pub rows: Vec<Stored>,
    /// More rows matched than `limit`; ask again with `after_version` set to
    /// `next_after`.
    pub truncated: bool,
    /// The version of the last row returned, when `truncated`.
    pub next_after: Option<u64>,
    /// Bytes that could not be read (damage). 0 normally.
    pub unreadable_bytes: u64,
}

/// A downsampling request: buckets of `bucket_ns` width starting at `from`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownsampleQuery {
    /// The series.
    pub series: SeriesKey,
    /// The start of the first bucket.
    pub from: UtcNanos,
    /// The end of the last bucket.
    pub to: UtcNanos,
    /// The width of each bucket, nanoseconds; above zero.
    pub bucket_ns: i64,
    /// Only readings whose version is at most this.
    pub as_of_version: Option<u64>,
}

/// One non-empty bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct Bucket {
    /// The start of the bucket.
    pub start: UtcNanos,
    /// Readings in it.
    pub count: u64,
    /// The first reading's value (lowest version), exact text.
    pub first: DecimalValue,
    /// The last reading's value (highest version), exact text.
    pub last: DecimalValue,
    /// The smallest value, exact text.
    pub min: DecimalValue,
    /// The largest value, exact text.
    pub max: DecimalValue,
    /// The arithmetic mean, for drawing; a double, not exact. A tool formats
    /// it to the instrument's resolution before showing it.
    pub mean: f64,
    /// The lowest and highest version in it.
    pub versions: (u64, u64),
}

/// The answer to a [`DownsampleQuery`].
#[derive(Debug, Clone, PartialEq)]
pub struct Buckets {
    /// See [`Rows::store_id`].
    pub store_id: u64,
    /// See [`Rows::version`].
    pub version: u64,
    /// Non-empty buckets, oldest first.
    pub buckets: Vec<Bucket>,
    /// Bytes that could not be read.
    pub unreadable_bytes: u64,
}

/// A series the store knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesInfo {
    /// Its key.
    pub key: SeriesKey,
    /// Its current version (0 when it has no reading).
    pub version: u64,
    /// Its newest reading, if any.
    pub latest: Option<Stored>,
}

struct SeriesState {
    key: SeriesKey,
    next_seq: u64,
    latest: Option<Stored>,
}

/// What the store knows about one segment file without reading it.
struct Seg {
    first_gseq: u64,
    bytes: u64,
    data: u64,
    min_recv: i64,
    max_recv: i64,
    newest_recorded: i64,
    /// The series (by index) this segment holds a definition of.
    defs: HashSet<usize>,
}

impl Seg {
    fn new(first_gseq: u64, bytes: u64) -> Self {
        Seg {
            first_gseq,
            bytes,
            data: 0,
            min_recv: i64::MAX,
            max_recv: i64::MIN,
            newest_recorded: i64::MIN,
            defs: HashSet::new(),
        }
    }

    fn note(&mut self, d: &DataRec) {
        self.data += 1;
        self.min_recv = self.min_recv.min(d.received_at.as_unix_nanos());
        self.max_recv = self.max_recv.max(d.received_at.as_unix_nanos());
        self.newest_recorded = self.newest_recorded.max(d.recorded_at.as_unix_nanos());
    }
}

/// The segment being appended to: its file and the series definitions it
/// already holds (series index to the segment's local index).
struct Active {
    file: File,
    defs: HashMap<usize, u32>,
    next_sidx: u32,
}

/// The reading store. Owned by one thread.
pub struct ReadingStore {
    dir: PathBuf,
    me: u32,
    cfg: StoreConfig,
    store_id: u64,
    segments: VecDeque<Seg>,
    active: Option<Active>,
    series: Vec<SeriesState>,
    index: BTreeMap<SeriesKey, usize>,
    next_gseq: u64,
    stats: StoreStats,
    dirty: bool,
    last_sync_ns: Option<i64>,
    /// A write or sync failed: the newest segment may end in a torn record.
    needs_recovery: bool,
}

impl std::fmt::Debug for ReadingStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadingStore")
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

#[cfg(target_os = "linux")]
fn nofollow() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
}
#[cfg(not(target_os = "linux"))]
fn nofollow() -> i32 {
    0
}

fn segment_name(first_gseq: u64) -> String {
    format!("{SEGMENT_PREFIX}{first_gseq:020}{SEGMENT_SUFFIX}")
}

fn parse_segment_name(name: &str) -> Option<u64> {
    let digits = name
        .strip_prefix(SEGMENT_PREFIX)?
        .strip_suffix(SEGMENT_SUFFIX)?;
    if digits.len() == 20 && digits.bytes().all(|b| b.is_ascii_digit()) {
        digits.parse().ok()
    } else {
        None
    }
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

/// What reading one segment found.
struct Scanned {
    header: Option<Header>,
    valid_len: usize,
    clean_end: bool,
}

/// Walks the frames of `bytes`, calling `on` for each good record after the
/// header; `on` returns false to stop (a record that makes no sense). Stops
/// at the first frame that is not good.
fn scan(bytes: &[u8], mut on: impl FnMut(Record) -> bool) -> Scanned {
    let mut out = Scanned {
        header: None,
        valid_len: 0,
        clean_end: false,
    };
    let mut pos = 0;
    loop {
        if pos == bytes.len() {
            out.clean_end = true;
            return out;
        }
        let Ok((body, used)) = take_frame(&bytes[pos..]) else {
            return out;
        };
        let Some(rec) = decode(body) else {
            return out;
        };
        match (&rec, out.header) {
            (Record::Header(h), None) => out.header = Some(*h),
            (Record::Header(_), Some(_)) | (_, None) => return out,
            _ => {
                if !on(rec) {
                    return out;
                }
            }
        }
        pos += used;
        out.valid_len = pos;
    }
}

/// Whether the bytes after the valid part could be one write cut short: all
/// zeros (what some file systems leave after a power cut), a frame that runs
/// past the end of the file, or a last frame that ends exactly at the end of
/// the file and fails its CRC (data blocks that never reached the disk). A bad
/// frame with more bytes behind it is damage, not a tear: a torn write is
/// always the end of the file.
///
/// A bit flip in the last few hundred bytes that changes a frame's length so
/// that it runs past the end looks the same as a torn write, and is treated as
/// one.
fn is_torn_tail(bytes: &[u8], valid_len: usize) -> bool {
    let rest = &bytes[valid_len..];
    if rest.is_empty() {
        return false;
    }
    if rest.iter().all(|b| *b == 0) {
        return true;
    }
    match take_frame(rest) {
        Ok(_) | Err(FrameStop::BadLength) => false,
        Err(FrameStop::Incomplete) => true,
        Err(FrameStop::BadCrc) => {
            let len = usize::from(u16::from_le_bytes([rest[0], rest[1]]));
            FRAME_OVERHEAD + len == rest.len()
        }
    }
}

/// The series definitions found in a segment, for resuming it.
struct Resume {
    defs: HashMap<usize, u32>,
    next_sidx: u32,
}

impl ReadingStore {
    /// Opens (or creates) the store under `state_dir`.
    ///
    /// Checks the fence first: the state directory must be a real directory
    /// of user `me` with no group or other bit; the store directory is made
    /// 0700 if missing; and the whole store tree must pass the daemon's
    /// [`check_state_tree`] (owner, mode, no links, no special files, no
    /// ACL). Then every segment is read once to rebuild the version counters
    /// and the latest readings. A torn tail on the newest segment is cut off
    /// and counted; any other damage is counted and left alone (see
    /// [`StoreStats`]).
    ///
    /// `now` names a new store (its id) when there is none on disk.
    ///
    /// # Errors
    ///
    /// [`StoreError`]: refused fence, unusable budgets, or a failed file
    /// operation. Nothing is written in the first two cases.
    pub fn open(
        state_dir: &Path,
        me: u32,
        cfg: StoreConfig,
        now: UtcNanos,
    ) -> Result<ReadingStore, StoreError> {
        if !cfg.valid() {
            return Err(StoreError::Config);
        }
        let m = fs::symlink_metadata(state_dir).map_err(|_| StoreError::StateDir)?;
        if !m.is_dir() || m.uid() != me || m.mode() & 0o077 != 0 {
            return Err(StoreError::StateDir);
        }
        let dir = state_dir.join(STORE_DIR);
        match fs::symlink_metadata(&dir) {
            Ok(m) => {
                if !m.is_dir() || m.uid() != me || m.mode() & 0o077 != 0 {
                    return Err(StoreError::StoreDir);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&dir)
                    .map_err(|_| StoreError::Io("create the store directory"))?;
                sync_dir(state_dir).map_err(|_| StoreError::Io("sync the state directory"))?;
            }
            Err(_) => return Err(StoreError::StoreDir),
        }
        check_state_tree(&dir, me).map_err(StoreError::Tree)?;

        let mut store = ReadingStore {
            dir,
            me,
            cfg,
            store_id: u64::from_le_bytes(now.as_unix_nanos().to_le_bytes()),
            segments: VecDeque::new(),
            active: None,
            series: Vec::new(),
            index: BTreeMap::new(),
            next_gseq: 1,
            stats: StoreStats::default(),
            dirty: false,
            last_sync_ns: None,
            needs_recovery: false,
        };
        store.load(now)?;
        Ok(store)
    }

    fn path_of(&self, first_gseq: u64) -> PathBuf {
        self.dir.join(segment_name(first_gseq))
    }

    fn series_index(&mut self, key: &SeriesKey) -> usize {
        if let Some(i) = self.index.get(key) {
            return *i;
        }
        let i = self.series.len();
        self.series.push(SeriesState {
            key: key.clone(),
            next_seq: 1,
            latest: None,
        });
        self.index.insert(key.clone(), i);
        i
    }

    /// Reads one segment's records into the in-memory state.
    fn absorb(&mut self, first_gseq: u64, bytes: &[u8]) -> (Seg, Scanned, Resume) {
        let mut seg = Seg::new(first_gseq, bytes.len() as u64);
        let mut by_sidx: HashMap<u32, usize> = HashMap::new();
        let mut resume = Resume {
            defs: HashMap::new(),
            next_sidx: 0,
        };
        let mut recovered = 0u64;
        let scanned = scan(bytes, |rec| match rec {
            Record::Series(d) => {
                if by_sidx.contains_key(&d.sidx) {
                    return false;
                }
                let i = self.series_index(&d.key);
                self.series[i].next_seq = self.series[i].next_seq.max(d.next_seq);
                by_sidx.insert(d.sidx, i);
                resume.defs.insert(i, d.sidx);
                resume.next_sidx = resume.next_sidx.max(d.sidx.saturating_add(1));
                true
            }
            Record::Data(d) => {
                let Some(i) = by_sidx.get(&d.sidx).copied() else {
                    return false;
                };
                seg.note(&d);
                recovered += 1;
                let s = &mut self.series[i];
                s.next_seq = s.next_seq.max(d.seq.saturating_add(1));
                if s.latest.as_ref().is_none_or(|l| d.seq >= l.version) {
                    s.latest = Some(Stored::from_rec(&d));
                }
                true
            }
            Record::Header(_) => false,
        });
        self.stats.recovered += recovered;
        seg.defs = resume.defs.keys().copied().collect();
        (seg, scanned, resume)
    }

    fn load(&mut self, now: UtcNanos) -> Result<(), StoreError> {
        let mut names: Vec<u64> = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(|_| StoreError::Io("list the store"))? {
            let entry = entry.map_err(|_| StoreError::Io("list the store"))?;
            match entry.file_name().to_str().and_then(parse_segment_name) {
                Some(g) => names.push(g),
                None => self.stats.foreign_files += 1,
            }
        }
        names.sort_unstable();
        let mut store_id = None;
        for (n, g) in names.iter().copied().enumerate() {
            let is_newest = n + 1 == names.len();
            let bytes = self.read_file(&self.path_of(g))?;
            let (mut seg, scanned, resume) = self.absorb(g, &bytes);
            if let Some(h) = scanned.header {
                store_id = Some(h.store_id);
            }
            self.next_gseq = self.next_gseq.max(g.saturating_add(seg.data));
            let rest = (bytes.len() - scanned.valid_len) as u64;
            let mut appendable = scanned.header.is_some();
            if !scanned.clean_end {
                if appendable && is_newest && is_torn_tail(&bytes, scanned.valid_len) {
                    self.cut_tail(g, scanned.valid_len)?;
                    self.stats.torn_tails += 1;
                    self.stats.torn_bytes += rest;
                    seg.bytes = scanned.valid_len as u64;
                } else {
                    self.stats.damaged_bytes += rest;
                    appendable = false;
                }
            }
            if is_newest && appendable {
                self.resume(g, resume)?;
            }
            self.segments.push_back(seg);
        }
        if let Some(id) = store_id {
            self.store_id = id;
        }
        self.enforce_budget(now);
        Ok(())
    }

    fn cut_tail(&self, first_gseq: u64, valid_len: usize) -> Result<(), StoreError> {
        let f = OpenOptions::new()
            .write(true)
            .custom_flags(nofollow())
            .open(self.path_of(first_gseq))
            .map_err(|_| StoreError::Io("open the newest segment to cut a torn tail"))?;
        f.set_len(valid_len as u64)
            .and_then(|()| f.sync_all())
            .map_err(|_| StoreError::Io("cut a torn tail"))
    }

    /// Makes a segment the one to append to.
    fn resume(&mut self, first_gseq: u64, r: Resume) -> Result<(), StoreError> {
        let file = OpenOptions::new()
            .append(true)
            .custom_flags(nofollow())
            .open(self.path_of(first_gseq))
            .map_err(|_| StoreError::Io("open the newest segment"))?;
        self.active = Some(Active {
            file,
            defs: r.defs,
            next_sidx: r.next_sidx,
        });
        Ok(())
    }

    /// Reads a store file whole, refusing one that is not a plain file of
    /// this user with no group or other bit (the fence, again, at every read).
    fn read_file(&self, path: &Path) -> Result<Vec<u8>, StoreError> {
        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(nofollow())
            .open(path)
            .map_err(|_| StoreError::Io("open a segment"))?;
        let m = f
            .metadata()
            .map_err(|_| StoreError::Io("look at a segment"))?;
        if !m.is_file() || m.uid() != self.me || m.mode() & 0o077 != 0 {
            return Err(StoreError::Tree(PathProblem::StateReachable));
        }
        let mut out = Vec::with_capacity(usize::try_from(m.len()).unwrap_or(0));
        f.read_to_end(&mut out)
            .map_err(|_| StoreError::Io("read a segment"))?;
        Ok(out)
    }

    /// The counters.
    #[must_use]
    pub fn stats(&self) -> StoreStats {
        let mut s = self.stats;
        s.segments = self.segments.len() as u64;
        s.bytes = self.segments.iter().map(|g| g.bytes).sum();
        s
    }

    /// The store's id (see [`Rows::store_id`]).
    #[must_use]
    pub const fn store_id(&self) -> u64 {
        self.store_id
    }

    /// Deletes the oldest closed segments while the byte budget is passed,
    /// and, if an age budget is set, those older than it. The newest segment
    /// is never deleted.
    ///
    /// Before a segment goes, every series whose only definition is in it is
    /// defined again in the newest segment, with its version counter, so a
    /// series keeps counting after all its old readings are gone.
    fn enforce_budget(&mut self, now: UtcNanos) {
        if self.active.is_none() {
            return;
        }
        while self.segments.len() >= 2 {
            let total: u64 = self.segments.iter().map(|s| s.bytes).sum();
            let aged = self.cfg.max_age.is_some_and(|a| {
                let limit = i64::try_from(a.as_nanos()).unwrap_or(i64::MAX);
                self.segments.front().is_some_and(|s| {
                    s.newest_recorded != i64::MIN
                        && now.as_unix_nanos().saturating_sub(s.newest_recorded) > limit
                })
            });
            if total <= self.cfg.max_bytes && !aged {
                break;
            }
            let Some(oldest) = self.segments.front() else {
                break;
            };
            let orphans: Vec<usize> = oldest
                .defs
                .iter()
                .filter(|i| !self.segments.iter().skip(1).any(|s| s.defs.contains(i)))
                .copied()
                .collect();
            if !orphans.is_empty() && self.carry_forward(&orphans).is_err() {
                self.stats.write_failures += 1;
                self.active = None;
                self.needs_recovery = true;
                break;
            }
            let Some(oldest) = self.segments.front() else {
                break;
            };
            if fs::remove_file(self.path_of(oldest.first_gseq)).is_err() {
                self.stats.write_failures += 1;
                break;
            }
            if sync_dir(&self.dir).is_err() {
                self.stats.sync_failures += 1;
            }
            self.segments.pop_front();
            self.stats.rolled_segments += 1;
        }
    }

    /// Defines `idxs` again in the newest segment.
    fn carry_forward(&mut self, idxs: &[usize]) -> Result<(), StoreError> {
        let Some(active) = self.active.as_mut() else {
            return Err(StoreError::Io("find the segment"));
        };
        let mut buf = Vec::with_capacity(idxs.len() * 160);
        let mut sidx = active.next_sidx;
        for i in idxs {
            let s = &self.series[*i];
            push_frame(
                &mut buf,
                &encode_series(&SeriesDef {
                    sidx,
                    next_seq: s.next_seq,
                    key: s.key.clone(),
                }),
            );
            sidx = sidx.saturating_add(1);
        }
        active
            .file
            .write_all(&buf)
            .map_err(|_| StoreError::Io("carry series definitions forward"))?;
        let mut sidx = active.next_sidx;
        for i in idxs {
            active.defs.insert(*i, sidx);
            sidx = sidx.saturating_add(1);
        }
        active.next_sidx = sidx;
        if let Some(back) = self.segments.back_mut() {
            back.bytes += buf.len() as u64;
            back.defs.extend(idxs.iter().copied());
        }
        self.dirty = true;
        Ok(())
    }

    /// Makes a new segment and writes its header.
    fn start_segment(&mut self, now: UtcNanos) -> Result<(), StoreError> {
        let g = self
            .next_gseq
            .max(self.segments.back().map_or(1, |s| s.first_gseq + 1));
        let mut buf = Vec::new();
        push_frame(
            &mut buf,
            &encode_header(&Header {
                store_id: self.store_id,
                first_gseq: g,
                created_ns: now.as_unix_nanos(),
            }),
        );
        let mut file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nofollow())
            .open(self.path_of(g))
            .map_err(|_| StoreError::Io("create a segment"))?;
        if file.write_all(&buf).and_then(|()| file.sync_all()).is_err() {
            // A segment with no good header would block this name for ever.
            drop(file);
            let _ = fs::remove_file(self.path_of(g));
            return Err(StoreError::Io("write a segment header"));
        }
        sync_dir(&self.dir).map_err(|_| StoreError::Io("sync the store directory"))?;
        self.next_gseq = g;
        self.segments.push_back(Seg::new(g, buf.len() as u64));
        self.active = Some(Active {
            file,
            defs: HashMap::new(),
            next_sidx: 0,
        });
        self.enforce_budget(now);
        Ok(())
    }

    fn seal(&mut self) {
        if let Some(a) = self.active.take() {
            if a.file.sync_all().is_err() {
                self.stats.sync_failures += 1;
            }
            self.dirty = false;
        }
    }

    /// After a failed write: look at the newest segment again, cut a torn
    /// tail, and carry on appending to it (or to a new one).
    fn recover(&mut self, now: UtcNanos) -> Result<(), StoreError> {
        self.active = None;
        self.needs_recovery = false;
        let Some(g) = self.segments.back().map(|s| s.first_gseq) else {
            return Ok(());
        };
        let bytes = self.read_file(&self.path_of(g))?;
        let mut resume = Resume {
            defs: HashMap::new(),
            next_sidx: 0,
        };
        let scanned = scan(&bytes, |rec| {
            if let Record::Series(d) = rec {
                resume.next_sidx = resume.next_sidx.max(d.sidx.saturating_add(1));
                if let Some(i) = self.index.get(&d.key) {
                    resume.defs.insert(*i, d.sidx);
                }
            }
            true
        });
        let rest = (bytes.len() - scanned.valid_len) as u64;
        if scanned.header.is_none() {
            self.stats.damaged_bytes += rest;
            return self.start_segment(now);
        }
        if !scanned.clean_end {
            if !is_torn_tail(&bytes, scanned.valid_len) {
                self.stats.damaged_bytes += rest;
                return self.start_segment(now);
            }
            self.cut_tail(g, scanned.valid_len)?;
            self.stats.torn_tails += 1;
            self.stats.torn_bytes += rest;
            if let Some(s) = self.segments.back_mut() {
                s.bytes = scanned.valid_len as u64;
            }
        }
        self.resume(g, resume)
    }

    /// Appends one reading.
    ///
    /// A failure is counted and returned and never panics; the next call
    /// looks at the newest segment again, cuts whatever torn bytes the failure
    /// left, and tries afresh. The in-memory versions move only after a
    /// successful write, so a version is never skipped or reused by a
    /// failure.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the segment could not be written.
    pub fn record(&mut self, e: &Entry<'_>) -> Result<(), StoreError> {
        let r = self.record_inner(e);
        if r.is_err() {
            self.stats.write_failures += 1;
            self.active = None;
            self.needs_recovery = true;
        }
        r
    }

    fn record_inner(&mut self, e: &Entry<'_>) -> Result<(), StoreError> {
        let key = SeriesKey {
            instrument: e.instrument.clone(),
            source: e.reading.source_id().clone(),
            quantity: e.reading.quantity().clone(),
            unit: e.reading.unit().cloned(),
        };
        let i = self.series_index(&key);
        if self.needs_recovery {
            self.recover(e.now)?;
        }
        let mut rolled = false;
        loop {
            if self.active.is_none() {
                self.start_segment(e.now)?;
            }
            let seq = self.series[i].next_seq;
            let rec = |sidx| DataRec {
                sidx,
                seq,
                recorded_at: e.now,
                received_at: e.reading.received_at(),
                identity: e.identity,
                trust: e.reading.trust(),
                freshness: e.freshness,
                time_quality: TimeQuality::of(e.reading.timestamp_quality()),
                value: e.reading.value().clone(),
            };
            let Some(active) = self.active.as_mut() else {
                return Err(StoreError::Io("find the segment"));
            };
            let (sidx, new_def) = match active.defs.get(&i) {
                Some(s) => (*s, false),
                None => (active.next_sidx, true),
            };
            let mut buf = Vec::with_capacity(2 * MAX_FRAME);
            if new_def {
                push_frame(
                    &mut buf,
                    &encode_series(&SeriesDef {
                        sidx,
                        next_seq: seq,
                        key: key.clone(),
                    }),
                );
            }
            push_frame(&mut buf, &encode_data(&rec(sidx)));
            let seg_bytes = self.segments.back().map_or(0, |s| s.bytes);
            let has_data = self.segments.back().is_some_and(|s| s.data > 0);
            if !rolled && has_data && seg_bytes + buf.len() as u64 > self.cfg.segment_bytes {
                self.seal();
                rolled = true;
                continue;
            }
            active
                .file
                .write_all(&buf)
                .map_err(|_| StoreError::Io("append a reading"))?;
            if new_def {
                active.defs.insert(i, sidx);
                active.next_sidx = sidx.saturating_add(1);
            }
            let stored = rec(sidx);
            if let Some(s) = self.segments.back_mut() {
                s.bytes += buf.len() as u64;
                s.note(&stored);
                if new_def {
                    s.defs.insert(i);
                }
            }
            let st = &mut self.series[i];
            st.next_seq = seq.saturating_add(1);
            st.latest = Some(Stored::from_rec(&stored));
            self.next_gseq = self.next_gseq.saturating_add(1);
            self.stats.appended += 1;
            self.dirty = true;
            self.sync_if_due(e.now);
            return Ok(());
        }
    }

    fn sync_if_due(&mut self, now: UtcNanos) {
        if !self.dirty {
            return;
        }
        let every = i64::try_from(self.cfg.sync_every.as_nanos()).unwrap_or(i64::MAX);
        let due = match self.last_sync_ns {
            None => true,
            Some(last) => {
                let d = now.as_unix_nanos().saturating_sub(last);
                d >= every || d < 0
            }
        };
        if !due {
            return;
        }
        self.last_sync_ns = Some(now.as_unix_nanos());
        if let Some(a) = &self.active {
            if a.file.sync_data().is_err() {
                self.stats.sync_failures += 1;
                self.needs_recovery = true;
            } else {
                self.dirty = false;
            }
        }
    }

    /// Housekeeping for the bench thread's idle moments: syncs what is due
    /// and applies the age budget.
    pub fn maintain(&mut self, now: UtcNanos) {
        self.sync_if_due(now);
        if self.cfg.max_age.is_some() {
            self.enforce_budget(now);
        }
    }

    /// Every series the store knows, with its version and newest reading.
    #[must_use]
    pub fn series(&self) -> Vec<SeriesInfo> {
        self.index
            .values()
            .map(|i| {
                let s = &self.series[*i];
                SeriesInfo {
                    key: s.key.clone(),
                    version: s.next_seq - 1,
                    latest: s.latest.clone(),
                }
            })
            .collect()
    }

    /// The newest reading of every series that has one.
    #[must_use]
    pub fn latest(&self) -> Vec<(SeriesKey, Stored)> {
        self.index
            .values()
            .filter_map(|i| {
                let s = &self.series[*i];
                s.latest.clone().map(|l| (s.key.clone(), l))
            })
            .collect()
    }

    /// The newest reading of one series.
    #[must_use]
    pub fn latest_of(&self, key: &SeriesKey) -> Option<Stored> {
        self.index
            .get(key)
            .and_then(|i| self.series[*i].latest.clone())
    }

    fn version_of(&self, key: &SeriesKey, as_of: Option<u64>) -> u64 {
        let cur = self
            .index
            .get(key)
            .map_or(0, |i| self.series[*i].next_seq - 1);
        as_of.map_or(cur, |n| n.min(cur))
    }

    /// Walks the matching readings of one series in version order until `f`
    /// returns false. Returns the bytes that could not be read.
    fn walk(
        &self,
        key: &SeriesKey,
        window: (i64, i64),
        versions: (Option<u64>, Option<u64>),
        f: &mut dyn FnMut(&DataRec) -> bool,
    ) -> Result<u64, StoreError> {
        let (from, to) = window;
        let (as_of, after) = versions;
        let mut unreadable = 0u64;
        for seg in &self.segments {
            if seg.data == 0 || seg.max_recv < from || seg.min_recv >= to {
                continue;
            }
            let bytes = self.read_file(&self.path_of(seg.first_gseq))?;
            let mut wanted: HashMap<u32, bool> = HashMap::new();
            let mut stopped = false;
            let scanned = scan(&bytes, |rec| match rec {
                Record::Series(d) => {
                    wanted.insert(d.sidx, d.key == *key);
                    true
                }
                Record::Data(d) => {
                    if wanted.get(&d.sidx) != Some(&true) {
                        return true;
                    }
                    let t = d.received_at.as_unix_nanos();
                    if t < from
                        || t >= to
                        || as_of.is_some_and(|n| d.seq > n)
                        || after.is_some_and(|n| d.seq <= n)
                    {
                        return true;
                    }
                    if f(&d) {
                        true
                    } else {
                        stopped = true;
                        false
                    }
                }
                Record::Header(_) => false,
            });
            if stopped {
                return Ok(unreadable);
            }
            if !scanned.clean_end {
                unreadable += (bytes.len() - scanned.valid_len) as u64;
            }
        }
        Ok(unreadable)
    }

    /// The readings of one series in a time range, in version order.
    ///
    /// # Errors
    ///
    /// [`StoreError::BadQuery`] for an empty or inverted range;
    /// [`StoreError::Tree`] or [`StoreError::Io`] when a segment cannot be
    /// read.
    pub fn range(&self, q: &RangeQuery) -> Result<Rows, StoreError> {
        let window = (q.from.as_unix_nanos(), q.to.as_unix_nanos());
        if window.0 >= window.1 {
            return Err(StoreError::BadQuery("the range is empty"));
        }
        let limit = q.limit.clamp(1, MAX_ROWS);
        let mut rows: Vec<Stored> = Vec::new();
        let mut truncated = false;
        let unreadable = self.walk(
            &q.series,
            window,
            (q.as_of_version, q.after_version),
            &mut |d| {
                if rows.len() == limit {
                    truncated = true;
                    return false;
                }
                rows.push(Stored::from_rec(d));
                true
            },
        )?;
        let next_after = if truncated {
            rows.last().map(|r| r.version)
        } else {
            None
        };
        Ok(Rows {
            store_id: self.store_id,
            version: self.version_of(&q.series, q.as_of_version),
            rows,
            truncated,
            next_after,
            unreadable_bytes: unreadable,
        })
    }

    /// One series in a time range, reduced to buckets of fixed width (count,
    /// first, last, min, max, mean), for a chart.
    ///
    /// # Errors
    ///
    /// [`StoreError::BadQuery`] for an empty range, a bucket of no width or
    /// more than [`MAX_BUCKETS`] buckets; otherwise as [`ReadingStore::range`].
    pub fn downsample(&self, q: &DownsampleQuery) -> Result<Buckets, StoreError> {
        let window = (q.from.as_unix_nanos(), q.to.as_unix_nanos());
        let from = window.0;
        if window.0 >= window.1 {
            return Err(StoreError::BadQuery("the range is empty"));
        }
        if q.bucket_ns <= 0 {
            return Err(StoreError::BadQuery("the bucket has no width"));
        }
        let span = i128::from(window.1) - i128::from(from);
        let width = i128::from(q.bucket_ns);
        if (span + width - 1) / width > MAX_BUCKETS as i128 {
            return Err(StoreError::BadQuery("too many buckets"));
        }
        struct Acc {
            count: u64,
            sum: f64,
            first: (u64, DecimalValue),
            last: (u64, DecimalValue),
            min: (f64, DecimalValue),
            max: (f64, DecimalValue),
        }
        let mut acc: BTreeMap<i128, Acc> = BTreeMap::new();
        let unreadable = self.walk(&q.series, window, (q.as_of_version, None), &mut |d| {
            let idx = (i128::from(d.received_at.as_unix_nanos()) - i128::from(from)) / width;
            let x = d.value.as_f64();
            match acc.get_mut(&idx) {
                None => {
                    acc.insert(
                        idx,
                        Acc {
                            count: 1,
                            sum: x,
                            first: (d.seq, d.value.clone()),
                            last: (d.seq, d.value.clone()),
                            min: (x, d.value.clone()),
                            max: (x, d.value.clone()),
                        },
                    );
                }
                Some(a) => {
                    a.count += 1;
                    a.sum += x;
                    if d.seq < a.first.0 {
                        a.first = (d.seq, d.value.clone());
                    }
                    if d.seq >= a.last.0 {
                        a.last = (d.seq, d.value.clone());
                    }
                    if x < a.min.0 {
                        a.min = (x, d.value.clone());
                    }
                    if x > a.max.0 {
                        a.max = (x, d.value.clone());
                    }
                }
            }
            true
        })?;
        let buckets = acc
            .into_iter()
            .map(|(idx, a)| Bucket {
                start: UtcNanos::from_unix_nanos(
                    i64::try_from(i128::from(from) + idx * width).unwrap_or(i64::MAX),
                ),
                count: a.count,
                versions: (a.first.0.min(a.last.0), a.first.0.max(a.last.0)),
                first: a.first.1,
                last: a.last.1,
                min: a.min.1,
                max: a.max.1,
                mean: a.sum / a.count as f64,
            })
            .collect();
        Ok(Buckets {
            store_id: self.store_id,
            version: self.version_of(&q.series, q.as_of_version),
            buckets,
            unreadable_bytes: unreadable,
        })
    }

    /// Syncs the active segment now, for an orderly stop.
    pub fn flush(&mut self) {
        if self.dirty {
            if let Some(a) = &self.active {
                if a.file.sync_all().is_err() {
                    self.stats.sync_failures += 1;
                }
            }
            self.dirty = false;
        }
    }
}

/// The version of every series in the store under `state_dir`, read without
/// opening the store: it takes no lock, writes nothing, cuts no torn tail and
/// creates nothing, so it is safe while a daemon is appending. A frame still
/// being written ends the scan of its segment. For tests that wait on a live
/// daemon.
///
/// # Errors
///
/// [`StoreError::Io`] or [`StoreError::Tree`] when a segment cannot be read.
pub fn peek_versions(state_dir: &Path, me: u32) -> Result<BTreeMap<SeriesKey, u64>, StoreError> {
    let dir = state_dir.join(STORE_DIR);
    let mut out: BTreeMap<SeriesKey, u64> = BTreeMap::new();
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(_) => return Err(StoreError::Io("list the store")),
    };
    for entry in rd {
        let entry = entry.map_err(|_| StoreError::Io("list the store"))?;
        if entry
            .file_name()
            .to_str()
            .and_then(parse_segment_name)
            .is_none()
        {
            continue;
        }
        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(nofollow())
            .open(entry.path())
            .map_err(|_| StoreError::Io("open a segment"))?;
        let m = f
            .metadata()
            .map_err(|_| StoreError::Io("look at a segment"))?;
        if !m.is_file() || m.uid() != me || m.mode() & 0o077 != 0 {
            return Err(StoreError::Tree(PathProblem::StateReachable));
        }
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes)
            .map_err(|_| StoreError::Io("read a segment"))?;
        let mut keys: HashMap<u32, SeriesKey> = HashMap::new();
        scan(&bytes, |rec| {
            match rec {
                Record::Series(d) => {
                    let v = out.entry(d.key.clone()).or_insert(0);
                    *v = (*v).max(d.next_seq.saturating_sub(1));
                    keys.insert(d.sidx, d.key);
                }
                Record::Data(d) => {
                    if let Some(k) = keys.get(&d.sidx) {
                        let v = out.entry(k.clone()).or_insert(0);
                        *v = (*v).max(d.seq);
                    }
                }
                Record::Header(_) => {}
            }
            true
        });
    }
    Ok(out)
}

impl Drop for ReadingStore {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests;
