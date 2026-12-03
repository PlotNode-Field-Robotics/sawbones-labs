//! The used-nonce store: an append-only text file, one line per nonce,
//! flushed to disk before the port is opened. See `docs/serial-send.md`.
//!
//! Line format: `<64 lower-case hex nonce> <unix nanoseconds>` and a line
//! feed. The file is refused (and nothing can be sent) if it is torn (does
//! not end with a line feed), has a malformed line or a duplicate nonce, is
//! larger than [`MAX_STORE_BYTES`], or is writable by group or others.
//!
//! The store is part of the audit trail: it is the only record of which
//! approvals are spent. So it is never made by accident (#326):
//! [`NonceStore::open`] refuses a missing file, and only
//! [`NonceStore::init`], a separate step at bring-up, makes a new one.
//!
//! What protects it:
//!
//! - Before every spend the held file must still be the file at the path,
//!   with at least one link, so deleting or replacing it while the bench
//!   runs stops sending.
//! - Before every spend the file must also be exactly the bytes this
//!   process last read or wrote: the same length and the same SHA-256. A
//!   truncation, a rewrite or another writer's line stops sending
//!   ([`NonceStoreError::Rewritten`]).
//! - At start the sender compares the store with the audit log, which
//!   records every nonce before it is spent. A store that lacks one the log
//!   records within the longest approval lifetime was reset or rolled back
//!   while the bench was stopped, and the sender refuses to start
//!   ([`NonceStoreError::BehindAuditLog`]) until a person runs
//!   [`NonceStore::adopt_audit_log`].
//!
//! Someone who can rewrite both this file and the audit log can still
//! replay an approval. Bring-up sets the append-only attribute on both.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use sawbones_reading::UtcNanos;
use sha2::{Digest as _, Sha256};

use crate::audit::{AuditHistory, AuditLog};
use crate::request::Nonce;

/// Largest store file accepted: 64 MiB (about 700 000 sends).
pub const MAX_STORE_BYTES: u64 = 64 * 1024 * 1024;

/// Why the store could not be opened or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum NonceStoreError {
    /// The file does not end with a line feed: a write was cut off. A
    /// person must remove the incomplete last line.
    #[error("the nonce store is torn: its last line is incomplete")]
    Torn,
    /// A line is malformed, or a nonce appears twice. Carries the 1-based
    /// line number.
    #[error("the nonce store is corrupt at line {0}")]
    Corrupt(usize),
    /// The file is larger than [`MAX_STORE_BYTES`].
    #[error("the nonce store is too large")]
    TooLarge,
    /// The file is writable by group or others, or is not a regular file.
    #[error("the nonce store is not a private regular file")]
    NotPrivate,
    /// There is no store at the path. Run [`NonceStore::init`] once at
    /// bring-up; never on the send path.
    #[error("the nonce store does not exist")]
    Missing,
    /// [`NonceStore::init`] found a file already there.
    #[error("a nonce store already exists")]
    AlreadyExists,
    /// The file held open is no longer the file at the path (deleted,
    /// renamed or replaced since it was opened).
    #[error("the nonce store was deleted or replaced while open")]
    Replaced,
    /// Another process holds the store.
    #[error("the nonce store is in use by another process")]
    Busy,
    /// The file is no longer exactly what this process last read or wrote:
    /// it is shorter (truncated), longer (another writer) or its bytes
    /// differ. Nothing more is spent from it.
    #[error("the nonce store was truncated or changed by another writer")]
    Rewritten,
    /// The audit log records nonces as spent, within the longest approval
    /// lifetime, that the store does not list: the store was reset, emptied
    /// or rolled back while the bench was stopped (or the bench stopped
    /// between the audit record and the nonce line). Carries how many are
    /// missing. Nothing is sent until a person runs
    /// [`NonceStore::adopt_audit_log`].
    #[error("the nonce store lacks {missing} nonce(s) the audit log records as spent: it was reset or rolled back")]
    BehindAuditLog {
        /// How many recorded nonces the store lacks.
        missing: usize,
    },
    /// [`NonceStore::adopt_audit_log`] found records dated beyond `now`
    /// plus the longest approval lifetime, and wrote nothing. Carries how
    /// many.
    #[error("{count} audit record(s) are dated ahead of the clock: check the clock first")]
    AuditAheadOfClock {
        /// How many records are dated ahead.
        count: usize,
    },
    /// An operating-system error.
    #[error("nonce store I/O error ({0:?})")]
    Io(io::ErrorKind),
}

