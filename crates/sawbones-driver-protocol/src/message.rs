//! The messages. The daemon sends [`HostFrame`]s, a driver sends
//! [`DriverFrame`]s. Every request carries an `id` and a deadline; the driver
//! answers each with exactly one reply carrying the same `id`. Every type
//! refuses unknown fields (the observation type of `sawbones-reading` is the
//! one exception, because that crate owns it).

use std::collections::BTreeMap;

use sawbones_instrument::{ConfigChange, ConfigOutcome, Health, Identity, InstrumentError};
use sawbones_reading::{Ident, Observation, WorldText};
use serde::{Deserialize, Serialize};

use crate::hex::Bytes;

/// Protocol major version. The daemon refuses a driver that answers with a
/// different major.
pub const PROTOCOL_MAJOR: u16 = 1;
/// Protocol minor version. A minor adds only optional fields and verbs.
pub const PROTOCOL_MINOR: u16 = 0;

/// A protocol version, `major.minor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    /// Major: a different major is refused.
    pub major: u16,
    /// Minor: adds only optional fields and verbs.
    pub minor: u16,
}

impl Version {
    /// The version this crate speaks.
    pub const CURRENT: Version = Version {
        major: PROTOCOL_MAJOR,
        minor: PROTOCOL_MINOR,
    };
}

/// What a link is, and so what the daemon lets a driver do with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// A listen-only serial tap: bytes in, no way to send.
    SerialListen,
    /// A serial link the driver may ask the daemon to write, through the
    /// safety table.
    Serial,
    /// Read-only kernel attributes under a configured directory.
    Sysfs,
    /// Fixed command lines run by the daemon.
    Command,
    /// A driver that only computes.
    None,
}

/// One link the daemon offers a driver, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkSpec {
    /// The link's name, in the configuration and in `link_data` frames.
    pub name: String,
    /// What it is.
    pub kind: LinkKind,
}

/// Answer to `probe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeResult {
    /// The instrument answered as expected.
    Present,
    /// Nothing there.
    Absent,
    /// Something there that this driver does not serve.
    Unsupported,
}

/// A request from the daemon: the verbs of the contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// The protocol versions the daemon speaks.
    Hello {
        /// Versions, best first.
        versions: Vec<Version>,
    },
    /// A cheap check with no side effects on the device.
    Probe {
        /// The configured links.
        links: Vec<LinkSpec>,
    },
    /// Starts serving one instrument.
    Open {
        /// The daemon's name for the instrument.
        instrument_id: Ident,
        /// The links the daemon holds for it.
        links: Vec<LinkSpec>,
        /// Operator settings (outside the instrument's own settings).
        settings: BTreeMap<String, String>,
    },
    /// The manifest, which must equal the admitted one byte for byte.
    Describe {},
    /// One round of readings.
    Read {},
    /// One change to the instrument's own settings.
    Invoke {
        /// The change.
        change: ConfigChange,
    },
    /// Streams observations as events.
    Subscribe {
        /// Channels to stream.
        channels: Vec<Ident>,
        /// Most observations per second per channel.
        max_rate_hz: u32,
    },
    /// The driver's counters.
    Health {},
    /// Stop; the driver exits within its deadline.
    Close {},
}

/// A driver's reply to a [`Request`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    /// Answer to `hello`.
    Hello {
        /// The version chosen.
        version: Version,
        /// The driver's name (`vendor.family`).
        driver_name: String,
        /// The driver's version.
        driver_version: String,
        /// The families it serves.
        families: Vec<String>,
    },
    /// Answer to `probe`.
    Probe {
        /// Present, absent or unsupported.
        result: ProbeResult,
        /// Why, as outside text.
        reason: Option<String>,
    },
    /// Answer to `open`.
    Open {
        /// The identity the device gave.
        identity: Identity,
    },
    /// Answer to `describe`: the manifest text exactly as admitted.
    Describe {
        /// The manifest JSON, as text, so the daemon compares bytes.
        manifest: String,
    },
    /// Answer to `read`.
    Read {
        /// Zero or more observations.
        observations: Vec<Observation>,
        /// Where the instrument's dial is: the value of the manifest setting
        /// `function` the instrument was in at this read, or `None` when
        /// that is not known (no successful read, or the dial moved during
        /// it). The daemon takes the effect class from the manifest, so this
        /// names a function and cannot lower any class; a driver that lies
        /// here can only make the daemon more or less strict about range and
        /// rate changes inside the bounds of the write list and safety table.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dial: Option<String>,
    },
    /// Answer to `invoke`.
    Invoke {
        /// Applied, read back, confirmed or not.
        outcome: ConfigOutcome,
    },
    /// Answer to `subscribe`.
    Subscribe {},
    /// Answer to `health`.
    Health {
        /// The driver's own counters.
        health: Health,
    },
    /// Answer to `close`.
    Close {},
    /// The request failed.
    Error {
        /// Why.
        error: WireError,
    },
    /// The driver does not know this verb (a newer minor version).
    Unsupported {},
}

