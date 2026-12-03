//! A strict reader for OpenSSH's armoured `SSHSIG` signatures, for the
//! pre-checks only: namespace, key type, flags and the key's fingerprint.
//! It does **no** cryptography; `ssh-keygen -Y verify` does that.
//!
//! The format is OpenSSH's `PROTOCOL.sshsig`
//! (<https://github.com/openssh/openssh-portable/blob/master/PROTOCOL.sshsig>):
//! the magic `SSHSIG`, a version (1), then SSH strings for the public key,
//! the namespace, a reserved field, the hash algorithm and the signature.
//! A security-key signature ends with a flags byte and a 32-bit counter
//! (`PROTOCOL.u2f` in the same repository); bit 0 of the flags is user
//! presence.

use sha2::{Digest as _, Sha256};

use crate::hex;

/// Most bytes of armoured signature accepted. A P-256 security-key
/// signature is about 400.
pub const MAX_ARMORED_BYTES: usize = 4096;

/// The key type every approval must be signed with: a P-256 security key,
/// which is what Apple's Secure Enclave provider presents (as FlynnOS uses).
pub const REQUIRED_KEY_TYPE: &str = "sk-ecdsa-sha2-nistp256@openssh.com";

/// The user-presence bit in a security-key signature's flags.
pub const FLAG_USER_PRESENCE: u8 = 0x01;

const BEGIN: &str = "-----BEGIN SSH SIGNATURE-----";
const END: &str = "-----END SSH SIGNATURE-----";
const MAGIC: &[u8; 6] = b"SSHSIG";

/// Why an armoured signature could not be read. No variant carries the
/// text that was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SigFormatError {
    /// Longer than [`MAX_ARMORED_BYTES`].
    #[error("signature is too long")]
    TooLong,
    /// Not the BEGIN line, base64 lines and the END line.
    #[error("signature armour is malformed")]
    BadArmour,
    /// The blob does not parse as `SSHSIG` version 1.
    #[error("signature blob is malformed")]
    BadBlob,
}

/// What the pre-checks read from a signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigInfo {
    /// The namespace it was made in.
    pub namespace: String,
    /// The public key's type name.
    pub key_type: String,
    /// The public key blob (the SSH wire form).
    pub key_blob: Vec<u8>,
    /// `SHA256:` and unpadded base64 of SHA-256 of `key_blob`, as
    /// `ssh-keygen -l` prints it.
    pub fingerprint: String,
    /// The hash algorithm named (`sha256` or `sha512`).
    pub hash_algorithm: String,
    /// The security-key flags, for a security-key signature.
    pub sk_flags: Option<u8>,
}

/// The fingerprint OpenSSH prints for a key blob.
pub fn fingerprint(key_blob: &[u8]) -> String {
    format!("SHA256:{}", hex::base64_unpadded(&Sha256::digest(key_blob)))
}

/// `ssh-keygen`'s short type name for a key type (what `sshkey_type`
/// prints in the `Good "..." signature` line), for the types it knows.
pub fn short_type_name(key_type: &str) -> Option<&'static str> {
    match key_type {
        "sk-ecdsa-sha2-nistp256@openssh.com" => Some("ECDSA-SK"),
        "ecdsa-sha2-nistp256" => Some("ECDSA"),
        "ssh-ed25519" => Some("ED25519"),
        "sk-ssh-ed25519@openssh.com" => Some("ED25519-SK"),
        _ => None,
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        let b = self.take(4)?;
        Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn string(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.u32()?).ok()?;
        self.take(n)
    }

    fn text(&mut self) -> Option<&'a str> {
        let s = self.string()?;
        // Names are short printable ASCII.
        if s.is_empty() || s.len() > 64 || !s.iter().all(|b| (0x21..=0x7e).contains(b)) {
            return None;
        }
        std::str::from_utf8(s).ok()
    }
}

/// Removes the armour and decodes the base64 inside.
fn dearmour(armored: &str) -> Result<Vec<u8>, SigFormatError> {
    if armored.len() > MAX_ARMORED_BYTES {
        return Err(SigFormatError::TooLong);
    }
    let body = armored
        .strip_suffix('\n')
        .ok_or(SigFormatError::BadArmour)?;
    let lines: Vec<&str> = body.split('\n').collect();
    if lines.len() < 3 || lines[0] != BEGIN || lines[lines.len() - 1] != END {
        return Err(SigFormatError::BadArmour);
    }
    let mut b64 = Vec::new();
    for line in &lines[1..lines.len() - 1] {
        if line.is_empty() || line.len() > 76 {
            return Err(SigFormatError::BadArmour);
        }
        b64.extend_from_slice(line.as_bytes());
    }
    hex::base64_decode(&b64).ok_or(SigFormatError::BadArmour)
}

