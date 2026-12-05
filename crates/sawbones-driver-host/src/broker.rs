//! Link brokering. The host owns every link; the driver gets bytes
//! (`link_data`) and may ask for a write (`link_call`), which the host checks
//! before it touches the link.
//!
//! A write goes through, in order:
//!
//! 1. the frame must be on the admitted manifest's write list, and the host
//!    builds the bytes itself from its fixed command and typed slots
//!    (`WriteDecl::render`), which refuses `;`, line breaks and anything but
//!    printable ASCII;
//! 2. the link must be a `serial` link (a listen-only link has no write);
//! 3. the [`WriteCheck`] must allow the frame. In this step the check is a
//!    trait with a deny-all default; the SCPI safety table that implements it
//!    for meters is step 2 (`standards/`). **A family with no table gets no
//!    writes at all.**
//! 4. unless the check marks the frame a pure query, the call must carry the
//!    `id` of the `invoke` that is running now.
//!
//! Three refused writes withhold the instrument.

use std::collections::{BTreeMap, BTreeSet};

use sawbones_driver_protocol::{LinkKind, LinkRequest, LinkResult, Manifest, WriteDecl};
use sawbones_instrument::{ConfigEffect, Link, ListenLink};

/// What a frame is, to the safety table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteClass {
    /// A query with no effect on the instrument's state. Allowed outside an
    /// `invoke`.
    PureQuery,
    /// Anything else. Allowed only inside the running `invoke` it names.
    Stateful,
}

/// A write the host is about to make, for the [`WriteCheck`] to judge.
#[derive(Debug)]
pub struct WriteRequest<'a> {
    /// The driver family (the manifest's driver name).
    pub family: &'a str,
    /// The write list entry's name.
    pub frame: &'a str,
    /// The bytes the host built, with the line ending.
    pub bytes: &'a [u8],
    /// The effect class the manifest claims. The table's class can only be
    /// higher.
    pub claimed_effect: ConfigEffect,
}

/// The safety table, as the host sees it. Implemented in step 2 from reviewed
/// data under `standards/`; here a trait so the binding and the plumbing can
/// be built and tested.
pub trait WriteCheck: Send {
    /// Judges one frame. `Err` is a refusal, with a reason (host text).
    fn check(&self, request: &WriteRequest<'_>) -> Result<WriteClass, String>;
}

/// The default: no table, so no writes at all.
#[derive(Debug, Default, Clone, Copy)]
pub struct DenyAllWrites;

impl WriteCheck for DenyAllWrites {
    fn check(&self, _request: &WriteRequest<'_>) -> Result<WriteClass, String> {
        Err("no safety table for this family".into())
    }
}

/// A table of exact frames, for tests and for simple families: the bytes
/// must be listed, as a query or as a stateful write.
#[derive(Debug, Default, Clone)]
pub struct StaticWriteCheck {
    queries: BTreeSet<Vec<u8>>,
    stateful: BTreeSet<Vec<u8>>,
}

impl StaticWriteCheck {
    /// An empty table (refuses everything).
    pub fn new() -> Self {
        Self::default()
    }

    /// Allows `bytes` as a pure query.
    pub fn query(mut self, bytes: &[u8]) -> Self {
        self.queries.insert(bytes.to_vec());
        self
    }

    /// Allows `bytes` as a stateful write.
    pub fn stateful(mut self, bytes: &[u8]) -> Self {
        self.stateful.insert(bytes.to_vec());
        self
    }
}

impl WriteCheck for StaticWriteCheck {
    fn check(&self, request: &WriteRequest<'_>) -> Result<WriteClass, String> {
        if self.queries.contains(request.bytes) {
            Ok(WriteClass::PureQuery)
        } else if self.stateful.contains(request.bytes) {
            Ok(WriteClass::Stateful)
        } else {
            Err("frame is not in the safety table".into())
        }
    }
}

/// A link the host holds.
pub enum HostLink {
    /// Can be read and written (a meter's serial port).
    Serial(Box<dyn Link + Send>),
    /// Can only be read (a tap).
    Listen(Box<dyn ListenLink + Send>),
}

impl HostLink {
    /// What the driver is told this link is.
    pub fn kind(&self) -> LinkKind {
        match self {
            HostLink::Serial(_) => LinkKind::Serial,
            HostLink::Listen(_) => LinkKind::SerialListen,
        }
    }