impl From<io::Error> for NonceStoreError {
    fn from(e: io::Error) -> Self {
        if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
            // O_NOFOLLOW met a symbolic link.
            return NonceStoreError::NotPrivate;
        }
        match e.kind() {
            io::ErrorKind::NotFound => NonceStoreError::Missing,
            io::ErrorKind::AlreadyExists => NonceStoreError::AlreadyExists,
            kind => NonceStoreError::Io(kind),
        }
    }
}

/// `O_NOFOLLOW`: a symbolic link at the path is refused, not followed.
fn no_follow() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
}

/// The store file with its exclusive `flock` held. Dropping it releases
/// the lock explicitly, before the descriptor is closed.
///
/// An `flock` belongs to an open file description, not to a descriptor:
/// closing the holder's descriptor releases it only if no other descriptor
/// shares the description. A child process that has forked but not yet
/// executed (the verifier runs `ssh-keygen` that way, on a thread of the
/// same process) holds such a copy for a moment, so a lock released only by
/// closing could outlive its holder and refuse the next `open` with
/// `Busy` (#342). `LOCK_UN` acts on the description, so every copy lets go
/// at once. Nothing waits and nothing retries: while a holder lives the
/// lock is held, and a second `open` is refused.
#[derive(Debug)]
struct LockedFile(File);

impl LockedFile {
    /// Takes the exclusive lock without waiting. `Busy` if another holder
    /// has it; `Busy` is never treated as free.
    fn lock(file: File) -> Result<Self, NonceStoreError> {
        rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive).map_err(
            |e| {
                if e == rustix::io::Errno::WOULDBLOCK {
                    NonceStoreError::Busy
                } else {
                    NonceStoreError::Io(io::Error::from(e).kind())
                }
            },
        )?;
        Ok(Self(file))
    }
}

impl std::ops::Deref for LockedFile {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}

impl std::ops::DerefMut for LockedFile {
    fn deref_mut(&mut self) -> &mut File {
        &mut self.0
    }
}

impl Drop for LockedFile {
    fn drop(&mut self) {
        // Best effort: if this fails the close that follows still releases
        // the lock when no copy of the descriptor exists.
        let _ = rustix::fs::flock(&self.0, rustix::fs::FlockOperation::Unlock);
    }
}

/// The open store. Holds an exclusive lock on the file for its lifetime.
#[derive(Debug)]
pub struct NonceStore {
    path: PathBuf,
    file: LockedFile,
    used: HashSet<[u8; 32]>,
    latest: Option<UtcNanos>,
    /// Device and inode of the file as opened.
    identity: (u64, u64),
    /// How many bytes of the file this process has read or written.
    seen_len: u64,
    /// SHA-256 state over those bytes.
    seen: Sha256,
}

fn parse_line(line: &[u8]) -> Option<([u8; 32], i64)> {
    let text = std::str::from_utf8(line).ok()?;
    let (nonce, at) = text.split_once(' ')?;
    let nonce = Nonce::from_hex(nonce)?;
    let b = at.as_bytes();
    if b.is_empty() || b.len() > 19 || (b[0] == b'0' && b.len() > 1) {
        return None;
    }
    if !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let at: i64 = at.parse().ok()?;
    Some((*nonce.as_bytes(), at))
}

impl NonceStore {
    /// Makes a new, empty store at `path`, mode 0600. Refuses if anything
    /// is already there, a symbolic link included. A bring-up step, run
    /// once by a person; the send path never calls it.
    pub fn init(path: impl AsRef<Path>) -> Result<(), NonceStoreError> {
        let path = path.as_ref();
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(no_follow())
            .open(path)?;
        file.sync_all()?;
        sync_dir_of(path);
        Ok(())
    }

