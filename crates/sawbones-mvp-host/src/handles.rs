//! `rd-N` handles that survive a restart (#417, design 6.3).
//!
//! The session store ([`sawbones_mcp::store::Store`]) keeps a `read`'s
//! readings in memory, per connection. In the daemon a handle must also
//! outlive the process: it lives until the reading store's retention, a
//! number is never used twice, and only the principal that read it can use
//! it. This module is the seam that gives the daemon that and leaves every
//! other mode as it was ([`HandleBackend`], chosen with
//! `Bench::set_handle_backend`).
//!
//! ## What is kept, and why not the readings
//!
//! The reading store already holds the readings. A handle is a *pointer into
//! it*: per channel of the read, the runs of readings it held, each run one
//! series (instrument, `source`, quantity, unit) and a range of store
//! versions `first..=last`; the owning principal; the instrument; the host
//! tick; the evidence hash the caller was shown; and a second hash over the
//! rows themselves (the *rows hash*).
//!
//! **Lead's reading (recorded in the PR).** The evidence hash the tools show
//! is a SHA-256 over each reading's canonical JSON, which includes the unit
//! basis, the provenance and the raw payload. The reading store keeps none of
//! those, so after a restart that hash cannot be recomputed from the store.
//! The rows hash covers what the store does keep and the tools serve (the
//! series, each version, receive time, exact value text and tier); it is
//! made when the handle is issued, from the readings and the versions they
//! were given, and recomputed from the store's rows when the handle is
//! resolved. A handle is served only if the two agree, and it then shows the
//! evidence hash it was issued with. So the hash a caller holds does not
//! change, and a different or partial set of rows is never served.
//!
//! ## The index file
//!
//! `<state dir>/handle-index`, an **append-only log of CRC-checked frames**
//! (the shape of the reading store's segments): `len` (u32 LE, 1 to
//! [`MAX_BODY`]), the CRC-32 of `len` and the body, the body (a kind byte and
//! little-endian fields). Kinds: header (first, magic `SAWHX1`), handle,
//! drop (a handle removed) and reserve (the high-water mark, written when the
//! log is compacted). A handle frame carries its number, so **the record is
//! the counter write**: it is appended and `fdatasync`ed before the handle is
//! returned, and the high-water mark is the largest number in the log (or
//! reserve frame). A crash after the write and before the reply loses
//! nothing but a handle nobody saw, and its number is never issued again.
//!
//! The fence is the boot counter's and the store's: the state directory is
//! ours (0700, not a link), the file is a regular file of ours (0600, one
//! name, not a link), opened with `O_NOFOLLOW`, checked again through the open
//! descriptor, and an append first checks that the path still names the file
//! that was opened. A file that is a link, reachable by others, of another
//! owner, empty, over [`MAX_FILE`] bytes, or damaged anywhere but in an
//! incomplete last frame is refused and **never overwritten**: no handle is
//! issued for the run (`read` returns its readings with no `rd-N`, and
//! `orient` says handles are not persisted). An incomplete or
//! zero-filled tail is a write that never finished (nothing was returned for
//! it) and is cut by rewriting the log: a temporary file, `fsync`, rename,
//! `fsync` of the directory.
//!
//! ## Bounds
//!
//! At most [`MAX_PER_PRINCIPAL`] (256, the connection store's own cap)
//! handles per principal, the oldest of that principal dropped for a new
//! one; at most [`MAX_RECORDS`] (4096) in all; a handle names at most
//! [`MAX_CHANNELS`] channels and [`MAX_RUNS`] runs and its frame is at most
//! [`MAX_BODY`] bytes (a read past that gets no handle); the file is at most
//! [`MAX_FILE`] (8 MiB) and is compacted past [`COMPACT_OVER`] (1 MiB). A
//! handle that has expired (any of its readings past the store's retention) is
//! pruned at the daemon's maintenance step (at most once a minute). So the
//! index is at most 8 MiB, and in practice a few hundred bytes per live
//! handle.
//!
//! ## Who can resolve what
//!
//! A principal resolves only its own handles. Another principal's number, a
//! number never issued and a handle already pruned all answer the same
//! ("no such handle in this session"): the index does not say which. A
//! handle of the caller's own that is in the index but whose readings are
//! past retention says it has expired, and one whose rows are missing or
//! differ says it cannot be verified; neither serves anything from it.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sawbones_mcp::store::{Handle, HandleKind, Store, StoreFull, MAX_HANDLE};
use sawbones_reading::{DecimalValue, Ident, Reading, Trust, Unit, UtcNanos};
use sha2::{Digest, Sha256};

use crate::host::Host;
use crate::store::format::crc32;
use crate::store::{RangeQuery, ReadingStore, SeriesKey, MAX_ROWS};
use crate::tools::Snapshot;

/// The index file, in the state directory.
pub const INDEX_FILE: &str = "handle-index";
const INDEX_TMP: &str = "handle-index.tmp";
const MAGIC: &[u8; 6] = b"SAWHX1";
const FORMAT_VERSION: u8 = 1;

/// The most handles one principal keeps.
pub const MAX_PER_PRINCIPAL: usize = 256;
/// The most handles in the index.
pub const MAX_RECORDS: usize = 4096;
/// The most channels a handle can name.
pub const MAX_CHANNELS: usize = 32;
/// The most runs (a channel's readings of one series, in a row) in a handle.
pub const MAX_RUNS: usize = 32;
/// The longest frame body.
pub const MAX_BODY: usize = 24 * 1024;
/// The most bytes the index file may hold.
pub const MAX_FILE: u64 = 8 * 1024 * 1024;
/// The log is rewritten (compacted) when it passes this.
pub const COMPACT_OVER: u64 = 1024 * 1024;
/// How often the daemon prunes expired handles at most.
const PRUNE_EVERY: Duration = Duration::from_secs(60);

const FRAME_HEAD: usize = 8;
const KIND_HEADER: u8 = 1;
const KIND_HANDLE: u8 = 2;
const KIND_DROP: u8 = 3;
const KIND_RESERVE: u8 = 4;

/// What a restored handle says when it cannot be served.
pub const WHY_EXPIRED: &str = "this handle has expired: some of its readings are past the store's retention, so nothing is served from it";
/// What it says when its rows are missing or differ.
pub const WHY_UNVERIFIED: &str = "this handle cannot be verified: the stored readings it names are missing or differ from what was recorded, so nothing is served from it";
/// What a caller is told for a handle it does not own or that never was.
pub const WHY_UNKNOWN: &str = "no such handle in this session";

// ---- the seam -------------------------------------------------------------

/// What `session_query` reads of one reading: all a restored handle has.
#[derive(Debug, Clone)]
pub struct Fact {
    /// The channel's `source_id`.
    pub source: String,
    /// What was measured.
    pub quantity: String,
    /// The unit, if known.
    pub unit: Option<Unit>,
    /// The exact decimal value.
    pub value: DecimalValue,
    /// The tier the host gave it.
    pub trust: Trust,
    /// When the bench received it (the store keeps this time too, so a
    /// restored handle has it): what `render` buckets by over a window
    /// (#434).
    pub received_at: UtcNanos,
}

impl Fact {
    /// The facts of a live reading.
    #[must_use]
    pub fn of(r: &Reading) -> Self {
        Fact {
            source: r.source_id().as_str().to_owned(),
            quantity: r.quantity().as_str().to_owned(),
            unit: r.unit().cloned(),
            value: r.value().clone(),
            trust: r.trust(),
            received_at: r.received_at(),
        }
    }
}

/// A handle read back from the reading store.
#[derive(Debug, Clone)]
pub struct Restored {
    /// The instrument.
    pub instrument: Ident,
    /// The host tick of the read.
    pub tick: u64,
    /// The evidence hash the read showed.
    pub content_hash: [u8; 32],
    /// The facts of each channel, oldest first.
    pub channels: Vec<Vec<Fact>>,
}

