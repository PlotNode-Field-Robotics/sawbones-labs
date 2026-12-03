//! The request the agent proposes, its one canonical encoding and its
//! digest. Pure data, no I/O except [`Nonce::random`].

use std::fmt;
use std::io::Read;

use sawbones_reading::UtcNanos;
use sawbones_serial::SerialSettings;
use sha2::{Digest as _, Sha256};

use crate::hex;

/// First line of every canonical request. The tag keeps a request's digest
/// apart from every other digest this project computes.
///
/// Version 2 added the `device=` line (#326). Version 3 added the
/// `energy=none` line: the owner approves only a send on a port declared
/// free of energy, and sees that in what he signs. Version 1 and 2
/// requests are refused, never read as version 3.
pub const REQUEST_TAG: &str = "sawbones-serial-send/request/v3";

/// The energy line every request carries: only ports declared free of
/// energy (`energy = "none"` in the config) can be sendable.
pub const ENERGY_LINE: &str = "energy=none";

/// The start of the statement the owner signs, before ` sha256=<hex>\n`.
pub const APPROVE_TAG: &str = "sawbones-serial-send/approve/v1";

/// The OpenSSH signature namespace for approvals of serial sends. Distinct
/// from FlynnOS's namespaces, so neither can stand for the other.
pub const NAMESPACE: &str = "sawbones-serial-send";

/// Most bytes one request may send, whatever a port's own cap says.
pub const MAX_MESSAGE_BYTES: usize = 256;

/// Most bytes of purpose text.
pub const MAX_PURPOSE_BYTES: usize = 200;

/// Most bytes of a port name.
pub const MAX_PORT_NAME_BYTES: usize = 64;

/// Most bytes of a device path.
pub const MAX_DEVICE_BYTES: usize = 255;

/// Longest a canonical request can be, in bytes. Anything longer is refused
/// unread.
pub const MAX_CANONICAL_BYTES: usize = 1536;

/// Why a request could not be built or parsed. No variant carries the text
/// that was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RequestError {
    /// The port name is empty, too long or has a character outside
    /// `[A-Za-z0-9_./-]`.
    #[error("port name is not 1 to 64 bytes of [A-Za-z0-9_./-]")]
    BadPortName,
    /// The device path is not an absolute path of at most 255 bytes of
    /// `[A-Za-z0-9_.:+@=#,/-]` with no empty, `.` or `..` component.
    #[error("device path is not a plain absolute path")]
    BadDevice,
    /// The purpose is empty, too long, has a character outside printable
    /// ASCII, or starts or ends with a space.
    #[error("purpose is not 1 to 200 bytes of printable ASCII without outer spaces")]
    BadPurpose,
    /// No bytes to send.
    #[error("the message is empty")]
    EmptyMessage,
    /// More than [`MAX_MESSAGE_BYTES`].
    #[error("the message is longer than {MAX_MESSAGE_BYTES} bytes")]
    MessageTooLong,
    /// The expiry is not a positive time.
    #[error("the expiry is not a positive time")]
    BadExpiry,
    /// The canonical text is not in the one accepted form.
    #[error("the request is not in canonical form")]
    NotCanonical,
}

/// SHA-256 of a canonical request.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestDigest(pub [u8; 32]);

impl RequestDigest {
    /// Lower-case hex.
    pub fn to_hex(&self) -> String {
        hex::encode(&self.0)
    }

    /// Parses 64 lower-case hex digits. Public because requests are
    /// parsed, so a caller can name any nonce this way; freshness comes
    /// from hosts using [`Nonce::random`], and reuse is refused by the
    /// nonce store.
    pub fn from_hex(text: &str) -> Option<Self> {
        hex::decode_fixed::<32>(text).map(Self)
    }

    /// The exact bytes the owner signs for this digest:
    /// `sawbones-serial-send/approve/v1 sha256=<hex>` and a line feed.
    pub fn statement(&self) -> Vec<u8> {
        format!("{APPROVE_TAG} sha256={}\n", self.to_hex()).into_bytes()
    }
}