    /// Opens and checks the existing store at `path`, and takes an
    /// exclusive lock on it. A missing store is refused
    /// ([`NonceStoreError::Missing`]), never created: see
    /// [`NonceStore::init`]. A symbolic link at the path is refused.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, NonceStoreError> {
        let path = path.as_ref().to_path_buf();
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .custom_flags(no_follow())
            .open(&path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.permissions().mode() & 0o022 != 0 {
            return Err(NonceStoreError::NotPrivate);
        }
        let mut file = LockedFile::lock(file)?;
        if meta.len() > MAX_STORE_BYTES {
            return Err(NonceStoreError::TooLarge);
        }
        let mut bytes = Vec::new();
        (&mut *file)
            .take(MAX_STORE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_STORE_BYTES {
            return Err(NonceStoreError::TooLarge);
        }
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            return Err(NonceStoreError::Torn);
        }
        let mut used = HashSet::new();
        let mut latest: Option<i64> = None;
        if !bytes.is_empty() {
            for (i, line) in bytes[..bytes.len() - 1].split(|&b| b == b'\n').enumerate() {
                let (nonce, at) = parse_line(line).ok_or(NonceStoreError::Corrupt(i + 1))?;
                if !used.insert(nonce) {
                    return Err(NonceStoreError::Corrupt(i + 1));
                }
                latest = Some(latest.map_or(at, |l| l.max(at)));
            }
        }
        let mut seen = Sha256::new();
        seen.update(&bytes);
        Ok(Self {
            path,
            file,
            used,
            latest: latest.map(UtcNanos::from_unix_nanos),
            identity: (meta.dev(), meta.ino()),
            seen_len: bytes.len() as u64,
            seen,
        })
    }

    /// Whether the file still holds exactly the bytes this process last
    /// read or wrote: the same length (`fstat`) and the same SHA-256 (read
    /// back from the held file).
    fn check_content(&self) -> Result<(), NonceStoreError> {
        let rewritten = |_| NonceStoreError::Rewritten;
        if self.file.metadata()?.len() != self.seen_len {
            return Err(NonceStoreError::Rewritten);
        }
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut at = 0u64;
        while at < self.seen_len {
            let n = usize::try_from(self.seen_len - at)
                .unwrap_or(usize::MAX)
                .min(buf.len());
            self.file
                .read_exact_at(&mut buf[..n], at)
                .map_err(rewritten)?;
            hash.update(&buf[..n]);
            at += n as u64;
        }
        if hash.finalize() != self.seen.clone().finalize() {
            return Err(NonceStoreError::Rewritten);
        }
        Ok(())
    }

    /// Checks the store against what the audit log records as spent (see
    /// [`AuditHistory::must_be_spent`]), with `now` from the bench's clock.
    /// Called by the sender at start.
    pub(crate) fn check_against(
        &self,
        history: &AuditHistory,
        now: i64,
    ) -> Result<(), NonceStoreError> {
        let missing = history
            .must_be_spent(now)
            .map(|(n, _)| n)
            .filter(|n| !self.used.contains(*n))
            .collect::<HashSet<_>>()
            .len();
        if missing > 0 {
            return Err(NonceStoreError::BehindAuditLog { missing });
        }
        Ok(())
    }

    /// The owner's step after [`NonceStoreError::BehindAuditLog`]: records
    /// as spent every nonce the audit log names that the store lacks, each
    /// at the log's time for it, so none of those approvals can be used
    /// again and the clock's floor never goes down.
    ///
    /// If any such record is dated beyond `now` plus the longest approval
    /// lifetime, it writes nothing and refuses
    /// ([`NonceStoreError::AuditAheadOfClock`]): either the clock is behind
    /// (fix it first, then adopt again) or the record is forged (then use
    /// [`NonceStore::adopt_audit_log_clamping_future`]). Like
    /// [`NonceStore::init`], a person runs it after looking at why the store
    /// fell behind; the send path never calls it.
    pub fn adopt_audit_log(
        &mut self,
        audit: &AuditLog,
        now: UtcNanos,
    ) -> Result<Adopted, NonceStoreError> {
        self.adopt(audit, now, false)
    }

    /// [`NonceStore::adopt_audit_log`] for a person who has checked that the
    /// clock is right and that records dated beyond `now` plus the longest
    /// approval lifetime are forged: those go in at `now`, so they cannot
    /// push the clock's floor into the future, and are counted in
    /// [`Adopted::clamped`]. The floor (the latest time in the store) never
    /// goes down, since lines are only added. It trusts `now`: after a
    /// store reset, run with a clock that is behind, the floor it leaves is
    /// behind too, which is why the plain step refuses such records.
    pub fn adopt_audit_log_clamping_future(
        &mut self,
        audit: &AuditLog,
        now: UtcNanos,
    ) -> Result<Adopted, NonceStoreError> {
        self.adopt(audit, now, true)
    }

