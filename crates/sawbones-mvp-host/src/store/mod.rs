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

pub(crate) mod decimal;
pub(crate) mod format;
mod recorder;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;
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
/// With a sync thread, a rollover waits for the sync thread to cover what it
/// depends on; once the store is this many segments over its byte budget the
/// sync is made on the calling thread instead, so the budget holds.
const BACKSTOP_SEGMENTS: u64 = 2;
/// Syncs that fail one after another (none succeeding between) before the
/// store refuses to append, so disk use cannot grow without bound while
/// nothing can be made durable or rolled away (#386).
const MAX_SYNC_FAILURES: u64 = 8;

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
    /// A series has used every version it can have; the store refuses to
    /// record another reading of it rather than repeat one.
    #[error("a series has no versions left")]
    SeriesFull,
    /// Syncs have failed [`MAX_SYNC_FAILURES`] times running, so nothing is
    /// durable and nothing can be rolled away: the store refuses to append
    /// until a sync succeeds, instead of growing the disk (#386).
    #[error("syncs keep failing; the store is not taking new readings")]
    SyncStalled,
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
    /// Appends refused with [`StoreError::SyncStalled`] (#386).
    pub refused_appends: u64,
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
    /// The lowest version of this series still in the store (0 when it has
    /// no reading kept). Versions below it have rolled away.
    pub oldest_version: u64,
    /// `after_version` was given and versions between it and
    /// `oldest_version` rolled away between the two calls: the rows skip
    /// them, and this says so.
    pub gap: bool,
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
    /// The arithmetic mean, for drawing: a running mean in doubles, so
    /// approximate, and `None` if it is not finite. A tool formats it to the
    /// instrument's resolution before showing it.
    pub mean: Option<f64>,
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

/// A record of one series is marked in the index every this many records, so
/// a read after a given version can start near it.
const MARK_EVERY: u64 = 128;

struct SeriesState {
    key: SeriesKey,
    /// The version the next reading gets.
    next_seq: u64,
    /// The newest reading, durable or not.
    latest: Option<Stored>,
    /// The highest version known to be on disk (synced): the only versions
    /// the read API shows.
    durable_seq: u64,
    /// The newest reading at `durable_seq`.
    durable_latest: Option<Stored>,
    /// Recorded since the last sync.
    dirty: bool,
}

/// What a segment holds of one series, kept in memory so a read can skip the
/// segment, and start inside it, without reading it.
struct SegSeries {
    /// The segment-local index the series has in this segment.
    sidx: u32,
    /// Where the series' definition in this segment ends (at most): once the
    /// segment is synced this far, the definition, and with it the series'
    /// version counter, is on disk.
    def_end: u64,
    count: u64,
    first_ver: u64,
    last_ver: u64,
    min_t: i64,
    max_t: i64,
    /// Offset of the first data frame of the series (a frame boundary).
    first_off: u64,
    /// (version, frame offset) of every [`MARK_EVERY`]th record.
    marks: Vec<(u64, u64)>,
}

impl SegSeries {
    fn new(sidx: u32, def_end: u64) -> Self {
        SegSeries {
            sidx,
            def_end,
            count: 0,
            first_ver: u64::MAX,
            last_ver: 0,
            min_t: i64::MAX,
            max_t: i64::MIN,
            first_off: u64::MAX,
            marks: Vec::new(),
        }
    }

    fn note(&mut self, d: &DataRec, off: u64) {
        if self.count == 0 {
            self.first_off = off;
        }
        if self.count.is_multiple_of(MARK_EVERY) {
            self.marks.push((d.seq, off));
        }
        self.count += 1;
        self.first_ver = self.first_ver.min(d.seq);
        self.last_ver = self.last_ver.max(d.seq);
        self.min_t = self.min_t.min(d.received_at.as_unix_nanos());
        self.max_t = self.max_t.max(d.received_at.as_unix_nanos());
    }

    /// The offset to start reading at for readings after version `after`.
    fn start_after(&self, after: Option<u64>) -> u64 {
        let Some(a) = after else {
            return self.first_off;
        };
        let want = a.saturating_add(1);
        match self.marks.partition_point(|m| m.0 <= want) {
            0 => self.first_off,
            n => self.marks[n - 1].1,
        }
    }
}

/// What the store knows about one segment file without reading it.
struct Seg {
    first_gseq: u64,
    /// The file's length, damage included (what the byte budget counts).
    bytes: u64,
    /// The length that reads and records may use: the frames that checked out.
    valid_len: u64,
    /// How many bytes of the file a successful sync is known to have covered.
    /// Set only from a sync that returned success, never from a guess.
    synced_len: u64,
    /// The file's directory entry is known to be on disk (a directory sync
    /// that succeeded after it was made).
    entry_durable: bool,
    data: u64,
    min_recv: i64,
    max_recv: i64,
    newest_recorded: i64,
    /// By series index: what this segment holds of it. A series with an
    /// entry here is defined in the segment.
    series: HashMap<usize, SegSeries>,
}

impl Seg {
    fn new(first_gseq: u64, bytes: u64) -> Self {
        Seg {
            first_gseq,
            bytes,
            valid_len: bytes,
            synced_len: 0,
            entry_durable: false,
            data: 0,
            min_recv: i64::MAX,
            max_recv: i64::MIN,
            newest_recorded: i64::MIN,
            series: HashMap::new(),
        }
    }

    fn note(&mut self, i: usize, d: &DataRec, off: u64) {
        self.data += 1;
        self.min_recv = self.min_recv.min(d.received_at.as_unix_nanos());
        self.max_recv = self.max_recv.max(d.received_at.as_unix_nanos());
        self.newest_recorded = self.newest_recorded.max(d.recorded_at.as_unix_nanos());
        if let Some(s) = self.series.get_mut(&i) {
            s.note(d, off);
        }
    }
}

/// The segment being appended to: its file and the series definitions it
/// already holds (series index to the segment's local index).
struct Active {
    file: File,
    defs: HashMap<usize, u32>,
    next_sidx: u32,
}

/// What the sync thread is asked to make durable.
struct SyncJob {
    /// A duplicate of the active segment's descriptor, and its path.
    file: Option<(File, PathBuf)>,
    /// Closed segments not yet known to be synced.
    paths: Vec<PathBuf>,
    /// The store directory, when an entry in it is not yet synced.
    dir: Option<PathBuf>,
    /// Report a failure whatever happens (tests).
    force_fail: bool,
}

/// The sync thread and its two channels: at most one job is ever in flight.
struct Background {
    jobs: Option<SyncSender<SyncJob>>,
    done: Receiver<bool>,
    handle: Option<JoinHandle<()>>,
}