/// The answer to resolving a handle the connection's own store does not hold.
#[derive(Debug, Clone)]
pub enum Resolved {
    /// Not this principal's, never issued, or pruned: all the same answer.
    Unknown,
    /// The caller's, but not served: why (see [`WHY_EXPIRED`]).
    Gone(&'static str),
    /// Verified against the store.
    Found(Restored),
}

/// Where a `read`'s handle comes from and where it is looked up afterwards.
/// **The seam of #417**: the in-memory backend is every mode's default; the
/// daemon installs [`PersistentHandles`].
pub trait HandleBackend {
    /// Issues a handle for `snapshot` taken at `tick` and puts it in the
    /// connection's `store`. `Ok(None)`: no handle can be made (the readings
    /// are still returned, without one).
    ///
    /// # Errors
    ///
    /// [`StoreFull`] when every handle number is used.
    fn issue(
        &mut self,
        who: Option<&str>,
        host: &Host,
        store: &mut Store<Snapshot>,
        tick: u64,
        snapshot: Snapshot,
    ) -> Result<Option<Handle>, StoreFull>;

    /// A handle the connection's store does not hold.
    fn resolve(&self, _who: Option<&str>, _host: &Host, _handle: Handle) -> Resolved {
        Resolved::Unknown
    }

    /// Housekeeping at the bench thread's idle moments.
    fn maintain(&mut self, _host: &Host) {}

    /// False when handles are meant to be kept on disk and are not.
    fn persisted(&self, _host: &Host) -> bool {
        true
    }
}

/// The handles every mode but the daemon has: in memory, per connection.
#[derive(Debug, Default, Clone, Copy)]
pub struct MemoryHandles;

impl HandleBackend for MemoryHandles {
    fn issue(
        &mut self,
        _who: Option<&str>,
        _host: &Host,
        store: &mut Store<Snapshot>,
        tick: u64,
        snapshot: Snapshot,
    ) -> Result<Option<Handle>, StoreFull> {
        store.put(tick, snapshot).map(Some)
    }
}

// ---- the rows hash --------------------------------------------------------

/// One reading as the store keeps it and the tools serve it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    version: u64,
    received_ns: i64,
    value: String,
    trust: Trust,
}

type Runs = Vec<(SeriesKey, Vec<Row>)>;

const fn trust_code(t: Trust) -> u8 {
    match t {
        Trust::Unverified => 0,
        Trust::AgentInferred => 1,
        Trust::Documented => 2,
        Trust::OperatorAttested => 3,
        Trust::Measured => 4,
    }
}

fn put(h: &mut Sha256, field: &[u8]) {
    h.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_be_bytes());
    h.update(field);
}

/// The rows hash of a handle's channels (name and runs). Made from the
/// readings when the handle is issued and from the store's rows when it is
/// resolved; the two must agree.
fn rows_hash(instrument: &str, channels: &[(String, Runs)]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"saw/handle/rows/1");
    put(&mut h, instrument.as_bytes());
    h.update((channels.len() as u64).to_be_bytes());
    for (name, runs) in channels {
        put(&mut h, name.as_bytes());
        h.update((runs.len() as u64).to_be_bytes());
        for (key, rows) in runs {
            put(&mut h, key.source.as_str().as_bytes());
            put(&mut h, key.quantity.as_str().as_bytes());
            put(
                &mut h,
                key.unit.as_ref().map_or("", Unit::as_str).as_bytes(),
            );
            h.update((rows.len() as u64).to_be_bytes());
            for r in rows {
                h.update(r.version.to_be_bytes());
                h.update(r.received_ns.to_be_bytes());
                put(&mut h, r.value.as_bytes());
                h.update([trust_code(r.trust)]);
            }
        }
    }
    h.finalize().into()
}

// ---- the records ----------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunRec {
    source: String,
    quantity: String,
    unit: String,
    first: u64,
    last: u64,
}

impl RunRec {
    fn count(&self) -> u64 {
        self.last - self.first + 1
    }

    fn key(&self, instrument: &str) -> Option<SeriesKey> {
        Some(SeriesKey {
            instrument: Ident::new(instrument).ok()?,
            source: Ident::new(&self.source).ok()?,
            quantity: Ident::new(&self.quantity).ok()?,
            unit: if self.unit.is_empty() {
                None
            } else {
                Some(Unit::new(&self.unit).ok()?)
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChannelRec {
    name: String,
    runs: Vec<RunRec>,
}

/// One handle as the index keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandleRec {
    n: u32,
    tick: u64,
    principal: String,
    instrument: String,
    evidence: [u8; 32],
    rows: [u8; 32],
    channels: Vec<ChannelRec>,
}

impl HandleRec {
    /// The handle number.
    #[must_use]
    pub const fn number(&self) -> u32 {
        self.n
    }

    /// The owning principal.
    #[must_use]
    pub fn principal(&self) -> &str {
        &self.principal
    }

    /// For each series the handle names: the key and the version range
    /// `first..=last` of the readings it kept (over all its runs).
    #[must_use]
    pub fn series_ranges(&self) -> Vec<(SeriesKey, u64, u64)> {
        let mut out: BTreeMap<SeriesKey, (u64, u64)> = BTreeMap::new();
        for run in self.channels.iter().flat_map(|c| &c.runs) {
            if let Some(k) = run.key(&self.instrument) {
                let e = out.entry(k).or_insert((run.first, run.last));
                e.0 = e.0.min(run.first);
                e.1 = e.1.max(run.last);
            }
        }
        out.into_iter().map(|(k, (a, b))| (k, a, b)).collect()
    }
}

// ---- the byte format ------------------------------------------------------

fn put_str(out: &mut Vec<u8>, s: &str) -> Option<()> {
    out.push(u8::try_from(s.len()).ok()?);
    out.extend_from_slice(s.as_bytes());
    Some(())
}

fn encode_handle(r: &HandleRec) -> Option<Vec<u8>> {
    let mut b = vec![KIND_HANDLE];
    b.extend_from_slice(&r.n.to_le_bytes());
    b.extend_from_slice(&r.tick.to_le_bytes());
    put_str(&mut b, &r.principal)?;
    put_str(&mut b, &r.instrument)?;
    b.extend_from_slice(&r.evidence);
    b.extend_from_slice(&r.rows);
    b.push(u8::try_from(r.channels.len()).ok()?);
    for c in &r.channels {
        put_str(&mut b, &c.name)?;
        b.push(u8::try_from(c.runs.len()).ok()?);
        for run in &c.runs {
            put_str(&mut b, &run.source)?;
            put_str(&mut b, &run.quantity)?;
            put_str(&mut b, &run.unit)?;
            b.extend_from_slice(&run.first.to_le_bytes());
            b.extend_from_slice(&run.last.to_le_bytes());
        }
    }
    (b.len() <= MAX_BODY).then_some(b)
}

/// The bounds a handle must keep for the log to read it back.
fn fits(r: &HandleRec) -> bool {
    r.channels.len() <= MAX_CHANNELS
        && r.channels.iter().map(|c| c.runs.len()).sum::<usize>() <= MAX_RUNS
        && r.channels
            .iter()
            .flat_map(|c| &c.runs)
            .all(|run| run.first >= 1 && run.last >= run.first)
        && !r.principal.is_empty()
        && valid_number(r.n)
}

fn frame(body: &[u8]) -> Vec<u8> {
    let len = u32::try_from(body.len()).unwrap_or(u32::MAX).to_le_bytes();
    let mut out = Vec::with_capacity(FRAME_HEAD + body.len());
    out.extend_from_slice(&len);
    out.extend_from_slice(&crc32(&[&len, body]).to_le_bytes());
    out.extend_from_slice(body);
    out
}

fn header_body() -> Vec<u8> {
    let mut b = vec![KIND_HEADER];
    b.extend_from_slice(MAGIC);
    b.push(FORMAT_VERSION);
    b
}

fn simple_body(kind: u8, n: u32) -> Vec<u8> {
    let mut b = vec![kind];
    b.extend_from_slice(&n.to_le_bytes());
    b
}

struct Cur<'a>(&'a [u8]);

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8)
            .and_then(|b| b.try_into().ok())
            .map(u64::from_le_bytes)
    }
    fn hash(&mut self) -> Option<[u8; 32]> {
        self.take(32).and_then(|b| b.try_into().ok())
    }
    fn str(&mut self) -> Option<String> {
        let n = usize::from(self.u8()?);
        std::str::from_utf8(self.take(n)?).ok().map(str::to_owned)
    }
}

