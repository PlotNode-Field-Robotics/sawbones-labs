//! The audit log: append-only JSON Lines, one record per event, each
//! flushed to disk before the sender goes on. Opened only for appending.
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
    /// Every check passed and the port is about to be opened.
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
    pub fn open(path: impl AsRef<Path>) -> Result<Self, AuditError> {
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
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