/// A job sent and not yet answered, with what to do with the answer.
struct InFlight {
    /// By series: the version and newest reading the job covers.
    marks: Vec<(usize, u64, Option<Stored>)>,
    /// The active segment and its length when the job was sent.
    active: Option<(u64, u64)>,
    /// Closed segments, each with its length when the job was sent.
    paths: Vec<(u64, u64)>,
    /// The directory is synced, covering the entries of every segment up to
    /// this one.
    dir: Option<u64>,
}

/// Test hook run just before the oldest segment is unlinked.
#[cfg(test)]
type UnlinkHook = Box<dyn FnMut(&ReadingStore)>;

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
    /// Series with a reading not yet synced.
    dirty: Vec<usize>,
    next_gseq: u64,
    stats: StoreStats,
    /// A write or sync failed: the newest segment may end in a torn record.
    needs_recovery: bool,
    last_sync_ns: Option<i64>,
    /// The store directory has an entry (a new segment) whose sync failed.
    dir_dirty: bool,
    /// Segments (by first record number) that are not the active file and are
    /// not yet known to be synced: nothing is shown as durable until they are.
    unsynced: Vec<u64>,
    /// Failed syncs since the last that succeeded (#386).
    sync_fail_streak: u64,
    /// The thread that syncs, when the store runs with one (see
    /// [`ReadingStore::start_background_sync`]).
    bg: Option<Background>,
    in_flight: Option<InFlight>,
    #[cfg(test)]
    bg_fail: u32,
    #[cfg(test)]
    fail_dir_syncs: u32,
    #[cfg(test)]
    fail_writes: u32,
    #[cfg(test)]
    fail_active_syncs: u32,
    /// Write only this many bytes of the next append, then fail.
    #[cfg(test)]
    fail_write_keep: Option<usize>,
    #[cfg(test)]
    before_unlink: Option<UnlinkHook>,
    /// Unlinks with a sync thread for which no sync was made on the calling
    /// thread in that call: covered by the thread's own jobs.
    #[cfg(test)]
    unlinks_by_jobs: u32,
}

impl std::fmt::Debug for ReadingStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadingStore")
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn nofollow() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
}
#[cfg(not(target_os = "linux"))]
pub(crate) fn nofollow() -> i32 {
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
    #[cfg(test)]
    let names = durable_log::list(dir);
    File::open(dir)?.sync_all()?;
    #[cfg(test)]
    durable_log::dir_synced(dir, names);
    Ok(())
}

/// `fdatasync` of a segment's open file. `path` names it for the tests' log
/// of what is really on disk.
fn sync_file_data(f: &File, path: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    let len = f.metadata()?.len();
    f.sync_data()?;
    #[cfg(test)]
    durable_log::file_synced(path, len);
    let _ = path;
    Ok(())
}

/// Tests only: a log, per watched store directory, of what successful syncs
/// have put on disk (each file's length before the sync, and the names in the
/// directory before a directory sync). It is written by the syncs themselves,
/// on whichever thread made them, and never read by the store: a test builds
/// from it the disk a power cut would leave, independently of what the store
/// believes.
#[cfg(test)]
pub(crate) mod durable_log {
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// What is known to be on disk in one directory.
    #[derive(Debug, Clone, Default)]
    pub(crate) struct View {
        /// By file name: the most bytes a sync covered.
        pub(crate) files: HashMap<String, u64>,
        /// Names whose directory entry a directory sync covered.
        pub(crate) entries: HashSet<String>,
    }

    static LOG: Mutex<Option<HashMap<PathBuf, View>>> = Mutex::new(None);

    fn with<T>(f: impl FnOnce(&mut HashMap<PathBuf, View>) -> T) -> T {
        let mut g = LOG
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(g.get_or_insert_with(HashMap::new))
    }

    /// Starts logging the syncs of files in `dir`.
    pub(crate) fn watch(dir: &Path) {
        with(|m| m.insert(dir.to_path_buf(), View::default()));
    }

    /// What has been logged for `dir`.
    pub(crate) fn view(dir: &Path) -> View {
        with(|m| m.get(dir).cloned().unwrap_or_default())
    }

    pub(super) fn list(dir: &Path) -> Option<Vec<String>> {
        if !with(|m| m.contains_key(dir)) {
            return None;
        }
        let names = std::fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .collect();
        Some(names)
    }

    pub(super) fn dir_synced(dir: &Path, names: Option<Vec<String>>) {
        let Some(names) = names else {
            return;
        };
        with(|m| {
            if let Some(v) = m.get_mut(dir) {
                v.entries.extend(names);
            }
        });
    }

    pub(super) fn file_synced(path: &Path, len: u64) {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let Some(name) = name.to_str() else {
            return;
        };
        with(|m| {
            if let Some(v) = m.get_mut(dir) {
                let e = v.files.entry(name.to_owned()).or_insert(0);
                *e = (*e).max(len);
            }
        });
    }
}

