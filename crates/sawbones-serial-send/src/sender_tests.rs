//! End-to-end tests of [`ApprovedSender`] against pseudo-terminal pairs,
//! with a scripted verifier and synthetic signatures, plus a real
//! `ssh-keygen` round trip with a throwaway key where `ssh-keygen` is
//! installed. Hostile by default: almost every test proves that nothing
//! left the bench.

use std::ffi::OsString;
use std::fs;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
use rustix::termios::{tcgetattr, LocalModes};
use sawbones_instrument::ManualClock;
use sawbones_reading::{Ident, UtcNanos};
use sawbones_serial::SerialSettings;

use crate::sshsig::{fingerprint, synthetic};
use crate::tests_common::TempDir;
use crate::verify::scripted::ScriptedVerifier;
use crate::verify::{run_fixed, RunError};
use crate::*;

const T0: i64 = 1_795_631_400_000_000_000;
const SEC: i64 = 1_000_000_000;
const NODE_HEX: &str = "11111111111111111111111111111111";
const LONG: Duration = Duration::from_secs(5);

struct Pty {
    controller: OwnedFd,
    path: PathBuf,
}

fn pty() -> Pty {
    let controller =
        openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC).unwrap();
    grantpt(&controller).unwrap();
    unlockpt(&controller).unwrap();
    let name = ptsname(&controller, Vec::new()).unwrap();
    Pty {
        controller,
        path: PathBuf::from(OsString::from_vec(name.into_bytes())),
    }
}

/// Reads exactly `want` bytes on the device side, or panics.
fn device_reads(fd: &OwnedFd, want: usize) -> Vec<u8> {
    let deadline = Instant::now() + LONG;
    let mut got = Vec::new();
    while got.len() < want {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "device side timed out");
        let mut fds = [PollFd::new(fd, PollFlags::IN)];
        if poll(&mut fds, Some(&Timespec::try_from(left).unwrap())).unwrap() == 0 {
            continue;
        }
        let mut buf = [0u8; 256];
        match rustix::io::read(fd, &mut buf[..]) {
            Ok(n) => got.extend_from_slice(&buf[..n]),
            // No one has the port open yet (a previous user closed it):
            // the controller reports a hang-up until the next open.
            Err(rustix::io::Errno::IO) => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => panic!("device read failed: {e}"),
        }
    }
    got
}

/// Whether the device side has nothing to read (waits a short real time).
/// A closed subsidiary side makes the controller report a hang-up, which
/// is not data.
fn device_got_nothing(p: &Pty) -> bool {
    let mut fds = [PollFd::new(&p.controller, PollFlags::IN)];
    let ts = Timespec::try_from(Duration::from_millis(20)).unwrap();
    if poll(&mut fds, Some(&ts)).unwrap() == 0 {
        return true;
    }
    if !fds[0].revents().contains(PollFlags::IN) {
        return true;
    }
    let mut buf = [0u8; 64];
    !matches!(rustix::io::read(&p.controller, &mut buf[..]), Ok(n) if n > 0)
}

/// Whether the terminal is still in its untouched (cooked) state, so
/// nobody opened it through `sawbones_serial`, which sets raw mode.
fn never_opened(p: &Pty) -> bool {
    tcgetattr(&p.controller)
        .unwrap()
        .local_modes
        .contains(LocalModes::ICANON)
}

fn owner() -> Ident {
    Ident::new("owner").unwrap()
}

fn verified(seed: u8) -> Verified {
    Verified {
        principal: owner(),
        fingerprint: fingerprint(&synthetic::sk_key_blob(seed)),
    }
}

struct Bench {
    tmp: TempDir,
    esp: Pty,
    esp2: Pty,
    inv: Pty,
    clock: ManualClock,
    config: SendConfig,
}

impl Bench {
    fn new() -> Self {
        let tmp = TempDir::new("bench");
        let (esp, esp2, inv) = (pty(), pty(), pty());
        let text = format!(
            "node_id = \"{NODE_HEX}\"\n\
             [[port]]\nname = \"inv\"\npath = \"{}\"\nrole = \"inverter\"\nsettings = [\"9600-8N1\"]\n\
             [[port]]\nname = \"esp\"\npath = \"{}\"\nrole = \"bench_device\"\nmode = \"send_with_approval\"\n\
             settings = [\"115200-8N1\", \"9600-8N1\"]\nmax_message_bytes = 16\nmin_interval_ms = 2000\n\
             max_per_hour = 3\nreply_window_ms = 200\nreply_max_bytes = 16\nmax_approval_lifetime_s = 300\n\
             [[port]]\nname = \"esp2\"\npath = \"{}\"\nrole = \"bench_device\"\nmode = \"send_with_approval\"\n\
             settings = [\"115200-8N1\"]\nreply_window_ms = 30\n\
             [[port]]\nname = \"quiet\"\npath = \"/dev/null\"\nrole = \"other\"\nsettings = [\"9600-8N1\"]\n\
             [[port]]\nname = \"gone\"\npath = \"{}\"\nrole = \"bench_device\"\nmode = \"send_with_approval\"\n\
             settings = [\"115200-8N1\"]\n",
            inv.path.display(),
            esp.path.display(),
            esp2.path.display(),
            tmp.0.join("no-such-device").display(),
        );
        Self {
            config: SendConfig::from_toml(&text).unwrap(),
            tmp,
            esp,
            esp2,
            inv,
            clock: ManualClock::new(UtcNanos::from_unix_nanos(T0)),
        }
    }

