//! [`ApprovedSender`]: the one way this crate transmits.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sawbones_instrument::{Clock, Link, ListenLink};
use sawbones_reading::{UtcNanos, WorldText};
use sawbones_serial::{Port, HANG_UP_KIND};

use crate::approval::Approval;
use crate::audit::{AuditEvent, AuditLog, AuditRecord};
use crate::config::{PortEnergy, PortMode, SendConfig, SendPolicy};
use crate::hex;
use crate::nonce_store::{NonceStore, NonceStoreError, SpendError};
use crate::request::{PortName, RequestDigest, SendRequest, NAMESPACE};
use crate::sshsig::{self, FLAG_USER_PRESENCE, REQUIRED_KEY_TYPE};
use crate::verify::{Verified, Verifier, VerifyError};

const HOUR_NANOS: i64 = 3_600_000_000_000;

/// The earliest time the bench's clock may read for a send: 1 January
/// 2026, 00:00 UTC. A clock before it (a board that lost its time and
/// started at 1970) is refused as [`Refusal::ClockWentBackwards`].
pub const CLOCK_FLOOR_UNIX_NANOS: i64 = 1_767_225_600_000_000_000;

/// Why a send was refused. Every variant has a stable [`Refusal::code`].
/// No variant carries outside text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// The port name is not in the config.
    #[error("the port is not configured")]
    UnknownPort,
    /// The port is listen-only, or its device is a listen-only port's
    /// device.
    #[error("the port is listen-only")]
    ListenOnly,
    /// The approved device path is not the port's configured path: the
    /// config was changed after the owner approved.
    #[error("the approved device is not the port's configured device")]
    DeviceMismatch,
    /// A listen-only port's path does not resolve to a character device
    /// right now (missing, a dangling link, or something that is not a
    /// device), so no sendable port can be shown to differ from it. Every
    /// send is refused until it resolves.
    #[error("a listen-only port cannot be resolved, so nothing is sent")]
    ListenOnlyUnresolved,
    /// The settings are not listed for the port.
    #[error("the line settings are not allowed on this port")]
    SettingsNotAllowed,
    /// The message is longer than the port's cap.
    #[error("the message is longer than this port allows")]
    TooLarge,
    /// The request is for another bench.
    #[error("the request is for another node")]
    WrongNode,
    /// The clock reads earlier than a time already used, or earlier than
    /// [`CLOCK_FLOOR_UNIX_NANOS`].
    #[error("the clock went backwards")]
    ClockWentBackwards,
    /// The request has expired.
    #[error("the request has expired")]
    Expired,
    /// The expiry is further away than the port allows.
    #[error("the expiry is further away than this port allows")]
    ExpiryTooFar,
    /// The approval names a different digest.
    #[error("the approval is for a different request")]
    DigestMismatch,
    /// The signature could not be read.
    #[error("the signature is malformed")]
    MalformedSignature,
    /// The signature was made in another namespace (a FlynnOS one, say).
    #[error("the signature was made for another purpose (namespace)")]
    WrongNamespace,
    /// The signing key is not in the P-256 security-key format. The format
    /// says nothing about where the private key lives: hardware backing is
    /// a property of how the key was made, and is not checked here.
    #[error("the signing key is not in the P-256 security-key format")]
    KeyTypeNotAllowed,
    /// The signature does not have the user-presence flag.
    #[error("the signature does not show user presence")]
    NoUserPresence,
    /// The key is not an allowed signer.
    #[error("the signing key is not an allowed signer")]
    UnknownSigner,
    /// The signature did not verify.
    #[error("the signature did not verify")]
    NotVerified,
    /// The verifier failed, timed out or answered with something
    /// unrecognised.
    #[error("the verifier is unavailable or misbehaved")]
    VerifierUnavailable,
    /// The verifier vouched for a different key than the signature's.
    #[error("the verified key is not the signature's key")]
    FingerprintMismatch,
    /// The port's rate limit is used up.
    #[error("the port's rate limit is used up")]
    RateLimited,
    /// The configured device is not present.
    #[error("the port's device is not present")]
    PortAbsent,
    /// This nonce was already used.
    #[error("the request was already used")]
    NonceReused,
    /// The nonce could not be recorded.
    #[error("the nonce store could not be written")]
    NonceStoreFailed,
    /// The audit record could not be written.
    #[error("the audit log could not be written")]
    AuditFailed,
    /// The port could not be opened, or after the open the device, its
    /// by-id link or a listen-only port no longer matched what was checked
    /// (the approval is spent; nothing was written).
    #[error("the port could not be opened")]
    OpenFailed,
    /// The write failed or timed out (the approval is spent; some bytes
    /// may have gone).
    #[error("the write failed")]
    WriteFailed,
}