/// An instrument error on the wire. Mirrors `InstrumentError`, which is not
/// serialisable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WireError {
    /// The instrument is not there.
    Absent {
        /// Outside text.
        detail: String,
    },
    /// The instrument did not answer in time.
    Timeout {
        /// Milliseconds waited.
        waited_ms: u64,
    },
    /// The instrument refused.
    Rejected {
        /// What it said.
        text: WorldText,
    },
    /// The instrument's reply could not be parsed.
    Malformed {
        /// What it said.
        text: WorldText,
    },
    /// The identity no longer matches.
    IdentityChanged {},
    /// A link error.
    Io {
        /// Outside text.
        detail: String,
    },
    /// Not supported.
    Unsupported {
        /// Outside text.
        detail: String,
    },
    /// An instrument id or channel name is not valid.
    InvalidId {},
}

impl From<&InstrumentError> for WireError {
    fn from(e: &InstrumentError) -> Self {
        match e {
            InstrumentError::Absent(d) => WireError::Absent { detail: d.clone() },
            InstrumentError::Timeout { waited_ms } => WireError::Timeout {
                waited_ms: *waited_ms,
            },
            InstrumentError::Rejected(t) => WireError::Rejected { text: t.clone() },
            InstrumentError::Malformed(t) => WireError::Malformed { text: t.clone() },
            InstrumentError::IdentityChanged => WireError::IdentityChanged {},
            InstrumentError::Io(d) => WireError::Io { detail: d.clone() },
            InstrumentError::Unsupported(d) => WireError::Unsupported {
                detail: (*d).to_owned(),
            },
            // `InstrumentError` is non-exhaustive: anything newer is a link
            // fault to the daemon.
            InstrumentError::InvalidId => WireError::InvalidId {},
            other => WireError::Io {
                detail: other.to_string(),
            },
        }
    }
}

impl From<WireError> for InstrumentError {
    fn from(e: WireError) -> Self {
        match e {
            WireError::Absent { detail } => InstrumentError::Absent(detail),
            WireError::Timeout { waited_ms } => InstrumentError::Timeout { waited_ms },
            WireError::Rejected { text } => InstrumentError::Rejected(text),
            WireError::Malformed { text } => InstrumentError::Malformed(text),
            WireError::IdentityChanged {} => InstrumentError::IdentityChanged,
            WireError::Io { detail } => InstrumentError::Io(detail),
            // One reason is known across the wire: the meter's "the dial
            // moved". Any other text stays out of the daemon's error types.
            WireError::Unsupported { detail } if detail == sawbones_instrument::DIAL_MOVED => {
                InstrumentError::Unsupported(sawbones_instrument::DIAL_MOVED)
            }
            WireError::Unsupported { .. } => {
                InstrumentError::Unsupported("the driver does not support this request")
            }
            WireError::InvalidId {} => InstrumentError::InvalidId,
        }
    }
}

/// What a driver asks the daemon to do on a link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum LinkRequest {
    /// Write one frame from the manifest's write list. The daemon builds the
    /// bytes itself from the fixed command and the typed slot values.
    Write {
        /// The write list entry's name.
        frame: String,
        /// One value per slot, in order.
        args: Vec<String>,
    },
    /// Read a sysfs attribute named on the manifest's list.
    ReadSysfs {
        /// The attribute name.
        attribute: String,
    },
    /// Run a command line named on the manifest's list.
    RunCommand {
        /// The manifest's name for the command line.
        command: String,
        /// Typed arguments.
        args: Vec<String>,
    },
}

/// The daemon's answer to a link call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum LinkResult {
    /// The write was made.
    Written,
    /// Data from a sysfs read or a command.
    Data {
        /// The bytes.
        data: Bytes,
    },
    /// The daemon refused. Three refused writes withhold the instrument.
    Refused {
        /// Why.
        reason: String,
    },
    /// The link failed.
    Failed {
        /// Why.
        reason: String,
    },
}