#[cfg(test)]
thread_local! {
    /// Test hooks for the file syncs made by path: how many failures to
    /// inject, and how many syncs were made.
    static FAIL_PATH_SYNCS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static PATH_SYNCS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Syncs a segment file that has no open handle of ours. A file that is gone
/// is an error here, never a success: the caller decides whether the segment
/// was rolled away by the store (nothing left to sync) or removed from outside
/// (not durable) (#386).
fn sync_path(path: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    {
        PATH_SYNCS.with(|c| c.set(c.get() + 1));
        if FAIL_PATH_SYNCS.with(|c| {
            let n = c.get();
            c.set(n.saturating_sub(1));
            n > 0
        }) {
            return Err(std::io::Error::other("injected file sync failure"));
        }
    }
    match OpenOptions::new()
        .read(true)
        .custom_flags(nofollow())
        .open(path)
    {
        Ok(f) => {
            #[cfg(test)]
            let len = f.metadata()?.len();
            f.sync_all()?;
            #[cfg(test)]
            durable_log::file_synced(path, len);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// What reading one segment found.
struct Scanned {
    header: Option<Header>,
    valid_len: usize,
    clean_end: bool,
}

/// Walks the frames of `bytes`, calling `on` with each good record's offset
/// and the record, after the header; `on` returns false to stop (a record
/// that makes no sense). Stops at the first frame that is not good.
fn scan(bytes: &[u8], mut on: impl FnMut(u64, Record) -> bool) -> Scanned {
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
                if !on(pos as u64, rec) {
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

/// The checks `open` makes on the state directory and the store directory.
/// With `create` the store directory is made if it is missing; without it a
/// missing store directory is `Ok(None)`.
fn check_fence(state_dir: &Path, me: u32, create: bool) -> Result<Option<PathBuf>, StoreError> {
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
            if !create {
                return Ok(None);
            }
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|_| StoreError::Io("create the store directory"))?;
            sync_dir(state_dir).map_err(|_| StoreError::Io("sync the state directory"))?;
        }
        Err(_) => return Err(StoreError::StoreDir),
    }
    check_state_tree(&dir, me).map_err(StoreError::Tree)?;
    Ok(Some(dir))
}

impl ReadingStore {
    /// Opens (or creates) the store under `state_dir`.
    ///
    /// Checks the fence first: the state directory must be a real directory
    /// of user `me` with no group or other bit; the store directory is made
    /// 0700 if missing; and the whole store tree must pass the daemon's
    /// [`check_state_tree`] (owner, mode, no links, no special files, no
    /// ACL). Then every segment is read once to rebuild the version counters,
    /// the index and the latest readings, and the newest segment is synced so
    /// that what is served is on disk. A torn tail on the newest segment is
    /// cut off and counted; any other damage is counted and left alone (see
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
        let dir = check_fence(state_dir, me, true)?.ok_or(StoreError::StoreDir)?;
        let mut store = ReadingStore {
            dir,
            me,
            cfg,
            store_id: u64::from_le_bytes(now.as_unix_nanos().to_le_bytes()),
            segments: VecDeque::new(),
            active: None,
            series: Vec::new(),
            index: BTreeMap::new(),
            dirty: Vec::new(),
            next_gseq: 1,
            stats: StoreStats::default(),
            needs_recovery: false,
            last_sync_ns: None,
            dir_dirty: false,
            unsynced: Vec::new(),
            sync_fail_streak: 0,
            bg: None,
            in_flight: None,
            #[cfg(test)]
            bg_fail: 0,
            #[cfg(test)]
            fail_dir_syncs: 0,
            #[cfg(test)]
            fail_writes: 0,
            #[cfg(test)]
            fail_active_syncs: 0,
            #[cfg(test)]
            fail_write_keep: None,
            #[cfg(test)]
            before_unlink: None,
            #[cfg(test)]
            unlinks_by_jobs: 0,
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
            durable_seq: 0,
            durable_latest: None,
            dirty: false,
        });
        self.index.insert(key.clone(), i);
        i
    }

    fn mark_dirty(&mut self, i: usize) {
        if !self.series[i].dirty {
            self.series[i].dirty = true;
            self.dirty.push(i);
        }
    }

    /// Counts a failed sync, in the total and in the run that stalls appends.
    fn sync_failed(&mut self) {
        self.stats.sync_failures += 1;
        self.sync_fail_streak = self.sync_fail_streak.saturating_add(1);
    }

    /// Everything recorded so far is on disk: show it.
    fn mark_durable(&mut self) {
        self.sync_fail_streak = 0;
        for i in std::mem::take(&mut self.dirty) {
            let s = &mut self.series[i];
            s.dirty = false;
            s.durable_seq = s.next_seq.saturating_sub(1);
            s.durable_latest = s.latest.clone();
        }
    }

    /// Syncs the store directory entry of new segments (if that failed
    /// before), every older segment not yet known to be synced and the active
    /// segment, and only then lets what was recorded be read. Returns whether
    /// everything is on disk.
    ///
    /// Nothing is marked durable without a sync that covered it: after a
    /// failed write or sync the file must be recovered first (the caller's
    /// job, with the clock), so this refuses while recovery is pending.
    fn sync_active(&mut self) -> bool {
        self.wait_sync();
        if self.dir_dirty {
            if self.sync_store_dir().is_err() {
                self.sync_failed();
                return false;
            }
            self.dir_dirty = false;
            for seg in &mut self.segments {
                seg.entry_durable = true;
            }
        }
        if !self.unsynced.is_empty() {
            let mut left = Vec::new();
            for g in std::mem::take(&mut self.unsynced) {
                let len = self.seg(g).map_or(0, |s| s.valid_len);
                match sync_path(&self.path_of(g)) {
                    Ok(()) => self.note_synced(g, len),
                    // Rolled away by the store: nothing left to sync.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound && self.seg(g).is_none() => {
                    }
                    // Still ours but gone: not durable, never credited.
                    Err(_) => left.push(g),
                }
            }
            if !left.is_empty() {
                self.unsynced = left;
                self.sync_failed();
                return false;
            }
        }
        if self.needs_recovery {
            return false;
        }
        #[cfg(test)]
        let injected = self.fail_active_syncs > 0 && {
            self.fail_active_syncs -= 1;
            true
        };
        #[cfg(not(test))]
        let injected = false;
        let Some(a) = self.active.as_ref() else {
            // No file to append to and nothing pending: what is known was
            // found on disk and synced by path above.
            self.mark_durable();
            return true;
        };
        let (g, len) = self
            .segments
            .back()
            .map_or((0, 0), |s| (s.first_gseq, s.valid_len));
        if injected || sync_file_data(&a.file, &self.path_of(g)).is_err() {
            self.sync_failed();
            self.needs_recovery = true;
            return false;
        }
        self.note_synced(g, len);
        self.mark_durable();
        true
    }

    fn seg(&self, first_gseq: u64) -> Option<&Seg> {
        self.segments.iter().find(|s| s.first_gseq == first_gseq)
    }

    /// A sync that returned success covered segment `g` up to `len`.
    fn note_synced(&mut self, g: u64, len: u64) {
        if let Some(s) = self.segments.iter_mut().find(|s| s.first_gseq == g) {
            s.synced_len = s.synced_len.max(len.min(s.valid_len));
        }
    }

    /// How far the newest segment is known to be synced.
    fn back_synced(&self) -> (u64, u64) {
        self.segments
            .back()
            .map_or((0, 0), |s| (s.synced_len, s.valid_len))
    }

    /// Starts the thread that syncs, so that the bench thread never waits
    /// for the disk: what is due is handed to it (one job at a time, a
    /// bounded queue of one), and a reading is shown only after the job that
    /// holds it has finished. Without it every sync is made on the calling
    /// thread. Opening, flushing, recovering from a failure and dropping the
    /// store still wait for the disk.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the thread cannot be started; the store keeps
    /// syncing on the calling thread.
    pub fn start_background_sync(&mut self) -> Result<(), StoreError> {
        self.spawn_sync_thread(None, Duration::ZERO)
    }

    /// `gate` (tests) holds each job until it is set; `delay` (tests) is
    /// added to each job, standing in for a slow disk.
    fn spawn_sync_thread(
        &mut self,
        gate: Option<Arc<AtomicBool>>,
        delay: Duration,
    ) -> Result<(), StoreError> {
        if self.bg.is_some() {
            return Ok(());
        }
        let (jobs, rx) = mpsc::sync_channel::<SyncJob>(1);
        let (done_tx, done) = mpsc::channel::<bool>();
        let handle = std::thread::Builder::new()
            .name("saw-store-sync".to_owned())
            .spawn(move || {
                for job in rx {
                    // Tests hold a job here to stand in for a slow disk.
                    if let Some(g) = &gate {
                        let mut waited = 0;
                        while !g.load(Ordering::SeqCst) && waited < 10_000 {
                            std::thread::sleep(Duration::from_millis(1));
                            waited += 1;
                        }
                    }
                    if !delay.is_zero() {
                        std::thread::sleep(delay);
                    }
                    let mut ok = !job.force_fail;
                    if let Some(d) = &job.dir {
                        ok &= sync_dir(d).is_ok();
                    }
                    for p in &job.paths {
                        ok &= sync_path(p).is_ok();
                    }
                    if let Some((f, p)) = &job.file {
                        ok &= sync_file_data(f, p).is_ok();
                    }
                    if done_tx.send(ok).is_err() {
                        return;
                    }
                }
            })
            .map_err(|_| StoreError::Io("start the sync thread"))?;
        self.bg = Some(Background {
            jobs: Some(jobs),
            done,
            handle: Some(handle),
        });
        Ok(())
    }

    /// Hands what is waiting to be synced to the sync thread, if it is idle
    /// and there is something. What the job covers is decided here, now: a
    /// reading recorded later is covered by a later job.
    fn request_sync(&mut self) {
        if self.in_flight.is_some() || self.needs_recovery {
            return;
        }
        let Some(bg) = self.bg.as_ref() else {
            return;
        };
        let Some(jobs) = bg.jobs.as_ref() else {
            return;
        };
        let (seg, valid) = self
            .segments
            .back()
            .map_or((0, 0), |s| (s.first_gseq, s.valid_len));
        let (synced, _) = self.back_synced();
        let behind = self.active.is_some() && synced < valid;
        if self.dirty.is_empty() && !self.dir_dirty && self.unsynced.is_empty() && !behind {
            return;
        }
        let file = match self.active.as_ref() {
            Some(a) => match a.file.try_clone() {
                Ok(f) => Some((f, self.path_of(seg))),
                Err(_) => {
                    self.sync_failed();
                    return;
                }
            },
            None => None,
        };
        let paths: Vec<(u64, u64)> = std::mem::take(&mut self.unsynced)
            .into_iter()
            .filter(|g| self.seg(*g).is_some())
            .map(|g| (g, self.seg(g).map_or(0, |s| s.valid_len)))
            .collect();
        let dir = self.dir_dirty.then_some(seg);
        let active = file.as_ref().map(|_| (seg, valid));
        let job = SyncJob {
            file,
            paths: paths.iter().map(|(g, _)| self.path_of(*g)).collect(),
            dir: dir.map(|_| self.dir.clone()),
            #[cfg(test)]
            force_fail: {
                let f = self.bg_fail > 0;
                self.bg_fail = self.bg_fail.saturating_sub(1);
                f
            },
            #[cfg(not(test))]
            force_fail: false,
        };
        let mut marks = Vec::new();
        for i in std::mem::take(&mut self.dirty) {
            let st = &mut self.series[i];
            st.dirty = false;
            marks.push((i, st.next_seq.saturating_sub(1), st.latest.clone()));
        }
        let flight = InFlight {
            marks,
            active,
            paths,
            dir,
        };
        match jobs.try_send(job) {
            Ok(()) => {
                self.dir_dirty = false;
                self.in_flight = Some(flight);
            }
            Err(_) => {
                // The thread is gone: undo, and sync on this thread from now on.
                self.undo(flight);
                self.sync_failed();
                self.stop_sync_thread();
            }
        }
    }

    /// Puts back what a job that did not happen was to cover.
    fn undo(&mut self, f: InFlight) {
        for (i, _, _) in f.marks {
            self.mark_dirty(i);
        }
        self.unsynced.extend(f.paths.iter().map(|(g, _)| *g));
        if f.dir.is_some() {
            self.dir_dirty = true;
        }
    }

    /// Applies the answer of the sync thread.
    fn finish_sync(&mut self, ok: bool, now: Option<UtcNanos>) {
        let Some(f) = self.in_flight.take() else {
            return;
        };
        if let Some(n) = now {
            // The next sync is `sync_every` after this one finished.
            self.last_sync_ns = Some(n.as_unix_nanos());
        }
        if !ok {
            self.sync_failed();
            self.undo(f);
            self.needs_recovery = true;
            return;
        }
        self.sync_fail_streak = 0;
        for (i, seq, latest) in f.marks {
            let st = &mut self.series[i];
            if seq >= st.durable_seq {
                st.durable_seq = seq;
                st.durable_latest = latest;
            }
        }
        // What the job covered, by segment: the closed ones it synced by
        // path and the active one up to its length when the job was sent
        // (also if that segment has been closed since).
        for (g, len) in f.paths {
            self.note_synced(g, len);
        }
        if let Some((g, len)) = f.active {
            self.note_synced(g, len);
        }
        if let Some(upto) = f.dir {
            for seg in &mut self.segments {
                if seg.first_gseq <= upto {
                    seg.entry_durable = true;
                }
            }
        }
    }

    /// Takes the sync thread's answer if it has come; never waits.
    fn poll_sync(&mut self, now: UtcNanos) {
        if self.in_flight.is_none() {
            return;
        }
        let Some(bg) = self.bg.as_ref() else {
            return;
        };
        match bg.done.try_recv() {
            Ok(ok) => self.finish_sync(ok, Some(now)),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.finish_sync(false, Some(now));
                self.stop_sync_thread();
            }
        }
    }

    /// Waits for the sync thread's answer, if a job is out.
    fn wait_sync(&mut self) {
        if self.in_flight.is_none() {
            return;
        }
        let Some(bg) = self.bg.as_ref() else {
            return;
        };
        match bg.done.recv() {
            Ok(ok) => self.finish_sync(ok, None),
            Err(_) => {
                self.finish_sync(false, None);
                self.stop_sync_thread();
            }
        }
    }

    fn stop_sync_thread(&mut self) {
        if let Some(mut bg) = self.bg.take() {
            drop(bg.jobs.take());
            if let Some(h) = bg.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn sync_store_dir(&mut self) -> std::io::Result<()> {
        #[cfg(test)]
        if self.fail_dir_syncs > 0 {
            self.fail_dir_syncs -= 1;
            return Err(std::io::Error::other("injected directory sync failure"));
        }
        sync_dir(&self.dir)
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
        let mut touched: Vec<usize> = Vec::new();
        let scanned = scan(bytes, |off, rec| match rec {
            Record::Series(d) => {
                let i = self.series_index(&d.key);
                if by_sidx.contains_key(&d.sidx) || resume.defs.contains_key(&i) {
                    return false;
                }
                self.series[i].next_seq = self.series[i].next_seq.max(d.next_seq);
                by_sidx.insert(d.sidx, i);
                resume.defs.insert(i, d.sidx);
                // Where the definition ends is not known here; the end of
                // what was read is set below (later, never earlier).
                seg.series.insert(i, SegSeries::new(d.sidx, u64::MAX));
                resume.next_sidx = resume.next_sidx.max(d.sidx.saturating_add(1));
                // A series with a definition and no reading here (carried
                // forward) still has its version counter to show.
                touched.push(i);
                true
            }
            Record::Data(d) => {
                let Some(i) = by_sidx.get(&d.sidx).copied() else {
                    return false;
                };
                // A version at the end of the range cannot have been given
                // out: the store refuses it.
                if d.seq == u64::MAX {
                    return false;
                }
                seg.note(i, &d, off);
                recovered += 1;
                touched.push(i);
                let s = &mut self.series[i];
                s.next_seq = s.next_seq.max(d.seq + 1);
                if s.latest.as_ref().is_none_or(|l| d.seq >= l.version) {
                    s.latest = Some(Stored::from_rec(&d));
                }
                true
            }
            Record::Header(_) => false,
        });
        for i in touched {
            self.mark_dirty(i);
        }
        self.stats.recovered += recovered;
        seg.valid_len = scanned.valid_len as u64;
        for ss in seg.series.values_mut() {
            ss.def_end = seg.valid_len;
        }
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
                    // `cut_tail` synced the file as it now is.
                    seg.synced_len = seg.valid_len;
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
        // What was found is shown only once it is known to be on disk: the
        // newest segment may hold bytes that only the page cache had.
        // Every segment and the store directory, not only the one that can be
        // appended to: a damaged newest segment has no open file, and its
        // readings must not be shown as durable on the strength of nothing.
        if !names.is_empty() {
            self.unsynced = names.clone();
            self.dir_dirty = true;
        }
        self.sync_active();
        if self.enforce_budget(now).is_err() {
            self.stats.write_failures += 1;
        }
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
            .map_err(|_| StoreError::Io("cut a torn tail"))?;
        #[cfg(test)]
        durable_log::file_synced(&self.path_of(first_gseq), valid_len as u64);
        Ok(())
    }

    /// Makes a segment the one to append to. How much of it is synced is the
    /// segment's own mark, set only by syncs that happened: opening the file
    /// claims nothing.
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

    /// Reads a store file from `from` to the end, refusing one that is not a
    /// plain file of this user with no group or other bit (the fence, again,
    /// at every read).
    fn read_file_from(&self, path: &Path, from: u64) -> Result<Vec<u8>, StoreError> {
        use std::io::{Seek, SeekFrom};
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
        f.seek(SeekFrom::Start(from))
            .map_err(|_| StoreError::Io("seek in a segment"))?;
        let mut out =
            Vec::with_capacity(usize::try_from(m.len().saturating_sub(from)).unwrap_or(0));
        f.read_to_end(&mut out)
            .map_err(|_| StoreError::Io("read a segment"))?;
        Ok(out)
    }

    fn read_file(&self, path: &Path) -> Result<Vec<u8>, StoreError> {
        self.read_file_from(path, 0)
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
    /// defined again in the newest segment, with its version counter. **Every
    /// unlink waits until each series of the oldest segment has a definition
    /// in a later segment that is known to be on disk** (see
    /// [`Self::unlink_covered`]): a power cut after the removal must find the
    /// definitions, or a series would start again at version 1 and reuse a
    /// version that was already served.
    ///
    /// Without a sync thread the sync is made here. With one, the wait is
    /// not made here: a later call finds the sync done and proceeds. If the
    /// store is more than [`BACKSTOP_SEGMENTS`] segments over its byte budget
    /// while it waits, the sync is made here, on the calling thread, so the
    /// budget always holds.
    ///
    /// # Errors
    ///
    /// The carrying forward could not be written; nothing was deleted.
    fn enforce_budget(&mut self, now: UtcNanos) -> Result<(), StoreError> {
        if self.active.is_none() {
            return Ok(());
        }
        #[cfg(test)]
        let mut synced_here = false;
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
                .series
                .keys()
                .filter(|i| {
                    !self
                        .segments
                        .iter()
                        .skip(1)
                        .any(|s| s.series.contains_key(i))
                        && !self.active.as_ref().is_some_and(|a| a.defs.contains_key(i))
                })
                .copied()
                .collect();
            if !orphans.is_empty() {
                if let Err(e) = self.carry_forward(&orphans) {
                    self.active = None;
                    self.needs_recovery = true;
                    return Err(e);
                }
            }
            if !self.unlink_covered() {
                let backstop = self
                    .cfg
                    .max_bytes
                    .saturating_add(self.cfg.segment_bytes.saturating_mul(BACKSTOP_SEGMENTS));
                if self.bg.is_none() || total > backstop {
                    // Not durable yet: sync here. A failure is counted, the
                    // old segment is kept, and a later call tries again.
                    self.sync_active();
                    #[cfg(test)]
                    {
                        synced_here = true;
                    }
                }
                if !self.unlink_covered() {
                    return Ok(());
                }
            }
            let Some(oldest) = self.segments.front() else {
                break;
            };
            let first = oldest.first_gseq;
            #[cfg(test)]
            if let Some(mut hook) = self.before_unlink.take() {
                hook(self);
                self.before_unlink = Some(hook);
            }
            if fs::remove_file(self.path_of(first)).is_err() {
                self.stats.write_failures += 1;
                break;
            }
            if self.bg.is_some() {
                self.dir_dirty = true;
            } else if sync_dir(&self.dir).is_err() {
                self.sync_failed();
                // Retried by the next due sync, which is also what resets the
                // failure run.
                self.dir_dirty = true;
            }
            self.segments.pop_front();
            self.stats.rolled_segments += 1;
            #[cfg(test)]
            if self.bg.is_some() && !synced_here {
                self.unlinks_by_jobs += 1;
            }
        }
        Ok(())
    }

    /// Whether the oldest segment may be unlinked: every series it defines
    /// is defined in a later segment whose directory entry and definition are
    /// known to be on disk. A definition in a later segment carries a version
    /// counter above every version of the series in the oldest one (versions
    /// only go up, and segments are in order), so after a power cut the
    /// series goes on from there. Judged by what successful syncs covered,
    /// whether or not a later sync is in flight.
    fn unlink_covered(&self) -> bool {
        let Some(oldest) = self.segments.front() else {
            return false;
        };
        oldest.series.keys().all(|i| {
            self.segments.iter().skip(1).any(|s| {
                s.entry_durable && s.series.get(i).is_some_and(|ss| s.synced_len >= ss.def_end)
            })
        })
    }

    /// Defines `idxs` again in the newest segment.
    fn carry_forward(&mut self, idxs: &[usize]) -> Result<(), StoreError> {
        let Some(active) = self.active.as_mut() else {
            return Err(StoreError::Io("find the segment"));
        };
        let mut buf = Vec::with_capacity(idxs.len() * 160);
        let mut sidx = active.next_sidx;
        let at = self.segments.back().map_or(0, |s| s.valid_len);
        let mut ends = Vec::with_capacity(idxs.len());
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
            ends.push(at + buf.len() as u64);
            sidx = sidx.saturating_add(1);
        }
        active
            .file
            .write_all(&buf)
            .map_err(|_| StoreError::Io("carry series definitions forward"))?;
        let mut sidx = active.next_sidx;
        for (i, end) in idxs.iter().zip(ends) {
            active.defs.insert(*i, sidx);
            if let Some(back) = self.segments.back_mut() {
                back.series.insert(*i, SegSeries::new(sidx, end));
            }
            sidx = sidx.saturating_add(1);
        }
        active.next_sidx = sidx;
        if let Some(back) = self.segments.back_mut() {
            back.bytes += buf.len() as u64;
            back.valid_len += buf.len() as u64;
        }
        Ok(())
    }

    /// Makes a new segment and writes its header. Once the file exists the
    /// segment is in use; a failed directory sync is counted and retried at
    /// the next sync, never a reason to refuse every later append.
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
        let bg = self.bg.is_some();
        let wrote = file.write_all(&buf).and_then(|()| {
            if bg {
                Ok(())
            } else {
                file.sync_all()?;
                #[cfg(test)]
                durable_log::file_synced(&self.path_of(g), buf.len() as u64);
                Ok(())
            }
        });
        if wrote.is_err() {
            // A segment with no good header would block this name for ever.
            drop(file);
            let _ = fs::remove_file(self.path_of(g));
            return Err(StoreError::Io("write a segment header"));
        }
        self.next_gseq = g;
        let mut seg = Seg::new(g, buf.len() as u64);
        if !bg {
            seg.synced_len = seg.valid_len;
        }
        self.segments.push_back(seg);
        self.active = Some(Active {
            file,
            defs: HashMap::new(),
            next_sidx: 0,
        });
        if bg {
            self.dir_dirty = true;
        } else if self.sync_store_dir().is_err() {
            self.sync_failed();
            self.dir_dirty = true;
        } else if let Some(s) = self.segments.back_mut() {
            s.entry_durable = true;
        }
        self.enforce_budget(now)
    }

    fn seal(&mut self) {
        if self.active.is_some() && self.bg.is_some() {
            // The sync thread syncs it by path; nothing waits for the disk.
            if let Some(g) = self.segments.back().map(|s| s.first_gseq) {
                self.unsynced.push(g);
            }
            self.active = None;
        } else if self.active.is_some() {
            if !self.sync_active() {
                // Not known to be on disk, and about to lose its handle:
                // it is synced by path before anything is shown again.
                if let Some(g) = self.segments.back().map(|s| s.first_gseq) {
                    self.unsynced.push(g);
                }
            }
            self.active = None;
        }
    }

    /// After a failed write: look at the newest segment again, cut a torn
    /// tail, and carry on appending to it (or to a new one). Recovery is
    /// pending until this succeeds, and nothing is shown as durable meanwhile.
    fn recover(&mut self, now: UtcNanos) -> Result<(), StoreError> {
        self.needs_recovery = false;
        let r = self.recover_inner(now);
        if r.is_err() {
            self.needs_recovery = true;
        }
        r
    }

    fn recover_inner(&mut self, now: UtcNanos) -> Result<(), StoreError> {
        self.active = None;
        let Some(g) = self.segments.back().map(|s| s.first_gseq) else {
            return Ok(());
        };
        let bytes = self.read_file(&self.path_of(g))?;
        let mut resume = Resume {
            defs: HashMap::new(),
            next_sidx: 0,
        };
        // The segment's index is rebuilt from what is really in the file: a
        // failed write may have left a definition (or more) that memory
        // never saw.
        let mut by_sidx: HashMap<u32, usize> = HashMap::new();
        let mut series: HashMap<usize, SegSeries> = HashMap::new();
        let scanned = scan(&bytes, |off, rec| {
            match rec {
                Record::Series(d) => {
                    let Some(i) = self.index.get(&d.key).copied() else {
                        return false;
                    };
                    if by_sidx.contains_key(&d.sidx) || resume.defs.contains_key(&i) {
                        return false;
                    }
                    resume.next_sidx = resume.next_sidx.max(d.sidx.saturating_add(1));
                    resume.defs.insert(i, d.sidx);
                    by_sidx.insert(d.sidx, i);
                    series.insert(i, SegSeries::new(d.sidx, u64::MAX));
                }
                Record::Data(d) => {
                    let Some(i) = by_sidx.get(&d.sidx).copied() else {
                        return false;
                    };
                    if let Some(ss) = series.get_mut(&i) {
                        ss.note(&d, off);
                    }
                }
                Record::Header(_) => return false,
            }
            true
        });
        let rest = (bytes.len() - scanned.valid_len) as u64;
        if scanned.header.is_none() {
            self.stats.damaged_bytes += rest;
            self.unsynced.push(g);
            return self.start_segment(now);
        }
        if !scanned.clean_end {
            if !is_torn_tail(&bytes, scanned.valid_len) {
                self.stats.damaged_bytes += rest;
                self.unsynced.push(g);
                return self.start_segment(now);
            }
            self.cut_tail(g, scanned.valid_len)?;
            self.stats.torn_tails += 1;
            self.stats.torn_bytes += rest;
        }
        let torn = !scanned.clean_end;
        // The file is what the scan found: complete frames a failed write
        // left count, and offsets for later records start after them.
        if let Some(s) = self.segments.back_mut() {
            s.bytes = scanned.valid_len as u64;
            s.valid_len = scanned.valid_len as u64;
            for ss in series.values_mut() {
                ss.def_end = s.valid_len;
            }
            s.series = series;
            // The synced mark is what a sync really covered: `cut_tail`
            // synced the whole file; otherwise it stays what it was (never
            // more than the file now holds).
            s.synced_len = if torn {
                s.valid_len
            } else {
                s.synced_len.min(s.valid_len)
            };
        }
        self.resume(g, resume)?;
        // Whatever the failed attempt left is cut or kept, and the file is
        // known: sync it, and only then let the readings recorded before the
        // failure show.
        if self.bg.is_some() {
            self.request_sync();
        } else {
            self.sync_active();
        }
        Ok(())
    }

    /// Appends one reading.
    ///
    /// A failure is counted and returned and never panics; the next call
    /// looks at the newest segment again, cuts whatever torn bytes the failure
    /// left, and tries afresh. The in-memory versions move only after a
    /// successful write, so a version is never skipped or reused by a
    /// failure. The reading is not shown by the read API until it is synced
    /// (at most `sync_every` later).
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the segment could not be written;
    /// [`StoreError::SeriesFull`] when the series has no version left;
    /// [`StoreError::SyncStalled`] when syncs have failed eight times running
    /// (the reading is not stored; the next sync that succeeds lifts it).
    pub fn record(&mut self, e: &Entry<'_>) -> Result<(), StoreError> {
        if self.sync_fail_streak >= MAX_SYNC_FAILURES {
            // One retry (at most once per `sync_every`) before refusing.
            self.sync_if_due(e.now);
            if self.sync_fail_streak >= MAX_SYNC_FAILURES {
                self.stats.refused_appends += 1;
                return Err(StoreError::SyncStalled);
            }
        }
        let r = self.record_inner(e);
        match r {
            Ok(()) | Err(StoreError::SeriesFull | StoreError::SyncStalled) => {}
            Err(_) => {
                self.stats.write_failures += 1;
                self.active = None;
                self.needs_recovery = true;
            }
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
        if self.series[i].next_seq == u64::MAX {
            return Err(StoreError::SeriesFull);
        }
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
            let data_at = buf.len() as u64;
            push_frame(&mut buf, &encode_data(&rec(sidx)));
            let seg_bytes = self.segments.back().map_or(0, |s| s.valid_len);
            let has_data = self.segments.back().is_some_and(|s| s.data > 0);
            if !rolled && has_data && seg_bytes + buf.len() as u64 > self.cfg.segment_bytes {
                self.seal();
                rolled = true;
                continue;
            }
            #[cfg(test)]
            {
                if self.fail_writes > 0 {
                    self.fail_writes -= 1;
                    return Err(StoreError::Io("append a reading"));
                }
                if let Some(n) = self.fail_write_keep.take() {
                    let _ = active.file.write_all(&buf[..n.min(buf.len())]);
                    return Err(StoreError::Io("append a reading"));
                }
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
                if new_def {
                    s.series
                        .insert(i, SegSeries::new(sidx, seg_bytes + data_at));
                }
                s.note(i, &stored, seg_bytes + data_at);
                s.bytes += buf.len() as u64;
                s.valid_len += buf.len() as u64;
            }
            let st = &mut self.series[i];
            st.next_seq = seq + 1;
            st.latest = Some(Stored::from_rec(&stored));
            self.mark_dirty(i);
            self.next_gseq = self.next_gseq.saturating_add(1);
            self.stats.appended += 1;
            self.sync_if_due(e.now);
            return Ok(());
        }
    }

    fn sync_if_due(&mut self, now: UtcNanos) {
        if self.bg.is_some() {
            self.poll_sync(now);
        }
        let (synced, valid) = self.back_synced();
        let pending_file = self.active.is_some() && synced < valid;
        if self.dirty.is_empty()
            && !self.dir_dirty
            && !(self.bg.is_some() && (!self.unsynced.is_empty() || pending_file))
        {
            return;
        }
        if self.bg.is_some() && self.in_flight.is_some() {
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
        if self.needs_recovery {
            // A failed write or sync left the file in an unknown state:
            // look at it again first, then sync, then (and only then) show.
            if self.recover(now).is_err() {
                self.stats.write_failures += 1;
            }
            return;
        }
        if self.bg.is_some() {
            self.request_sync();
            return;
        }
        self.sync_active();
    }

    /// Housekeeping for the bench thread's idle moments: syncs what is due
    /// (which is also what makes recent readings readable) and applies the
    /// budgets, including a rollover that was waiting for a sync.
    pub fn maintain(&mut self, now: UtcNanos) {
        self.sync_if_due(now);
        if self.enforce_budget(now).is_err() {
            self.stats.write_failures += 1;
        }
    }

    /// Every series the store knows, with its version and newest reading as
    /// of the last sync.
    #[must_use]
    pub fn series(&self) -> Vec<SeriesInfo> {
        self.index
            .values()
            .map(|i| {
                let s = &self.series[*i];
                SeriesInfo {
                    key: s.key.clone(),
                    version: s.durable_seq,
                    latest: s.durable_latest.clone(),
                }
            })
            .collect()
    }

    /// The newest synced reading of every series that has one.
    #[must_use]
    pub fn latest(&self) -> Vec<(SeriesKey, Stored)> {
        self.index
            .values()
            .filter_map(|i| {
                let s = &self.series[*i];
                s.durable_latest.clone().map(|l| (s.key.clone(), l))
            })
            .collect()
    }

    /// The newest synced reading of one series.
    #[must_use]
    pub fn latest_of(&self, key: &SeriesKey) -> Option<Stored> {
        self.index
            .get(key)
            .and_then(|i| self.series[*i].durable_latest.clone())
    }

    /// The newest reading of one series as recorded, synced or not. Its
    /// version is the one the next reading follows; a reader of the store
    /// (`range`) may not see it until the next sync (#417).
    #[must_use]
    pub fn recorded_latest_of(&self, key: &SeriesKey) -> Option<Stored> {
        self.index
            .get(key)
            .and_then(|i| self.series[*i].latest.clone())
    }

    /// The lowest version of a series still held, as `range` reports it: the
    /// newest version plus one when every row has rolled away. `None` when
    /// the series is unknown or nothing of it is readable yet (#417).
    #[must_use]
    pub fn oldest_held(&self, key: &SeriesKey) -> Option<u64> {
        let i = *self.index.get(key)?;
        let held = self.oldest_version(i);
        let durable = self.series[i].durable_seq;
        match (held, durable) {
            (0, 0) => None,
            (0, d) => Some(d.saturating_add(1)),
            (h, _) => Some(h),
        }
    }

    fn version_of(&self, key: &SeriesKey, as_of: Option<u64>) -> u64 {
        let cur = self
            .index
            .get(key)
            .map_or(0, |i| self.series[*i].durable_seq);
        as_of.map_or(cur, |n| n.min(cur))
    }

    /// The lowest version of series `i` still on disk, or 0.
    fn oldest_version(&self, i: usize) -> u64 {
        self.segments
            .iter()
            .filter_map(|s| s.series.get(&i))
            .filter(|s| s.count > 0)
            .map(|s| s.first_ver)
            .min()
            .unwrap_or(0)
    }

    /// Walks the synced readings of one series in version order until `f`
    /// returns false. Returns the bytes that could not be read.
    ///
    /// Segments with nothing of the series in the window or version range
    /// are not read, and a read starts at the series' first frame, or at the
    /// nearest mark before `after`. Frames of other series are stepped over
    /// by length; frames of this series are checked and decoded.
    fn walk(
        &self,
        i: usize,
        window: (i64, i64),
        versions: (Option<u64>, Option<u64>),
        f: &mut dyn FnMut(&DataRec) -> bool,
    ) -> Result<u64, StoreError> {
        let (from, to) = window;
        let (as_of, after) = versions;
        let durable = self.series[i].durable_seq;
        let mut unreadable = 0u64;
        for seg in &self.segments {
            // Bytes behind damage are never read; say how many there are.
            unreadable += seg.bytes.saturating_sub(seg.valid_len);
            let Some(ss) = seg.series.get(&i) else {
                continue;
            };
            if ss.count == 0
                || ss.max_t < from
                || ss.min_t >= to
                || ss.first_ver > durable
                || as_of.is_some_and(|n| ss.first_ver > n)
                || after.is_some_and(|n| ss.last_ver <= n)
            {
                continue;
            }
            let start = ss.start_after(after);
            let bytes = self.read_file_from(&self.path_of(seg.first_gseq), start)?;
            let end = usize::try_from(seg.valid_len.saturating_sub(start))
                .unwrap_or(0)
                .min(bytes.len());
            let bytes = &bytes[..end];
            let mut pos = 0usize;
            while pos < bytes.len() {
                // Every frame is checked, the other series' too: damage that
                // appeared after open must stop the read and be counted, not
                // move it off the frame boundaries and skip rows unseen.
                let Ok((body, used)) = take_frame(&bytes[pos..]) else {
                    unreadable += (bytes.len() - pos) as u64;
                    break;
                };
                if format::raw_data_sidx(body) != Some(ss.sidx) {
                    pos += used;
                    continue;
                }
                let Some(Record::Data(d)) = decode(body) else {
                    unreadable += (bytes.len() - pos) as u64;
                    break;
                };
                pos += used;
                let t = d.received_at.as_unix_nanos();
                if t < from
                    || t >= to
                    || d.seq > durable
                    || as_of.is_some_and(|n| d.seq > n)
                    || after.is_some_and(|n| d.seq <= n)
                {
                    continue;
                }
                if !f(&d) {
                    return Ok(unreadable);
                }
            }
        }
        Ok(unreadable)
    }

    /// The synced readings of one series in a time range, in version order.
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
        let idx = self.index.get(&q.series).copied();
        let unreadable = match idx {
            Some(i) => self.walk(i, window, (q.as_of_version, q.after_version), &mut |d| {
                if rows.len() == limit {
                    truncated = true;
                    return false;
                }
                rows.push(Stored::from_rec(d));
                true
            })?,
            None => 0,
        };
        let next_after = if truncated {
            rows.last().map(|r| r.version)
        } else {
            None
        };
        let held = idx.map_or(0, |i| self.oldest_version(i));
        let durable = idx.map_or(0, |i| self.series[i].durable_seq);
        // Every row rolled away: the next version that could be read is the
        // one after the newest, and everything before it is gone.
        let oldest_version = if held == 0 && durable > 0 {
            durable.saturating_add(1)
        } else {
            held
        };
        Ok(Rows {
            store_id: self.store_id,
            version: self.version_of(&q.series, q.as_of_version),
            rows,
            truncated,
            next_after,
            oldest_version,
            gap: match q.after_version {
                Some(a) => oldest_version > a.saturating_add(1),
                None => held == 0 && durable > 0,
            },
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
            mean: f64,
            first: (u64, DecimalValue),
            last: (u64, DecimalValue),
            min: (DecimalValue, decimal::Dec),
            max: (DecimalValue, decimal::Dec),
        }
        let mut acc: BTreeMap<i128, Acc> = BTreeMap::new();
        let unreadable = match self.index.get(&q.series).copied() {
            Some(i) => self.walk(i, window, (q.as_of_version, None), &mut |d| {
                let idx = (i128::from(d.received_at.as_unix_nanos()) - i128::from(from)) / width;
                let x = d.value.as_f64();
                match acc.get_mut(&idx) {
                    None => {
                        acc.insert(
                            idx,
                            Acc {
                                count: 1,
                                mean: x,
                                first: (d.seq, d.value.clone()),
                                last: (d.seq, d.value.clone()),
                                min: (d.value.clone(), decimal::parse(d.value.text())),
                                max: (d.value.clone(), decimal::parse(d.value.text())),
                            },
                        );
                    }
                    Some(a) => {
                        a.count += 1;
                        // Running mean, each term divided before it is
                        // added: no sum of values to overflow.
                        let n = a.count as f64;
                        a.mean += x / n - a.mean / n;
                        if d.seq < a.first.0 {
                            a.first = (d.seq, d.value.clone());
                        }
                        if d.seq >= a.last.0 {
                            a.last = (d.seq, d.value.clone());
                        }
                        let dec = decimal::parse(d.value.text());
                        if decimal::cmp_dec(&dec, &a.min.1).is_lt() {
                            a.min = (d.value.clone(), dec);
                        } else if decimal::cmp_dec(&dec, &a.max.1).is_gt() {
                            a.max = (d.value.clone(), dec);
                        }
                    }
                }
                true
            })?,
            None => 0,
        };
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
                min: a.min.0,
                max: a.max.0,
                mean: a.mean.is_finite().then_some(a.mean),
            })
            .collect();
        Ok(Buckets {
            store_id: self.store_id,
            version: self.version_of(&q.series, q.as_of_version),
            buckets,
            unreadable_bytes: unreadable,
        })
    }

    /// Syncs the active segment now (and so makes everything recorded
    /// readable), for an orderly stop.
    pub fn flush(&mut self) {
        self.sync_active();
    }
}