impl Refusal {
    /// A stable snake_case code for logs and for the agent.
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::UnknownPort => "unknown_port",
            Refusal::ListenOnly => "listen_only",
            Refusal::DeviceMismatch => "device_mismatch",
            Refusal::ListenOnlyUnresolved => "listen_only_unresolved",
            Refusal::SettingsNotAllowed => "settings_not_allowed",
            Refusal::TooLarge => "too_large",
            Refusal::WrongNode => "wrong_node",
            Refusal::ClockWentBackwards => "clock_went_backwards",
            Refusal::Expired => "expired",
            Refusal::ExpiryTooFar => "expiry_too_far",
            Refusal::DigestMismatch => "digest_mismatch",
            Refusal::MalformedSignature => "malformed_signature",
            Refusal::WrongNamespace => "wrong_namespace",
            Refusal::KeyTypeNotAllowed => "key_type_not_allowed",
            Refusal::NoUserPresence => "no_user_presence",
            Refusal::UnknownSigner => "unknown_signer",
            Refusal::NotVerified => "not_verified",
            Refusal::VerifierUnavailable => "verifier_unavailable",
            Refusal::FingerprintMismatch => "fingerprint_mismatch",
            Refusal::RateLimited => "rate_limited",
            Refusal::PortAbsent => "port_absent",
            Refusal::NonceReused => "nonce_reused",
            Refusal::NonceStoreFailed => "nonce_store_failed",
            Refusal::AuditFailed => "audit_failed",
            Refusal::OpenFailed => "open_failed",
            Refusal::WriteFailed => "write_failed",
        }
    }

    /// Whether the owner's approval may have been spent: from the attempt to
    /// write the nonce on, it must be treated as used.
    pub fn approval_spent(&self) -> bool {
        matches!(
            self,
            Refusal::NonceStoreFailed | Refusal::OpenFailed | Refusal::WriteFailed
        )
    }
}

/// A refused send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("serial send refused: {refusal}")]
pub struct Refused {
    /// Why.
    pub refusal: Refusal,
    /// Whether the refusal reached the audit log.
    pub audited: bool,
}

/// The bytes one read returned, stamped by the injected clock when the read
/// returned (like the serial tap's `Chunk`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyChunk {
    /// When the read returned.
    pub received_at: UtcNanos,
    /// The bytes. Outside data; never decoded here.
    pub bytes: Vec<u8>,
}

/// How the reply window ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyEnd {
    /// The window ran out.
    WindowClosed,
    /// The byte cap was reached; more may have followed.
    ByteCapReached,
    /// The line hung up.
    HangUp,
    /// A read failed otherwise.
    ReadError,
}

/// What came back after a send. Outside data, never interpreted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The chunks, in order.
    pub chunks: Vec<ReplyChunk>,
    /// How the window ended.
    pub ended: ReplyEnd,
}

impl Reply {
    /// Every reply byte, in order.
    pub fn bytes(&self) -> Vec<u8> {
        self.chunks
            .iter()
            .flat_map(|c| c.bytes.iter().copied())
            .collect()
    }

    /// The reply as outside text, for the agent (fenced by `WorldText`).
    pub fn text(&self) -> WorldText {
        WorldText::from_bytes_lossy(&self.bytes(), WorldText::HARD_MAX_BYTES)
    }
}

/// A completed send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    /// The digest that was approved and sent.
    pub digest: RequestDigest,
    /// Who approved it.
    pub approver: Verified,
    /// What came back.
    pub reply: Reply,
}