    fn adopt(
        &mut self,
        audit: &AuditLog,
        now: UtcNanos,
        clamp: bool,
    ) -> Result<Adopted, NonceStoreError> {
        let now = now.as_unix_nanos().max(0);
        let cap = now.saturating_add(crate::audit::lifetime_nanos());
        let mut missing: Vec<([u8; 32], i64)> = Vec::new();
        for &(nonce, at) in audit.history().all_spent() {
            if !self.used.contains(&nonce) && !missing.iter().any(|(n, _)| *n == nonce) {
                missing.push((nonce, at));
            }
        }
        let ahead = missing.iter().filter(|&&(_, at)| at > cap).count();
        if ahead > 0 && !clamp {
            return Err(NonceStoreError::AuditAheadOfClock { count: ahead });
        }
        let mut report = Adopted::default();
        for (nonce, at) in missing {
            self.check_identity()?;
            self.check_content()?;
            self.used.insert(nonce);
            let at = if at > cap {
                report.clamped += 1;
                now
            } else {
                at.max(0)
            };
            self.append(&nonce, at)?;
            report.added += 1;
        }
        Ok(report)
    }

    /// Appends one line, flushes it, and takes it into the seen state.
    fn append(&mut self, nonce: &[u8; 32], at: i64) -> Result<(), NonceStoreError> {
        let line = format!("{} {}\n", crate::hex::encode(nonce), at);
        self.file.write_all(line.as_bytes())?;
        self.file.sync_data()?;
        self.seen.update(line.as_bytes());
        self.seen_len += line.len() as u64;
        self.latest = Some(match self.latest {
            Some(l) if l.as_unix_nanos() >= at => l,
            _ => UtcNanos::from_unix_nanos(at),
        });
        Ok(())
    }

    /// Whether the file held open is still the file at the path: at least
    /// one link (`fstat`), and the path names the same device and inode
    /// without following a link.
    fn check_identity(&self) -> Result<(), NonceStoreError> {
        let held = self.file.metadata()?;
        if held.nlink() == 0 || (held.dev(), held.ino()) != self.identity {
            return Err(NonceStoreError::Replaced);
        }
        match std::fs::symlink_metadata(&self.path) {
            Ok(m) if m.is_file() && (m.dev(), m.ino()) == self.identity => Ok(()),
            _ => Err(NonceStoreError::Replaced),
        }
    }

    /// Whether `nonce` was used.
    pub fn is_used(&self, nonce: &Nonce) -> bool {
        self.used.contains(nonce.as_bytes())
    }

    /// How many nonces were used.
    pub fn len(&self) -> usize {
        self.used.len()
    }

    /// Whether no nonce was used yet.
    pub fn is_empty(&self) -> bool {
        self.used.is_empty()
    }

    /// The latest time any nonce was used: the clock's floor.
    pub fn latest(&self) -> Option<UtcNanos> {
        self.latest
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Records `nonce` as used at `at`, and flushes it to disk before
    /// returning. Refuses a nonce already used, and refuses to write to a
    /// file that is not the one held or not the bytes last seen. On a write
    /// error the store
    /// keeps the nonce marked used in memory, so it cannot be tried again in
    /// this process either.
    pub(crate) fn spend(&mut self, nonce: &Nonce, at: UtcNanos) -> Result<(), SpendError> {
        if self.used.contains(nonce.as_bytes()) {
            return Err(SpendError::Reused);
        }
        self.check_identity().map_err(SpendError::Store)?;
        self.check_content().map_err(SpendError::Store)?;
        self.used.insert(*nonce.as_bytes());
        self.append(nonce.as_bytes(), at.as_unix_nanos().max(0))
            .map_err(SpendError::Store)
    }
}

/// What [`NonceStore::adopt_audit_log`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Adopted {
    /// Nonces added to the store.
    pub added: usize,
    /// Of those, how many the log dated beyond `now` plus the longest
    /// approval lifetime: added at `now` instead. A person should find out
    /// where such a record came from.
    pub clamped: usize,
}

/// Why [`NonceStore::spend`] refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpendError {
    Reused,
    Store(NonceStoreError),
}