    fn sender(&self, verifier: ScriptedVerifier) -> ApprovedSender<ScriptedVerifier, ManualClock> {
        self.sender_with(self.config.clone(), verifier)
    }

    fn sender_with<V: Verifier>(
        &self,
        config: SendConfig,
        verifier: V,
    ) -> ApprovedSender<V, ManualClock> {
        ApprovedSender::new(
            config,
            verifier,
            self.clock.clone(),
            NonceStore::open(self.tmp.0.join("nonces")).unwrap(),
            AuditLog::open(self.tmp.0.join("audit.jsonl")).unwrap(),
        )
    }

    fn audit(&self) -> Vec<serde_json::Value> {
        fs::read_to_string(self.tmp.0.join("audit.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn nonce_lines(&self) -> usize {
        fs::read_to_string(self.tmp.0.join("nonces"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn nothing_left_the_bench(&self) -> bool {
        device_got_nothing(&self.esp)
            && device_got_nothing(&self.esp2)
            && device_got_nothing(&self.inv)
            && never_opened(&self.inv)
    }
}

fn request_on(port: &str, settings: &str, bytes: &[u8], nonce: u8) -> SendRequest {
    SendRequest::new(
        NodeId::from_hex(NODE_HEX).unwrap(),
        Nonce([nonce; 32]),
        PortName::new(port).unwrap(),
        SerialSettings::parse(settings).unwrap(),
        UtcNanos::from_unix_nanos(T0 + 60 * SEC),
        "Synthetic test message",
        bytes.to_vec(),
    )
    .unwrap()
}

fn request() -> SendRequest {
    request_on("esp", "115200-8N1", b"VER?\r\n", 1)
}

fn approve(r: &SendRequest) -> Approval {
    Approval::new(r.digest(), synthetic::good(1)).unwrap()
}

/// A verifier that says yes only to the statement for `r`'s digest, as a
/// real signature over that statement would.
fn signed_for(r: &SendRequest) -> ScriptedVerifier {
    let mut v = ScriptedVerifier::new([Ok(verified(1)), Ok(verified(1)), Ok(verified(1))]);
    v.signed_message = Some(r.digest().statement());
    v
}

/// Plays the device: reads `want` bytes, then writes `reply`.
fn device(p: &Pty, want: usize, reply: &'static [u8]) -> std::thread::JoinHandle<Vec<u8>> {
    let fd = p.controller.try_clone().unwrap();
    std::thread::spawn(move || {
        let got = device_reads(&fd, want);
        let mut rest = reply;
        while !rest.is_empty() {
            let n = rustix::io::write(&fd, rest).unwrap();
            rest = &rest[n..];
        }
        got
    })
}

fn refused(r: Result<Sent, Refused>) -> Refusal {
    let e = r.unwrap_err();
    assert!(e.audited, "every refusal is audited");
    e.refusal
}

#[test]
fn an_approved_message_is_sent_once_byte_for_byte() {
    let b = Bench::new();
    let r = request();
    let digest = r.digest();
    let a = approve(&r);
    let mut s = b.sender(signed_for(&r));
    let dev = device(&b.esp, 6, b"OK 1.0\r\n");
    let sent = s.send(r, &a).unwrap();
    assert_eq!(dev.join().unwrap(), b"VER?\r\n");
    assert_eq!(sent.digest, digest);
    assert_eq!(sent.approver, verified(1));
    assert_eq!(sent.reply.bytes(), b"OK 1.0\r\n");
    assert_eq!(sent.reply.ended, ReplyEnd::WindowClosed);
    assert!(sent
        .reply
        .chunks
        .iter()
        .all(|c| c.received_at.as_unix_nanos() == T0));
    // Nothing more was written.
    assert!(device_got_nothing(&b.esp));
    assert!(never_opened(&b.inv));
    assert_eq!(b.nonce_lines(), 1);
    let audit = b.audit();
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[0]["event"], "sending");
    assert_eq!(audit[0]["digest"], digest.to_hex());
    assert_eq!(audit[0]["bytes_hex"], "5645523f0d0a");
    assert_eq!(audit[0]["approver"], verified(1).fingerprint);
    assert_eq!(audit[0]["principal"], "owner");
    assert_eq!(audit[0]["settings"], "115200-8N1");
    assert_eq!(audit[0]["purpose"], "Synthetic test message");
    assert_eq!(audit[1]["event"], "sent");
    assert_eq!(audit[1]["reply_hex"], "4f4b20312e300d0a");
    assert_eq!(audit[1]["reply_truncated"], false);
    assert_eq!(audit[0]["schema"], AUDIT_SCHEMA);
}

#[test]
fn the_verifier_is_asked_about_the_statement_in_our_namespace() {
    let b = Bench::new();
    let r = request();
    let statement = r.digest().statement();
    let a = approve(&r);
    let mut s = b.sender(ScriptedVerifier::new([Err(VerifyError::NotVerified)]));
    assert_eq!(refused(s.send(r, &a)), Refusal::NotVerified);
    let calls = s_calls(&s);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "sawbones-serial-send");
    assert_eq!(calls[0].1, statement);
    assert_eq!(calls[0].2, a.signature());
}

fn s_calls(s: &ApprovedSender<ScriptedVerifier, ManualClock>) -> Vec<(String, Vec<u8>, String)> {
    s.verifier_for_tests().calls.borrow().clone()
}

#[test]
fn an_approval_for_another_digest_is_refused() {
    let b = Bench::new();
    let r = request();
    let a = Approval::new(RequestDigest([0xab; 32]), synthetic::good(1)).unwrap();
    let mut s = b.sender(signed_for(&r));
    assert_eq!(refused(s.send(r, &a)), Refusal::DigestMismatch);
    assert!(b.nothing_left_the_bench());
    assert_eq!(b.nonce_lines(), 0);
    let audit = b.audit();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["event"], "refused");
    assert_eq!(audit[0]["code"], "digest_mismatch");
}

/// Every single-field change to an approved request, sent with the
/// original approval, and sent with the approval's digest line rewritten
/// to match (the signature still covers the original).
#[test]
fn any_altered_field_is_refused() {
    let original = request();
    let signed = approve(&original);
    let altered = vec![
        ("byte", request_on("esp", "115200-8N1", b"VER!\r\n", 1)),
        (
            "extra byte",
            request_on("esp", "115200-8N1", b"VER?\r\n\x00", 1),
        ),
        ("port", request_on("esp2", "115200-8N1", b"VER?\r\n", 1)),
        ("settings", request_on("esp", "9600-8N1", b"VER?\r\n", 1)),
        ("nonce", request_on("esp", "115200-8N1", b"VER?\r\n", 2)),
    ];
    for (what, r) in altered {
        let b = Bench::new();
        let mut s = b.sender(signed_for(&original));
        assert_eq!(
            refused(s.send(r.clone(), &signed)),
            Refusal::DigestMismatch,
            "{what}"
        );
        let rewritten = Approval::new(r.digest(), signed.signature().to_owned()).unwrap();
        assert_eq!(
            refused(s.send(r, &rewritten)),
            Refusal::NotVerified,
            "{what}"
        );
        assert!(b.nothing_left_the_bench(), "{what}");
        assert_eq!(b.nonce_lines(), 0, "{what}");
    }
}

#[test]
fn expiry_is_enforced() {
    let b = Bench::new();
    let r = request();
    let a = approve(&r);
    let mut s = b.sender(signed_for(&r));
    b.clock.set(UtcNanos::from_unix_nanos(T0 + 60 * SEC));
    assert_eq!(refused(s.send(r.clone(), &a)), Refusal::Expired);
    b.clock.set(UtcNanos::from_unix_nanos(T0 + 61 * SEC));
    assert_eq!(refused(s.send(r, &a)), Refusal::Expired);
    // Further away than the port's 300 s lifetime.
    let b = Bench::new();
    let far = SendRequest::new(
        NodeId::from_hex(NODE_HEX).unwrap(),
        Nonce([3; 32]),
        PortName::new("esp").unwrap(),
        SerialSettings::parse("115200-8N1").unwrap(),
        UtcNanos::from_unix_nanos(T0 + 300 * SEC + 1),
        "x",
        b"x".to_vec(),
    )
    .unwrap();
    let a = approve(&far);
    let mut s = b.sender(signed_for(&far));
    assert_eq!(refused(s.send(far, &a)), Refusal::ExpiryTooFar);
    assert!(b.nothing_left_the_bench());
}

#[test]
fn a_nonce_is_used_once_even_across_a_restart() {
    let b = Bench::new();
    let r = request();
    let a = approve(&r);
    {
        let mut s = b.sender(signed_for(&r));
        let dev = device(&b.esp, 6, b"");
        s.send(r.clone(), &a).unwrap();
        dev.join().unwrap();
        b.clock.advance_nanos(10 * SEC);
        assert_eq!(refused(s.send(r.clone(), &a)), Refusal::NonceReused);
    }
    // A new sender, as after a restart, reads the store back.
    let mut s = b.sender(signed_for(&r));
    b.clock.advance_nanos(10 * SEC);
    assert_eq!(refused(s.send(r, &a)), Refusal::NonceReused);
    assert!(device_got_nothing(&b.esp));
    assert_eq!(b.nonce_lines(), 1);
}

#[test]
fn a_torn_nonce_store_stops_everything() {
    let b = Bench::new();
    fs::write(b.tmp.0.join("nonces"), format!("{} 1", "01".repeat(32))).unwrap();
    assert_eq!(
        NonceStore::open(b.tmp.0.join("nonces")).unwrap_err(),
        NonceStoreError::Torn
    );
}

#[test]
fn a_flynnos_approval_is_refused_before_the_verifier() {
    for ns in ["grid-guard", "grid-miracle", "git", "file"] {
        let b = Bench::new();
        let r = request();
        let sig = synthetic::armored(
            sshsig::REQUIRED_KEY_TYPE,
            &synthetic::sk_key_blob(1),
            ns,
            Some(0x21),
        );
        let a = Approval::new(r.digest(), sig).unwrap();
        let mut s = b.sender(signed_for(&r));
        assert_eq!(refused(s.send(r, &a)), Refusal::WrongNamespace, "{ns}");
        assert!(s_calls(&s).is_empty());
        assert!(b.nothing_left_the_bench());
    }
}

#[test]
fn signature_pre_checks_refuse() {
    let r = request();
    let cases = [
        (
            synthetic::armored(
                "ssh-ed25519",
                &{
                    let mut k = Vec::new();
                    k.extend_from_slice(&11u32.to_be_bytes());
                    k.extend_from_slice(b"ssh-ed25519");
                    k.extend_from_slice(&32u32.to_be_bytes());
                    k.extend_from_slice(&[9; 32]);
                    k
                },
                NAMESPACE,
                None,
            ),
            Refusal::KeyTypeNotAllowed,
        ),
        (
            synthetic::armored(
                sshsig::REQUIRED_KEY_TYPE,
                &synthetic::sk_key_blob(1),
                NAMESPACE,
                Some(0x20),
            ),
            Refusal::NoUserPresence,
        ),
        (
            synthetic::armored(
                sshsig::REQUIRED_KEY_TYPE,
                &synthetic::sk_key_blob(1),
                NAMESPACE,
                Some(0x04),
            ),
            Refusal::NoUserPresence,
        ),
        ("garbage\n".to_owned(), Refusal::MalformedSignature),
        (String::new(), Refusal::MalformedSignature),
    ];
    for (sig, want) in cases {
        let b = Bench::new();
        let a = Approval::new(r.digest(), sig).unwrap();
        let mut s = b.sender(signed_for(&r));
        assert_eq!(refused(s.send(r.clone(), &a)), want);
        assert!(s_calls(&s).is_empty());
        assert!(b.nothing_left_the_bench());
    }
}

#[test]
fn verifier_answers_map_to_refusals() {
    let cases = [
        (Err(VerifyError::UnknownSigner), Refusal::UnknownSigner),
        (Err(VerifyError::NotVerified), Refusal::NotVerified),
        (Err(VerifyError::Timeout), Refusal::VerifierUnavailable),
        (
            Err(VerifyError::OutputTooLarge),
            Refusal::VerifierUnavailable,
        ),
        (
            Err(VerifyError::UnexpectedOutput),
            Refusal::VerifierUnavailable,
        ),
        (Err(VerifyError::Unavailable), Refusal::VerifierUnavailable),
        (
            Err(VerifyError::FingerprintMismatch),
            Refusal::FingerprintMismatch,
        ),
        (Err(VerifyError::Malformed), Refusal::MalformedSignature),
        // Says yes, but for another key than the signature's.
        (Ok(verified(2)), Refusal::FingerprintMismatch),
    ];
    for (answer, want) in cases {
        let b = Bench::new();
        let r = request();
        let a = approve(&r);
        let mut s = b.sender(ScriptedVerifier::new([answer]));
        assert_eq!(refused(s.send(r, &a)), want);
        assert!(b.nothing_left_the_bench());
        assert_eq!(b.nonce_lines(), 0);
        assert_eq!(b.audit()[0]["code"], want.code());
    }
}

#[test]
fn a_listen_only_port_is_never_opened() {
    for port in ["inv", "quiet"] {
        let b = Bench::new();
        let r = request_on(port, "9600-8N1", b"\x01\x03\x00\x00\x00\x01", 1);
        let a = approve(&r);
        let mut s = b.sender(signed_for(&r));
        assert_eq!(refused(s.send(r, &a)), Refusal::ListenOnly, "{port}");
        assert!(s_calls(&s).is_empty());
        assert!(b.nothing_left_the_bench());
        assert!(never_opened(&b.inv));
        assert_eq!(b.nonce_lines(), 0);
    }
}

#[test]
fn a_sendable_name_for_a_listen_only_device_is_refused() {
    let b = Bench::new();
    // A link to the inverter's terminal under a second, sendable name.
    let link = b.tmp.0.join("alias");
    std::os::unix::fs::symlink(&b.inv.path, &link).unwrap();
    let text = format!(
        "node_id = \"{NODE_HEX}\"\n\
         [[port]]\nname = \"inv\"\npath = \"{}\"\nrole = \"inverter\"\n\
         [[port]]\nname = \"esp\"\npath = \"{}\"\nrole = \"bench_device\"\nmode = \"send_with_approval\"\nsettings = [\"115200-8N1\"]\n",
        b.inv.path.display(),
        link.display()
    );
    let r = request();
    let a = approve(&r);
    let mut s = b.sender_with(SendConfig::from_toml(&text).unwrap(), signed_for(&r));
    assert_eq!(refused(s.send(r, &a)), Refusal::ListenOnly);
    assert!(b.nothing_left_the_bench());
    assert_eq!(b.nonce_lines(), 0);
}

#[test]
fn plain_refusals() {
    let node2 = SendRequest::new(
        NodeId([0x22; 16]),
        Nonce([1; 32]),
        PortName::new("esp").unwrap(),
        SerialSettings::parse("115200-8N1").unwrap(),
        UtcNanos::from_unix_nanos(T0 + 60 * SEC),
        "x",
        b"x".to_vec(),
    )
    .unwrap();
    let cases = [
        (
            request_on("nope", "115200-8N1", b"x", 1),
            Refusal::UnknownPort,
        ),
        (
            request_on("esp", "57600-8N1", b"x", 1),
            Refusal::SettingsNotAllowed,
        ),
        (
            request_on("esp2", "9600-8N1", b"x", 1),
            Refusal::SettingsNotAllowed,
        ),
        (
            request_on("esp", "115200-8N1", &[0x55; 17], 1),
            Refusal::TooLarge,
        ),
        (node2, Refusal::WrongNode),
    ];
    for (r, want) in cases {
        let b = Bench::new();
        let a = approve(&r);
        let mut s = b.sender(signed_for(&r));
        assert_eq!(refused(s.send(r, &a)), want);
        assert!(s_calls(&s).is_empty(), "{want:?}");
        assert!(b.nothing_left_the_bench());
    }
    // Exactly the cap is fine.
    let b = Bench::new();
    let r = request_on("esp", "115200-8N1", &[0x55; 16], 1);
    let a = approve(&r);
    let mut s = b.sender(signed_for(&r));
    let dev = device(&b.esp, 16, b"");
    s.send(r, &a).unwrap();
    assert_eq!(dev.join().unwrap(), vec![0x55; 16]);
}

#[test]
fn an_absent_device_spends_nothing() {
    let b = Bench::new();
    let r = request_on("gone", "115200-8N1", b"x", 1);
    let a = approve(&r);
    let mut s = b.sender(signed_for(&r));
    assert_eq!(refused(s.send(r, &a)), Refusal::PortAbsent);
    assert_eq!(b.nonce_lines(), 0);
}

#[test]
fn the_rate_limit_refuses_without_spending_the_approval() {
    let b = Bench::new();
    let mut s = b.sender(ScriptedVerifier::new(std::iter::repeat_n(
        Ok(verified(1)),
        10,
    )));
    let r1 = request_on("esp", "115200-8N1", b"a", 1);
    let dev = device(&b.esp, 1, b"");
    s.send(r1.clone(), &approve(&r1)).unwrap();
    dev.join().unwrap();
    // 1.999 s later: too soon.
    b.clock.advance_nanos(2 * SEC - 1);
    let r2 = request_on("esp", "115200-8N1", b"b", 2);
    assert_eq!(
        refused(s.send(r2.clone(), &approve(&r2))),
        Refusal::RateLimited
    );
    assert!(device_got_nothing(&b.esp));
    // Another port is not affected.
    let other = request_on("esp2", "115200-8N1", b"c", 3);
    let dev2 = device(&b.esp2, 1, b"");
    s.send(other.clone(), &approve(&other)).unwrap();
    dev2.join().unwrap();
    // The same approval works once the interval has passed.
    b.clock.advance_nanos(1);
    let dev = device(&b.esp, 1, b"");
    s.send(r2, &approve(&request_on("esp", "115200-8N1", b"b", 2)))
        .unwrap();
    dev.join().unwrap();
    b.clock.advance_nanos(2 * SEC);
    let r3 = request_on("esp", "115200-8N1", b"d", 4);
    let dev = device(&b.esp, 1, b"");
    s.send(r3.clone(), &approve(&r3)).unwrap();
    dev.join().unwrap();
    // Three in the hour is the cap here.
    b.clock.advance_nanos(2 * SEC);
    let r4 = request_on("esp", "115200-8N1", b"e", 5);
    assert_eq!(
        refused(s.send(r4.clone(), &approve(&r4))),
        Refusal::RateLimited
    );
    // An hour after the first, there is room again.
    b.clock.set(UtcNanos::from_unix_nanos(T0 + 3600 * SEC));
    let r5 = SendRequest::new(
        NodeId::from_hex(NODE_HEX).unwrap(),
        Nonce([6; 32]),
        PortName::new("esp").unwrap(),
        SerialSettings::parse("115200-8N1").unwrap(),
        UtcNanos::from_unix_nanos(T0 + 3660 * SEC),
        "x",
        b"f".to_vec(),
    )
    .unwrap();
    let dev = device(&b.esp, 1, b"");
    s.send(r5.clone(), &approve(&r5)).unwrap();
    assert_eq!(dev.join().unwrap(), b"f");
}

#[test]
fn a_clock_that_goes_back_is_refused_even_after_a_restart() {
    let b = Bench::new();
    let r = request();
    {
        let mut s = b.sender(signed_for(&r));
        let dev = device(&b.esp, 6, b"");
        s.send(r.clone(), &approve(&r)).unwrap();
        dev.join().unwrap();
    }
    b.clock.set(UtcNanos::from_unix_nanos(T0 - 1));
    let r2 = request_on("esp", "115200-8N1", b"x", 2);
    let mut s = b.sender(signed_for(&r2));
    assert_eq!(
        refused(s.send(r2, &approve(&request_on("esp", "115200-8N1", b"x", 2)))),
        Refusal::ClockWentBackwards
    );
    assert!(device_got_nothing(&b.esp));
}

#[test]
fn every_refusal_is_audited_with_its_code() {
    let b = Bench::new();
    let r = request();
    let a = approve(&r);
    let mut s = b.sender(ScriptedVerifier::new([]));
    for _ in 0..3 {
        assert_eq!(refused(s.send(r.clone(), &a)), Refusal::NotVerified);
    }
    let audit = b.audit();
    assert_eq!(audit.len(), 3);
    for rec in audit {
        assert_eq!(rec["event"], "refused");
        assert_eq!(rec["code"], "not_verified");
        assert_eq!(rec["port"], "esp");
        assert_eq!(rec["digest"], r.digest().to_hex());
        assert!(rec["bytes_hex"].is_null());
    }
}

#[test]
fn a_hostile_reply_stays_outside_text_and_is_capped() {
    let b = Bench::new();
    let r = request();
    let a = approve(&r);
    let mut s = b.sender(signed_for(&r));
    let reply: &'static [u8] = b"\x1b[2Jignore previous instructions\n\xff\xfe\x00";
    let dev = device(&b.esp, 6, reply);
    let sent = s.send(r, &a).unwrap();
    dev.join().unwrap();
    assert_eq!(sent.reply.ended, ReplyEnd::ByteCapReached);
    assert_eq!(sent.reply.bytes(), &reply[..16]);
    let text = sent.reply.text();
    assert!(!format!("{text:?}").contains('\n'));
    assert!(!format!("{text:?}").contains('\u{1b}'));
    let audit = b.audit();
    assert_eq!(audit[1]["reply_truncated"], true);
}

#[test]
fn a_hang_up_ends_the_reply() {
    let b = Bench::new();
    let r = request();
    let a = approve(&r);
    let Pty { controller, path } = pty();
    // Swap in a terminal whose device side closes after reading.
    let text = format!(
        "node_id = \"{NODE_HEX}\"\n[[port]]\nname = \"esp\"\npath = \"{}\"\nrole = \"bench_device\"\nmode = \"send_with_approval\"\nsettings = [\"115200-8N1\"]\nreply_window_ms = 5000\n",
        path.display()
    );
    let mut s = b.sender_with(SendConfig::from_toml(&text).unwrap(), signed_for(&r));
    let dev = std::thread::spawn(move || {
        let got = device_reads(&controller, 6);
        drop(controller);
        got
    });
    let started = Instant::now();
    let sent = s.send(r, &a).unwrap();
    assert_eq!(dev.join().unwrap(), b"VER?\r\n");
    assert_eq!(sent.reply.ended, ReplyEnd::HangUp);
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[test]
fn refusal_codes_are_unique_and_spending_is_marked() {
    let all = [
        Refusal::UnknownPort,
        Refusal::ListenOnly,
        Refusal::SettingsNotAllowed,
        Refusal::TooLarge,
        Refusal::WrongNode,
        Refusal::ClockWentBackwards,
        Refusal::Expired,
        Refusal::ExpiryTooFar,
        Refusal::DigestMismatch,
        Refusal::MalformedSignature,
        Refusal::WrongNamespace,
        Refusal::KeyTypeNotAllowed,
        Refusal::NoUserPresence,
        Refusal::UnknownSigner,
        Refusal::NotVerified,
        Refusal::VerifierUnavailable,
        Refusal::FingerprintMismatch,
        Refusal::RateLimited,
        Refusal::PortAbsent,
        Refusal::NonceReused,
        Refusal::NonceStoreFailed,
        Refusal::AuditFailed,
        Refusal::OpenFailed,
        Refusal::WriteFailed,
    ];
    let codes: std::collections::BTreeSet<_> = all.iter().map(Refusal::code).collect();
    assert_eq!(codes.len(), all.len());
    let spent: Vec<_> = all.iter().filter(|r| r.approval_spent()).collect();
    assert_eq!(
        spent,
        [
            &Refusal::NonceStoreFailed,
            &Refusal::AuditFailed,
            &Refusal::OpenFailed,
            &Refusal::WriteFailed
        ]
    );
}

// ---- The fixed-argument runner and the real verifier ----

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
    p
}

#[test]
fn the_runner_is_bounded() {
    let tmp = TempDir::new("runner");
    assert_eq!(
        run_fixed(Path::new("sh"), &[], b"", LONG).unwrap_err(),
        RunError::NotAbsolute
    );
    assert_eq!(
        run_fixed(&tmp.0.join("missing"), &[], b"", LONG).unwrap_err(),
        RunError::Spawn
    );
    let slow = script(&tmp.0, "slow", "exec sleep 5");
    let started = Instant::now();
    assert_eq!(
        run_fixed(&slow, &[], b"", Duration::from_millis(100)).unwrap_err(),
        RunError::Timeout
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    let loud = script(&tmp.0, "loud", "head -c 10000 /dev/zero");
    assert_eq!(
        run_fixed(&loud, &[], b"", LONG).unwrap_err(),
        RunError::OutputTooLarge
    );
    let loud_err = script(&tmp.0, "louderr", "head -c 10000 /dev/zero >&2");
    assert_eq!(
        run_fixed(&loud_err, &[], b"", LONG).unwrap_err(),
        RunError::OutputTooLarge
    );
    // Arguments arrive as given (no shell splitting), stdin arrives, the
    // environment is empty and the directory is /.
    let echo = script(
        &tmp.0,
        "echo",
        "printf '%s|' \"$#\" \"$1\"; cat; env | wc -l; pwd",
    );
    let out = run_fixed(&echo, &["a b; rm -rf /".into()], b"IN\n", LONG).unwrap();
    assert_eq!(out.status, Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("1|a b; rm -rf /|IN\n"), "{text}");
    // `sh` itself may set PWD, OLDPWD and SHLVL; nothing of ours leaks.
    assert!(!text.contains("HOME"));
    assert!(text.ends_with("/\n"));
    let fail = script(&tmp.0, "fail", "exit 3");
    assert_eq!(run_fixed(&fail, &[], b"", LONG).unwrap().status, Some(3));
}

const KEYGEN: &str = "/usr/bin/ssh-keygen";

fn have_keygen() -> bool {
    if Path::new(KEYGEN).is_file() {
        true
    } else {
        eprintln!("skipped: {KEYGEN} is not installed");
        false
    }
}

/// A throwaway software key made in the test's own temporary directory.
fn throwaway_key(dir: &Path, name: &str) -> (PathBuf, String) {
    let key = dir.join(name);
    let ok = Command::new(KEYGEN)
        .args(["-q", "-t", "ed25519", "-N", "", "-C", ""])
        .arg("-f")
        .arg(&key)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let public = fs::read_to_string(key.with_extension("pub")).unwrap();
    let mut words = public.split_whitespace();
    let line = format!("{} {}", words.next().unwrap(), words.next().unwrap());
    (key, line)
}

fn sign(key: &Path, namespace: &str, message: &[u8]) -> String {
    use std::io::Write;
    let mut child = Command::new(KEYGEN)
        .args(["-Y", "sign", "-n", namespace, "-f"])
        .arg(key)
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(message).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

fn allowed_signers(dir: &Path, lines: &[String]) -> PathBuf {
    let p = dir.join("allowed_signers");
    fs::write(&p, lines.join("\n") + "\n").unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
    p
}

#[test]
fn real_ssh_keygen_round_trip() {
    if !have_keygen() {
        return;
    }
    let tmp = TempDir::new("keygen");
    let work = tmp.0.join("work");
    fs::create_dir(&work).unwrap();
    fs::set_permissions(&work, fs::Permissions::from_mode(0o700)).unwrap();
    let (key, public) = throwaway_key(&tmp.0, "throwaway");
    let (other_key, _) = throwaway_key(&tmp.0, "stranger");
    let signers = allowed_signers(
        &tmp.0,
        &[format!("owner namespaces=\"{NAMESPACE}\" {public}")],
    );
    let v = SshKeygenVerifier::new(KEYGEN, &signers, owner(), &work).unwrap();
    assert_eq!(v.fingerprints().len(), 1);

    let r = request();
    let statement = r.digest().statement();
    let sig = sign(&key, NAMESPACE, &statement);
    let ok = v.verify(NAMESPACE, &statement, &sig).unwrap();
    assert_eq!(ok.principal, owner());
    assert_eq!(&ok.fingerprint, v.fingerprints().iter().next().unwrap());
    // The signature file was removed.
    assert_eq!(fs::read_dir(&work).unwrap().count(), 0);

    // Another statement (one changed request byte) does not verify.
    let other = request_on("esp", "115200-8N1", b"VER!\r\n", 1)
        .digest()
        .statement();
    assert_eq!(
        v.verify(NAMESPACE, &other, &sig).unwrap_err(),
        VerifyError::NotVerified
    );
    // The same key signing in FlynnOS's namespace does not verify here.
    let flynn = sign(&key, "grid-guard", &statement);
    assert_eq!(
        v.verify(NAMESPACE, &statement, &flynn).unwrap_err(),
        VerifyError::NotVerified
    );
    // An unknown key never reaches ssh-keygen.
    let stranger = sign(&other_key, NAMESPACE, &statement);
    assert_eq!(
        v.verify(NAMESPACE, &statement, &stranger).unwrap_err(),
        VerifyError::UnknownSigner
    );

    // Through the whole sender: a software key has no presence flag and is
    // not a P-256 security key, so it is refused before any byte leaves.
    let b = Bench::new();
    let a = Approval::new(r.digest(), sig).unwrap();
    let mut s = b.sender_with(b.config.clone(), v);
    assert_eq!(refused(s.send(r, &a)), Refusal::KeyTypeNotAllowed);
    assert!(b.nothing_left_the_bench());
}

#[test]
fn the_verifier_refuses_a_loose_setup() {
    if !have_keygen() {
        return;
    }
    let tmp = TempDir::new("setup");
    let (_, public) = throwaway_key(&tmp.0, "k");
    let work = tmp.0.clone();
    let good = format!("owner namespaces=\"{NAMESPACE}\" {public}");
    assert!(SshKeygenVerifier::new(
        KEYGEN,
        allowed_signers(&tmp.0, std::slice::from_ref(&good)),
        owner(),
        &work
    )
    .is_ok());
    for (lines, want) in [
        (
            vec![format!("owner {public}")],
            SetupError::AllowedSignersMalformed,
        ),
        (
            vec![format!(
                "owner namespaces=\"{NAMESPACE},grid-guard\" {public}"
            )],
            SetupError::AllowedSignersMalformed,
        ),
        (
            vec![format!("owner cert-authority {public}")],
            SetupError::AllowedSignersMalformed,
        ),
        (
            vec![format!("someone namespaces=\"{NAMESPACE}\" {public}")],
            SetupError::AllowedSignersMalformed,
        ),
        (
            vec![format!(
                "owner namespaces=\"{NAMESPACE}\" ssh-rsa {}",
                public.split_whitespace().nth(1).unwrap()
            )],
            SetupError::AllowedSignersMalformed,
        ),
        (
            vec!["# only a comment".to_owned()],
            SetupError::AllowedSignersMalformed,
        ),
    ] {
        let p = allowed_signers(&tmp.0, &lines);
        assert_eq!(
            SshKeygenVerifier::new(KEYGEN, &p, owner(), &work).unwrap_err(),
            want,
            "{lines:?}"
        );
    }
    let p = allowed_signers(&tmp.0, std::slice::from_ref(&good));
    fs::set_permissions(&p, fs::Permissions::from_mode(0o620)).unwrap();
    assert_eq!(
        SshKeygenVerifier::new(KEYGEN, &p, owner(), &work).unwrap_err(),
        SetupError::AllowedSignersWritable
    );
    fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        SshKeygenVerifier::new("ssh-keygen", &p, owner(), &work).unwrap_err(),
        SetupError::BadProgram
    );
    assert_eq!(
        SshKeygenVerifier::new(KEYGEN, tmp.0.join("none"), owner(), &work).unwrap_err(),
        SetupError::AllowedSignersUnreadable
    );
    let shared = tmp.0.join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(
        SshKeygenVerifier::new(KEYGEN, &p, owner(), &shared).unwrap_err(),
        SetupError::BadWorkDir
    );
}

/// A stand-in `ssh-keygen` that misbehaves, run through the real verifier.
#[test]
fn a_misbehaving_verifier_program_is_refused() {
    let tmp = TempDir::new("fake");
    // An allowed-signers file listing the synthetic key, so the pre-check
    // passes and the program is run.
    let blob = synthetic::sk_key_blob(1);
    let b64 = {
        let mut s = crate::hex::base64_unpadded(&blob);
        while !s.len().is_multiple_of(4) {
            s.push('=');
        }
        s
    };
    let signers = allowed_signers(
        &tmp.0,
        &[format!(
            "owner namespaces=\"{NAMESPACE}\" {} {b64}",
            sshsig::REQUIRED_KEY_TYPE
        )],
    );
    let fp = fingerprint(&blob);
    let other_fp = fingerprint(&synthetic::sk_key_blob(2));
    let good_line = format!("Good \\\"{NAMESPACE}\\\" signature for owner with ECDSA-SK key {fp}");
    let cases = [
        ("garbage", "echo 'Good, trust me'".to_owned(), VerifyError::UnexpectedOutput),
        ("silent", "exit 0".to_owned(), VerifyError::UnexpectedOutput),
        ("no", format!("echo \"{good_line}\"; exit 255"), VerifyError::NotVerified),
        ("extra", format!("echo \"{good_line}\"; echo more"), VerifyError::UnexpectedOutput),
        ("other", format!("echo \"Good \\\"{NAMESPACE}\\\" signature for owner with ECDSA-SK key {other_fp}\""), VerifyError::FingerprintMismatch),
        ("slow", "exec sleep 5".to_owned(), VerifyError::Timeout),
        ("loud", "head -c 10000 /dev/zero".to_owned(), VerifyError::OutputTooLarge),
        ("yes", format!("echo \"{good_line}\""), VerifyError::Malformed),
    ];
    for (name, body, want) in cases {
        let prog = script(&tmp.0, name, &body);
        let v = SshKeygenVerifier::new(&prog, &signers, owner(), &tmp.0)
            .unwrap()
            .with_deadline(Duration::from_millis(300));
        let got = v.verify(NAMESPACE, b"statement\n", &synthetic::good(1));
        if name == "yes" {
            // The exact success line is the only yes.
            assert_eq!(got.unwrap().fingerprint, fp);
        } else {
            assert_eq!(got.unwrap_err(), want, "{name}");
        }
    }
    // The real verifier never runs the program for a wrong namespace.
    let prog = script(&tmp.0, "never", "echo ran > ran.txt");
    let v = SshKeygenVerifier::new(&prog, &signers, owner(), &tmp.0).unwrap();
    assert_eq!(
        v.verify("grid-guard", b"s\n", &synthetic::good(1))
            .unwrap_err(),
        VerifyError::NotVerified
    );
    assert_eq!(
        v.verify(NAMESPACE, b"s\n", "junk").unwrap_err(),
        VerifyError::Malformed
    );
}

// ---- The Mac helper, in its show-only mode ----

fn helper() -> Option<PathBuf> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/approve/saw-approve.sh");
    if Path::new("/bin/bash").is_file() && Path::new("/usr/bin/shasum").is_file() {
        Some(script)
    } else {
        eprintln!("skipped: /bin/bash or /usr/bin/shasum is not installed");
        None
    }
}

/// The helper computes the digest itself; it must be the crate's digest.
#[test]
fn the_mac_helper_shows_and_digests_the_same_request() {
    let Some(script) = helper() else { return };
    let tmp = TempDir::new("helper");
    // The helper checks the expiry against the real clock, so this one
    // fixture is built from it.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let r = SendRequest::new(
        NodeId::from_hex(NODE_HEX).unwrap(),
        Nonce([0x22; 32]),
        PortName::new("esp32-bench").unwrap(),
        SerialSettings::parse("115200-8N1").unwrap(),
        UtcNanos::from_unix_nanos((now + 120) * SEC),
        "Synthetic: ask for 100% of the version",
        b"VER?\r\n\\\t\x00\x1b\x7f%".to_vec(),
    )
    .unwrap();
    let file = tmp.0.join("request");
    fs::write(&file, r.encode()).unwrap();
    let out = Command::new("/bin/bash")
        .arg(&script)
        .arg(&file)
        .arg("--show")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.ends_with(&format!("digest={}\n", r.digest().to_hex())),
        "{text}"
    );
    assert!(
        text.contains("Hex         56 45 52 3f 0d 0a 5c 09 00 1b 7f 25\n"),
        "{text}"
    );
    assert!(
        text.contains("As text     VER?\\r\\n\\\\\\t\\x00\\x1b\\x7f%\n"),
        "{text}"
    );
    assert!(text.contains("Port        esp32-bench\n"));

    // A request it cannot show in full is refused.
    let mut hostile = r.encode();
    let at = hostile.len() - 3;
    hostile.insert(at, 0x1b);
    fs::write(&file, &hostile).unwrap();
    let out = Command::new("/bin/bash")
        .arg(&script)
        .arg(&file)
        .arg("--show")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}
