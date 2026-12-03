//! The used-nonce store: an append-only text file, one line per nonce,
//! flushed to disk before the port is opened. See `docs/serial-send.md`.
//!
//! Line format: `<64 lower-case hex nonce> <unix nanoseconds>` and a line
//! feed. The file is refused (and nothing can be sent) if it is torn (does
//! not end with a line feed), has a malformed line or a duplicate nonce, is
//! larger than [`MAX_STORE_BYTES`], or is writable by group or others.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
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
    /// Another process holds the store.
    #[error("the nonce store is in use by another process")]
    Busy,
    /// An operating-system error.
    #[error("nonce store I/O error ({0:?})")]
    Io(io::ErrorKind),
}

impl From<io::Error> for NonceStoreError {
    fn from(e: io::Error) -> Self {
        NonceStoreError::Io(e.kind())
    }
}

/// The open store. Holds an exclusive lock on the file for its lifetime.
#[derive(Debug)]
pub struct NonceStore {
    path: PathBuf,
    file: File,
    used: HashSet<[u8; 32]>,
    latest: Option<UtcNanos>,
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
    Some((nonce.0, at))
}

impl NonceStore {
    /// Opens (creating, mode 0600) and checks the store at `path`, and
    /// takes an exclusive lock on it.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, NonceStoreError> {
        let path = path.as_ref().to_path_buf();
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&path)?;
        sync_dir_of(&path);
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
        })
    }

    /// Whether `nonce` was used.
    pub fn is_used(&self, nonce: &Nonce) -> bool {
        self.used.contains(&nonce.0)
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
        if self.used.contains(&nonce.0) {
            return Err(SpendError::Reused);
        }
        self.used.insert(nonce.0);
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
        let tmp = TempDir::new("nonce");
        let path = tmp.0.join("nonces");
        {
            let mut s = NonceStore::open(&path).unwrap();
            assert!(s.is_empty());
            s.spend(&Nonce([1; 32]), UtcNanos::from_unix_nanos(10))
                .unwrap();
            s.spend(&Nonce([2; 32]), UtcNanos::from_unix_nanos(5))
                .unwrap();
            assert_eq!(
                s.spend(&Nonce([1; 32]), UtcNanos::from_unix_nanos(11)),
                Err(SpendError::Reused)
            );
            assert_eq!(s.latest(), Some(UtcNanos::from_unix_nanos(10)));
        }
        let s = NonceStore::open(&path).unwrap();
        assert_eq!(s.len(), 2);
        assert!(s.is_used(&Nonce([1; 32])));
        assert!(s.is_used(&Nonce([2; 32])));
        assert!(!s.is_used(&Nonce([3; 32])));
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
        let first = NonceStore::open(&path).unwrap();
        assert_eq!(NonceStore::open(&path).unwrap_err(), NonceStoreError::Busy);
        drop(first);
        assert!(NonceStore::open(&path).is_ok());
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