impl fmt::Debug for RequestDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RequestDigest({})", self.to_hex())
    }
}

impl fmt::Display for RequestDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// The bench's node id: 16 random bytes made on first start, never taken
/// from a hardware serial number (`docs/flynnos-alignment.md` 4h).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(pub [u8; 16]);

impl NodeId {
    /// Lower-case hex.
    pub fn to_hex(&self) -> String {
        hex::encode(&self.0)
    }

    /// Parses 32 lower-case hex digits.
    pub fn from_hex(text: &str) -> Option<Self> {
        hex::decode_fixed::<16>(text).map(Self)
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeId({})", self.to_hex())
    }
}

/// A one-time number. The bench refuses a second send under the same one.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Nonce([u8; 32]);

impl Nonce {
    /// 32 bytes from the kernel's random source (`/dev/urandom`).
    pub fn random() -> std::io::Result<Self> {
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        Ok(Self(bytes))
    }

    /// Lower-case hex.
    pub fn to_hex(&self) -> String {
        hex::encode(&self.0)
    }

    /// Parses 64 lower-case hex digits. Public because requests are
    /// parsed, so a caller can name any nonce this way; freshness comes
    /// from hosts using [`Nonce::random`], and reuse is refused by the
    /// nonce store.
    pub fn from_hex(text: &str) -> Option<Self> {
        hex::decode_fixed::<32>(text).map(Self)
    }

    /// The raw bytes, for the nonce store.
    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// A fixed nonce, for tests that pin exact bytes. Shipped code draws
    /// nonces from the kernel ([`Nonce::random`]); a parsed request
    /// ([`Nonce::from_hex`]) carries whatever nonce it was made with, and
    /// the nonce store refuses any reuse.
    #[cfg(test)]
    pub(crate) fn from_bytes_for_tests(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl fmt::Debug for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Nonce({})", self.to_hex())
    }
}

/// A configured port's name: 1 to 64 bytes of `[A-Za-z0-9_./-]`. Never a
/// path: the path is in the bench's config.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PortName(String);

impl PortName {
    /// Validates a port name.
    pub fn new(name: &str) -> Result<Self, RequestError> {
        let ok = !name.is_empty()
            && name.len() <= MAX_PORT_NAME_BYTES
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'));
        if ok {
            Ok(Self(name.to_owned()))
        } else {
            Err(RequestError::BadPortName)
        }
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PortName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether `path` may stand in a request's `device=` line: absolute, at most
/// [`MAX_DEVICE_BYTES`], only `[A-Za-z0-9_.:+@=#,/-]`, and no empty, `.` or
/// `..` component (so it cannot be spelled two ways).
pub(crate) fn valid_device(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    path.len() <= MAX_DEVICE_BYTES
        && path.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'_' | b'.' | b':' | b'+' | b'@' | b'=' | b'#' | b',' | b'/' | b'-'
                )
        })
        && rest
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
}

fn valid_purpose(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_PURPOSE_BYTES
        && text.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && !text.starts_with(' ')
        && !text.ends_with(' ')
}

/// One proposed send: where, how, what, why, until when. Its fields are
/// private and fixed once built, so its digest always describes it.
#[derive(Clone, PartialEq, Eq)]
pub struct SendRequest {
    node: NodeId,
    nonce: Nonce,
    port: PortName,
    device: String,
    settings: SerialSettings,
    expires_at: UtcNanos,
    purpose: String,
    bytes: Vec<u8>,
}

impl fmt::Debug for SendRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendRequest")
            .field("port", &self.port)
            .field("settings", &self.settings.summary())
            .field("expires_at", &self.expires_at.as_unix_nanos())
            .field("bytes", &self.bytes.len())
            .field("digest", &self.digest())
            .finish_non_exhaustive()
    }
}