    fn read(&mut self, buf: &mut [u8], timeout: std::time::Duration) -> std::io::Result<usize> {
        match self {
            HostLink::Serial(l) => l.read(buf, timeout),
            HostLink::Listen(l) => l.read(buf, timeout),
        }
    }
}

/// The links of one instrument, by name.
#[derive(Default)]
pub struct LinkSet {
    links: BTreeMap<String, HostLink>,
}

/// What came of reading the links once.
pub(crate) struct Pumped {
    /// `(link name, bytes)` read.
    pub data: Vec<(String, Vec<u8>)>,
    /// Links whose read failed.
    pub errors: u64,
}

impl LinkSet {
    /// No links.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a link under `name`.
    pub fn with(mut self, name: &str, link: HostLink) -> Self {
        self.links.insert(name.to_owned(), link);
        self
    }

    /// The names and kinds, for `probe` and `open`.
    pub fn specs(&self) -> Vec<sawbones_driver_protocol::LinkSpec> {
        self.links
            .iter()
            .map(|(name, l)| sawbones_driver_protocol::LinkSpec {
                name: name.clone(),
                kind: l.kind(),
            })
            .collect()
    }

    /// Reads whatever each link has right now, without waiting.
    pub(crate) fn pump(&mut self) -> Pumped {
        let mut out = Pumped {
            data: Vec::new(),
            errors: 0,
        };
        let mut buf = [0u8; 512];
        for (name, link) in &mut self.links {
            match link.read(&mut buf, std::time::Duration::from_millis(1)) {
                Ok(0) => {}
                Ok(n) => out.data.push((name.clone(), buf[..n].to_vec())),
                Err(_) => out.errors += 1,
            }
        }
        out
    }

