//! The request the helper fetches from the daemon, and its checks.
//!
//! The helper never takes a request from the agent's side. It is given only
//! a request id, asks the daemon for the rest, and refuses anything that is
//! not in the closed shapes below. There is no free-text field: no purpose,
//! no summary, nothing an agent could word.

use crate::kind::Kind;

/// The longest life of any request: 120 s (HWS-APR-3).
pub const MAX_LIFE_MS: u64 = 120_000;

/// The longest bench id or request id.
pub const MAX_ID_BYTES: usize = 64;

/// What the owner declared about power behind a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerLine {
    /// Not declared; counts as powered.
    Undeclared,
    /// Declared: none.
    None,
    /// Declared: power is behind the wire.
    Behind,
}

impl PowerLine {
    /// The word in the signed text and on the prompt.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            PowerLine::Undeclared => "undeclared",
            PowerLine::None => "none",
            PowerLine::Behind => "behind",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "undeclared" => Some(Self::Undeclared),
            "none" => Some(Self::None),
            "behind" => Some(Self::Behind),
            _ => None,
        }
    }
}

/// The port's mark now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkLine {
    /// Each send needs the owner.
    Ask,
    /// Sends go without asking.
    Free,
}

impl MarkLine {
    /// The word in the signed text and on the prompt.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            MarkLine::Ask => "ask",
            MarkLine::Free => "free",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "ask" => Some(Self::Ask),
            "free" => Some(Self::Free),
            _ => None,
        }
    }
}

/// A request as the daemon hands it over, before any check. All text.
#[derive(Debug, Clone, Default)]
pub struct RawRequest {
    /// The kind's wire name.
    pub kind: String,
    /// The bench's id.
    pub bench_id: String,
    /// The request's id; must equal the id the helper asked for.
    pub request_id: String,
    /// Hex of the 32-byte digest of the canonical request.
    pub digest_hex: String,
    /// `undeclared`, `none` or `behind`; only for kinds that name a port.
    pub power: Option<String>,
    /// `ask` or `free`; only for kinds that name a port.
    pub mark: Option<String>,
    /// Milliseconds left of the request's life, on the daemon's monotonic
    /// clock.
    pub life_left_ms: u64,
}

/// A request that passed every shape check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The kind.
    pub kind: Kind,
    /// The bench's id.
    pub bench_id: String,
    /// The request's id.
    pub request_id: String,
    /// The digest of the canonical request.
    pub digest: [u8; 32],
    /// The power line, for port kinds.
    pub power: Option<PowerLine>,
    /// The mark, for port kinds.
    pub mark: Option<MarkLine>,
    /// Life left when fetched, at most [`MAX_LIFE_MS`].
    pub life_ms: u64,
}

/// Why a request was refused. Closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BadRequest {
    /// The kind is not one of the closed list.
    #[error("unknown kind")]
    UnknownKind,
    /// An id is empty, too long or has a character outside `A-Za-z0-9._-`.
    #[error("bad id")]
    BadId,
    /// The daemon returned a different request than the one asked for.
    #[error("request id mismatch")]
    IdMismatch,
    /// The digest is not 64 hex digits.
    #[error("bad digest")]
    BadDigest,
    /// A port kind without a power line and mark, or another kind with one.
    #[error("port fields do not fit the kind")]
    PortFields,
    /// A power line or mark that is not in the closed lists. `never` is not
    /// a mark a request can carry: nothing is ever signed for such a port.
    #[error("bad power line or mark")]
    BadLine,
    /// A promotion to `free` of a port that is not declared free of power,
    /// or a port that is already `free`.
    #[error("promotion not allowed for this port")]
    PromotionNotAllowed,
    /// No life left.
    #[error("request expired")]
    Expired,
    /// More life than 120 s: the daemon is wrong, so the request is void.
    #[error("life over the 120 s limit")]
    LifeTooLong,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn decode_digest(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, pair) in bytes.chunks(2).enumerate() {
        let hi = char::from(pair[0]).to_digit(16)?;
        let lo = char::from(pair[1]).to_digit(16)?;
        // Lower case only, so one digest has one spelling.
        if pair.iter().any(u8::is_ascii_uppercase) {
            return None;
        }
        out[i] = u8::try_from(hi * 16 + lo).ok()?;
    }
    Some(out)
}

impl RawRequest {
    /// Checks the shapes. `asked_for` is the id the helper requested.
    ///
    /// # Errors
    /// A [`BadRequest`] naming the first check that failed.
    pub fn check(&self, asked_for: &str) -> Result<Request, BadRequest> {
        let kind = Kind::from_wire(&self.kind).ok_or(BadRequest::UnknownKind)?;
        if !valid_id(&self.bench_id) || !valid_id(&self.request_id) {
            return Err(BadRequest::BadId);
        }
        if self.request_id != asked_for {
            return Err(BadRequest::IdMismatch);
        }
        let digest = decode_digest(&self.digest_hex).ok_or(BadRequest::BadDigest)?;
        let (power, mark) = match (kind.names_a_port(), &self.power, &self.mark) {
            (true, Some(p), Some(m)) => (
                Some(PowerLine::parse(p).ok_or(BadRequest::BadLine)?),
                Some(MarkLine::parse(m).ok_or(BadRequest::BadLine)?),
            ),
            (false, None, None) => (None, None),
            _ => return Err(BadRequest::PortFields),
        };
        if kind == Kind::PromoteFree
            && (power != Some(PowerLine::None) || mark != Some(MarkLine::Ask))
        {
            return Err(BadRequest::PromotionNotAllowed);
        }
        if self.life_left_ms == 0 {
            return Err(BadRequest::Expired);
        }
        if self.life_left_ms > MAX_LIFE_MS {
            return Err(BadRequest::LifeTooLong);
        }
        Ok(Request {
            kind,
            bench_id: self.bench_id.clone(),
            request_id: self.request_id.clone(),
            digest,
            power,
            mark,
            life_ms: self.life_left_ms,
        })
    }
}