impl SendRequest {
    /// Builds a request. The nonce must be fresh ([`Nonce::random`]).
    /// `device` is the port's configured path, exactly as the bench's
    /// config gives it ([`crate::SendPolicy::path`]): the approval binds it,
    /// and the bench refuses the send if the config names another path.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        node: NodeId,
        nonce: Nonce,
        port: PortName,
        device: &str,
        settings: SerialSettings,
        expires_at: UtcNanos,
        purpose: &str,
        bytes: Vec<u8>,
    ) -> Result<Self, RequestError> {
        if !valid_device(device) {
            return Err(RequestError::BadDevice);
        }
        if !valid_purpose(purpose) {
            return Err(RequestError::BadPurpose);
        }
        if bytes.is_empty() {
            return Err(RequestError::EmptyMessage);
        }
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(RequestError::MessageTooLong);
        }
        if expires_at.as_unix_nanos() <= 0 {
            return Err(RequestError::BadExpiry);
        }
        Ok(Self {
            node,
            nonce,
            port,
            device: device.to_owned(),
            settings,
            expires_at,
            purpose: purpose.to_owned(),
            bytes,
        })
    }

    /// The bench this request is for.
    pub fn node(&self) -> NodeId {
        self.node
    }

    /// The one-time number.
    pub fn nonce(&self) -> Nonce {
        self.nonce
    }

    /// The configured port's name.
    pub fn port(&self) -> &PortName {
        &self.port
    }

    /// The device path the owner approved: the port's configured path.
    pub fn device(&self) -> &str {
        &self.device
    }

    /// The line settings.
    pub fn settings(&self) -> SerialSettings {
        self.settings
    }

    /// When the request stops being valid.
    pub fn expires_at(&self) -> UtcNanos {
        self.expires_at
    }

    /// Why, in printable ASCII.
    pub fn purpose(&self) -> &str {
        &self.purpose
    }

    /// The exact bytes to send.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The one canonical encoding (see `docs/serial-send.md`).
    pub fn encode(&self) -> Vec<u8> {
        canonical(
            &self.node,
            &self.nonce,
            &self.port,
            &self.device,
            &self.settings,
            self.expires_at,
            &self.purpose,
            &self.bytes,
        )
    }

    /// SHA-256 of [`SendRequest::encode`].
    pub fn digest(&self) -> RequestDigest {
        RequestDigest(Sha256::digest(self.encode()).into())
    }

    /// Parses the canonical encoding and nothing else: the exact ten lines
    /// in order, each ended by one line feed, so
    /// `from_canonical(x)?.encode() == x`.
    pub fn from_canonical(text: &[u8]) -> Result<Self, RequestError> {
        if text.len() > MAX_CANONICAL_BYTES || !text.ends_with(b"\n") {
            return Err(RequestError::NotCanonical);
        }
        let text = std::str::from_utf8(text).map_err(|_| RequestError::NotCanonical)?;
        let body = &text[..text.len() - 1];
        let lines: Vec<&str> = body.split('\n').collect();
        let [tag, node, nonce, port, device, energy, settings, expires, purpose, bytes] = lines[..]
        else {
            return Err(RequestError::NotCanonical);
        };
        if tag != REQUEST_TAG || energy != ENERGY_LINE {
            return Err(RequestError::NotCanonical);
        }
        let field = |line: &'_ str, key: &str| -> Result<String, RequestError> {
            line.strip_prefix(key)
                .and_then(|rest| rest.strip_prefix('='))
                .map(str::to_owned)
                .ok_or(RequestError::NotCanonical)
        };
        let node = NodeId::from_hex(&field(node, "node")?).ok_or(RequestError::NotCanonical)?;
        let nonce = Nonce::from_hex(&field(nonce, "nonce")?).ok_or(RequestError::NotCanonical)?;
        let port = PortName::new(&field(port, "port")?).map_err(|_| RequestError::NotCanonical)?;
        let device = field(device, "device")?;
        let settings = SerialSettings::parse(&field(settings, "settings")?)
            .map_err(|_| RequestError::NotCanonical)?;
        let expires = parse_positive_i64(&field(expires, "expires_at_unix_nanos")?)
            .ok_or(RequestError::NotCanonical)?;
        let purpose = field(purpose, "purpose")?;
        let bytes = hex::decode(&field(bytes, "bytes")?).ok_or(RequestError::NotCanonical)?;
        let request = Self::new(
            node,
            nonce,
            port,
            &device,
            settings,
            UtcNanos::from_unix_nanos(expires),
            &purpose,
            bytes,
        )
        .map_err(|_| RequestError::NotCanonical)?;
        // Belt and braces: the form is canonical only if it encodes back to
        // itself byte for byte.
        if request.encode() != text.as_bytes() {
            return Err(RequestError::NotCanonical);
        }
        Ok(request)
    }
}

