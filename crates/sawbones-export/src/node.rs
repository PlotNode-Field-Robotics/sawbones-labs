//! The node identity: 16 random bytes made on first start and kept on the
//! bench.
//!
//! It is never derived from a hardware serial or any other property of the
//! machine (alignment document, section 4h). A state file that cannot be read
//! or has the wrong size is an error: minting a fresh identity over it would
//! silently split one bench into two nodes and reset its sequence.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

use thiserror::Error;

use crate::fsutil;

/// Name of the identity file inside the state directory.
pub const NODE_ID_FILE: &str = "node-id";

/// Source of random bytes, injected so tests are deterministic.
pub trait RandomSource {
    /// Fills `buf` entirely, or fails.
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<()>;
}

/// The operating system's random source, `/dev/urandom`.
#[derive(Debug, Clone, Copy, Default)]
pub struct UrandomSource;

impl RandomSource for UrandomSource {
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<()> {
        fs::File::open("/dev/urandom")?.read_exact(buf)
    }
}

/// A fixed byte string handed out in order, for tests. Fails with
/// `UnexpectedEof` once it runs out.
#[derive(Debug, Clone)]
pub struct FixedRandom {
    bytes: Vec<u8>,
    used: usize,
}

impl FixedRandom {
    /// Hands out `bytes` from the front.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes, used: 0 }
    }
}

impl RandomSource for FixedRandom {
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<()> {
        let end = self
            .used
            .checked_add(buf.len())
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        let chunk = self
            .bytes
            .get(self.used..end)
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(chunk);
        self.used = end;
        Ok(())
    }
}

/// Why the node identity could not be loaded or made.
#[derive(Debug, Error)]
pub enum NodeIdError {
    /// The identity file exists but could not be read.
    #[error("the node identity file exists but cannot be read")]
    Unreadable(#[source] io::Error),
    /// The identity file is not exactly 16 bytes. It is left untouched.
    #[error("the node identity file is not 16 bytes long")]
    WrongSize,
    /// The random source failed or returned 16 zero bytes.
    #[error("the random source failed or returned no entropy")]
    Randomness(#[source] Option<io::Error>),
    /// Writing the new identity failed.
    #[error("the node identity could not be stored")]
    Store(#[source] io::Error),
}

/// A node identity.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId([u8; 16]);

impl NodeId {
    /// Wraps 16 bytes.
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// The 16 bytes.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Lower-case hexadecimal, 32 characters.
    pub fn to_hex(&self) -> String {
        crate::hex::encode(&self.0)
    }

    /// Reads the identity from `state_dir`, or makes and stores one if the
    /// file does not exist. Any other state of the file is an error.
    ///
    /// The new identity is written to a temporary file, synced, then linked
    /// into place with `hard_link`, which refuses to replace an existing file,
    /// and the directory is synced.
    pub fn load_or_create(
        state_dir: &Path,
        random: &mut dyn RandomSource,
    ) -> Result<Self, NodeIdError> {
        let path = state_dir.join(NODE_ID_FILE);
        match fs::read(&path) {
            Ok(bytes) => return Self::from_file_bytes(&bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(NodeIdError::Unreadable(e)),
        }
        fs::create_dir_all(state_dir).map_err(NodeIdError::Store)?;
        let mut fresh = [0u8; 16];
        random
            .fill(&mut fresh)
            .map_err(|e| NodeIdError::Randomness(Some(e)))?;
        if fresh == [0u8; 16] {
            return Err(NodeIdError::Randomness(None));
        }
        let tmp = state_dir.join(format!("{NODE_ID_FILE}.tmp"));
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(NodeIdError::Store(e)),
        }
        {
            use std::io::Write;
            let mut file = fsutil::create_private(&tmp).map_err(NodeIdError::Store)?;
            file.write_all(&fresh).map_err(NodeIdError::Store)?;
            file.sync_all().map_err(NodeIdError::Store)?;
        }
        let linked = fs::hard_link(&tmp, &path);
        let _ = fs::remove_file(&tmp);
        match linked {
            Ok(()) => {
                fsutil::sync_dir(state_dir).map_err(NodeIdError::Store)?;
                Ok(Self(fresh))
            }
            // Another process made it first: use theirs, never overwrite.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let bytes = fs::read(&path).map_err(NodeIdError::Unreadable)?;
                Self::from_file_bytes(&bytes)
            }
            Err(e) => Err(NodeIdError::Store(e)),
        }
    }

    fn from_file_bytes(bytes: &[u8]) -> Result<Self, NodeIdError> {
        let array: [u8; 16] = bytes.try_into().map_err(|_| NodeIdError::WrongSize)?;
        Ok(Self(array))
    }
}

impl std::fmt::Debug for NodeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NodeId({})", self.to_hex())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sawbones-export-node-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn rng(byte: u8) -> FixedRandom {
        FixedRandom::new(vec![byte; 16])
    }

