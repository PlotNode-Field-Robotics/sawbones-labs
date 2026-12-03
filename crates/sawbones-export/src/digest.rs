//! Keys and digests of `saw-obs/1` (alignment document, section 5).
//!
//! Every hash is SHA-256. Each input starts with a fixed tag, and the tag is
//! followed directly by the data: no separator and no length prefix. The three
//! tags are ASCII and none is a prefix of another, so two inputs under
//! different tags can never collide by construction.

use sha2::{Digest as _, Sha256};

use crate::NodeId;

/// Tag of the idempotency key.
pub const KEY_TAG: &[u8] = b"saw/obs-key/1";
/// Tag of the entry digest.
pub const ENTRY_TAG: &[u8] = b"saw/obs/1";
/// Tag of the segment digest.
pub const SEGMENT_TAG: &[u8] = b"saw/seg/1";

/// A SHA-256 output.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest([u8; 32]);

impl Digest {
    /// Wraps 32 bytes.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The 32 bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Lower-case hexadecimal, 64 characters.
    pub fn to_hex(&self) -> String {
        crate::hex::encode(&self.0)
    }

    /// Parses exactly 64 lower-case hexadecimal characters.
    pub fn from_hex(text: &str) -> Option<Self> {
        let bytes = crate::hex::decode(text)?;
        let array: [u8; 32] = bytes.try_into().ok()?;
        Some(Self(array))
    }
}

impl std::fmt::Debug for Digest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Digest({})", self.to_hex())
    }
}

fn tagged(tag: &[u8], parts: &[&[u8]]) -> Digest {
    let mut hasher = Sha256::new();
    hasher.update(tag);
    for part in parts {
        hasher.update(part);
    }
    Digest(hasher.finalize().into())
}

/// SHA-256 of `saw/obs-key/1`, the node id, then the sequence as eight
/// big-endian bytes. Not stored in the entry; anyone can recompute it.
pub fn idempotency_key(node: &NodeId, seq: u64) -> Digest {
    tagged(KEY_TAG, &[node.as_bytes(), &seq.to_be_bytes()])
}

/// SHA-256 of `saw/obs/1` then the encoded entry bytes. The same key with a
/// different digest means a receiver refuses the entry and raises an alarm.
pub fn entry_digest(entry_bytes: &[u8]) -> Digest {
    tagged(ENTRY_TAG, &[entry_bytes])
}

/// SHA-256 of `saw/seg/1` then the whole segment file (every length prefix
/// and every entry, exactly as written).
pub fn segment_digest(file_bytes: &[u8]) -> Digest {
    tagged(SEGMENT_TAG, &[file_bytes])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tags_are_distinct_and_none_is_a_prefix_of_another() {
        let tags = [KEY_TAG, ENTRY_TAG, SEGMENT_TAG];
        for (i, a) in tags.iter().enumerate() {
            for (j, b) in tags.iter().enumerate() {
                if i != j {
                    assert!(!b.starts_with(a));
                }
            }
        }
    }

    #[test]
    fn the_same_bytes_under_different_tags_hash_differently() {
        let bytes = b"abc";
        assert_ne!(entry_digest(bytes), segment_digest(bytes));
    }

    #[test]
    fn hex_round_trips_and_refuses_bad_text() {
        let d = entry_digest(b"x");
        assert_eq!(Digest::from_hex(&d.to_hex()), Some(d));
        assert_eq!(d.to_hex().len(), 64);
        assert_eq!(Digest::from_hex(&d.to_hex().to_uppercase()), None);
        assert_eq!(Digest::from_hex(&d.to_hex()[..62]), None);
        assert_eq!(Digest::from_hex(""), None);
        assert_eq!(Digest::from_hex(&format!("{}0", d.to_hex())), None);
        assert_eq!(Digest::from_hex(&"g".repeat(64)), None);
    }

    #[test]
    fn the_key_depends_on_node_and_sequence() {
        let a = NodeId::from_bytes([1; 16]);
        let b = NodeId::from_bytes([2; 16]);
        assert_eq!(idempotency_key(&a, 5), idempotency_key(&a, 5));
        assert_ne!(idempotency_key(&a, 5), idempotency_key(&a, 6));
        assert_ne!(idempotency_key(&a, 5), idempotency_key(&b, 5));
        // Big-endian: sequence 1 and sequence 256 differ in the right byte.
        assert_ne!(idempotency_key(&a, 1), idempotency_key(&a, 256));
    }

    #[test]
    fn a_digest_is_not_the_plain_hash_of_the_data() {
        let plain: [u8; 32] = Sha256::digest(b"abc").into();
        assert_ne!(entry_digest(b"abc").as_bytes(), &plain);
    }
}