/// Makes sure a fresh store file's directory entry is on disk too.
fn sync_dir_of(path: &Path) {
    if let Some(dir) = path.parent() {
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_common::TempDir;
    use std::fs;

    #[test]
    fn spent_nonces_survive_a_restart() {
        // Fixed because the last assertion pins the exact bytes of the file.
        let (n1, n2, n3) = (
            Nonce::from_bytes_for_tests([1; 32]),
            Nonce::from_bytes_for_tests([2; 32]),
            Nonce::from_bytes_for_tests([3; 32]),
        );
        let tmp = TempDir::new("nonce");
        let path = tmp.0.join("nonces");
        NonceStore::init(&path).unwrap();
        {
            let mut s = NonceStore::open(&path).unwrap();
            assert!(s.is_empty());
            s.spend(&n1, UtcNanos::from_unix_nanos(10)).unwrap();
            s.spend(&n2, UtcNanos::from_unix_nanos(5)).unwrap();
            assert_eq!(
                s.spend(&n1, UtcNanos::from_unix_nanos(11)),
                Err(SpendError::Reused)
            );
            assert_eq!(s.latest(), Some(UtcNanos::from_unix_nanos(10)));
        }
        let s = NonceStore::open(&path).unwrap();
        assert_eq!(s.len(), 2);
        assert!(s.is_used(&n1));
        assert!(s.is_used(&n2));
        assert!(!s.is_used(&n3));
        assert_eq!(s.latest(), Some(UtcNanos::from_unix_nanos(10)));
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            format!("{} 10\n{} 5\n", "01".repeat(32), "02".repeat(32))
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_torn_store_is_refused() {
        let tmp = TempDir::new("torn");
        let path = tmp.0.join("nonces");
        let full = format!("{} 10\n", "01".repeat(32));
        // Every cut of a two-line file that does not end on a line feed.
        let two = format!("{full}{} 11\n", "02".repeat(32));
        for cut in 1..two.len() {
            if two.as_bytes()[cut - 1] == b'\n' {
                continue;
            }
            fs::write(&path, &two.as_bytes()[..cut]).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(
                NonceStore::open(&path).unwrap_err(),
                NonceStoreError::Torn,
                "{cut}"
            );
        }
        fs::write(&path, &full).unwrap();
        assert!(NonceStore::open(&path).is_ok());
    }

    #[test]
    fn corrupt_stores_are_refused() {
        let tmp = TempDir::new("corrupt");
        let path = tmp.0.join("nonces");
        let n = "01".repeat(32);
        let cases = [
            ("\n".to_owned(), 1),
            (format!("{n} 1\n\n"), 2),
            (format!("{n}  1\n"), 1),
            (format!("{n} 01\n"), 1),
            (format!("{n} -1\n"), 1),
            (format!("{n} 1x\n"), 1),
            (format!("{n}\n"), 1),
            (format!("{} 1\n", "01".repeat(31)), 1),
            (format!("{} 1\n", n.to_uppercase().replace('1', "A")), 1),
            (format!("{n} 1\n{n} 2\n"), 2),
            (format!("{n} 99999999999999999999\n"), 1),
            ("\u{0}\n".to_owned(), 1),
        ];
        for (text, line) in cases {
            fs::write(&path, &text).unwrap();
            assert_eq!(
                NonceStore::open(&path).unwrap_err(),
                NonceStoreError::Corrupt(line),
                "{text:?}"
            );
        }
        fs::write(&path, format!("{n} 0\n")).unwrap();
        assert!(NonceStore::open(&path).is_ok());
    }

    #[test]
    fn a_shared_store_is_refused() {
        let tmp = TempDir::new("perm");
        let path = tmp.0.join("nonces");
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o622)).unwrap();
        assert_eq!(
            NonceStore::open(&path).unwrap_err(),
            NonceStoreError::NotPrivate
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(NonceStore::open(&path).is_ok());
        let dir = tmp.0.join("adir");
        fs::create_dir(&dir).unwrap();
        assert!(NonceStore::open(&dir).is_err());
    }

    #[test]
    fn a_second_holder_is_refused() {
        let tmp = TempDir::new("busy");
        let path = tmp.0.join("nonces");
        NonceStore::init(&path).unwrap();
        let first = NonceStore::open(&path).unwrap();
        assert_eq!(NonceStore::open(&path).unwrap_err(), NonceStoreError::Busy);
        drop(first);
        assert!(NonceStore::open(&path).is_ok());
    }

    /// #326: opening never creates a store. Only `init`, a separate step,
    /// does, and only where nothing exists.
    #[test]
    fn regression_326_missing_store_is_never_created() {
        let tmp = TempDir::new("missing");
        let path = tmp.0.join("nonces");
        assert_eq!(
            NonceStore::open(&path).unwrap_err(),
            NonceStoreError::Missing
        );
        assert!(!path.exists());
        NonceStore::init(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read(&path).unwrap(), b"");
        assert_eq!(
            NonceStore::init(&path).unwrap_err(),
            NonceStoreError::AlreadyExists
        );
        let s = NonceStore::open(&path).unwrap();
        assert!(s.is_empty());
        assert_eq!(s.path(), path);
    }

    /// #326: deleting, replacing or renaming the store while it is open
    /// stops every spend; a fresh empty file at the path is not taken up.
    #[test]
    fn regression_326_deleted_or_replaced_store_refuses_to_spend() {
        let n: Vec<Nonce> = (0..4).map(|_| Nonce::random().unwrap()).collect();
        let tmp = TempDir::new("replaced");
        let path = tmp.0.join("nonces");
        NonceStore::init(&path).unwrap();
        let mut s = NonceStore::open(&path).unwrap();
        s.spend(&n[0], UtcNanos::from_unix_nanos(1)).unwrap();
        // Deleted.
        fs::remove_file(&path).unwrap();
        assert_eq!(
            s.spend(&n[1], UtcNanos::from_unix_nanos(2)),
            Err(SpendError::Store(NonceStoreError::Replaced))
        );
        assert!(!s.is_used(&n[1]));
        // A new empty store at the path is a different file.
        NonceStore::init(&path).unwrap();
        assert_eq!(
            s.spend(&n[1], UtcNanos::from_unix_nanos(2)),
            Err(SpendError::Store(NonceStoreError::Replaced))
        );
        // The used nonce is still refused as used.
        assert_eq!(
            s.spend(&n[0], UtcNanos::from_unix_nanos(3)),
            Err(SpendError::Reused)
        );
        drop(s);
        // Renamed away and a copy put back.
        let mut s = NonceStore::open(&path).unwrap();
        s.spend(&n[2], UtcNanos::from_unix_nanos(3)).unwrap();
        let moved = tmp.0.join("moved");
        fs::rename(&path, &moved).unwrap();
        fs::copy(&moved, &path).unwrap();
        assert_eq!(
            s.spend(&n[3], UtcNanos::from_unix_nanos(4)),
            Err(SpendError::Store(NonceStoreError::Replaced))
        );
        // A link at the path to the very file is still refused.
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&moved, &path).unwrap();
        assert_eq!(
            s.spend(&n[3], UtcNanos::from_unix_nanos(4)),
            Err(SpendError::Store(NonceStoreError::Replaced))
        );
        // Put back under its own name, it is the same file again.
        fs::remove_file(&path).unwrap();
        fs::rename(&moved, &path).unwrap();
        s.spend(&n[3], UtcNanos::from_unix_nanos(4)).unwrap();
    }

    #[test]
    fn a_linked_store_is_refused() {
        let tmp = TempDir::new("link");
        let real = tmp.0.join("real");
        NonceStore::init(&real).unwrap();
        let link = tmp.0.join("nonces");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            NonceStore::open(&link).unwrap_err(),
            NonceStoreError::NotPrivate
        );
        let dangling = tmp.0.join("dangling");
        std::os::unix::fs::symlink(tmp.0.join("nowhere"), &dangling).unwrap();
        assert_eq!(
            NonceStore::init(&dangling).unwrap_err(),
            NonceStoreError::AlreadyExists
        );
        assert!(!tmp.0.join("nowhere").exists());
    }

    #[test]
    fn an_oversized_store_is_refused() {
        let tmp = TempDir::new("big");
        let path = tmp.0.join("nonces");
        let f = File::create(&path).unwrap();
        f.set_len(MAX_STORE_BYTES + 1).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            NonceStore::open(&path).unwrap_err(),
            NonceStoreError::TooLarge
        );
    }

    /// R2-1: while the bench runs, the store must hold exactly the bytes
    /// this process last read or wrote. A truncation, a same-length
    /// rewrite or another writer's line stops every spend.
    #[test]
    fn regression_326_store_changed_while_open_refuses_to_spend() {
        for how in [
            "truncate",
            "shrink_one_byte",
            "same_length_rewrite",
            "another_writer",
        ] {
            let n: Vec<Nonce> = (0..3).map(|_| Nonce::random().unwrap()).collect();
            let tmp = TempDir::new("rewritten");
            let path = tmp.0.join("nonces");
            NonceStore::init(&path).unwrap();
            let mut s = NonceStore::open(&path).unwrap();
            s.spend(&n[0], UtcNanos::from_unix_nanos(1)).unwrap();
            let before = fs::read(&path).unwrap();
            let other = OpenOptions::new().write(true).open(&path).unwrap();
            match how {
                "truncate" => other.set_len(0).unwrap(),
                "shrink_one_byte" => other.set_len(before.len() as u64 - 1).unwrap(),
                "same_length_rewrite" => {
                    // Another nonce in the same place: same length, same inode.
                    let line = format!("{} 1\n", n[2].to_hex());
                    assert_eq!(line.len(), before.len());
                    other.write_all_at(line.as_bytes(), 0).unwrap();
                }
                _ => {
                    let line = format!("{} 2\n", n[2].to_hex());
                    other
                        .write_all_at(line.as_bytes(), before.len() as u64)
                        .unwrap();
                }
            }
            assert_eq!(
                s.spend(&n[1], UtcNanos::from_unix_nanos(3)),
                Err(SpendError::Store(NonceStoreError::Rewritten)),
                "{how}"
            );
            assert!(!s.is_used(&n[1]), "{how}");
        }
        // An untouched store goes on spending, and its own lines count as seen.
        let tmp = TempDir::new("untouched");
        let path = tmp.0.join("nonces");
        NonceStore::init(&path).unwrap();
        let mut s = NonceStore::open(&path).unwrap();
        for i in 0..5 {
            s.spend(&Nonce::random().unwrap(), UtcNanos::from_unix_nanos(i))
                .unwrap();
        }
        drop(s);
        let mut s = NonceStore::open(&path).unwrap();
        s.spend(&Nonce::random().unwrap(), UtcNanos::from_unix_nanos(9))
            .unwrap();
        assert_eq!(s.len(), 6);
    }

    fn record(event: &str, at: i64, nonce: Option<&Nonce>) -> String {
        let nonce = nonce.map_or("null".to_owned(), |n| format!("\"{}\"", n.to_hex()));
        format!(
            "{{\"schema\":\"{}\",\"event\":\"{event}\",\"at\":{at},\"port\":\"p\",\"digest\":\"00\",\"nonce\":{nonce}}}\n",
            crate::audit::AUDIT_SCHEMA
        )
    }

    /// R2-1: the store must list every nonce the audit log records as
    /// spent no more than the longest approval lifetime before the log's
    /// latest spent-class record; older ones and `refused` records do not
    /// count.
    #[test]
    fn regression_326_audit_cross_check_window_is_the_longest_lifetime() {
        let life = i64::try_from(crate::config::MAX_APPROVAL_LIFETIME.as_nanos()).unwrap();
        let latest = 10 * life;
        let n: Vec<Nonce> = (0..3).map(|_| Nonce::random().unwrap()).collect();
        let tmp = TempDir::new("window");
        let audit = tmp.0.join("audit.jsonl");
        let log = [
            record("sending", latest - life - 1, Some(&n[0])),
            record("sent", latest - life - 1, Some(&n[0])),
            record("sending", latest - life, Some(&n[1])),
            record("send_failed", latest - life, Some(&n[1])),
            record("sending", latest, Some(&n[2])),
            record("sent", latest, Some(&n[2])),
            // A refusal later still moves nothing.
            record("refused", latest + 5 * life, None),
        ]
        .concat();
        fs::write(&audit, log).unwrap();
        fs::set_permissions(&audit, fs::Permissions::from_mode(0o600)).unwrap();
        let history = AuditLog::open(&audit).unwrap().history().clone();
        assert_eq!(history.anchor(latest), Some(latest));
        for (lines, missing) in [
            (vec![], 2),
            (vec![0], 2),
            (vec![1], 1),
            (vec![2], 1),
            (vec![1, 2], 0),
            (vec![0, 1, 2], 0),
        ] {
            let path = tmp.0.join("nonces");
            let text: String = lines
                .iter()
                .map(|&i: &usize| format!("{} 1\n", n[i].to_hex()))
                .collect();
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let s = NonceStore::open(&path).unwrap();
            let got = s.check_against(&history, latest);
            if missing == 0 {
                assert_eq!(got, Ok(()), "{lines:?}");
            } else {
                assert_eq!(
                    got,
                    Err(NonceStoreError::BehindAuditLog { missing }),
                    "{lines:?}"
                );
            }
        }
        // The owner's step adds every recorded nonce the store lacks, old
        // ones included, at the log's time.
        let path = tmp.0.join("nonces");
        fs::write(&path, "").unwrap();
        let mut s = NonceStore::open(&path).unwrap();
        let log = AuditLog::open(&audit).unwrap();
        assert_eq!(
            s.adopt_audit_log(&log, UtcNanos::from_unix_nanos(latest))
                .unwrap(),
            Adopted {
                added: 3,
                clamped: 0
            }
        );
        assert!(n.iter().all(|x| s.is_used(x)));
        assert_eq!(s.latest(), Some(UtcNanos::from_unix_nanos(latest)));
        assert_eq!(s.check_against(&history, latest), Ok(()));
        drop(s);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!(
                "{} {}\n{} {}\n{} {latest}\n",
                n[0].to_hex(),
                latest - life - 1,
                n[1].to_hex(),
                latest - life,
                n[2].to_hex()
            )
        );
    }

    /// R2-4: a nonce a caller names (`from_hex`, public because requests
    /// are parsed) is still used once: the store refuses it again, also
    /// after a restart.
    #[test]
    fn regression_326_a_parsed_nonce_is_used_once() {
        let n = Nonce::from_hex(&"00".repeat(32)).unwrap();
        let tmp = TempDir::new("parsed");
        let path = tmp.0.join("nonces");
        NonceStore::init(&path).unwrap();
        let mut s = NonceStore::open(&path).unwrap();
        s.spend(&n, UtcNanos::from_unix_nanos(1)).unwrap();
        assert_eq!(
            s.spend(&n, UtcNanos::from_unix_nanos(2)),
            Err(SpendError::Reused)
        );
        drop(s);
        let mut s = NonceStore::open(&path).unwrap();
        assert!(s.is_used(&n));
        assert_eq!(
            s.spend(&n, UtcNanos::from_unix_nanos(3)),
            Err(SpendError::Reused)
        );
    }

    /// #342: the lock is on an open file description, and a copy of the
    /// descriptor in another process (a child that has forked but not yet
    /// executed, as in the verifier's `ssh-keygen` runs) shares that
    /// description. Closing the holder's own descriptor then did not
    /// release the lock, so the next `open` right after a drop failed
    /// `Busy`. `try_clone` makes the same kind of copy, held here for as
    /// long as the test wants, so the window is not left to chance.
    #[test]
    fn regression_342_a_copy_of_the_descriptor_does_not_keep_the_lock() {
        let tmp = TempDir::new("copy-lock");
        let path = tmp.0.join("nonces");
        NonceStore::init(&path).unwrap();
        let store = NonceStore::open(&path).unwrap();
        let copy = store.file.try_clone().unwrap();
        drop(store);
        // The copy is still open, as in a child before its exec.
        let again = NonceStore::open(&path).expect("the lock goes with the holder, not the copy");
        drop(again);
        drop(copy);
    }

    /// #342: the other half. Releasing on drop must not let a second
    /// holder in while the first still lives, with or without a copy of
    /// its descriptor around.
    #[test]
    fn regression_342_a_live_holder_is_still_refused_with_copies_around() {
        let tmp = TempDir::new("live-lock");
        let path = tmp.0.join("nonces");
        NonceStore::init(&path).unwrap();
        let first = NonceStore::open(&path).unwrap();
        let copy = first.file.try_clone().unwrap();
        for _ in 0..3 {
            assert_eq!(NonceStore::open(&path).unwrap_err(), NonceStoreError::Busy);
        }
        drop(copy);
        assert_eq!(NonceStore::open(&path).unwrap_err(), NonceStoreError::Busy);
        drop(first);
        let second = NonceStore::open(&path).unwrap();
        assert_eq!(NonceStore::open(&path).unwrap_err(), NonceStoreError::Busy);
        drop(second);
    }
}