    /// Handles one driver link call. The second value is true if the call
    /// was a refused write (counted by the caller).
    pub(crate) fn handle_call(
        &mut self,
        manifest: &Manifest,
        check: &dyn WriteCheck,
        running_invoke: Option<u64>,
        link: &str,
        invoke: Option<u64>,
        request: &LinkRequest,
    ) -> (LinkResult, bool) {
        let refuse = |reason: &str| {
            (
                LinkResult::Refused {
                    reason: reason.to_owned(),
                },
                true,
            )
        };
        let LinkRequest::Write { frame, args } = request else {
            return (
                LinkResult::Failed {
                    reason: "sysfs and command links are not available in this build".into(),
                },
                false,
            );
        };
        let Some(decl) = manifest.write(frame) else {
            return refuse("frame is not on the manifest's write list");
        };
        let bytes: Vec<u8> = match WriteDecl::render(decl, args) {
            Ok(b) => b,
            Err(e) => return refuse(&e),
        };
        let Some(HostLink::Serial(_)) = self.links.get(link) else {
            return refuse("link is unknown or cannot be written");
        };
        let class = match check.check(&WriteRequest {
            family: &manifest.driver.name,
            frame,
            bytes: &bytes,
            claimed_effect: decl.effect,
        }) {
            Ok(c) => c,
            Err(reason) => return refuse(&reason),
        };
        if class == WriteClass::Stateful && (invoke.is_none() || invoke != running_invoke) {
            return refuse("a write that changes state needs the running invoke");
        }
        let Some(HostLink::Serial(l)) = self.links.get_mut(link) else {
            return refuse("link is unknown or cannot be written");
        };
        match l.write_all(&bytes) {
            Ok(()) => (LinkResult::Written, false),
            Err(e) => (
                LinkResult::Failed {
                    reason: format!("write failed: {}", e.kind()),
                },
                false,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simkit::SIM_MANIFEST;
    use sawbones_instrument::{ScriptedLink, Step};

    fn manifest() -> Manifest {
        Manifest::parse(SIM_MANIFEST.as_bytes()).unwrap()
    }

    fn write(frame: &str, args: &[&str]) -> LinkRequest {
        LinkRequest::Write {
            frame: frame.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
        }
    }

    fn links(steps: Vec<Step>) -> LinkSet {
        LinkSet::new().with("port", HostLink::Serial(Box::new(ScriptedLink::new(steps))))
    }

    fn refused(r: &(LinkResult, bool)) -> bool {
        r.1 && matches!(r.0, LinkResult::Refused { .. })
    }

    #[test]
    fn a_query_passes_anywhere_and_a_stateful_write_needs_the_running_invoke() {
        let m = manifest();
        let check = StaticWriteCheck::new()
            .query(b"*IDN?\n")
            .stateful(b"CONF:res\n");
        let mut set = links(vec![
            Step::Expect(b"*IDN?\n".to_vec()),
            Step::Expect(b"CONF:res\n".to_vec()),
        ]);
        let q = set.handle_call(&m, &check, None, "port", None, &write("idn", &[]));
        assert_eq!(q, (LinkResult::Written, false));
        let c = write("conf", &["res"]);
        // No invoke named, or one that is not the running one, or none running.
        assert!(refused(&set.handle_call(
            &m,
            &check,
            Some(5),
            "port",
            None,
            &c
        )));
        assert!(refused(&set.handle_call(
            &m,
            &check,
            Some(5),
            "port",
            Some(4),
            &c
        )));
        assert!(refused(&set.handle_call(
            &m,
            &check,
            None,
            "port",
            Some(5),
            &c
        )));
        let ok = set.handle_call(&m, &check, Some(5), "port", Some(5), &c);
        assert_eq!(ok, (LinkResult::Written, false));
    }

    #[test]
    fn unknown_frames_bad_slots_and_unknown_links_are_refused() {
        let m = manifest();
        let check = StaticWriteCheck::new()
            .query(b"*IDN?\n")
            .stateful(b"CONF:res\n");
        let mut set = links(vec![]);
        for (link, req) in [
            ("port", write("reset", &[])),
            ("port", write("conf", &["res;*RST"])),
            ("port", write("conf", &["curr"])),
            ("port", write("conf", &[])),
            ("nope", write("idn", &[])),
        ] {
            assert!(refused(&set.handle_call(
                &m,
                &check,
                Some(1),
                link,
                Some(1),
                &req
            )));
        }
    }

    #[test]
    fn a_listen_link_cannot_be_written_and_no_table_means_no_writes() {
        let m = manifest();
        let mut tap = LinkSet::new().with(
            "port",
            HostLink::Listen(Box::new(ScriptedLink::new(vec![]))),
        );
        let allow = StaticWriteCheck::new().query(b"*IDN?\n");
        assert!(refused(&tap.handle_call(
            &m,
            &allow,
            None,
            "port",
            None,
            &write("idn", &[])
        )));
        let mut set = links(vec![]);
        assert!(refused(&set.handle_call(
            &m,
            &DenyAllWrites,
            None,
            "port",
            None,
            &write("idn", &[])
        )));
    }

    #[test]
    fn sysfs_and_command_calls_are_not_available_yet() {
        let m = manifest();
        let mut set = links(vec![]);
        let r = set.handle_call(
            &m,
            &DenyAllWrites,
            None,
            "port",
            None,
            &LinkRequest::ReadSysfs {
                attribute: "name".into(),
            },
        );
        assert!(matches!(r.0, LinkResult::Failed { .. }));
    }
}