/// Sends one owner-approved message at a time. See `docs/serial-send.md`
/// for every check and its order.
pub struct ApprovedSender<V: Verifier, C: Clock> {
    config: SendConfig,
    verifier: V,
    clock: C,
    nonces: NonceStore,
    audit: AuditLog,
    sends: HashMap<PortName, VecDeque<i64>>,
    floor: Option<UtcNanos>,
    /// Runs right after the port is opened, so tests can change the
    /// filesystem inside the window the re-checks after the open guard.
    #[cfg(test)]
    pub(crate) after_open: Option<Box<dyn Fn()>>,
}

impl<V: Verifier, C: Clock> std::fmt::Debug for ApprovedSender<V, C> {
    /// Names no path: the config's `Debug` leaves device paths out.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovedSender")
            .field("config", &self.config)
            .field("nonces_used", &self.nonces.len())
            .field("floor", &self.floor)
            .finish_non_exhaustive()
    }
}

/// A port that passed every check and may be opened for this one send.
/// Only `check` makes one, and only for a `send_with_approval` port.
struct Cleared {
    policy: SendPolicy,
    /// The kernel's name for the device, all links followed.
    device: PathBuf,
    /// Its device number when checked.
    rdev: u64,
    approver: Verified,
}

/// What a path names, links followed: its identity and, for a character
/// device, its device number.
struct Node {
    dev: u64,
    ino: u64,
    rdev: Option<u64>,
}

impl Node {
    /// What `path` names now, links followed; `None` if nothing.
    fn of(path: &Path) -> Option<Self> {
        let m = fs::metadata(path).ok()?;
        Some(Self {
            dev: m.dev(),
            ino: m.ino(),
            rdev: m.file_type().is_char_device().then(|| m.rdev()),
        })
    }

    /// Whether two paths reach the same device: the same character device
    /// number under any name, or the very same file.
    fn same_device(&self, other: &Node) -> bool {
        (self.rdev.is_some() && self.rdev == other.rdev)
            || (self.dev, self.ino) == (other.dev, other.ino)
    }
}

impl<V: Verifier, C: Clock> ApprovedSender<V, C> {
    /// Builds a sender from the bench's config, a verifier, a clock, the
    /// opened nonce store and the opened audit log.
    ///
    /// Refuses ([`NonceStoreError::BehindAuditLog`]) if the audit log
    /// records a nonce as spent, within the longest approval lifetime of
    /// its latest such record, that the store does not list: the store was
    /// reset or rolled back. A record dated beyond the clock's now plus
    /// that lifetime must also be listed, but moves neither the window nor
    /// the floor. The clock's floor is the later of the store's latest time
    /// and the log's latest spent-class record not dated beyond that.
    pub fn new(
        config: SendConfig,
        verifier: V,
        clock: C,
        nonces: NonceStore,
        audit: AuditLog,
    ) -> Result<Self, NonceStoreError> {
        let now = clock.now().as_unix_nanos();
        nonces.check_against(audit.history(), now)?;
        let floor = match (nonces.latest(), audit.history().anchor(now)) {
            (Some(s), Some(a)) => Some(UtcNanos::from_unix_nanos(s.as_unix_nanos().max(a))),
            (Some(s), None) => Some(s),
            (None, a) => a.map(UtcNanos::from_unix_nanos),
        };
        Ok(Self {
            config,
            verifier,
            clock,
            nonces,
            audit,
            sends: HashMap::new(),
            floor,
            #[cfg(test)]
            after_open: None,
        })
    }

    /// The config.
    pub fn config(&self) -> &SendConfig {
        &self.config
    }

    #[cfg(test)]
    pub(crate) fn verifier_for_tests(&self) -> &V {
        &self.verifier
    }

