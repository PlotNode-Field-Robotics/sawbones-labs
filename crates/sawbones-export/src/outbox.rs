//! The append-only outbox: segment files of length-prefixed entries.
//!
//! ## Files
//!
//! In the outbox directory:
//!
//! | File | Meaning |
//! | --- | --- |
//! | `seg-<first seq, 20 digits>.saw` | Records: a two-byte big-endian length, then that many bytes of one [`Entry`]. Appended only. |
//! | `seg-<first seq>.saw.sha256` | Present only once the segment is **sealed**: 64 lower-case hex characters and a newline, the `saw/seg/1` digest of the whole segment file. |
//!
//! At most one segment is unsealed, the newest. A segment is created by the
//! first append that needs it, so an empty segment file does not normally
//! exist. Names carry the first sequence number, so sorting names sorts time.
//!
//! ## Sync points
//!
//! Every point is an explicit `sync_all`:
//!
//! 1. after each appended record, before the append returns (the record is
//!    only then "used", see [`crate::sequence`]);
//! 2. after creating a segment file, on the directory;
//! 3. when sealing: the segment, then the digest file (write, sync, rename,
//!    sync the directory), then the checkpoint (same way).
//!
//! ## Recovery on open
//!
//! Only the newest segment is examined. A torn tail (a final record cut
//! short, a final full-length record that does not decode, or a zero-filled
//! tail, which some file systems leave after a power cut) is truncated and
//! reported in [`Recovery`]. Anything else wrong (a bad record in the middle,
//! a foreign node id, a sequence gap, a digest that does not match a sealed
//! segment) is an error and the files are left untouched. Older segments are
//! checked by [`read_outbox`].
//!
//! ## Rotation
//!
//! A segment is sealed before an append that would take it over
//! `max_segment_bytes`, or when its age reaches `max_segment_age` on the
//! injected clock. After a restart the age of a resumed segment counts from
//! the restart, because no clock reading is stored.
//!
//! ## Monotonic hold
//!
//! The outbox remembers the last `t_rx` (and recovers it). An entry whose
//! `t_rx` is lower gets the last value instead and flag bit 0.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sawbones_instrument::Clock;
use sawbones_reading::{Reading, UtcNanos};
use thiserror::Error;

use crate::digest::{entry_digest, idempotency_key, segment_digest, Digest};
use crate::entry::{BuildError, Entry, MAX_ENTRY_BYTES, MIN_ENTRY_BYTES};
use crate::fsutil;
use crate::sequence::{Checkpoint, CheckpointError, Sequence, SequenceExhausted};
use crate::NodeId;

const SEGMENT_PREFIX: &str = "seg-";
const SEGMENT_SUFFIX: &str = ".saw";
const DIGEST_SUFFIX: &str = ".sha256";
/// Bytes of a digest file: 64 hex characters and a newline.
const DIGEST_FILE_BYTES: usize = 65;
const LEN_PREFIX: usize = 2;

/// Size and age limits. The defaults are proposals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboxConfig {
    /// Seal a segment before it would grow past this. Proposal: 1 MiB.
    pub max_segment_bytes: u64,
    /// Seal a segment when it is this old. Proposal: one hour.
    pub max_segment_age: Duration,
}

impl Default for OutboxConfig {
    fn default() -> Self {
        Self {
            max_segment_bytes: 1024 * 1024,
            max_segment_age: Duration::from_secs(3600),
        }
    }
}

/// What kind of damage a [`OutboxError::Corrupt`] names. No file content is
/// quoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorruptKind {
    /// A file named like a segment does not carry a valid first sequence.
    BadFileName,
    /// A digest file with no segment.
    OrphanDigest,
    /// A digest file that is not 64 hex characters and a newline.
    BadDigestFile,
    /// A sealed segment whose bytes do not match its digest file.
    DigestMismatch,
    /// More than one unsealed segment, or an unsealed one that is not the newest.
    UnsealedNotNewest,
    /// A sealed segment with no entries.
    EmptySealed,
    /// A bad record that is not at the end of the newest segment, or any bad
    /// record in a sealed segment.
    BadRecord,
    /// An entry written by a different node.
    ForeignNode,
    /// The first entry's sequence is not the one in the file name.
    FirstSeqMismatch,
    /// A sequence number is not the previous one plus one.
    SeqGap,
    /// An entry's `t_rx` is lower than the one before it.
    TimeWentBack,
}