/// Digits only, no sign, no leading zero, fits an `i64`, greater than zero.
fn parse_positive_i64(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() > 19 || bytes[0] == b'0' {
        return None;
    }
    let mut value: i64 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(i64::from(b - b'0'))?;
    }
    Some(value)
}

#[allow(clippy::too_many_arguments)]
fn canonical(
    node: &NodeId,
    nonce: &Nonce,
    port: &PortName,
    device: &str,
    settings: &SerialSettings,
    expires_at: UtcNanos,
    purpose: &str,
    bytes: &[u8],
) -> Vec<u8> {
    format!(
        "{REQUEST_TAG}\nnode={}\nnonce={}\nport={}\ndevice={}\n{ENERGY_LINE}\nsettings={}\nexpires_at_unix_nanos={}\npurpose={}\nbytes={}\n",
        node.to_hex(),
        nonce.to_hex(),
        port.as_str(),
        device,
        settings.summary(),
        expires_at.as_unix_nanos(),
        purpose,
        hex::encode(bytes),
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV: &str = "/dev/serial/by-id/usb-Synthetic_ESP32-if00";

    pub(crate) fn sample() -> SendRequest {
        SendRequest::new(
            NodeId([0x11; 16]),
            // Fixed because the encoding and digest tests pin exact bytes.
            Nonce::from_bytes_for_tests([0x22; 32]),
            PortName::new("esp32-bench").unwrap(),
            DEV,
            SerialSettings::parse("115200-8N1").unwrap(),
            UtcNanos::from_unix_nanos(1_795_631_400_000_000_000),
            "Ask the synthetic ESP32 for its version",
            b"VER?\r\n".to_vec(),
        )
        .unwrap()
    }

    #[test]
    fn the_encoding_is_pinned() {
        let text = String::from_utf8(sample().encode()).unwrap();
        let want = format!(
            "sawbones-serial-send/request/v3\nnode={}\nnonce={}\nport=esp32-bench\ndevice=/dev/serial/by-id/usb-Synthetic_ESP32-if00\nenergy=none\nsettings=115200-8N1\nexpires_at_unix_nanos=1795631400000000000\npurpose=Ask the synthetic ESP32 for its version\nbytes=5645523f0d0a\n",
            "11".repeat(16),
            "22".repeat(32)
        );
        assert_eq!(text, want);
        // The digest is SHA-256 of exactly that text.
        let expect: [u8; 32] = Sha256::digest(want.as_bytes()).into();
        assert_eq!(sample().digest().0, expect);
        assert_eq!(
            sample().digest().statement(),
            format!(
                "sawbones-serial-send/approve/v1 sha256={}\n",
                hex::encode(&expect)
            )
            .into_bytes()
        );
    }

    #[test]
    fn the_encoding_round_trips() {
        let r = sample();
        assert_eq!(SendRequest::from_canonical(&r.encode()).unwrap(), r);
    }

    #[test]
    fn every_field_changes_the_digest() {
        let base = sample();
        let s = SerialSettings::parse("115200-8N1").unwrap();
        let variants = [
            SendRequest::new(
                NodeId([0x12; 16]),
                base.nonce,
                base.port.clone(),
                &base.device,
                s,
                base.expires_at,
                &base.purpose,
                base.bytes.clone(),
            ),
            SendRequest::new(
                base.node,
                Nonce::random().unwrap(),
                base.port.clone(),
                &base.device,
                s,
                base.expires_at,
                &base.purpose,
                base.bytes.clone(),
            ),
            SendRequest::new(
                base.node,
                base.nonce,
                PortName::new("esp32-bencH").unwrap(),
                &base.device,
                s,
                base.expires_at,
                &base.purpose,
                base.bytes.clone(),
            ),
            SendRequest::new(
                base.node,
                base.nonce,
                base.port.clone(),
                &base.device,
                SerialSettings::parse("115200-8N2").unwrap(),
                base.expires_at,
                &base.purpose,
                base.bytes.clone(),
            ),
            SendRequest::new(
                base.node,
                base.nonce,
                base.port.clone(),
                &base.device,
                s,
                UtcNanos::from_unix_nanos(base.expires_at.as_unix_nanos() + 1),
                &base.purpose,
                base.bytes.clone(),
            ),
            SendRequest::new(
                base.node,
                base.nonce,
                base.port.clone(),
                &base.device,
                s,
                base.expires_at,
                "ask the synthetic ESP32 for its version",
                base.bytes.clone(),
            ),
            SendRequest::new(
                base.node,
                base.nonce,
                base.port.clone(),
                &base.device,
                s,
                base.expires_at,
                &base.purpose,
                b"VER?\r\x0a\x00".to_vec(),
            ),
            SendRequest::new(
                base.node,
                base.nonce,
                base.port.clone(),
                &base.device,
                s,
                base.expires_at,
                &base.purpose,
                b"VER!\r\n".to_vec(),
            ),
            SendRequest::new(
                base.node,
                base.nonce,
                base.port.clone(),
                "/dev/serial/by-id/usb-Synthetic_ESP32-if01",
                s,
                base.expires_at,
                &base.purpose,
                base.bytes.clone(),
            ),
        ];
        for v in variants {
            assert_ne!(v.unwrap().digest(), base.digest());
        }
    }

    #[test]
    fn bad_fields_are_refused() {
        let b = sample();
        let s = b.settings;
        let mk = |purpose: &str, bytes: Vec<u8>, at: i64| {
            SendRequest::new(
                b.node,
                b.nonce,
                b.port.clone(),
                &b.device,
                s,
                UtcNanos::from_unix_nanos(at),
                purpose,
                bytes,
            )
        };
        assert_eq!(mk("", vec![1], 1).unwrap_err(), RequestError::BadPurpose);
        assert_eq!(mk(" x", vec![1], 1).unwrap_err(), RequestError::BadPurpose);
        assert_eq!(mk("x ", vec![1], 1).unwrap_err(), RequestError::BadPurpose);
        assert_eq!(
            mk("a\nbytes=00", vec![1], 1).unwrap_err(),
            RequestError::BadPurpose
        );
        assert_eq!(
            mk("a\u{1b}[2J", vec![1], 1).unwrap_err(),
            RequestError::BadPurpose
        );
        assert_eq!(
            mk("menu \u{e9}", vec![1], 1).unwrap_err(),
            RequestError::BadPurpose
        );
        assert_eq!(
            mk("a\x7f", vec![1], 1).unwrap_err(),
            RequestError::BadPurpose
        );
        assert!(mk(&"x".repeat(MAX_PURPOSE_BYTES), vec![1], 1).is_ok());
        assert_eq!(
            mk(&"x".repeat(MAX_PURPOSE_BYTES + 1), vec![1], 1).unwrap_err(),
            RequestError::BadPurpose
        );
        assert_eq!(mk("x", vec![], 1).unwrap_err(), RequestError::EmptyMessage);
        assert!(mk("x", vec![0; MAX_MESSAGE_BYTES], 1).is_ok());
        assert_eq!(
            mk("x", vec![0; MAX_MESSAGE_BYTES + 1], 1).unwrap_err(),
            RequestError::MessageTooLong
        );
        assert_eq!(mk("x", vec![1], 0).unwrap_err(), RequestError::BadExpiry);
        assert_eq!(mk("x", vec![1], -5).unwrap_err(), RequestError::BadExpiry);
        for bad in ["", "/dev/ttyUSB0 x", "a=b", "a\nb", "é", &"p".repeat(65)] {
            assert_eq!(
                PortName::new(bad).unwrap_err(),
                RequestError::BadPortName,
                "{bad:?}"
            );
        }
        assert!(PortName::new(&"p".repeat(64)).is_ok());
    }

    #[test]
    fn non_canonical_text_is_refused() {
        let good = String::from_utf8(sample().encode()).unwrap();
        let mutations: Vec<String> = vec![
            good.trim_end().to_owned(),               // no final line feed
            format!("{good}\n"),                      // extra blank line
            good.replace('\n', "\r\n"),               // CR LF
            good.replace("request/v3", "request/v4"), // wrong tag
            good.replace("energy=none", "energy=low"),
            good.replace("energy=none", "energy=none "),
            good.replace("energy=none\n", ""),
            good.replace("energy=none\n", "energy=none\nenergy=none\n"),
            good.replace("device=", "device= "),
            good.replace("device=/dev/serial/by-id/", "device=/dev/serial/by-id//"),
            good.replace("device=/dev/serial/by-id/", "device=/dev/serial/../by-id/"),
            good.replace("device=/dev/", "device=dev/"),
            good.replace("device=", "devices="),
            good.replace("bytes=5645523f0d0a", "bytes=5645523F0D0A"), // upper-case hex
            good.replace("bytes=5645523f0d0a", "bytes=5645523f0d0"),  // odd hex
            good.replace("bytes=5645523f0d0a", "bytes="),             // empty
            good.replace("node=", "node ="),
            good.replace("port=esp32-bench", "port=../x y"),
            good.replace("settings=115200-8N1", "settings=115200-7N1"),
            good.replace("=1795631400000000000", "=01795631400000000000"),
            good.replace("=1795631400000000000", "=+1795631400000000000"),
            good.replace("=1795631400000000000", "=99999999999999999999"),
            good.replace("=1795631400000000000", "=0"),
            good.replace("purpose=Ask", "purpose= Ask"),
            {
                // Lines swapped.
                let mut l: Vec<&str> = good.lines().collect();
                l.swap(8, 9);
                format!("{}\n", l.join("\n"))
            },
            format!("{good}x"),
        ];
        for m in mutations {
            assert_eq!(
                SendRequest::from_canonical(m.as_bytes()).unwrap_err(),
                RequestError::NotCanonical,
                "{m:?}"
            );
        }
        // Non-UTF-8, oversize, and a trailing NUL.
        let mut nonutf = good.clone().into_bytes();
        nonutf[40] = 0xff;
        assert!(SendRequest::from_canonical(&nonutf).is_err());
        assert!(SendRequest::from_canonical(&vec![b'a'; MAX_CANONICAL_BYTES + 1]).is_err());
        let mut nul = good.into_bytes();
        nul.push(0);
        assert!(SendRequest::from_canonical(&nul).is_err());
    }

    /// #326: a version 1 request (no device line) is refused, never read
    /// as version 2, so an approval made before the device was bound cannot
    /// be used.
    #[test]
    fn regression_326_old_format_request_is_refused() {
        let v3 = String::from_utf8(sample().encode()).unwrap();
        let v2 = v3
            .replace("energy=none\n", "")
            .replace("request/v3", "request/v2");
        let without_device: String = v2
            .lines()
            .filter(|l| !l.starts_with("device="))
            .map(|l| format!("{l}\n"))
            .collect();
        let v1 = without_device.replace("request/v2", "request/v1");
        // A version 2 request (no energy line) is refused, as is a v3 tag
        // in front of a v2 body.
        assert_eq!(
            SendRequest::from_canonical(v2.as_bytes()).unwrap_err(),
            RequestError::NotCanonical
        );
        assert_eq!(
            SendRequest::from_canonical(v2.replace("request/v2", "request/v3").as_bytes())
                .unwrap_err(),
            RequestError::NotCanonical
        );
        assert_eq!(
            SendRequest::from_canonical(v1.as_bytes()).unwrap_err(),
            RequestError::NotCanonical
        );
        // Nor with the v2 tag and the device line missing.
        assert_eq!(
            SendRequest::from_canonical(without_device.as_bytes()).unwrap_err(),
            RequestError::NotCanonical
        );
        // Nor a v1 tag in front of a v2 body.
        assert_eq!(
            SendRequest::from_canonical(v2.replace("request/v2", "request/v1").as_bytes())
                .unwrap_err(),
            RequestError::NotCanonical
        );
        assert_eq!(REQUEST_TAG, "sawbones-serial-send/request/v3");
    }

    #[test]
    fn device_paths_are_strict() {
        let longest = format!("/{}", "a".repeat(MAX_DEVICE_BYTES - 1));
        for good in [
            "/dev/serial/by-id/usb-Silicon_Labs_CP2102_0001-if00-port0",
            "/dev/pts/3",
            "/a",
            longest.as_str(),
        ] {
            assert!(valid_device(good), "{good}");
        }
        let too_long = format!("/{}", "a".repeat(MAX_DEVICE_BYTES));
        for bad in [
            "",
            "/",
            "dev/ttyUSB0",
            "/dev//ttyUSB0",
            "/dev/./ttyUSB0",
            "/dev/../dev/ttyUSB0",
            "/dev/ttyUSB0/",
            "/dev/tty USB0",
            "/dev/tty\nUSB0",
            "/dev/ttyUSB0\n",
            "/dev/tty\\x20",
            "/dev/tty$USB",
            "/dev/tty\u{e9}",
            too_long.as_str(),
        ] {
            assert!(!valid_device(bad), "{bad:?}");
        }
        let b = sample();
        assert_eq!(
            SendRequest::new(
                b.node,
                b.nonce,
                b.port.clone(),
                "/dev/../x",
                b.settings,
                b.expires_at,
                "x",
                vec![1]
            )
            .unwrap_err(),
            RequestError::BadDevice
        );
        assert_eq!(b.device(), DEV);
    }

    #[test]
    fn the_longest_request_fits_the_cap() {
        let b = sample();
        let r = SendRequest::new(
            b.node,
            b.nonce,
            PortName::new(&"p".repeat(MAX_PORT_NAME_BYTES)).unwrap(),
            &format!("/{}", "d".repeat(MAX_DEVICE_BYTES - 1)),
            SerialSettings::parse("4000000-8N2").unwrap(),
            UtcNanos::from_unix_nanos(i64::MAX),
            &"x".repeat(MAX_PURPOSE_BYTES),
            vec![0xff; MAX_MESSAGE_BYTES],
        )
        .unwrap();
        assert!(r.encode().len() <= MAX_CANONICAL_BYTES);
        assert_eq!(SendRequest::from_canonical(&r.encode()).unwrap(), r);
    }

    #[test]
    fn parse_positive_i64_is_strict() {
        assert_eq!(parse_positive_i64("1"), Some(1));
        assert_eq!(parse_positive_i64("9223372036854775807"), Some(i64::MAX));
        for bad in ["", "0", "01", "-1", "+1", "1 ", "9223372036854775808", "1a"] {
            assert_eq!(parse_positive_i64(bad), None, "{bad}");
        }
    }

    #[test]
    fn debug_output_shows_no_bytes_or_purpose() {
        let d = format!("{:?}", sample());
        assert!(!d.contains("ESP32"));
        assert!(d.contains("esp32-bench"));
        assert!(!d.contains("by-id"));
    }
}