    /// Checks `request` and `approval` and, only if every check passes,
    /// sends the request's bytes once and reads the reply. Every outcome is
    /// written to the audit log.
    pub fn send(&mut self, request: SendRequest, approval: &Approval) -> Result<Sent, Refused> {
        let now = self.clock.now();
        let digest = request.digest();
        let cleared = match self.check(&request, approval, now, &digest) {
            Ok(c) => c,
            Err((refusal, approver)) => {
                return Err(self.refuse(&request, &digest, now, refusal, approver))
            }
        };
        // The intent goes into the audit log first, flushed, so no nonce is
        // ever spent and no port opened without a record that says why. A
        // failure here spends nothing.
        let mut sending = AuditRecord::new(
            AuditEvent::Sending,
            now.as_unix_nanos(),
            request.port().as_str(),
            digest.to_hex(),
        );
        sending.nonce = Some(request.nonce().to_hex());
        sending.approver = Some(cleared.approver.fingerprint.clone());
        sending.principal = Some(cleared.approver.principal.to_string());
        sending.settings = Some(request.settings().summary());
        sending.purpose = Some(request.purpose().to_owned());
        sending.bytes_hex = Some(hex::encode(request.bytes()));
        sending.device_rdev = Some(cleared.rdev);
        if self.audit.append(&sending).is_err() {
            return Err(Refused {
                refusal: Refusal::AuditFailed,
                audited: false,
            });
        }
        // From here the approval is spent.
        match self.nonces.spend(&request.nonce(), now) {
            Ok(()) => {}
            Err(SpendError::Reused) => {
                return Err(self.refuse(
                    &request,
                    &digest,
                    now,
                    Refusal::NonceReused,
                    Some(cleared.approver),
                ))
            }
            Err(SpendError::Store(_)) => {
                return Err(self.refuse(
                    &request,
                    &digest,
                    now,
                    Refusal::NonceStoreFailed,
                    Some(cleared.approver),
                ))
            }
        }
        self.floor = Some(now);
        self.sends
            .entry(request.port().clone())
            .or_default()
            .push_back(now.as_unix_nanos());

        match self.transmit(&request, &cleared) {
            Ok(reply) => {
                let mut sent = AuditRecord::new(
                    AuditEvent::Sent,
                    self.clock.now().as_unix_nanos(),
                    request.port().as_str(),
                    digest.to_hex(),
                );
                sent.nonce = Some(request.nonce().to_hex());
                sent.approver = Some(cleared.approver.fingerprint.clone());
                sent.reply_hex = Some(hex::encode(&reply.bytes()));
                sent.reply_truncated = Some(reply.ended == ReplyEnd::ByteCapReached);
                // The bytes have gone; a failed audit write cannot undo
                // that, so the send is still reported.
                let _ = self.audit.append(&sent);
                Ok(Sent {
                    digest,
                    approver: cleared.approver,
                    reply,
                })
            }
            Err(refusal) => {
                let mut failed = AuditRecord::new(
                    AuditEvent::SendFailed,
                    self.clock.now().as_unix_nanos(),
                    request.port().as_str(),
                    digest.to_hex(),
                );
                failed.nonce = Some(request.nonce().to_hex());
                failed.code = Some(refusal.code());
                failed.approver = Some(cleared.approver.fingerprint.clone());
                let audited = self.audit.append(&failed).is_ok();
                Err(Refused { refusal, audited })
            }
        }
    }

    fn refuse(
        &mut self,
        request: &SendRequest,
        digest: &RequestDigest,
        now: UtcNanos,
        refusal: Refusal,
        approver: Option<Verified>,
    ) -> Refused {
        let mut rec = AuditRecord::new(
            AuditEvent::Refused,
            now.as_unix_nanos(),
            request.port().as_str(),
            digest.to_hex(),
        );
        rec.code = Some(refusal.code());
        if let Some(v) = approver {
            rec.approver = Some(v.fingerprint);
            rec.principal = Some(v.principal.to_string());
        }
        let audited = self.audit.append(&rec).is_ok();
        Refused { refusal, audited }
    }