    #[test]
    fn the_first_start_makes_an_identity_and_the_second_reads_it() {
        let dir = unique_dir("persist");
        let first = NodeId::load_or_create(&dir, &mut rng(7)).unwrap();
        assert_eq!(first.as_bytes(), &[7; 16]);
        assert_eq!(fs::read(dir.join(NODE_ID_FILE)).unwrap(), vec![7; 16]);
        // A different random source on the second start changes nothing.
        let second = NodeId::load_or_create(&dir, &mut rng(9)).unwrap();
        assert_eq!(second, first);
        assert!(!dir.join("node-id.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_random_source_is_not_asked_when_the_file_exists() {
        let dir = unique_dir("no-draw");
        NodeId::load_or_create(&dir, &mut rng(1)).unwrap();
        let mut empty = FixedRandom::new(Vec::new());
        assert!(NodeId::load_or_create(&dir, &mut empty).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wrong_sized_file_is_refused_and_left_alone() {
        for len in [0usize, 1, 15, 17, 32] {
            let dir = unique_dir(&format!("size{len}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(NODE_ID_FILE), vec![5u8; len]).unwrap();
            let err = NodeId::load_or_create(&dir, &mut rng(1)).unwrap_err();
            assert!(matches!(err, NodeIdError::WrongSize), "{len}");
            assert_eq!(fs::read(dir.join(NODE_ID_FILE)).unwrap(), vec![5u8; len]);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn an_unreadable_identity_is_refused_not_replaced() {
        // A directory where the file should be cannot be read as a file.
        let dir = unique_dir("unreadable");
        fs::create_dir_all(dir.join(NODE_ID_FILE)).unwrap();
        let err = NodeId::load_or_create(&dir, &mut rng(1)).unwrap_err();
        assert!(matches!(err, NodeIdError::Unreadable(_)));
        assert!(dir.join(NODE_ID_FILE).is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failing_or_all_zero_random_source_makes_no_identity() {
        let dir = unique_dir("rng-fail");
        let err = NodeId::load_or_create(&dir, &mut FixedRandom::new(vec![1; 15])).unwrap_err();
        assert!(matches!(err, NodeIdError::Randomness(Some(_))));
        let err = NodeId::load_or_create(&dir, &mut FixedRandom::new(vec![0; 16])).unwrap_err();
        assert!(matches!(err, NodeIdError::Randomness(None)));
        assert!(!dir.join(NODE_ID_FILE).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stale_temporary_file_does_not_block_a_first_start() {
        let dir = unique_dir("stale-tmp");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("node-id.tmp"), b"junk").unwrap();
        let id = NodeId::load_or_create(&dir, &mut rng(3)).unwrap();
        assert_eq!(id.as_bytes(), &[3; 16]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_real_random_source_gives_different_bytes() {
        let mut a = [0u8; 16];
        let mut b = [0u8; 16];
        UrandomSource.fill(&mut a).unwrap();
        UrandomSource.fill(&mut b).unwrap();
        assert_ne!(a, b);
    }

    #[cfg(unix)]
    #[test]
    fn the_identity_file_is_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = unique_dir("mode");
        NodeId::load_or_create(&dir, &mut rng(2)).unwrap();
        let mode = fs::metadata(dir.join(NODE_ID_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_hex_form_is_32_characters() {
        assert_eq!(NodeId::from_bytes([0xab; 16]).to_hex(), "ab".repeat(16));
    }

    #[test]
    fn fixed_random_serves_in_order_then_fails() {
        let mut r = FixedRandom::new(vec![1, 2, 3, 4]);
        let mut two = [0u8; 2];
        r.fill(&mut two).unwrap();
        assert_eq!(two, [1, 2]);
        r.fill(&mut two).unwrap();
        assert_eq!(two, [3, 4]);
        assert!(r.fill(&mut two).is_err());
    }
}