impl Drop for ReadingStore {
    fn drop(&mut self) {
        self.flush();
        self.stop_sync_thread();
    }
}

/// The version of every series in the store under `state_dir`, as of what is
/// on disk, without opening the store: it takes no lock, writes nothing, cuts
/// no torn tail and creates nothing, so it is safe while a daemon is
/// appending. It makes **exactly the checks [`ReadingStore::open`] makes**
/// (the state directory, the store directory, the daemon's
/// [`check_state_tree`], then every file again) and returns an empty map when
/// there is no store yet. A frame still being written ends the scan of its
/// segment; a segment deleted under it is skipped. It is not what the read
/// API serves: it can show versions that are not synced yet. For tests that
/// wait on a live daemon.
///
/// # Errors
///
/// The fence's refusals, or [`StoreError::Io`] when a segment cannot be read.
pub fn peek_versions(state_dir: &Path, me: u32) -> Result<BTreeMap<SeriesKey, u64>, StoreError> {
    let mut out: BTreeMap<SeriesKey, u64> = BTreeMap::new();
    let Some(dir) = check_fence(state_dir, me, false)? else {
        return Ok(out);
    };
    for entry in fs::read_dir(&dir).map_err(|_| StoreError::Io("list the store"))? {
        let entry = entry.map_err(|_| StoreError::Io("list the store"))?;
        if entry
            .file_name()
            .to_str()
            .and_then(parse_segment_name)
            .is_none()
        {
            continue;
        }
        let mut f = match OpenOptions::new()
            .read(true)
            .custom_flags(nofollow())
            .open(entry.path())
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(StoreError::Io("open a segment")),
        };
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
        scan(&bytes, |_, rec| {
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

#[cfg(test)]
mod tests;