    /// Every check before the audit intent (see the docs). Changes nothing.
    fn check(
        &mut self,
        request: &SendRequest,
        approval: &Approval,
        now: UtcNanos,
        digest: &RequestDigest,
    ) -> Result<Cleared, (Refusal, Option<Verified>)> {
        let no = |r| Err((r, None));
        let Some(policy) = self.config.port(request.port()) else {
            return no(Refusal::UnknownPort);
        };
        // A sendable port must be declared free of energy (the config
        // already refuses one that is not; checked again here).
        if policy.mode != PortMode::SendWithApproval
            || policy.role.is_solar()
            || policy.energy != Some(PortEnergy::NoneDeclared)
        {
            return no(Refusal::ListenOnly);
        }
        // The owner approved a device path, not just a name: a config that
        // now points the name somewhere else is refused.
        if policy.path.as_os_str().as_encoded_bytes() != request.device().as_bytes() {
            return no(Refusal::DeviceMismatch);
        }
        if !policy.settings.contains(&request.settings()) {
            return no(Refusal::SettingsNotAllowed);
        }
        if request.bytes().len() > policy.max_message_bytes {
            return no(Refusal::TooLarge);
        }
        if request.node() != self.config.node {
            return no(Refusal::WrongNode);
        }
        let now_ns = now.as_unix_nanos();
        let floor = self
            .floor
            .map_or(CLOCK_FLOOR_UNIX_NANOS, |f| f.as_unix_nanos())
            .max(CLOCK_FLOOR_UNIX_NANOS);
        if now_ns < floor {
            return no(Refusal::ClockWentBackwards);
        }
        let expires = request.expires_at().as_unix_nanos();
        if expires <= now_ns {
            return no(Refusal::Expired);
        }
        let lifetime = i64::try_from(policy.max_approval_lifetime.as_nanos()).unwrap_or(i64::MAX);
        // Checked: a difference that does not fit is refused, never wrapped.
        match expires.checked_sub(now_ns) {
            Some(left) if left <= lifetime => {}
            _ => return no(Refusal::ExpiryTooFar),
        }
        if approval.digest() != *digest {
            return no(Refusal::DigestMismatch);
        }
        let Ok(info) = sshsig::inspect(approval.signature()) else {
            return no(Refusal::MalformedSignature);
        };
        if info.namespace != NAMESPACE {
            return no(Refusal::WrongNamespace);
        }
        if info.key_type != REQUIRED_KEY_TYPE {
            return no(Refusal::KeyTypeNotAllowed);
        }
        if info.sk_flags.unwrap_or(0) & FLAG_USER_PRESENCE == 0 {
            return no(Refusal::NoUserPresence);
        }
        let verified =
            match self
                .verifier
                .verify(NAMESPACE, &digest.statement(), approval.signature())
            {
                Ok(v) => v,
                Err(e) => {
                    return no(match e {
                        VerifyError::UnknownSigner => Refusal::UnknownSigner,
                        VerifyError::NotVerified => Refusal::NotVerified,
                        VerifyError::FingerprintMismatch => Refusal::FingerprintMismatch,
                        VerifyError::Malformed => Refusal::MalformedSignature,
                        _ => Refusal::VerifierUnavailable,
                    })
                }
            };
        if verified.fingerprint != info.fingerprint {
            return no(Refusal::FingerprintMismatch);
        }
        let v = Some(verified.clone());
        // A used nonce is refused here, before the intent is written, so a
        // replay leaves only a `refused` record.
        if self.nonces.is_used(&request.nonce()) {
            return Err((Refusal::NonceReused, v));
        }
        // Rate limit, from the injected clock.
        if let Some(times) = self.sends.get_mut(request.port()) {
            while times
                .front()
                .is_some_and(|&t| now_ns.saturating_sub(t) >= HOUR_NANOS)
            {
                times.pop_front();
            }
            let min = i64::try_from(policy.min_interval.as_nanos()).unwrap_or(i64::MAX);
            let too_soon = times
                .back()
                .is_some_and(|&t| now_ns.saturating_sub(t) < min);
            if too_soon || times.len() >= policy.max_per_hour as usize {
                return Err((Refusal::RateLimited, v));
            }
        }
        // Every listen-only port must resolve to a character device right
        // now. One that does not (unplugged, a by-id link not yet made, or
        // a placeholder that is not a device) could be the very device the
        // sendable path reaches, so nothing is sent.
        let Some(listen_only) = self.listen_only_devices() else {
            return Err((Refusal::ListenOnlyUnresolved, v));
        };
        // The device must be there and be a character device, and must not
        // be any listen-only port's device under another name, link or
        // device node: compared by device number, not by path.
        let Ok(device) = fs::canonicalize(&policy.path) else {
            return Err((Refusal::PortAbsent, v));
        };
        let Some(target) = Node::of(&device) else {
            return Err((Refusal::PortAbsent, v));
        };
        let Some(rdev) = target.rdev else {
            return Err((Refusal::PortAbsent, v));
        };
        if listen_only.iter().any(|n| n.same_device(&target)) {
            return Err((Refusal::ListenOnly, v));
        }
        Ok(Cleared {
            policy: policy.clone(),
            device,
            rdev,
            approver: verified,
        })
    }

