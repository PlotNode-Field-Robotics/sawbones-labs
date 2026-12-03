//! The audit log: append-only JSON Lines, one record per event, each
//! flushed to disk before the sender goes on. Opened only for appending,
//! and never through a symbolic link (`O_NOFOLLOW`). At bring-up, root sets
//! the append-only attribute on it (`chattr +a`), so not even its owner can
//! rewrite what is there.
//!
//! The log holds the bytes sent and the replies, which may describe the
//! owner's equipment. It stays on the bench and never goes into the
//! repository.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use serde::Serialize;

/// Schema label written into every record.
pub const AUDIT_SCHEMA: &str = "sawbones.serial-send-audit/0-provisional";

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditEvent {
    /// A request was refused before anything was sent.
    Refused,
    /// Every check passed: the intent to send, written before the nonce is
    /// spent and the port opened. Followed by `sent`, `send_failed`, or a
    /// `refused` record if the nonce could not be spent. A `sending` record
    /// with nothing after it means the bench stopped in between: if the
    /// nonce store does not list the nonce, nothing was sent.
    Sending,
    /// The bytes were written and the reply window has closed.
    Sent,
    /// The open or the write failed after the approval was spent.
    SendFailed,
}

/// One audit record. Fields are fixed and in this order on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditRecord {
    /// Always [`AUDIT_SCHEMA`].
    pub schema: &'static str,
    /// What happened.
    pub event: AuditEvent,
    /// When, by the injected clock, unix nanoseconds.
    pub at: i64,
    /// The port name asked for.
    pub port: String,
    /// The request's digest, lower-case hex.
    pub digest: String,
    /// The refusal or failure code, if any.
    pub code: Option<&'static str>,
    /// The approving key's fingerprint, once known.
    pub approver: Option<String>,
    /// The principal the verifier named, once known.
    pub principal: Option<String>,
    /// The line settings (on `sending`).
    pub settings: Option<String>,
    /// The purpose (on `sending`): printable ASCII the agent wrote.
    pub purpose: Option<String>,
    /// The bytes sent, lower-case hex (on `sending`).
    pub bytes_hex: Option<String>,
    /// The kernel device number (`st_rdev`) the approved path resolved to
    /// when the checks passed (on `sending`).
    pub device_rdev: Option<u64>,
    /// The reply, lower-case hex (on `sent`). Outside data.
    pub reply_hex: Option<String>,
    /// Whether the reply was cut short by the byte cap (on `sent`).
    pub reply_truncated: Option<bool>,
}

impl AuditRecord {
    /// A record with only the always-present fields.
    pub(crate) fn new(event: AuditEvent, at: i64, port: &str, digest: String) -> Self {
        Self {
            schema: AUDIT_SCHEMA,
            event,
            at,
            port: port.to_owned(),
            digest,
            code: None,
            approver: None,
            principal: None,
            settings: None,
            purpose: None,
            bytes_hex: None,
            device_rdev: None,
            reply_hex: None,
            reply_truncated: None,
        }
    }
}

/// Why the audit log could not be opened or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AuditError {
    /// The file is writable by group or others, or is not a regular file.
    #[error("the audit log is not a private regular file")]
    NotPrivate,
    /// An operating-system error.
    #[error("audit log I/O error ({0:?})")]
    Io(io::ErrorKind),
}

impl From<io::Error> for AuditError {
    fn from(e: io::Error) -> Self {
        if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
            // O_NOFOLLOW met a symbolic link.
            return AuditError::NotPrivate;
        }
        AuditError::Io(e.kind())
    }
}

/// The open audit log.
#[derive(Debug)]
pub struct AuditLog {
    file: File,
}

impl AuditLog {
    /// Opens (creating, mode 0600) the log at `path` for appending only.
    /// A symbolic link at `path` is refused, not followed.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, AuditError> {
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(path.as_ref())?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.permissions().mode() & 0o022 != 0 {
            return Err(AuditError::NotPrivate);
        }
        Ok(Self { file })
    }

    /// Appends one record and flushes it to disk.
    pub(crate) fn append(&mut self, record: &AuditRecord) -> Result<(), AuditError> {
        let mut line =
            serde_json::to_vec(record).map_err(|_| AuditError::Io(io::ErrorKind::InvalidData))?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.file.sync_data()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_common::TempDir;
    use std::fs;

    /// #326: the audit log is never opened through a symbolic link, so a
    /// link cannot send the records into another file.
    #[test]
    fn regression_326_audit_log_is_not_opened_through_a_link() {
        let tmp = TempDir::new("audit-link");
        let target = tmp.0.join("elsewhere");
        let link = tmp.0.join("audit.jsonl");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // A dangling link: following it would create the target.
        assert_eq!(AuditLog::open(&link).unwrap_err(), AuditError::NotPrivate);
        assert!(!target.exists());
        // A link to an existing private file.
        fs::write(&target, b"").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(AuditLog::open(&link).unwrap_err(), AuditError::NotPrivate);
        assert_eq!(fs::read(&target).unwrap(), b"");
        // The real file opens and appends.
        let mut log = AuditLog::open(&target).unwrap();
        log.append(&AuditRecord::new(AuditEvent::Refused, 1, "p", "00".into()))
            .unwrap();
        assert!(fs::read_to_string(&target)
            .unwrap()
            .contains("\"device_rdev\":null"));
    }

    #[test]
    fn a_shared_audit_log_is_refused() {
        let tmp = TempDir::new("audit-perm");
        let p = tmp.0.join("audit.jsonl");
        fs::write(&p, b"").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o602)).unwrap();
        assert_eq!(AuditLog::open(&p).unwrap_err(), AuditError::NotPrivate);
        assert!(AuditLog::open(&tmp.0).is_err());
    }
}