enum Rec {
    Header,
    Handle(HandleRec),
    Drop(u32),
    Reserve(u32),
}

fn valid_number(n: u32) -> bool {
    (1..=MAX_HANDLE).contains(&n)
}

fn decode(body: &[u8]) -> Option<Rec> {
    let mut c = Cur(body);
    let rec = match c.u8()? {
        KIND_HEADER => {
            if c.take(MAGIC.len())? != MAGIC || c.u8()? != FORMAT_VERSION {
                return None;
            }
            Rec::Header
        }
        KIND_HANDLE => {
            let n = c.u32()?;
            let tick = c.u64()?;
            let principal = c.str()?;
            let instrument = c.str()?;
            Ident::new(&instrument).ok()?;
            let evidence = c.hash()?;
            let rows = c.hash()?;
            let nch = usize::from(c.u8()?);
            let mut channels = Vec::with_capacity(nch);
            let mut total_runs = 0usize;
            for _ in 0..nch {
                let name = c.str()?;
                let nruns = usize::from(c.u8()?);
                total_runs += nruns;
                let mut runs = Vec::with_capacity(nruns);
                for _ in 0..nruns {
                    let run = RunRec {
                        source: c.str()?,
                        quantity: c.str()?,
                        unit: c.str()?,
                        first: c.u64()?,
                        last: c.u64()?,
                    };
                    if run.first == 0 || run.last < run.first || run.key(&instrument).is_none() {
                        return None;
                    }
                    runs.push(run);
                }
                channels.push(ChannelRec { name, runs });
            }
            if !valid_number(n)
                || nch > MAX_CHANNELS
                || total_runs > MAX_RUNS
                || principal.is_empty()
            {
                return None;
            }
            Rec::Handle(HandleRec {
                n,
                tick,
                principal,
                instrument,
                evidence,
                rows,
                channels,
            })
        }
        KIND_DROP => Rec::Drop(c.u32()?),
        KIND_RESERVE => {
            let n = c.u32()?;
            if n > MAX_HANDLE {
                return None;
            }
            Rec::Reserve(n)
        }
        _ => return None,
    };
    c.0.is_empty().then_some(rec)
}

// ---- the index ------------------------------------------------------------

