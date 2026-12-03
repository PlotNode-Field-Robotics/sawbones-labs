//! The owner's approval: the digest it is for and the armoured OpenSSH
//! signature over that digest's statement.

use crate::request::RequestDigest;
use crate::sshsig::MAX_ARMORED_BYTES;

/// First line of an approval file.
pub const APPROVAL_TAG: &str = "sawbones-serial-send/approval/v1";

/// Why an approval could not be built or parsed. No variant carries the
/// refused text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ApprovalError {
    /// Not the tag line, the digest line and an armoured signature.
    #[error("the approval is not in the accepted form")]
    Malformed,
    /// The signature is longer than the cap, or holds anything but
    /// printable ASCII and line feeds.
    #[error("the approval's signature is too long or not plain ASCII")]
    BadSignatureText,
}

/// An approval as received. Nothing in it is trusted until
/// [`crate::ApprovedSender::send`] has checked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    digest: RequestDigest,
    signature: String,
}

impl Approval {
    /// An approval from its parts. The signature must be at most
    /// [`MAX_ARMORED_BYTES`] of printable ASCII and line feeds.
    pub fn new(digest: RequestDigest, signature: String) -> Result<Self, ApprovalError> {
        let plain = signature
            .bytes()
            .all(|b| b == b'\n' || (0x20..=0x7e).contains(&b));
        if signature.len() > MAX_ARMORED_BYTES || !plain {
            return Err(ApprovalError::BadSignatureText);
        }
        Ok(Self { digest, signature })
    }

    /// The digest the approval says it is for.
    pub fn digest(&self) -> RequestDigest {
        self.digest
    }

    /// The armoured signature.
    pub fn signature(&self) -> &str {
        &self.signature
    }

    /// The approval file: the tag line, `digest=<hex>`, then the armoured
    /// signature.
    pub fn encode(&self) -> String {
        format!(
            "{APPROVAL_TAG}\ndigest={}\n{}",
            self.digest.to_hex(),
            self.signature
        )
    }

    /// Parses an approval file in exactly the form [`Approval::encode`]
    /// writes.
    pub fn parse(bytes: &[u8]) -> Result<Self, ApprovalError> {
        if bytes.len() > MAX_ARMORED_BYTES + 256 {
            return Err(ApprovalError::BadSignatureText);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| ApprovalError::Malformed)?;
        let rest = text
            .strip_prefix(APPROVAL_TAG)
            .and_then(|r| r.strip_prefix("\ndigest="))
            .ok_or(ApprovalError::Malformed)?;
        let (hex, signature) = rest.split_once('\n').ok_or(ApprovalError::Malformed)?;
        let digest = RequestDigest::from_hex(hex).ok_or(ApprovalError::Malformed)?;
        Self::new(digest, signature.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sshsig::synthetic;

    #[test]
    fn an_approval_round_trips() {
        let a = Approval::new(RequestDigest([7; 32]), synthetic::good(1)).unwrap();
        let text = a.encode();
        assert!(text.starts_with(&format!(
            "{APPROVAL_TAG}\ndigest={}\n-----BEGIN",
            "07".repeat(32)
        )));
        assert_eq!(Approval::parse(text.as_bytes()).unwrap(), a);
    }

    #[test]
    fn malformed_approvals_are_refused() {
        let good = Approval::new(RequestDigest([7; 32]), synthetic::good(1))
            .unwrap()
            .encode();
        for bad in [
            good.replacen("approval/v1", "approval/v2", 1),
            good.replacen("digest=", "digest =", 1),
            good.replacen(&"07".repeat(32), &"07".repeat(31), 1),
            good.replacen(&"07".repeat(32), &"0F".repeat(32), 1),
            good.lines().take(2).collect::<Vec<_>>().join("\n"),
        ] {
            assert_eq!(
                Approval::parse(bad.as_bytes()).unwrap_err(),
                ApprovalError::Malformed,
                "{bad:?}"
            );
        }
        let esc = good.replacen("-----BEGIN", "\u{1b}[2J-----BEGIN", 1);
        assert_eq!(
            Approval::parse(esc.as_bytes()).unwrap_err(),
            ApprovalError::BadSignatureText
        );
        let cr = good.replace('\n', "\r\n");
        assert!(Approval::parse(cr.as_bytes()).is_err());
        assert!(Approval::parse(b"\xff\xfe").is_err());
        assert_eq!(
            Approval::new(RequestDigest([0; 32]), "a".repeat(MAX_ARMORED_BYTES + 1)).unwrap_err(),
            ApprovalError::BadSignatureText
        );
        assert!(Approval::parse(&vec![b'a'; MAX_ARMORED_BYTES + 257]).is_err());
    }
}