/// Reads an armoured signature. Strict: the armour exactly as `ssh-keygen`
/// writes it (lines of base64 between the BEGIN and END lines, each ended
/// by a line feed), version 1, an empty reserved field, nothing left over.
pub fn inspect(armored: &str) -> Result<SigInfo, SigFormatError> {
    let blob = dearmour(armored)?;
    let bad = SigFormatError::BadBlob;
    let mut r = Reader(&blob);
    if r.take(6) != Some(MAGIC.as_slice()) || r.u32() != Some(1) {
        return Err(bad);
    }
    let key_blob = r.string().ok_or(bad)?;
    let namespace = r.text().ok_or(bad)?;
    let reserved = r.string().ok_or(bad)?;
    let hash_algorithm = r.text().ok_or(bad)?;
    let signature = r.string().ok_or(bad)?;
    if !r.0.is_empty() || !reserved.is_empty() {
        return Err(bad);
    }
    if hash_algorithm != "sha256" && hash_algorithm != "sha512" {
        return Err(bad);
    }
    let key_type = Reader(key_blob).text().ok_or(bad)?;
    let mut s = Reader(signature);
    let sig_type = s.text().ok_or(bad)?;
    let _raw = s.string().ok_or(bad)?;
    let sk_flags = if sig_type.starts_with("sk-") {
        let flags = s.take(1).ok_or(bad)?[0];
        let _counter = s.u32().ok_or(bad)?;
        Some(flags)
    } else {
        None
    };
    if !s.0.is_empty() || sig_type != key_type {
        return Err(bad);
    }
    Ok(SigInfo {
        namespace: namespace.to_owned(),
        key_type: key_type.to_owned(),
        key_blob: key_blob.to_vec(),
        fingerprint: fingerprint(key_blob),
        hash_algorithm: hash_algorithm.to_owned(),
        sk_flags,
    })
}

/// Builders for synthetic signatures, for tests only. They are **not**
/// valid signatures: the bytes where the curve values go are filler.
#[cfg(test)]
pub(crate) mod synthetic {
    use super::*;

    fn string(out: &mut Vec<u8>, s: &[u8]) {
        out.extend_from_slice(&(s.len() as u32).to_be_bytes());
        out.extend_from_slice(s);
    }

    /// A synthetic P-256 security-key public key blob; `seed` varies it.
    pub(crate) fn sk_key_blob(seed: u8) -> Vec<u8> {
        let mut k = Vec::new();
        string(&mut k, REQUIRED_KEY_TYPE.as_bytes());
        string(&mut k, b"nistp256");
        let mut q = vec![0x04];
        q.extend(std::iter::repeat_n(seed, 64));
        string(&mut k, &q);
        string(&mut k, b"ssh:");
        k
    }

    /// An armoured signature with the given parts.
    pub(crate) fn armored(
        key_type: &str,
        key_blob: &[u8],
        namespace: &str,
        flags: Option<u8>,
    ) -> String {
        let mut blob = Vec::new();
        blob.extend_from_slice(MAGIC);
        blob.extend_from_slice(&1u32.to_be_bytes());
        string(&mut blob, key_blob);
        string(&mut blob, namespace.as_bytes());
        string(&mut blob, b"");
        string(&mut blob, b"sha512");
        let mut sig = Vec::new();
        string(&mut sig, key_type.as_bytes());
        string(&mut sig, &[0x5a; 72]);
        if let Some(f) = flags {
            sig.push(f);
            sig.extend_from_slice(&7u32.to_be_bytes());
        }
        string(&mut blob, &sig);
        armour(&blob)
    }

    /// Wraps a blob in the armour, 70 characters a line like `ssh-keygen`.
    pub(crate) fn armour(blob: &[u8]) -> String {
        let b64 = base64_padded(blob);
        let mut out = format!("{BEGIN}\n");
        for chunk in b64.as_bytes().chunks(70) {
            out.push_str(std::str::from_utf8(chunk).unwrap());
            out.push('\n');
        }
        out.push_str(END);
        out.push('\n');
        out
    }

    fn base64_padded(bytes: &[u8]) -> String {
        let mut s = hex::base64_unpadded(bytes);
        while !s.len().is_multiple_of(4) {
            s.push('=');
        }
        s
    }