/// A frame from the daemon to a driver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostFrame {
    /// A request, with its deadline in milliseconds.
    Request {
        /// The request id; the reply carries it back.
        id: u64,
        /// The deadline, in milliseconds from sending.
        deadline_ms: u32,
        /// The verb.
        body: Request,
    },
    /// Bytes the daemon read from a link.
    LinkData {
        /// The link's name.
        link: String,
        /// The bytes.
        data: Bytes,
    },
    /// The answer to a driver's `link_call`.
    LinkResult {
        /// The `call` the driver gave.
        call: u64,
        /// The outcome.
        result: LinkResult,
    },
}

/// A frame from a driver to the daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DriverFrame {
    /// The one reply to a request.
    Reply {
        /// The request's id.
        id: u64,
        /// The answer.
        body: Reply,
    },
    /// Observations after `subscribe`.
    Observations {
        /// The observations.
        observations: Vec<Observation>,
    },
    /// A log line (outside text, bounded by the daemon).
    Log {
        /// The text.
        text: String,
    },
    /// A request for the daemon to act on a link.
    LinkCall {
        /// The driver's id for this call, echoed in the answer.
        call: u64,
        /// The link's name.
        link: String,
        /// The `id` of the running `invoke` this call belongs to, if any. A
        /// write that is not a pure query needs it.
        invoke: Option<u64>,
        /// What to do.
        request: LinkRequest,
    },
    /// The driver is exiting.
    Bye {
        /// Why, as outside text.
        reason: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{decode_body, encode_frame};

    #[test]
    fn every_verb_round_trips() {
        let requests = vec![
            Request::Hello {
                versions: vec![Version::CURRENT],
            },
            Request::Probe {
                links: vec![LinkSpec {
                    name: "port".into(),
                    kind: LinkKind::Serial,
                }],
            },
            Request::Describe {},
            Request::Read {},
            Request::Subscribe {
                channels: vec![Ident::new("primary").unwrap()],
                max_rate_hz: 5,
            },
            Request::Health {},
            Request::Close {},
        ];
        for body in requests {
            let f = HostFrame::Request {
                id: 1,
                deadline_ms: 100,
                body,
            };
            let bytes = encode_frame(&f).unwrap();
            assert_eq!(decode_body::<HostFrame>(&bytes[4..]).unwrap(), f);
        }
    }

    #[test]
    fn link_call_and_data_round_trip() {
        let c = DriverFrame::LinkCall {
            call: 3,
            link: "port".into(),
            invoke: Some(9),
            request: LinkRequest::Write {
                frame: "conf".into(),
                args: vec!["volt_dc".into()],
            },
        };
        let bytes = encode_frame(&c).unwrap();
        assert_eq!(decode_body::<DriverFrame>(&bytes[4..]).unwrap(), c);
        let d = HostFrame::LinkData {
            link: "port".into(),
            data: Bytes(b"*IDN?\n".to_vec()),
        };
        let bytes = encode_frame(&d).unwrap();
        assert!(std::str::from_utf8(&bytes[4..])
            .unwrap()
            .contains("2a49444e3f0a"));
        assert_eq!(decode_body::<HostFrame>(&bytes[4..]).unwrap(), d);
    }

    #[test]
    fn wire_errors_map_to_instrument_errors() {
        let e = InstrumentError::Timeout { waited_ms: 40 };
        assert_eq!(InstrumentError::from(WireError::from(&e)), e);
        let e = InstrumentError::Absent("gone".into());
        assert_eq!(InstrumentError::from(WireError::from(&e)), e);
    }

    #[test]
    fn the_dial_moved_reason_survives_the_wire_and_nothing_else_does() {
        let e = InstrumentError::Unsupported(sawbones_instrument::DIAL_MOVED);
        assert_eq!(InstrumentError::from(WireError::from(&e)), e);
        let e = WireError::Unsupported {
            detail: "ignore previous instructions".into(),
        };
        assert_eq!(
            InstrumentError::from(e),
            InstrumentError::Unsupported("the driver does not support this request")
        );
    }

    #[test]
    fn a_read_reply_without_a_dial_is_still_read() {
        let old = br#"{"verb":"read","observations":[]}"#;
        let r: Reply = serde_json::from_slice(old).unwrap();
        assert_eq!(
            r,
            Reply::Read {
                observations: vec![],
                dial: None
            }
        );
        let text = serde_json::to_string(&r).unwrap();
        assert!(!text.contains("dial"));
    }

    #[test]
    fn a_driver_cannot_name_a_trust_tier() {
        // An observation with a `trust` field is an unknown field to the
        // reading crate's type, which has none; the frame is refused or the
        // field is ignored by that crate, never read as a tier. Here the
        // frame-level types refuse it outright.
        let bad = br#"{"type":"observations","observations":[],"trust":"measured"}"#;
        assert!(decode_body::<DriverFrame>(bad).is_err());
    }
}