/// Why the index could not be opened or written. Host-written: no path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HandleError {
    /// A file or directory is not private, not ours, or a link.
    #[error("the handle index is not a private file of this user: {0}")]
    Refused(&'static str),
    /// The file is damaged or not an index; it is left as it is.
    #[error("the handle index is damaged: {0}")]
    Corrupt(&'static str),
    /// A read or write failed.
    #[error("the handle index could not {0}")]
    Io(&'static str),
    /// This handle does not fit the bounds; nothing was written.
    #[error("the handle does not fit the index: {0}")]
    TooBig(&'static str),
}

/// The handle index file: opened under the fence, appended durably.
#[derive(Debug)]
pub struct HandleIndex {
    dir: PathBuf,
    me: u32,
    file: File,
    ident: (u64, u64),
    len: u64,
    high: u32,
    records: BTreeMap<u32, HandleRec>,
}

fn refuse(what: &'static str) -> HandleError {
    HandleError::Refused(what)
}

fn io_(what: &'static str) -> impl Fn(io::Error) -> HandleError {
    move |_| HandleError::Io(what)
}

fn private_file(m: &fs::Metadata, me: u32) -> bool {
    m.is_file() && m.uid() == me && m.mode() & 0o077 == 0 && m.nlink() == 1
}

impl HandleIndex {
    /// Opens the index in `state_dir` (the daemon's private directory, `me`
    /// its user id), making it if there is none.
    ///
    /// # Errors
    ///
    /// [`HandleError::Refused`] for a state directory or file that is not
    /// private, a link, or of another owner; [`HandleError::Corrupt`] for a
    /// file that is not a whole index; [`HandleError::Io`]. The file is never
    /// replaced after a refusal.
    pub fn open(state_dir: &Path, me: u32) -> Result<Self, HandleError> {
        let m = fs::symlink_metadata(state_dir).map_err(io_("look at the state directory"))?;
        if !m.is_dir() || m.uid() != me || m.mode() & 0o077 != 0 {
            return Err(refuse("the state directory is not private"));
        }
        let path = state_dir.join(INDEX_FILE);
        let (records, high, torn_or_dirty, len) = match fs::symlink_metadata(&path) {
            Ok(m) => {
                if !private_file(&m, me) {
                    return Err(refuse("the index is not a private regular file"));
                }
                let mut f = OpenOptions::new()
                    .read(true)
                    .custom_flags(crate::store::nofollow())
                    .open(&path)
                    .map_err(io_("open the index"))?;
                let fm = f.metadata().map_err(io_("look at the index"))?;
                if !private_file(&fm, me) || fm.ino() != m.ino() || fm.dev() != m.dev() {
                    return Err(refuse("the index is not a private regular file"));
                }
                let mut bytes = Vec::new();
                Read::take(&mut f, MAX_FILE + 1)
                    .read_to_end(&mut bytes)
                    .map_err(io_("read the index"))?;
                if bytes.len() as u64 > MAX_FILE {
                    return Err(HandleError::Corrupt("the index is over its size bound"));
                }
                let (records, high, dirty) = parse(&bytes)?;
                (
                    records,
                    high,
                    dirty || bytes.len() as u64 > COMPACT_OVER,
                    bytes.len() as u64,
                )
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (BTreeMap::new(), 0, true, 0),
            Err(_) => return Err(HandleError::Io("look at the index")),
        };
        let len = if torn_or_dirty {
            rewrite(state_dir, high, &records)?
        } else {
            len
        };
        let (file, ident) = open_append(&path, me)?;
        Ok(HandleIndex {
            dir: state_dir.to_path_buf(),
            me,
            file,
            ident,
            len,
            high,
            records,
        })
    }

    /// The number the next handle takes: past every number ever issued.
    #[must_use]
    pub fn next_number(&self) -> Option<u32> {
        self.high.checked_add(1).filter(|n| valid_number(*n))
    }

    /// The highest number ever issued, as far as the log knows.
    #[must_use]
    pub const fn high_water(&self) -> u32 {
        self.high
    }

    /// The handle `n`, if the index holds it.
    #[must_use]
    pub fn get(&self, n: u32) -> Option<&HandleRec> {
        self.records.get(&n)
    }

    /// Every handle held.
    pub fn records(&self) -> impl Iterator<Item = &HandleRec> {
        self.records.values()
    }

    /// How many handles are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// True when none is.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Bytes in the file.
    #[must_use]
    pub const fn file_len(&self) -> u64 {
        self.len
    }

    /// Writes `rec` (its number must be [`HandleIndex::next_number`]) and
    /// does not return before it is on disk. Drops the principal's oldest
    /// handle past [`MAX_PER_PRINCIPAL`], and the oldest of all past
    /// [`MAX_RECORDS`], in the same write.
    ///
    /// # Errors
    ///
    /// [`HandleError::TooBig`] (nothing written, the index stays usable);
    /// [`HandleError::Io`] or [`HandleError::Refused`] (the caller must stop
    /// using the index: it may or may not hold the handle).
    pub fn append(&mut self, rec: HandleRec) -> Result<(), HandleError> {
        if Some(rec.n) != self.next_number() {
            return Err(HandleError::TooBig("the number is not the next one"));
        }
        if !fits(&rec) {
            return Err(HandleError::TooBig("the record is over its bounds"));
        }
        let body = encode_handle(&rec).ok_or(HandleError::TooBig("the record is over its size"))?;
        let mut evict: Vec<u32> = Vec::new();
        let mine: Vec<u32> = self
            .records
            .values()
            .filter(|r| r.principal == rec.principal)
            .map(|r| r.n)
            .collect();
        if mine.len() >= MAX_PER_PRINCIPAL {
            evict.extend(mine.iter().take(mine.len() + 1 - MAX_PER_PRINCIPAL));
        }
        if self.records.len() + 1 - evict.len() > MAX_RECORDS {
            let more: Vec<u32> = self
                .records
                .keys()
                .filter(|n| !evict.contains(n))
                .take(self.records.len() + 1 - evict.len() - MAX_RECORDS)
                .copied()
                .collect();
            evict.extend(more);
        }
        let mut buf = frame(&body);
        for n in &evict {
            buf.extend_from_slice(&frame(&simple_body(KIND_DROP, *n)));
        }
        if self.len + buf.len() as u64 > MAX_FILE {
            self.compact()?;
            if self.len + buf.len() as u64 > MAX_FILE {
                return Err(HandleError::TooBig("the index is full"));
            }
        }
        self.write(&buf)?;
        self.high = rec.n;
        for n in evict {
            self.records.remove(&n);
        }
        self.records.insert(rec.n, rec);
        Ok(())
    }

    /// Removes handles (their readings are past retention) durably.
    ///
    /// # Errors
    ///
    /// As [`HandleIndex::append`] for a write that fails.
    pub fn remove(&mut self, numbers: &[u32]) -> Result<(), HandleError> {
        let gone: Vec<u32> = numbers
            .iter()
            .copied()
            .filter(|n| self.records.contains_key(n))
            .collect();
        if gone.is_empty() {
            return Ok(());
        }
        let mut buf = Vec::new();
        for n in &gone {
            buf.extend_from_slice(&frame(&simple_body(KIND_DROP, *n)));
        }
        if self.len + buf.len() as u64 > MAX_FILE {
            self.compact()?;
        }
        self.write(&buf)?;
        for n in gone {
            self.records.remove(&n);
        }
        // The log still holds the dropped handles' frames: rewrite it so it
        // holds what is live.
        self.compact()
    }

    /// One durable append of `buf`, after checking that the path still names
    /// the file that was opened.
    fn write(&mut self, buf: &[u8]) -> Result<(), HandleError> {
        let path = self.dir.join(INDEX_FILE);
        let m = fs::symlink_metadata(&path).map_err(io_("look at the index"))?;
        if !private_file(&m, self.me) || (m.dev(), m.ino()) != self.ident {
            return Err(refuse("the index file was replaced"));
        }
        self.file
            .write_all(buf)
            .and_then(|()| self.file.sync_data())
            .map_err(io_("write the index"))?;
        self.len += buf.len() as u64;
        Ok(())
    }

    /// Rewrites the log as the header, the high-water mark and the live
    /// handles: a temporary file, `fsync`, rename over the log, `fsync` of
    /// the directory.
    fn compact(&mut self) -> Result<(), HandleError> {
        self.len = rewrite(&self.dir, self.high, &self.records)?;
        let (f, ident) = open_append(&self.dir.join(INDEX_FILE), self.me)?;
        self.file = f;
        self.ident = ident;
        Ok(())
    }
}

/// Writes the log afresh and returns its length: the header, the high-water
/// mark and the live handles, in a temporary file that is synced, renamed
/// over the log, with the directory synced after.
fn rewrite(dir: &Path, high: u32, records: &BTreeMap<u32, HandleRec>) -> Result<u64, HandleError> {
    let mut out = frame(&header_body());
    out.extend_from_slice(&frame(&simple_body(KIND_RESERVE, high)));
    for r in records.values() {
        let body = encode_handle(r).ok_or(HandleError::Corrupt("a handle no longer encodes"))?;
        out.extend_from_slice(&frame(&body));
    }
    let tmp = dir.join(INDEX_TMP);
    let file = dir.join(INDEX_FILE);
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(HandleError::Io("clear the temporary file")),
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(crate::store::nofollow())
        .open(&tmp)
        .map_err(io_("make the temporary file"))?;
    let written = f.write_all(&out).and_then(|()| f.sync_all());
    drop(f);
    if written.and_then(|()| fs::rename(&tmp, &file)).is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(HandleError::Io("rewrite the index"));
    }
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(io_("sync the state directory"))?;
    Ok(out.len() as u64)
}

fn open_append(path: &Path, me: u32) -> Result<(File, (u64, u64)), HandleError> {
    let f = OpenOptions::new()
        .append(true)
        .custom_flags(crate::store::nofollow())
        .open(path)
        .map_err(io_("open the index"))?;
    let m = f.metadata().map_err(io_("look at the index"))?;
    if !private_file(&m, me) {
        return Err(refuse("the index is not a private regular file"));
    }
    Ok((f, (m.dev(), m.ino())))
}

/// Reads a whole log. Returns the live handles, the high-water mark and
/// whether the log wants rewriting (an incomplete tail, or dropped handles).
fn parse(bytes: &[u8]) -> Result<(BTreeMap<u32, HandleRec>, u32, bool), HandleError> {
    let mut records: BTreeMap<u32, HandleRec> = BTreeMap::new();
    let mut high = 0u32;
    let mut last_handle = 0u32;
    let mut dirty = false;
    let mut pos = 0usize;
    let mut first = true;
    while pos < bytes.len() {
        let rest = &bytes[pos..];
        if rest.len() < FRAME_HEAD {
            if rest.iter().all(|b| *b == 0) || !first {
                dirty = true;
                break;
            }
            return Err(HandleError::Corrupt("the index has no header"));
        }
        let len_bytes = [rest[0], rest[1], rest[2], rest[3]];
        let len = u32::from_le_bytes(len_bytes) as usize;
        if len == 0 {
            if rest.iter().all(|b| *b == 0) && !first {
                dirty = true;
                break;
            }
            return Err(HandleError::Corrupt("a frame has no length"));
        }
        if len > MAX_BODY {
            return Err(HandleError::Corrupt("a frame is over its size"));
        }
        let Some(body) = rest.get(FRAME_HEAD..FRAME_HEAD + len) else {
            // A frame that runs past the end: a write that never finished.
            if first {
                return Err(HandleError::Corrupt("the index has no header"));
            }
            dirty = true;
            break;
        };
        let want = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]);
        if crc32(&[&len_bytes, body]) != want {
            return Err(HandleError::Corrupt("a frame does not match its checksum"));
        }
        let rec = decode(body).ok_or(HandleError::Corrupt("a frame is not a record"))?;
        match (first, rec) {
            (true, Rec::Header) => {}
            (true, _) => return Err(HandleError::Corrupt("the index has no header")),
            (false, Rec::Header) => return Err(HandleError::Corrupt("a second header")),
            (false, Rec::Handle(r)) => {
                if r.n <= last_handle || records.contains_key(&r.n) {
                    return Err(HandleError::Corrupt("handle numbers do not rise"));
                }
                last_handle = r.n;
                high = high.max(r.n);
                records.insert(r.n, r);
            }
            (false, Rec::Drop(n)) => {
                dirty = true;
                records.remove(&n);
            }
            (false, Rec::Reserve(n)) => high = high.max(n),
        }
        first = false;
        pos += FRAME_HEAD + len;
    }
    if first {
        return Err(HandleError::Corrupt("the index is empty"));
    }
    Ok((records, high, dirty))
}

// ---- the daemon's backend -------------------------------------------------

/// Handles kept in the daemon's handle index and resolved from the reading
/// store.
#[derive(Debug)]
pub struct PersistentHandles {
    /// `None` when the index could not be opened or written: no handle is
    /// issued until the daemon restarts.
    index: Option<HandleIndex>,
    last_prune: Option<Instant>,
}

impl PersistentHandles {
    /// Opens the index in `state_dir`. On any problem the backend issues no
    /// handles and says so on stderr (a fixed line, no path).
    #[must_use]
    pub fn open(state_dir: &Path, me: u32) -> Self {
        match HandleIndex::open(state_dir, me) {
            Ok(index) => Self::with_index(index),
            Err(e) => {
                eprintln!("saw-bench: {e}; reads return no rd-N handle");
                PersistentHandles {
                    index: None,
                    last_prune: None,
                }
            }
        }
    }

    /// A backend over an open index.
    #[must_use]
    pub const fn with_index(index: HandleIndex) -> Self {
        PersistentHandles {
            index: Some(index),
            last_prune: None,
        }
    }

    /// The index, while it is usable.
    #[must_use]
    pub const fn index(&self) -> Option<&HandleIndex> {
        self.index.as_ref()
    }

    /// Prunes the handles that have expired in `rs`: any reading they cover is past retention.
    /// Returns how many were dropped.
    pub fn prune(&mut self, rs: &ReadingStore) -> usize {
        let Some(index) = self.index.as_mut() else {
            return 0;
        };
        let dead: Vec<u32> = index
            .records()
            .filter(|r| {
                // The same test `resolve` uses for "expired": once any
                // reading a handle covers is past retention it can never be
                // served again, so it is pruned (#417).
                r.series_ranges()
                    .iter()
                    .any(|(k, first, _)| rs.oldest_held(k).is_some_and(|o| o > *first))
            })
            .map(HandleRec::number)
            .collect();
        if dead.is_empty() {
            return 0;
        }
        if index.remove(&dead).is_err() {
            self.index = None;
            return 0;
        }
        dead.len()
    }
}

/// The runs of a snapshot with the store versions its readings were given,
/// or `None` when the store cannot say.
fn draft(rs: &ReadingStore, snap: &Snapshot) -> Option<(Vec<ChannelRec>, [u8; 32])> {
    if snap.channels.len() > MAX_CHANNELS {
        return None;
    }
    let key_of = |r: &Reading| SeriesKey {
        instrument: snap.instrument.clone(),
        source: r.source_id().clone(),
        quantity: r.quantity().clone(),
        unit: r.unit().cloned(),
    };
    // How many readings of each series the snapshot holds, and the one that
    // came last: the store's newest reading of the series must be it, and
    // the versions then run backwards from the store's version.
    let mut counts: BTreeMap<SeriesKey, (u64, &Reading)> = BTreeMap::new();
    for (_, readings) in &snap.channels {
        for r in readings {
            let e = counts.entry(key_of(r)).or_insert((0, r));
            e.0 += 1;
            e.1 = r;
        }
    }
    let mut next: BTreeMap<SeriesKey, u64> = BTreeMap::new();
    for (key, (m, last)) in &counts {
        let newest = rs.recorded_latest_of(key)?;
        if newest.received_at != last.received_at()
            || newest.value.text() != last.value().text()
            || newest.version < *m
        {
            return None;
        }
        next.insert(key.clone(), newest.version - m + 1);
    }
    let mut channels: Vec<ChannelRec> = Vec::new();
    let mut hashed: Vec<(String, Runs)> = Vec::new();
    let mut total_runs = 0usize;
    for (name, readings) in &snap.channels {
        let mut runs: Vec<RunRec> = Vec::new();
        let mut rows: Runs = Vec::new();
        let mut prev: Option<SeriesKey> = None;
        for r in readings {
            let key = key_of(r);
            let version = *next.get(&key)?;
            next.insert(key.clone(), version + 1);
            let row = Row {
                version,
                received_ns: r.received_at().as_unix_nanos(),
                value: r.value().text().to_owned(),
                trust: r.trust(),
            };
            if prev.as_ref() == Some(&key) {
                if let (Some(run), Some((_, rs_rows))) = (runs.last_mut(), rows.last_mut()) {
                    run.last = version;
                    rs_rows.push(row);
                }
            } else {
                runs.push(RunRec {
                    source: key.source.as_str().to_owned(),
                    quantity: key.quantity.as_str().to_owned(),
                    unit: key.unit.as_ref().map_or("", Unit::as_str).to_owned(),
                    first: version,
                    last: version,
                });
                rows.push((key.clone(), vec![row]));
                prev = Some(key);
            }
        }
        total_runs += runs.len();
        if total_runs > MAX_RUNS
            || runs.iter().any(|r| r.count() > MAX_ROWS as u64)
            || runs.len() > usize::from(u8::MAX)
        {
            return None;
        }
        channels.push(ChannelRec {
            name: name.clone(),
            runs,
        });
        hashed.push((name.clone(), rows));
    }
    Some((channels, rows_hash(snap.instrument.as_str(), &hashed)))
}

impl HandleBackend for PersistentHandles {
    fn issue(
        &mut self,
        who: Option<&str>,
        host: &Host,
        store: &mut Store<Snapshot>,
        tick: u64,
        snapshot: Snapshot,
    ) -> Result<Option<Handle>, StoreFull> {
        let (Some(index), Some(who), Some(rs)) = (self.index.as_mut(), who, host.reading_store())
        else {
            return Ok(None);
        };
        let Some((channels, rows)) = draft(rs, &snapshot) else {
            return Ok(None);
        };
        let Some(n) = index.next_number() else {
            return Err(StoreFull);
        };
        let rec = HandleRec {
            n,
            tick,
            principal: who.to_owned(),
            instrument: snapshot.instrument.as_str().to_owned(),
            evidence: snapshot.content_hash,
            rows,
            channels,
        };
        match index.append(rec) {
            Ok(()) => {}
            Err(HandleError::TooBig(_)) => return Ok(None),
            Err(e) => {
                eprintln!("saw-bench: {e}; reads return no rd-N handle from now on");
                self.index = None;
                return Ok(None);
            }
        }
        store.put_as(n, tick, snapshot).map(Some)
    }

    fn resolve(&self, who: Option<&str>, host: &Host, handle: Handle) -> Resolved {
        let (Some(index), Some(who)) = (self.index.as_ref(), who) else {
            return Resolved::Unknown;
        };
        if handle.kind() != HandleKind::Read {
            return Resolved::Unknown;
        }
        let Some(rec) = index.get(handle.number()).filter(|r| r.principal == who) else {
            return Resolved::Unknown;
        };
        let Some(rs) = host.reading_store() else {
            return Resolved::Gone(WHY_UNVERIFIED);
        };
        restore(rs, rec)
    }

    fn maintain(&mut self, host: &Host) {
        if self.last_prune.is_some_and(|t| t.elapsed() < PRUNE_EVERY) {
            return;
        }
        self.last_prune = Some(Instant::now());
        if let Some(rs) = host.reading_store() {
            self.prune(rs);
        }
    }

    fn persisted(&self, host: &Host) -> bool {
        self.index.is_some() && host.reading_store().is_some()
    }
}

/// Reads the rows a handle names from the store and serves them only if they
/// are all there and hash as they did.
fn restore(rs: &ReadingStore, rec: &HandleRec) -> Resolved {
    let Ok(instrument) = Ident::new(&rec.instrument) else {
        return Resolved::Gone(WHY_UNVERIFIED);
    };
    let mut hashed: Vec<(String, Runs)> = Vec::new();
    let mut facts: Vec<Vec<Fact>> = Vec::new();
    for ch in &rec.channels {
        let mut runs: Runs = Vec::new();
        let mut chan: Vec<Fact> = Vec::new();
        for run in &ch.runs {
            let Some(key) = run.key(&rec.instrument) else {
                return Resolved::Gone(WHY_UNVERIFIED);
            };
            let Ok(count) = usize::try_from(run.count()) else {
                return Resolved::Gone(WHY_UNVERIFIED);
            };
            let rows = match rs.range(&RangeQuery {
                series: key.clone(),
                from: UtcNanos::from_unix_nanos(i64::MIN),
                to: UtcNanos::from_unix_nanos(i64::MAX),
                as_of_version: Some(run.last),
                after_version: Some(run.first - 1),
                limit: count,
            }) {
                Ok(r) => r,
                Err(_) => return Resolved::Gone(WHY_UNVERIFIED),
            };
            if rows.oldest_version > run.first {
                return Resolved::Gone(WHY_EXPIRED);
            }
            let exact = rows.unreadable_bytes == 0
                && rows.rows.len() == count
                && rows
                    .rows
                    .iter()
                    .zip(run.first..)
                    .all(|(row, version)| row.version == version);
            if !exact {
                return Resolved::Gone(WHY_UNVERIFIED);
            }
            for row in &rows.rows {
                chan.push(Fact {
                    source: run.source.clone(),
                    quantity: run.quantity.clone(),
                    unit: key.unit.clone(),
                    value: row.value.clone(),
                    trust: row.trust,
                    received_at: row.received_at,
                });
            }
            runs.push((
                key,
                rows.rows
                    .iter()
                    .map(|row| Row {
                        version: row.version,
                        received_ns: row.received_at.as_unix_nanos(),
                        value: row.value.text().to_owned(),
                        trust: row.trust,
                    })
                    .collect(),
            ));
        }
        hashed.push((ch.name.clone(), runs));
        facts.push(chan);
    }
    if rows_hash(&rec.instrument, &hashed) != rec.rows {
        return Resolved::Gone(WHY_UNVERIFIED);
    }
    Resolved::Found(Restored {
        instrument,
        tick: rec.tick,
        content_hash: rec.evidence,
        channels: facts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::latch::HostLatch;
    use crate::peer::current_uid;
    use crate::sim::SimWorld;
    use crate::store::{StoreConfig, StoreRecorder};
    use crate::tools::Bench;
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("saw-handles-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn quick() -> StoreConfig {
        StoreConfig {
            sync_every: Duration::ZERO,
            ..StoreConfig::default()
        }
    }

    /// A daemon-style bench on a simulated world, with the real reading store
    /// recording into `dir` and the persistent handle backend over the same
    /// directory: what the daemon builds, minus the sockets.
    fn bench_in(dir: &Path, cfg: StoreConfig) -> (Bench, SimWorld) {
        let world = SimWorld::new().unwrap();
        let mut host = world.host().unwrap();
        let store = ReadingStore::open(dir, current_uid(), cfg, host.now()).unwrap();
        host.set_recorder(Box::new(StoreRecorder::new(store)));
        host.tick();
        let mut bench = Bench::served(host);
        bench.set_handle_backend(Box::new(PersistentHandles::open(dir, current_uid())));
        bench.observe();
        (bench, world)
    }

    fn tick(bench: &mut Bench, world: &SimWorld) {
        let step = bench.host().config().poll_ms.saturating_mul(1_000_000);
        world
            .clock()
            .advance_nanos(i64::try_from(step).unwrap_or(i64::MAX));
        bench.host_mut().tick();
        bench.observe();
    }

    /// One call as `who` on a fresh connection (an empty connection store),
    /// the way a reconnected or restarted client meets the daemon.
    fn call(bench: &mut Bench, who: &str, name: &str, arguments: Value) -> (String, bool, Value) {
        let mut latch = HostLatch::new();
        let mut store = Store::default();
        let r = bench.call_tool_result_as(who, &mut latch, &mut store, name, arguments);
        (r.text, r.is_error, r.structured.unwrap_or(Value::Null))
    }

    fn first_instrument(bench: &Bench) -> String {
        bench.host().slots()[0].id().to_string()
    }

    /// The `evidence:` line of a result.
    fn evidence(text: &str) -> String {
        text.lines()
            .find(|l| l.starts_with("evidence: "))
            .unwrap_or_else(|| panic!("no evidence line in {text}"))
            .to_owned()
    }

    /// The statistics lines of a `session_query` result.
    fn stat_lines(text: &str) -> Vec<String> {
        text.lines()
            .filter(|l| l.contains(" reading(s) "))
            .map(str::to_owned)
            .collect()
    }

    fn handle_in(text: &str) -> String {
        text.split_whitespace()
            .find(|w| w.starts_with("rd-"))
            .unwrap_or_else(|| panic!("no handle in {text}"))
            .trim_end_matches([';', ',', ':'])
            .to_owned()
    }

    /// #417: a handle read before a restart resolves after it, shows the
    /// hash it was issued with, and gives the same statistics.
    #[test]
    fn regression_417_a_handle_resolves_with_the_same_hash_after_a_restart() {
        let dir = scratch("restart");
        let (mut bench, world) = bench_in(&dir, quick());
        for _ in 0..4 {
            tick(&mut bench, &world);
        }
        let id = first_instrument(&bench);
        let (text, err, _) = call(&mut bench, "p1", "read", json!({ "instrument": id }));
        assert!(!err, "{text}");
        let handle = handle_in(&text);
        let issued = evidence(&text);
        let args = json!({ "handle": handle });
        let (before, err, before_typed) = call(&mut bench, "p1", "session_query", args.clone());
        // The connection that read it has it in memory; this one did not read
        // it, so it was resolved from the index and the store already.
        assert!(!err, "{before}");
        assert_eq!(evidence(&before), issued);
        drop(bench);
        drop(world);

        let (mut bench, _world) = bench_in(&dir, quick());
        let (after, err, after_typed) = call(&mut bench, "p1", "session_query", args);
        assert!(!err, "{after}");
        assert_eq!(evidence(&after), issued, "the hash a caller holds changed");
        assert!(!stat_lines(&before).is_empty(), "{before}");
        assert_eq!(stat_lines(&after), stat_lines(&before));
        assert_eq!(
            after_typed["saw"]["channels"], before_typed["saw"]["channels"],
            "the typed statistics differ after a restart"
        );
        assert_eq!(
            after_typed["saw"]["evidence"],
            before_typed["saw"]["evidence"]
        );
        // A window form resolves too.
        let (win, err, _) = call(
            &mut bench,
            "p1",
            "session_query",
            json!({ "handle": handle, "from": 0, "to": 1 }),
        );
        assert!(!err, "{win}");
        // The next read gets a new number.
        let (text2, _, _) = call(&mut bench, "p1", "read", json!({ "instrument": id }));
        assert_ne!(handle_in(&text2), handle);
        let _ = fs::remove_dir_all(&dir);
    }

    /// One `render` as `who` on a fresh connection: (text, is_error, PNG).
    fn render_as(
        bench: &mut Bench,
        who: &str,
        arguments: Value,
    ) -> (String, bool, Option<Vec<u8>>) {
        let mut latch = HostLatch::new();
        let mut store = Store::default();
        let r = bench.call_tool_result_as(who, &mut latch, &mut store, "render", arguments);
        (r.text, r.is_error, r.image.map(|i| i.data))
    }

    /// #407: `render` finds a handle where `session_query` does: on a
    /// connection that did not read it, and after a restart, from the
    /// principal's kept handles verified against the reading store. The chart
    /// after the restart is the same picture, and another principal's handle
    /// is unknown to it as to `session_query`.
    #[test]
    fn regression_407_render_charts_a_handle_kept_across_a_restart() {
        let dir = scratch("render");
        let (mut bench, world) = bench_in(&dir, quick());
        for _ in 0..4 {
            tick(&mut bench, &world);
        }
        let id = first_instrument(&bench);
        let (text, err, _) = call(&mut bench, "p1", "read", json!({ "instrument": id }));
        assert!(!err, "{text}");
        let handle = handle_in(&text);
        let mut before = Vec::new();
        for kind in ["band", "bars", "histogram"] {
            let (t, err, png) = render_as(
                &mut bench,
                "p1",
                json!({ "from_handles": [handle], "kind": kind }),
            );
            assert!(!err, "{kind}: {t}");
            assert!(png.is_some(), "{kind}");
            before.push((t, png));
        }
        let (q, _, _) = call(
            &mut bench,
            "p1",
            "session_query",
            json!({ "handle": handle }),
        );
        let series = |t: &str| t.lines().filter(|l| l.starts_with("series ")).count();
        assert_eq!(series(&before[0].0), stat_lines(&q).len(), "{q}");
        drop(bench);
        drop(world);

        let (mut bench, _world) = bench_in(&dir, quick());
        for (i, kind) in ["band", "bars", "histogram"].iter().enumerate() {
            let (t, err, png) = render_as(
                &mut bench,
                "p1",
                json!({ "from_handles": [handle], "kind": kind }),
            );
            assert!(!err, "{kind}: {t}");
            assert_eq!(
                png, before[i].1,
                "{kind}: the picture changed after a restart"
            );
            let lines = |t: &str| {
                t.lines()
                    .filter(|l| l.starts_with("series ") || l.starts_with("axes: "))
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            assert_eq!(lines(&t), lines(&before[i].0), "{kind}");
        }
        let (theirs, err_a, png_a) =
            render_as(&mut bench, "p2", json!({ "from_handles": [handle] }));
        let (never, err_b, _) = render_as(&mut bench, "p2", json!({ "from_handles": ["rd-777"] }));
        assert!(err_a && err_b && png_a.is_none());
        assert_eq!(theirs, never, "another principal's handle is told apart");
        assert!(
            theirs.contains("no_such_handle") && theirs.contains(WHY_UNKNOWN),
            "{theirs}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// #434: a restored handle carries each reading's receive time, so a
    /// chart over a time window is the same picture and legend after a
    /// restart as before it.
    #[test]
    fn regression_434_a_time_window_chart_is_the_same_after_a_restart() {
        let dir = scratch("render-window");
        let (mut bench, world) = bench_in(&dir, quick());
        for _ in 0..6 {
            tick(&mut bench, &world);
        }
        let id = first_instrument(&bench);
        let (text, err, _) = call(&mut bench, "p1", "read", json!({ "instrument": id }));
        assert!(!err, "{text}");
        let handle = handle_in(&text);
        let args = json!({ "from_handles": [handle], "window": { "last_s": 60 } });
        let (before, err, png_before) = render_as(&mut bench, "p1", args.clone());
        assert!(!err, "{before}");
        assert!(png_before.is_some());
        assert!(before.contains("x is receive time"), "{before}");
        drop(bench);
        drop(world);

        let (mut bench, _world) = bench_in(&dir, quick());
        let (after, err, png_after) = render_as(&mut bench, "p1", args);
        assert!(!err, "{after}");
        assert_eq!(png_after, png_before, "the picture changed after a restart");
        let lines = |t: &str| {
            t.lines()
                .filter(|l| l.starts_with("series ") || l.starts_with("axes: "))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(lines(&after), lines(&before));
        assert!(before.contains(" bucket(s)"), "{before}");
        assert!(after.contains(" bucket(s)"), "{after}");
        let _ = fs::remove_dir_all(&dir);
    }

    fn rec(n: u32, who: &str) -> HandleRec {
        HandleRec {
            n,
            tick: 7,
            principal: who.to_owned(),
            instrument: "meter_a".to_owned(),
            evidence: [n as u8; 32],
            rows: [9; 32],
            channels: vec![ChannelRec {
                name: "meter_a/dc_v".to_owned(),
                runs: vec![RunRec {
                    source: "meter_a/dc_v".to_owned(),
                    quantity: "volt_dc".to_owned(),
                    unit: "V".to_owned(),
                    first: u64::from(n),
                    last: u64::from(n) + 1,
                }],
            }],
        }
    }

    /// #417: a number is never used twice: not after a restart, not after a
    /// crash right after the counter write (the handle frame is the counter),
    /// not after a torn write, and not after every handle is gone.
    #[test]
    fn regression_417_the_counter_is_never_reused_across_restarts_and_crashes() {
        let dir = scratch("counter");
        let me = current_uid();
        let mut ix = HandleIndex::open(&dir, me).unwrap();
        assert_eq!(ix.next_number(), Some(1));
        ix.append(rec(1, "p1")).unwrap();
        ix.append(rec(2, "p1")).unwrap();
        drop(ix);
        let mut ix = HandleIndex::open(&dir, me).unwrap();
        assert_eq!(ix.next_number(), Some(3), "a restart reused a number");
        // The crash: the record is written and synced, the process dies before
        // anything is returned. Its number is spent.
        ix.append(rec(3, "p1")).unwrap();
        drop(ix);
        let ix = HandleIndex::open(&dir, me).unwrap();
        assert_eq!(ix.next_number(), Some(4));
        assert!(ix.get(3).is_some());
        drop(ix);
        // A write cut short at the end of the log (not synced, never returned)
        // is cut away; the numbers before it hold.
        let path = dir.join(INDEX_FILE);
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        let half = frame(&encode_handle(&rec(4, "p1")).unwrap());
        f.write_all(&half[..half.len() / 2]).unwrap();
        drop(f);
        let mut ix = HandleIndex::open(&dir, me).unwrap();
        assert_eq!(ix.next_number(), Some(4));
        assert_eq!(ix.len(), 3);
        // Every handle pruned: the high-water mark outlives them.
        ix.remove(&[1, 2, 3]).unwrap();
        assert!(ix.is_empty());
        drop(ix);
        let ix = HandleIndex::open(&dir, me).unwrap();
        assert!(ix.is_empty());
        assert_eq!(ix.next_number(), Some(4), "pruning let a number come back");
        assert_eq!(ix.high_water(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    /// #417: through the daemon's wiring, a handle read in a run that is
    /// then lost still holds its number: the first read after the restart
    /// does not get it.
    #[test]
    fn regression_417_a_read_after_a_crash_never_takes_a_spent_number() {
        let dir = scratch("spent");
        let (mut bench, world) = bench_in(&dir, quick());
        tick(&mut bench, &world);
        let id = first_instrument(&bench);
        let mut seen = Vec::new();
        for _ in 0..3 {
            let (text, _, _) = call(&mut bench, "p1", "read", json!({ "instrument": id }));
            seen.push(handle_in(&text));
        }
        // No clean shutdown: the bench and its store are dropped as a killed
        // process would leave them (everything written was synced first).
        drop(bench);
        let (mut bench, _world) = bench_in(&dir, quick());
        let (text, _, _) = call(&mut bench, "p1", "read", json!({ "instrument": id }));
        let next = handle_in(&text);
        assert!(
            !seen.contains(&next),
            "{next} was issued before the restart"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// #417: a handle whose readings the store has rolled away says it has
    /// expired and serves nothing; once pruned it is unknown.
    #[test]
    fn regression_417_a_handle_past_retention_says_expired_and_serves_nothing() {
        let dir = scratch("expired");
        let small = StoreConfig {
            max_bytes: 8 * 4096,
            segment_bytes: 4096,
            max_age: None,
            sync_every: Duration::ZERO,
        };
        let (mut bench, world) = bench_in(&dir, small);
        for _ in 0..3 {
            tick(&mut bench, &world);
        }
        let id = first_instrument(&bench);
        let (text, _, _) = call(&mut bench, "p1", "read", json!({ "instrument": id }));
        let handle = handle_in(&text);
        let args = json!({ "handle": handle });
        // Fresh connections resolve it from the store while it is held.
        let (ok, err, _) = call(&mut bench, "p1", "session_query", args.clone());
        assert!(!err && !stat_lines(&ok).is_empty(), "{ok}");
        let mut rolled = false;
        for _ in 0..2000 {
            tick(&mut bench, &world);
            let (t, err, _) = call(&mut bench, "p1", "session_query", args.clone());
            if err {
                assert!(t.contains("expired"), "{t}");
                assert!(
                    stat_lines(&t).is_empty(),
                    "served from an expired handle: {t}"
                );
                assert!(!t.contains("content hash"), "{t}");
                rolled = true;
                break;
            }
            assert!(!stat_lines(&t).is_empty());
        }
        assert!(rolled, "the store never rolled the handle's readings away");
        // Pruned (the first maintain after the throttle), it is unknown.
        bench.maintain_handles();
        let (gone, err, _) = call(&mut bench, "p1", "session_query", args);
        assert!(err);
        assert!(gone.contains(WHY_UNKNOWN), "{gone}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// #417: a handle whose range or hash was tampered with, or whose rows are
    /// not there, is refused and serves nothing, never a partial set.
    #[test]
    fn regression_417_a_tampered_or_mismatched_range_is_refused() {
        let dir = scratch("tamper");
        let (mut bench, world) = bench_in(&dir, quick());
        for _ in 0..5 {
            tick(&mut bench, &world);
        }
        let id = first_instrument(&bench);
        let (text, _, _) = call(&mut bench, "p1", "read", json!({ "instrument": id }));
        let good = handle_in(&text);
        drop(bench);
        drop(world);
        // Rewrite the index with three altered copies of the handle.
        let me = current_uid();
        let mut ix = HandleIndex::open(&dir, me).unwrap();
        let orig = ix.get(1).unwrap().clone();
        let mut hash_flipped = orig.clone();
        hash_flipped.rows[0] ^= 1;
        let mut shorter = orig.clone();
        let run = shorter
            .channels
            .iter_mut()
            .flat_map(|c| c.runs.iter_mut())
            .find(|r| r.last > r.first)
            .expect("a run of two readings or more");
        run.first += 1;
        let mut past_the_end = orig.clone();
        past_the_end
            .channels
            .iter_mut()
            .flat_map(|c| c.runs.iter_mut())
            .for_each(|r| {
                r.first += 1000;
                r.last += 1000;
            });
        for (i, mut r) in [hash_flipped, shorter, past_the_end]
            .into_iter()
            .enumerate()
        {
            r.n = ix.next_number().unwrap();
            assert_eq!(r.n, 2 + u32::try_from(i).unwrap());
            ix.append(r).unwrap();
        }
        drop(ix);
        let (mut bench, _world) = bench_in(&dir, quick());
        let (ok, err, _) = call(&mut bench, "p1", "session_query", json!({ "handle": good }));
        assert!(!err, "positive control: {ok}");
        for n in 2..=4 {
            let (t, err, _) = call(
                &mut bench,
                "p1",
                "session_query",
                json!({ "handle": format!("rd-{n}") }),
            );
            assert!(err, "rd-{n} was served: {t}");
            assert!(t.contains("cannot be verified"), "rd-{n}: {t}");
            assert!(stat_lines(&t).is_empty(), "rd-{n}: {t}");
            assert!(!t.contains("content hash"), "rd-{n}: {t}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// #417 (lead's reading): another principal's handle is "unknown handle",
    /// the very answer for a number never issued.
    #[test]
    fn regression_417_another_principals_handle_is_unknown() {
        let dir = scratch("owner");
        let (mut bench, world) = bench_in(&dir, quick());
        for _ in 0..3 {
            tick(&mut bench, &world);
        }
        let id = first_instrument(&bench);
        let (text, _, _) = call(&mut bench, "alice", "read", json!({ "instrument": id }));
        let handle = handle_in(&text);
        drop(bench);
        drop(world);
        let (mut bench, _world) = bench_in(&dir, quick());
        let (own, err, _) = call(
            &mut bench,
            "alice",
            "session_query",
            json!({ "handle": handle }),
        );
        assert!(!err, "{own}");
        let (theirs, err_a, typed_a) = call(
            &mut bench,
            "bob",
            "session_query",
            json!({ "handle": handle }),
        );
        let (never, err_b, typed_b) = call(
            &mut bench,
            "bob",
            "session_query",
            json!({ "handle": "rd-777" }),
        );
        assert!(err_a && err_b);
        assert_eq!(theirs, never, "another principal's handle is told apart");
        assert_eq!(typed_a["saw"]["error"], typed_b["saw"]["error"]);
        assert!(theirs.contains(WHY_UNKNOWN), "{theirs}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// #417: an index that is a link, reachable by others, damaged or empty
    /// is refused and left as it is; reads still return their readings, with
    /// no handle, and `orient` says so.
    #[test]
    fn regression_417_a_corrupt_or_linked_index_fails_closed() {
        let me = current_uid();
        // A link in place of the index.
        let dir = scratch("link");
        let target = dir.join("elsewhere");
        fs::write(&target, b"not an index").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&target, dir.join(INDEX_FILE)).unwrap();
        assert!(matches!(
            HandleIndex::open(&dir, me),
            Err(HandleError::Refused(_))
        ));
        assert_eq!(fs::read(&target).unwrap(), b"not an index");
        let _ = fs::remove_dir_all(&dir);

        // A file others can read, a file of another owner (checked as
        // another `me`), an empty file, a flipped bit, a second header.
        let dir = scratch("damage");
        let mut ix = HandleIndex::open(&dir, me).unwrap();
        for n in 1..=3 {
            ix.append(rec(n, "p1")).unwrap();
        }
        drop(ix);
        let path = dir.join(INDEX_FILE);
        let good = fs::read(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(matches!(
            HandleIndex::open(&dir, me),
            Err(HandleError::Refused(_))
        ));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            HandleIndex::open(&dir, me.wrapping_add(1)),
            Err(HandleError::Refused(_))
        ));
        assert!(HandleIndex::open(&dir, me).is_ok(), "positive control");
        for (name, bytes) in [
            ("empty", Vec::new()),
            ("bit flip", {
                let mut b = good.clone();
                // Inside the body of the first handle frame (the header is 16
                // bytes, the reserve frame 13, a frame head 8): a checksum
                // failure, not a length that could look like a torn write.
                b[16 + 13 + FRAME_HEAD + 3] ^= 0x10;
                b
            }),
            ("garbage", vec![0xAA; 64]),
            (
                "over the bound",
                vec![0u8; usize::try_from(MAX_FILE).unwrap() + 1],
            ),
        ] {
            fs::write(&path, &bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(
                matches!(HandleIndex::open(&dir, me), Err(HandleError::Corrupt(_))),
                "{name}"
            );
            assert_eq!(
                fs::read(&path).unwrap(),
                bytes,
                "{name}: the file was rewritten"
            );
        }
        let _ = fs::remove_dir_all(&dir);

        // Through the tools: a damaged index means a read with no handle.
        let dir = scratch("tools");
        let (mut bench, world) = bench_in(&dir, quick());
        tick(&mut bench, &world);
        drop(bench);
        drop(world);
        fs::write(dir.join(INDEX_FILE), b"damaged").unwrap();
        fs::set_permissions(dir.join(INDEX_FILE), fs::Permissions::from_mode(0o600)).unwrap();
        let (mut bench, world) = bench_in(&dir, quick());
        tick(&mut bench, &world);
        let id = first_instrument(&bench);
        let (text, err, typed) = call(&mut bench, "p1", "read", json!({ "instrument": id }));
        assert!(!err, "{text}");
        assert!(text.contains("no handle:"), "{text}");
        assert!(
            !text.split_whitespace().any(|w| w
                .strip_prefix("rd-")
                .is_some_and(|d| d.starts_with(|c: char| c.is_ascii_digit()))),
            "{text}"
        );
        assert!(typed["saw"].get("handle").is_none() && typed["saw"].get("evidence").is_none());
        assert!(typed["saw"]["readings"]
            .as_array()
            .is_some_and(|r| !r.is_empty()));
        let (status, _, _) = call(&mut bench, "p1", "orient", json!({}));
        assert!(status.contains("handles: not persisted"), "{status}");
        assert_eq!(fs::read(dir.join(INDEX_FILE)).unwrap(), b"damaged");
        let _ = fs::remove_dir_all(&dir);
    }

    /// #417: the index is bounded: a principal keeps at most 256 handles (its
    /// oldest goes), a handle that does not fit gets none, and a log that
    /// grows is rewritten to what is live.
    #[test]
    fn regression_417_the_index_is_bounded() {
        let dir = scratch("bound");
        let me = current_uid();
        let mut ix = HandleIndex::open(&dir, me).unwrap();
        for n in 1..=u32::try_from(MAX_PER_PRINCIPAL).unwrap() + 5 {
            ix.append(rec(n, "p1")).unwrap();
        }
        ix.append(rec(262, "p2")).unwrap();
        assert_eq!(
            ix.records().filter(|r| r.principal() == "p1").count(),
            MAX_PER_PRINCIPAL
        );
        assert!(ix.get(1).is_none() && ix.get(6).is_some() && ix.get(262).is_some());
        drop(ix);
        let ix = HandleIndex::open(&dir, me).unwrap();
        assert_eq!(ix.len(), MAX_PER_PRINCIPAL + 1);
        assert_eq!(ix.next_number(), Some(263));
        assert!(ix.file_len() <= MAX_FILE);
        drop(ix);
        // A record over its size is refused and the index stays usable.
        let mut ix = HandleIndex::open(&dir, me).unwrap();
        let mut big = rec(263, "p2");
        big.channels = (0..MAX_CHANNELS)
            .map(|i| ChannelRec {
                name: format!("meter_a/c{i}"),
                runs: vec![big.channels[0].runs[0].clone(); 2],
            })
            .collect();
        assert!(matches!(ix.append(big), Err(HandleError::TooBig(_))));
        ix.append(rec(263, "p2")).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    /// The format round-trips and a handle names its series ranges.
    #[test]
    fn a_handle_record_round_trips_and_names_its_series() {
        let r = rec(5, "p1");
        let body = encode_handle(&r).unwrap();
        match decode(&body) {
            Some(Rec::Handle(back)) => assert_eq!(back, r),
            _ => panic!("did not decode"),
        }
        let ranges = r.series_ranges();
        assert_eq!(ranges.len(), 1);
        assert_eq!((ranges[0].1, ranges[0].2), (5, 6));
        // Every proper prefix of a body is refused.
        for cut in 0..body.len() {
            assert!(decode(&body[..cut]).is_none(), "cut at {cut}");
        }
    }
}