    /// A well-formed security-key signature in our namespace with UP set.
    pub(crate) fn good(seed: u8) -> String {
        armored(
            REQUIRED_KEY_TYPE,
            &sk_key_blob(seed),
            crate::NAMESPACE,
            Some(0x21),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::synthetic::*;
    use super::*;

    #[test]
    fn a_good_synthetic_signature_reads_back() {
        let info = inspect(&good(1)).unwrap();
        assert_eq!(info.namespace, "sawbones-serial-send");
        assert_eq!(info.key_type, REQUIRED_KEY_TYPE);
        assert_eq!(info.sk_flags, Some(0x21));
        assert_eq!(info.hash_algorithm, "sha512");
        assert_eq!(info.fingerprint, fingerprint(&sk_key_blob(1)));
        assert_ne!(info.fingerprint, fingerprint(&sk_key_blob(2)));
        assert!(info.fingerprint.starts_with("SHA256:"));
        assert_eq!(info.fingerprint.len(), 7 + 43);
    }

    #[test]
    fn a_real_ed25519_signature_reads_back() {
        // Made with a throwaway key (`ssh-keygen -Y sign -n
        // sawbones-serial-send`), never used for anything else. Public data.
        let armored = "-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgr28EaDuFdFlJyUC5mYgjMMt6Yi\n\
imR3/a8fsHjdSmCuMAAAAUc2F3Ym9uZXMtc2VyaWFsLXNlbmQAAAAAAAAABnNoYTUxMgAA\n\
AFMAAAALc3NoLWVkMjU1MTkAAABA7Fh+TdaWnaCUSYqDxWy1nNjdDvG/9GwCRP/8y67QWm\n\
IiNRsqyANjHY6TQrSB1DVH8IDpHgewcCV4qp0BHqndAw==\n\
-----END SSH SIGNATURE-----\n";
        let info = inspect(armored).unwrap();
        assert_eq!(info.key_type, "ssh-ed25519");
        assert_eq!(info.sk_flags, None);
        // The fingerprint ssh-keygen -l printed for that key.
        assert_eq!(
            info.fingerprint,
            "SHA256:Lss4UY7CQVzLDucpkvX/r3BjCQ3+1NNnwcw/ODkpsuo"
        );
    }

    #[test]
    fn malformed_armour_is_refused() {
        let g = good(1);
        let cases = [
            g.trim_end().to_owned(),
            g.replace(
                "-----BEGIN SSH SIGNATURE-----",
                "-----BEGIN SSH SIGNATURE----",
            ),
            g.replace("-----END SSH SIGNATURE-----", ""),
            g.replace('\n', "\r\n"),
            format!("x{g}"),
            format!("{g}\n"),
            {
                // A blank line inside.
                g.replacen('\n', "\n\n", 2)
            },
            g.replacen('A', "!", 1),
            format!("{BEGIN}\n{END}\n"),
        ];
        for c in cases {
            assert!(inspect(&c).is_err(), "{c:?}");
        }
        assert_eq!(
            inspect(&"a".repeat(MAX_ARMORED_BYTES + 1)).unwrap_err(),
            SigFormatError::TooLong
        );
    }

    #[test]
    fn malformed_blobs_are_refused() {
        let key = sk_key_blob(1);
        let mut base = Vec::new();
        base.extend_from_slice(MAGIC);
        base.extend_from_slice(&1u32.to_be_bytes());
        // Truncated after the version.
        assert_eq!(
            inspect(&armour(&base)).unwrap_err(),
            SigFormatError::BadBlob
        );
        // Wrong magic and wrong version.
        let mut wrong = base.clone();
        wrong[0] = b'X';
        assert_eq!(
            inspect(&armour(&wrong)).unwrap_err(),
            SigFormatError::BadBlob
        );
        let good_blob = dearmour(&good(1)).unwrap();
        let mut v2 = good_blob.clone();
        v2[9] = 2;
        assert_eq!(inspect(&armour(&v2)).unwrap_err(), SigFormatError::BadBlob);
        // Trailing garbage.
        let mut trailing = good_blob.clone();
        trailing.push(0);
        assert_eq!(
            inspect(&armour(&trailing)).unwrap_err(),
            SigFormatError::BadBlob
        );
        // Every truncation.
        for n in 0..good_blob.len() {
            assert!(inspect(&armour(&good_blob[..n])).is_err(), "{n}");
        }
        // A key type that differs from the signature type.
        let mixed = armored("ssh-ed25519", &key, crate::NAMESPACE, None);
        assert_eq!(inspect(&mixed).unwrap_err(), SigFormatError::BadBlob);
        // A security-key signature without its flags.
        let no_flags = armored(REQUIRED_KEY_TYPE, &key, crate::NAMESPACE, None);
        assert_eq!(inspect(&no_flags).unwrap_err(), SigFormatError::BadBlob);
        // A namespace with a control character or a space.
        for ns in ["saw\nbones", "saw bones", ""] {
            let s = armored(REQUIRED_KEY_TYPE, &key, ns, Some(1));
            assert_eq!(inspect(&s).unwrap_err(), SigFormatError::BadBlob, "{ns:?}");
        }
        // A huge declared length.
        let mut huge = base.clone();
        huge.extend_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(
            inspect(&armour(&huge)).unwrap_err(),
            SigFormatError::BadBlob
        );
    }

    #[test]
    fn short_type_names_match_ssh_keygen() {
        assert_eq!(short_type_name(REQUIRED_KEY_TYPE), Some("ECDSA-SK"));
        assert_eq!(short_type_name("ssh-ed25519"), Some("ED25519"));
        assert_eq!(short_type_name("ssh-rsa"), None);
    }
}