    /// Every listen-only port's node, or `None` if any does not resolve to
    /// a character device.
    fn listen_only_devices(&self) -> Option<Vec<Node>> {
        self.config
            .ports()
            .iter()
            .filter(|p| p.mode == PortMode::ListenOnly || p.role.is_solar())
            .map(|p| Node::of(&p.path).filter(|n| n.rdev.is_some()))
            .collect()
    }

    /// Opens the cleared port, writes the request's bytes once, reads the
    /// reply. The only write in the crate.
    fn transmit(&self, request: &SendRequest, cleared: &Cleared) -> Result<Reply, Refusal> {
        let mut port =
            Port::open(&cleared.device, &request.settings()).map_err(|_| Refusal::OpenFailed)?;
        #[cfg(test)]
        if let Some(hook) = &self.after_open {
            hook();
        }
        // After the open, before any byte, everything the checks resolved
        // is resolved again: the audit and nonce writes in between take
        // time, and an adapter can drop off and another enumerate onto the
        // same number in that window.
        // `Port::open` resolves the path again and checks the node it
        // opened is the node it looked at. (a) It must be the device checked
        // above, with the same device number.
        let opened = Node::of(Path::new(port.device()));
        let same = Path::new(port.device()) == cleared.device
            && opened.as_ref().and_then(|n| n.rdev) == Some(cleared.rdev);
        let Some(opened) = opened.filter(|_| same) else {
            return Err(Refusal::OpenFailed);
        };
        // (b) No listen-only port may now be that device, and each must
        // still resolve to a device.
        match self.listen_only_devices() {
            Some(nodes) if !nodes.iter().any(|n| n.same_device(&opened)) => {}
            _ => return Err(Refusal::OpenFailed),
        }
        // (c) The approved by-id path must still lead to the same device.
        if fs::canonicalize(&cleared.policy.path).ok().as_deref() != Some(cleared.device.as_path())
        {
            return Err(Refusal::OpenFailed);
        }
        port.set_write_timeout(cleared.policy.write_timeout);
        // Byte-exact: the bytes written are the request's own. The request
        // is owned by this send and cannot change after its digest was
        // checked against the approval.
        port.write_all(request.bytes())
            .map_err(|_| Refusal::WriteFailed)?;
        Ok(self.read_reply(&mut port, &cleared.policy))
    }

    fn read_reply(&self, port: &mut Port, policy: &SendPolicy) -> Reply {
        // A monotonic deadline for the window; chunk times from the Clock.
        let started = Instant::now();
        let mut chunks = Vec::new();
        let mut total = 0usize;
        let mut buf = [0u8; 256];
        let ended = loop {
            if total >= policy.reply_max_bytes {
                break ReplyEnd::ByteCapReached;
            }
            let left = policy.reply_window.saturating_sub(started.elapsed());
            if left == Duration::ZERO {
                break ReplyEnd::WindowClosed;
            }
            let room = (policy.reply_max_bytes - total).min(buf.len());
            match port.read(&mut buf[..room], left) {
                Ok(0) => break ReplyEnd::WindowClosed,
                Ok(n) => {
                    total += n;
                    chunks.push(ReplyChunk {
                        received_at: self.clock.now(),
                        bytes: buf[..n].to_vec(),
                    });
                }
                Err(e) if e.kind() == HANG_UP_KIND => break ReplyEnd::HangUp,
                Err(_) => break ReplyEnd::ReadError,
            }
        };
        Reply { chunks, ended }
    }
}
