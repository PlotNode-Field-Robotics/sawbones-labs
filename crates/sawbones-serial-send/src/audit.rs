//! The audit log: append-only JSON Lines, one record per event, each
//! flushed to disk before the sender goes on. Only ever written by
//! appending (`O_APPEND`), and never opened through a symbolic link (`O_NOFOLLOW`). At bring-up, root sets
//! the append-only attribute on it (`chattr +a`), so not even its owner can
//! rewrite what is there.
//!
//! The log holds the bytes sent and the replies, which may describe the
//! owner's equipment. It stays on the bench and never goes into the
//! repository.
//!
//! It is also read once, when it is opened: every `sending`, `sent` and
//! `send_failed` record names the request's nonce, and the sender checks
//! at start that the nonce store still lists every one of them that could
//! still be in its lifetime (R2-1 of #326; see `docs/serial-send.md`).

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::MAX_APPROVAL_LIFETIME;
use crate::request::Nonce;

/// Longest audit line read back (64 KiB). A record holds at most 256
/// message bytes and 4096 reply bytes as hex, far below this.
const MAX_LINE_BYTES: u64 = 64 * 1024;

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
    /// The request's nonce, lower-case hex (on `sending`, `sent` and
    /// `send_failed`). The sender checks these against the nonce store at
    /// start.
    pub nonce: Option<String>,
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
            nonce: None,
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
    /// The file does not end with a line feed: a write was cut off. A
    /// person must look at it (as root, since bring-up makes it
    /// append-only).
    #[error("the audit log is torn: its last line is incomplete")]
    Torn,
    /// A line is not a record this crate writes, or a `sending`, `sent` or
    /// `send_failed` record has no valid nonce. Carries the 1-based line
    /// number.
    #[error("the audit log is unreadable at line {0}")]
    Corrupt(usize),
    /// There is no audit log at the path. Run [`AuditLog::init`] once at
    /// bring-up; the send path never makes one.
    #[error("the audit log does not exist")]
    Missing,
    /// [`AuditLog::init`] found a file already there.
    #[error("an audit log already exists")]
    AlreadyExists,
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
        match e.kind() {
            io::ErrorKind::NotFound => AuditError::Missing,
            io::ErrorKind::AlreadyExists => AuditError::AlreadyExists,
            kind => AuditError::Io(kind),
        }
    }
}

/// What the log says was spent: the nonce and the time of every
/// `sending`, `sent` and `send_failed` record, in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AuditHistory {
    spent: Vec<([u8; 32], i64)>,
}

/// [`MAX_APPROVAL_LIFETIME`] in nanoseconds.
pub(crate) fn lifetime_nanos() -> i64 {
    i64::try_from(MAX_APPROVAL_LIFETIME.as_nanos()).unwrap_or(i64::MAX)
}

impl AuditHistory {
    /// The latest time on a spent-class record that is not dated beyond
    /// `now` plus [`MAX_APPROVAL_LIFETIME`]: the anchor of the window and a
    /// floor for the clock. A record dated further ahead (forged, or from a
    /// clock that was far ahead) moves neither, so one appended line cannot
    /// push the floor into the future for good.
    pub(crate) fn anchor(&self, now: i64) -> Option<i64> {
        let cap = now.saturating_add(lifetime_nanos());
        self.spent
            .iter()
            .map(|&(_, at)| at)
            .filter(|&at| at <= cap)
            .max()
    }

    /// The nonces that must be in the nonce store: those on spent-class
    /// records no more than [`MAX_APPROVAL_LIFETIME`] older than the anchor,
    /// and every record dated beyond the anchor's cap. An approval used
    /// earlier than the window expired before the anchor, which is the
    /// clock's floor, so it can never pass the expiry check again.
    pub(crate) fn must_be_spent(&self, now: i64) -> impl Iterator<Item = &([u8; 32], i64)> {
        let from = self
            .anchor(now)
            .map_or(i64::MAX, |a| a.saturating_sub(lifetime_nanos()));
        let cap = now.saturating_add(lifetime_nanos());
        self.spent
            .iter()
            .filter(move |&&(_, at)| at >= from || at > cap)
    }

    /// Every nonce on a spent-class record, with its time, in file order.
    pub(crate) fn all_spent(&self) -> &[([u8; 32], i64)] {
        &self.spent
    }
}

/// The fields read back from a record. Others are ignored.
#[derive(Deserialize)]
struct SeenRecord {
    schema: String,
    event: String,
    at: i64,
    #[serde(default)]
    nonce: Option<String>,
}

/// Reads every record in `file` from its start.
fn read_history(file: &mut File) -> Result<AuditHistory, AuditError> {
    let mut reader = BufReader::new(file);
    let mut history = AuditHistory::default();
    let mut line = Vec::new();
    let mut number = 0usize;
    loop {
        line.clear();
        number += 1;
        let n = (&mut reader)
            .take(MAX_LINE_BYTES + 1)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(history);
        }
        if !line.ends_with(b"\n") {
            return Err(if n as u64 > MAX_LINE_BYTES {
                AuditError::Corrupt(number)
            } else {
                AuditError::Torn
            });
        }
        let corrupt = AuditError::Corrupt(number);
        let rec: SeenRecord =
            serde_json::from_slice(&line[..line.len() - 1]).map_err(|_| corrupt)?;
        if rec.schema != AUDIT_SCHEMA {
            return Err(corrupt);
        }
        match rec.event.as_str() {
            "refused" => {}
            "sending" | "sent" | "send_failed" => {
                let nonce = rec
                    .nonce
                    .as_deref()
                    .and_then(Nonce::from_hex)
                    .ok_or(corrupt)?;
                history.spent.push((*nonce.as_bytes(), rec.at));
            }
            _ => return Err(corrupt),
        }
    }
}

