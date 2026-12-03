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
//! [`NonceStore::init`], a separate step at bring-up, makes a new one. Before
//! every spend the held file must still be the file at the path, with at
//! least one link, so deleting or replacing it while the bench runs stops
//! sending instead of starting a fresh, empty store.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use sawbones_reading::UtcNanos;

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

/// The open store. Holds an exclusive lock on the file for its lifetime.
#[derive(Debug)]
pub struct NonceStore {
    path: PathBuf,
    file: File,
    used: HashSet<[u8; 32]>,
    latest: Option<UtcNanos>,
    /// Device and inode of the file as opened.
    identity: (u64, u64),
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
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .custom_flags(no_follow())
            .open(&path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.permissions().mode() & 0o022 != 0 {
            return Err(NonceStoreError::NotPrivate);
        }
        rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive).map_err(
            |e| {
                if e == rustix::io::Errno::WOULDBLOCK {
                    NonceStoreError::Busy
                } else {
                    NonceStoreError::Io(io::Error::from(e).kind())
                }
            },
        )?;
        if meta.len() > MAX_STORE_BYTES {
            return Err(NonceStoreError::TooLarge);
        }
        let mut bytes = Vec::new();
        (&mut file)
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
        Ok(Self {
            path,
            file,
            used,
            latest: latest.map(UtcNanos::from_unix_nanos),
            identity: (meta.dev(), meta.ino()),
        })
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
    /// returning. Refuses a nonce already used. On a write error the store
    /// keeps the nonce marked used in memory, so it cannot be tried again in
    /// this process either.
    pub(crate) fn spend(&mut self, nonce: &Nonce, at: UtcNanos) -> Result<(), SpendError> {
        if self.used.contains(nonce.as_bytes()) {
            return Err(SpendError::Reused);
        }
        self.check_identity().map_err(SpendError::Store)?;
        self.used.insert(*nonce.as_bytes());
        let line = format!("{} {}\n", nonce.to_hex(), at.as_unix_nanos().max(0));
        self.file
            .write_all(line.as_bytes())
            .and_then(|()| self.file.sync_data())
            .map_err(|e| SpendError::Store(e.into()))?;
        self.latest = Some(match self.latest {
            Some(l) if l.as_unix_nanos() >= at.as_unix_nanos() => l,
            _ => at,
        });
        Ok(())
    }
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
}