/// Why a torn tail was cut off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TornCause {
    /// The final record was cut short.
    IncompleteRecord,
    /// The tail was all zero bytes.
    ZeroFill,
    /// The final record was complete in length but did not decode.
    InvalidFinalRecord,
}

/// What recovery on open found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recovery {
    /// Bytes cut off the newest segment. 0 when nothing was torn.
    pub truncated_bytes: u64,
    /// Why, when `truncated_bytes` is not 0.
    pub cause: Option<TornCause>,
    /// The sequence number the next append gets.
    pub next_seq: u64,
    /// The last `t_rx` recovered.
    pub last_t_rx: Option<UtcNanos>,
    /// An unsealed segment was found and will be appended to.
    pub resumed_segment: bool,
}

/// Outbox failures. None carries file content.
#[derive(Debug, Error)]
pub enum OutboxError {
    /// A file operation failed.
    #[error("outbox file operation failed: {0}")]
    Io(&'static str, #[source] io::Error),
    /// The configuration cannot hold one maximum-size record.
    #[error("the segment size limit is below one maximum-size record")]
    Config,
    /// The checkpoint could not be loaded.
    #[error(transparent)]
    Checkpoint(#[from] CheckpointError),
    /// A file is damaged in a way recovery does not repair.
    #[error("outbox files are damaged: {kind:?}")]
    Corrupt {
        /// What is wrong.
        kind: CorruptKind,
        /// The first sequence number in the segment's name, when known.
        segment: Option<u64>,
    },
    /// The entry could not be built from the reading.
    #[error(transparent)]
    Build(#[from] BuildError),
    /// The builder returned an entry for another node or sequence.
    #[error("the entry does not match this outbox's node and sequence")]
    EntryMismatch,
    /// The sequence has no numbers left.
    #[error(transparent)]
    Exhausted(#[from] SequenceExhausted),
    /// An earlier write failed; reopen the outbox to recover.
    #[error("an earlier write failed; reopen the outbox")]
    Poisoned,
}

/// The result of one append.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Appended {
    /// The entry's sequence number.
    pub seq: u64,
    /// The `t_rx` written (after any hold).
    pub t_rx: UtcNanos,
    /// Whether `t_rx` was held at the previous value.
    pub held: bool,
    /// The idempotency key.
    pub key: Digest,
    /// The entry digest.
    pub digest: Digest,
}

struct Active {
    file: File,
    path: PathBuf,
    first_seq: u64,
    bytes: u64,
    opened_at: UtcNanos,
}

/// The writer side of the outbox.
pub struct Outbox<C: Clock> {
    dir: PathBuf,
    state_dir: PathBuf,
    node: NodeId,
    clock: C,
    config: OutboxConfig,
    seq: Sequence,
    floor: Option<i64>,
    active: Option<Active>,
    poisoned: bool,
}

fn segment_name(first_seq: u64) -> String {
    format!("{SEGMENT_PREFIX}{first_seq:020}{SEGMENT_SUFFIX}")
}

fn digest_name(first_seq: u64) -> String {
    format!("{}{DIGEST_SUFFIX}", segment_name(first_seq))
}

fn parse_segment_name(name: &str) -> Option<Option<u64>> {
    // Outer None: not a segment name at all. Inner None: looks like one but
    // is malformed.
    let middle = name
        .strip_prefix(SEGMENT_PREFIX)?
        .strip_suffix(SEGMENT_SUFFIX)?;
    let ok = middle.len() == 20 && middle.bytes().all(|b| b.is_ascii_digit());
    Some(if ok { middle.parse().ok() } else { None })
}

struct SegmentFile {
    first_seq: u64,
    path: PathBuf,
    sealed: bool,
}

fn corrupt(kind: CorruptKind, segment: Option<u64>) -> OutboxError {
    OutboxError::Corrupt { kind, segment }
}

fn io_err(what: &'static str) -> impl FnOnce(io::Error) -> OutboxError {
    move |e| OutboxError::Io(what, e)
}

/// Lists segments oldest first and checks the digest files against them.
fn list_segments(dir: &Path) -> Result<Vec<SegmentFile>, OutboxError> {
    let mut segments: Vec<(u64, PathBuf)> = Vec::new();
    let mut digests: Vec<u64> = Vec::new();
    for item in fs::read_dir(dir).map_err(io_err("list the outbox"))? {
        let item = item.map_err(io_err("list the outbox"))?;
        let file_name = item.file_name();
        // A file name that is not UTF-8 cannot be one of ours.
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if let Some(stem) = name.strip_suffix(DIGEST_SUFFIX) {
            match parse_segment_name(stem) {
                Some(Some(first)) => digests.push(first),
                Some(None) => return Err(corrupt(CorruptKind::BadFileName, None)),
                None => {}
            }
        } else if let Some(parsed) = parse_segment_name(name) {
            match parsed {
                Some(first) => segments.push((first, item.path())),
                None => return Err(corrupt(CorruptKind::BadFileName, None)),
            }
        }
    }
    segments.sort();
    for d in &digests {
        if !segments.iter().any(|(first, _)| first == d) {
            return Err(corrupt(CorruptKind::OrphanDigest, Some(*d)));
        }
    }
    Ok(segments
        .into_iter()
        .map(|(first_seq, path)| SegmentFile {
            first_seq,
            path,
            sealed: digests.contains(&first_seq),
        })
        .collect())
}

fn read_digest_file(dir: &Path, first_seq: u64) -> Result<Digest, OutboxError> {
    let bytes = fs::read(dir.join(digest_name(first_seq))).map_err(io_err("read a digest file"))?;
    if bytes.len() != DIGEST_FILE_BYTES || bytes.last() != Some(&b'\n') {
        return Err(corrupt(CorruptKind::BadDigestFile, Some(first_seq)));
    }
    let text = std::str::from_utf8(&bytes[..DIGEST_FILE_BYTES - 1])
        .map_err(|_| corrupt(CorruptKind::BadDigestFile, Some(first_seq)))?;
    Digest::from_hex(text).ok_or_else(|| corrupt(CorruptKind::BadDigestFile, Some(first_seq)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    End,
    Incomplete,
    BadLength,
    BadEntry,
}

struct Scan {
    entries: Vec<Entry>,
    valid_len: usize,
    stop: Stop,
}

/// Parses records from the start. Stops at the first thing that is not a
/// whole, valid record and says why.
fn scan(bytes: &[u8]) -> Scan {
    let mut entries = Vec::new();
    let mut pos = 0usize;
    let stop = loop {
        let rest = bytes.get(pos..).unwrap_or(&[]);
        if rest.is_empty() {
            break Stop::End;
        }
        let Some(prefix) = rest.get(..LEN_PREFIX) else {
            break Stop::Incomplete;
        };
        let len = usize::from(u16::from_be_bytes([prefix[0], prefix[1]]));
        if !(MIN_ENTRY_BYTES..=MAX_ENTRY_BYTES).contains(&len) {
            break Stop::BadLength;
        }
        let Some(body) = rest.get(LEN_PREFIX..LEN_PREFIX + len) else {
            break Stop::Incomplete;
        };
        match Entry::decode(body) {
            Ok(entry) => entries.push(entry),
            Err(_) => break Stop::BadEntry,
        }
        pos += LEN_PREFIX + len;
    };
    Scan {
        entries,
        valid_len: pos,
        stop,
    }
}

/// Decides whether what follows `valid_len` is a torn tail (`Ok(Some)`), a
/// clean end (`Ok(None)`), or damage (`Err`).
fn classify_tail(bytes: &[u8], scan: &Scan) -> Result<Option<TornCause>, ()> {
    let rest = bytes.get(scan.valid_len..).unwrap_or(&[]);
    match scan.stop {
        Stop::End => Ok(None),
        Stop::Incomplete => Ok(Some(TornCause::IncompleteRecord)),
        Stop::BadLength if rest.iter().all(|b| *b == 0) => Ok(Some(TornCause::ZeroFill)),
        Stop::BadEntry => {
            let len = rest
                .get(..LEN_PREFIX)
                .map_or(0, |p| usize::from(u16::from_be_bytes([p[0], p[1]])));
            if rest.len() == LEN_PREFIX + len {
                Ok(Some(TornCause::InvalidFinalRecord))
            } else {
                Err(())
            }
        }
        Stop::BadLength => Err(()),
    }
}

/// Checks node, first sequence, gap-freeness and time order of a segment's
/// entries. `prev` is the last (seq, `t_rx`) before the segment, if known.
fn check_entries(
    entries: &[Entry],
    first_seq: u64,
    node: Option<&NodeId>,
    prev: Option<(u64, i64)>,
) -> Result<(), OutboxError> {
    let seg = Some(first_seq);
    if let Some(first) = entries.first() {
        if first.seq() != first_seq {
            return Err(corrupt(CorruptKind::FirstSeqMismatch, seg));
        }
    }
    let mut prev = prev;
    for e in entries {
        if node.is_some_and(|n| n != e.node()) {
            return Err(corrupt(CorruptKind::ForeignNode, seg));
        }
        if let Some((s, t)) = prev {
            if s.checked_add(1) != Some(e.seq()) {
                return Err(corrupt(CorruptKind::SeqGap, seg));
            }
            if e.t_rx().as_unix_nanos() < t {
                return Err(corrupt(CorruptKind::TimeWentBack, seg));
            }
        }
        prev = Some((e.seq(), e.t_rx().as_unix_nanos()));
    }
    Ok(())
}

impl<C: Clock> Outbox<C> {
    /// Opens the outbox in `dir`, with its checkpoint in `state_dir`,
    /// recovering a torn tail. Creates both directories if missing.
    pub fn open(
        state_dir: &Path,
        dir: &Path,
        node: NodeId,
        clock: C,
        config: OutboxConfig,
    ) -> Result<(Self, Recovery), OutboxError> {
        if config.max_segment_bytes < (LEN_PREFIX + MAX_ENTRY_BYTES) as u64 {
            return Err(OutboxError::Config);
        }
        fs::create_dir_all(dir).map_err(io_err("create the outbox directory"))?;
        fs::create_dir_all(state_dir).map_err(io_err("create the state directory"))?;
        remove_stale_temporaries(dir)?;
        let checkpoint = Checkpoint::load(state_dir)?;
        let segments = list_segments(dir)?;
        if let Some(pos) = segments.iter().position(|s| !s.sealed) {
            if pos + 1 != segments.len() {
                return Err(corrupt(
                    CorruptKind::UnsealedNotNewest,
                    Some(segments[pos].first_seq),
                ));
            }
        }

        let mut truncated_bytes = 0u64;
        let mut cause = None;
        let mut last: Option<(u64, i64)> = None;
        let mut active = None;
        let mut resumed = false;
        let now = clock.now();

        if let Some(newest) = segments.last() {
            let seg = Some(newest.first_seq);
            let bytes = fs::read(&newest.path).map_err(io_err("read the newest segment"))?;
            let scanned = scan(&bytes);
            if newest.sealed {
                let expected = read_digest_file(dir, newest.first_seq)?;
                if segment_digest(&bytes) != expected {
                    return Err(corrupt(CorruptKind::DigestMismatch, seg));
                }
                if scanned.stop != Stop::End {
                    return Err(corrupt(CorruptKind::BadRecord, seg));
                }
                if scanned.entries.is_empty() {
                    return Err(corrupt(CorruptKind::EmptySealed, seg));
                }
            } else {
                let torn = classify_tail(&bytes, &scanned)
                    .map_err(|()| corrupt(CorruptKind::BadRecord, seg))?;
                if let Some(c) = torn {
                    cause = Some(c);
                    truncated_bytes = (bytes.len() - scanned.valid_len) as u64;
                }
            }
            check_entries(&scanned.entries, newest.first_seq, Some(&node), None)?;
            last = scanned
                .entries
                .last()
                .map(|e| (e.seq(), e.t_rx().as_unix_nanos()));

            if !newest.sealed {
                if truncated_bytes > 0 {
                    let file = OpenOptions::new()
                        .write(true)
                        .open(&newest.path)
                        .map_err(io_err("open the newest segment to truncate it"))?;
                    file.set_len(scanned.valid_len as u64)
                        .map_err(io_err("truncate a torn tail"))?;
                    file.sync_all().map_err(io_err("sync after truncating"))?;
                }
                if scanned.valid_len == 0 {
                    // Nothing valid in it: drop the empty file; the next append
                    // makes it again under the same name.
                    fs::remove_file(&newest.path).map_err(io_err("remove an empty segment"))?;
                    fsutil::sync_dir(dir).map_err(io_err("sync the outbox directory"))?;
                } else {
                    let file = OpenOptions::new()
                        .append(true)
                        .open(&newest.path)
                        .map_err(io_err("reopen the newest segment"))?;
                    active = Some(Active {
                        file,
                        path: newest.path.clone(),
                        first_seq: newest.first_seq,
                        bytes: scanned.valid_len as u64,
                        opened_at: now,
                    });
                    resumed = true;
                }
            }
        }

        let seq = Sequence::recover(checkpoint.map(|c| c.next_seq), last.map(|(s, _)| s));
        let floor = match (checkpoint.and_then(|c| c.floor), last.map(|(_, t)| t)) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let recovery = Recovery {
            truncated_bytes,
            cause,
            next_seq: seq.next_value(),
            last_t_rx: floor.map(UtcNanos::from_unix_nanos),
            resumed_segment: resumed,
        };
        Ok((
            Self {
                dir: dir.to_path_buf(),
                state_dir: state_dir.to_path_buf(),
                node,
                clock,
                config,
                seq,
                floor,
                active,
                poisoned: false,
            },
            recovery,
        ))
    }

    /// The number the next entry will get.
    pub fn next_seq(&self) -> u64 {
        self.seq.next_value()
    }

    /// The last `t_rx` written, which later entries are held to.
    pub fn last_t_rx(&self) -> Option<UtcNanos> {
        self.floor.map(UtcNanos::from_unix_nanos)
    }

    /// Appends the entry for a host reading, with the injected clock's stated
    /// source as `tsrc`.
    pub fn append_reading(&mut self, reading: &Reading) -> Result<Appended, OutboxError> {
        let node = self.node;
        let tsrc = self.clock.source();
        self.append_with(|seq| Entry::from_reading(node, seq, reading, tsrc, false))
    }

    /// Appends an entry made by `make`, which gets the sequence number to use.
    /// The entry must carry that number and this outbox's node id. If `make`
    /// fails, nothing is written and no number is used.
    pub fn append_with(
        &mut self,
        make: impl FnOnce(u64) -> Result<Entry, BuildError>,
    ) -> Result<Appended, OutboxError> {
        if self.poisoned {
            return Err(OutboxError::Poisoned);
        }
        let seq = self.seq.peek()?;
        let mut entry = make(seq)?;
        if entry.seq() != seq || entry.node() != &self.node {
            return Err(OutboxError::EntryMismatch);
        }
        if let Some(floor) = self.floor {
            entry.hold_to(floor);
        }
        let bytes = entry.encode();
        let mut record = Vec::with_capacity(LEN_PREFIX + bytes.len());
        // An entry is at most 263 bytes, so this always fits.
        record.extend_from_slice(&u16::try_from(bytes.len()).unwrap_or(u16::MAX).to_be_bytes());
        record.extend_from_slice(&bytes);

        if let Err(e) = self.write_record(seq, &record) {
            self.poisoned = true;
            return Err(e);
        }
        // The record is durable: the number is now used.
        self.seq.advance()?;
        self.floor = Some(entry.t_rx().as_unix_nanos());
        if let Some(active) = self.active.as_mut() {
            active.bytes += record.len() as u64;
        }
        Ok(Appended {
            seq,
            t_rx: entry.t_rx(),
            held: entry.held(),
            key: idempotency_key(&self.node, seq),
            digest: entry_digest(&bytes),
        })
    }

    fn write_record(&mut self, seq: u64, record: &[u8]) -> Result<(), OutboxError> {
        if self.rotation_due(record.len() as u64) {
            self.seal_active()?;
        }
        if self.active.is_none() {
            let path = self.dir.join(segment_name(seq));
            let file = OpenOptions::new()
                .create_new(true)
                .append(true)
                .open(&path)
                .map_err(io_err("create a segment"))?;
            fsutil::sync_dir(&self.dir).map_err(io_err("sync the outbox directory"))?;
            self.active = Some(Active {
                file,
                path,
                first_seq: seq,
                bytes: 0,
                opened_at: self.clock.now(),
            });
        }
        let active = self.active.as_mut().ok_or(OutboxError::Poisoned)?;
        active
            .file
            .write_all(record)
            .map_err(io_err("append a record"))?;
        active.file.sync_all().map_err(io_err("sync a record"))
    }

    fn rotation_due(&self, incoming: u64) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        let too_big = active.bytes.saturating_add(incoming) > self.config.max_segment_bytes;
        let age = self.clock.now().nanos_since(active.opened_at);
        let max_age = i64::try_from(self.config.max_segment_age.as_nanos()).unwrap_or(i64::MAX);
        too_big || age >= max_age
    }

    /// Seals the open segment: sync it, write its digest beside it, then the
    /// checkpoint. Does nothing when no segment is open.
    fn seal_active(&mut self) -> Result<(), OutboxError> {
        let Some(active) = self.active.take() else {
            return Ok(());
        };
        active
            .file
            .sync_all()
            .map_err(io_err("sync before sealing"))?;
        let bytes = fs::read(&active.path).map_err(io_err("read a segment to seal it"))?;
        let digest = segment_digest(&bytes);
        let mut text = digest.to_hex().into_bytes();
        text.push(b'\n');
        fsutil::write_atomic(&self.dir, &digest_name(active.first_seq), &text)
            .map_err(io_err("write a segment digest"))?;
        Checkpoint {
            next_seq: self.seq.next_value(),
            floor: self.floor,
        }
        .store(&self.state_dir)
        .map_err(io_err("write the checkpoint"))
    }

    /// Seals the open segment, if any, and closes the outbox. Dropping an
    /// outbox without this is a crash as far as the files are concerned: the
    /// newest segment stays unsealed and the next open resumes it.
    pub fn close(mut self) -> Result<(), OutboxError> {
        if self.poisoned {
            return Err(OutboxError::Poisoned);
        }
        self.seal_active()
    }
}

fn remove_stale_temporaries(dir: &Path) -> Result<(), OutboxError> {
    for item in fs::read_dir(dir).map_err(io_err("list the outbox"))? {
        let item = item.map_err(io_err("list the outbox"))?;
        let is_tmp = item
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(SEGMENT_PREFIX) && n.ends_with(".tmp"));
        if is_tmp {
            fs::remove_file(item.path()).map_err(io_err("remove a stale temporary file"))?;
        }
    }
    Ok(())
}

/// Reads every entry in the outbox directory in order, verifying as it goes:
/// the digest of each sealed segment (before any of its entries is returned),
/// gap-free sequence numbers, a constant node id and non-decreasing `t_rx`.
///
/// The newest, unsealed segment is read up to its last whole record; a torn
/// tail is ignored here (the writer repairs it on open). After the first
/// error the iterator ends. Opening a directory that does not exist is an
/// error; an empty directory yields nothing.
pub fn read_outbox(dir: &Path) -> Result<Entries, OutboxError> {
    let segments = list_segments(dir)?;
    if let Some(pos) = segments.iter().position(|s| !s.sealed) {
        if pos + 1 != segments.len() {
            return Err(corrupt(
                CorruptKind::UnsealedNotNewest,
                Some(segments[pos].first_seq),
            ));
        }
    }
    Ok(Entries {
        dir: dir.to_path_buf(),
        segments: segments.into(),
        current: VecDeque::new(),
        node: None,
        prev: None,
        done: false,
    })
}

/// The iterator returned by [`read_outbox`].
pub struct Entries {
    dir: PathBuf,
    segments: VecDeque<SegmentFile>,
    current: VecDeque<Entry>,
    node: Option<NodeId>,
    prev: Option<(u64, i64)>,
    done: bool,
}

impl Entries {
    fn load_next_segment(&mut self) -> Result<bool, OutboxError> {
        let Some(seg) = self.segments.pop_front() else {
            return Ok(false);
        };
        let at = Some(seg.first_seq);
        let bytes = fs::read(&seg.path).map_err(io_err("read a segment"))?;
        let scanned = scan(&bytes);
        if seg.sealed {
            let expected = read_digest_file(&self.dir, seg.first_seq)?;
            if segment_digest(&bytes) != expected {
                return Err(corrupt(CorruptKind::DigestMismatch, at));
            }
            if scanned.stop != Stop::End {
                return Err(corrupt(CorruptKind::BadRecord, at));
            }
            if scanned.entries.is_empty() {
                return Err(corrupt(CorruptKind::EmptySealed, at));
            }
        } else {
            classify_tail(&bytes, &scanned).map_err(|()| corrupt(CorruptKind::BadRecord, at))?;
        }
        if self.node.is_none() {
            self.node = scanned.entries.first().map(|e| *e.node());
        }
        check_entries(
            &scanned.entries,
            seg.first_seq,
            self.node.as_ref(),
            self.prev,
        )?;
        self.current = scanned.entries.into();
        Ok(true)
    }
}

impl Iterator for Entries {
    type Item = Result<Entry, OutboxError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        loop {
            if let Some(entry) = self.current.pop_front() {
                self.prev = Some((entry.seq(), entry.t_rx().as_unix_nanos()));
                return Some(Ok(entry));
            }
            match self.load_next_segment() {
                Ok(true) => {}
                Ok(false) => {
                    self.done = true;
                    return None;
                }
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
            }
        }
    }
}