fn check_private(file: &File) -> Result<(), AuditError> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.permissions().mode() & 0o022 != 0 {
        return Err(AuditError::NotPrivate);
    }
    Ok(())
}

/// The open audit log.
#[derive(Debug)]
pub struct AuditLog {
    file: File,
    history: AuditHistory,
}

impl AuditLog {
    /// Makes a new, empty log at `path`, mode 0600. Refuses if anything is
    /// already there, a symbolic link included. A bring-up step, run once
    /// by a person; the send path never calls it.
    pub fn init(path: impl AsRef<Path>) -> Result<(), AuditError> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(path.as_ref())?;
        file.sync_all()?;
        if let Some(dir) = path.as_ref().parent() {
            if let Ok(d) = File::open(dir) {
                let _ = d.sync_all();
            }
        }
        Ok(())
    }

    /// Opens the existing log at `path` for appending, and reads back what
    /// is already there. A missing log is refused ([`AuditError::Missing`]),
    /// never created: see [`AuditLog::init`]. A symbolic link at `path` is
    /// refused, not followed. A torn last line or a line this crate would
    /// not write is refused ([`AuditError::Torn`], [`AuditError::Corrupt`]).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, AuditError> {
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(path.as_ref())?;
        check_private(&file)?;
        let history = read_history(&mut file)?;
        Ok(Self { file, history })
    }

    /// What the log held when it was opened.
    pub(crate) fn history(&self) -> &AuditHistory {
        &self.history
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

    /// R2-1: the log is read back at open, so it must be whole, and every
    /// `sending`, `sent` and `send_failed` record must name a valid nonce.
    #[test]
    fn regression_326_audit_log_must_be_whole_and_name_nonces() {
        let tmp = TempDir::new("audit-read");
        let p = tmp.0.join("audit.jsonl");
        let n = "ab".repeat(32);
        let rec = |event: &str, nonce: &str| {
            format!("{{\"schema\":\"{AUDIT_SCHEMA}\",\"event\":\"{event}\",\"at\":5,\"nonce\":{nonce}}}\n")
        };
        let good = rec("sending", &format!("\"{n}\""));
        let cases: Vec<(String, AuditError)> = vec![
            (good[..good.len() - 1].to_owned(), AuditError::Torn),
            (format!("{good}{}", &good[..10]), AuditError::Torn),
            (format!("{good}\n"), AuditError::Corrupt(2)),
            (
                good.replace(AUDIT_SCHEMA, "other/1"),
                AuditError::Corrupt(1),
            ),
            (rec("sending", "null"), AuditError::Corrupt(1)),
            (rec("sent", "\"zz\""), AuditError::Corrupt(1)),
            (
                rec("send_failed", &format!("\"{}\"", "AB".repeat(32))),
                AuditError::Corrupt(1),
            ),
            (rec("teleported", "null"), AuditError::Corrupt(1)),
            (
                good.replace("\"at\":5", "\"at\":\"5\""),
                AuditError::Corrupt(1),
            ),
            (
                format!("{good}{}\n", "x".repeat(MAX_LINE_BYTES as usize + 1)),
                AuditError::Corrupt(2),
            ),
        ];
        for (text, want) in cases {
            fs::write(&p, &text).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(
                AuditLog::open(&p).unwrap_err(),
                want,
                "{:?}",
                &text[..text.len().min(120)]
            );
        }
        // Refusals need no nonce; spent-class records are read with theirs.
        fs::write(
            &p,
            format!(
                "{}{good}{}",
                rec("refused", "null"),
                rec("sent", &format!("\"{n}\""))
            ),
        )
        .unwrap();
        let log = AuditLog::open(&p).unwrap();
        assert_eq!(log.history().all_spent().len(), 2);
        assert_eq!(log.history().anchor(5), Some(5));
        // A new log, made by `init`, has no history.
        let fresh = tmp.0.join("new.jsonl");
        AuditLog::init(&fresh).unwrap();
        assert_eq!(AuditLog::open(&fresh).unwrap().history().anchor(5), None);
    }

    /// R3-4: opening never creates the audit log. Only `init`, a separate
    /// bring-up step, does, and only where nothing exists; a missing log
    /// would otherwise be an empty history that hides every spent nonce.
    #[test]
    fn regression_326_missing_audit_log_is_never_created() {
        let tmp = TempDir::new("audit-missing");
        let p = tmp.0.join("audit.jsonl");
        assert_eq!(AuditLog::open(&p).unwrap_err(), AuditError::Missing);
        assert!(!p.exists());
        AuditLog::init(&p).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(AuditLog::init(&p).unwrap_err(), AuditError::AlreadyExists);
        assert!(AuditLog::open(&p).is_ok());
        let dangling = tmp.0.join("dangling");
        std::os::unix::fs::symlink(tmp.0.join("nowhere"), &dangling).unwrap();
        assert_eq!(
            AuditLog::init(&dangling).unwrap_err(),
            AuditError::AlreadyExists
        );
        assert!(!tmp.0.join("nowhere").exists());
    }
}
