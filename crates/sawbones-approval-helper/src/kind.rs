//! The closed list of kinds of approval (design section 23, question 13).
//!
//! Each kind has its own key and its own signature namespace, so a signature
//! from one kind's key can never stand for another kind. The words the owner
//! sees are fixed here, in code. No agent writes any of them.

/// One kind of approval. Closed: a new kind is a code change and a design
/// change, never a runtime string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// A serial send, or the settle of a stuck port.
    SerialSend,
    /// Promotion of a port, or one named command, to `free`.
    PromoteFree,
    /// A signature on the bench configuration.
    ConfigSign,
    /// A timed root window on the brain.
    RootWindow,
    /// A build install.
    BuildInstall,
}

impl Kind {
    /// Every kind, in a fixed order.
    pub const ALL: [Kind; 5] = [
        Kind::SerialSend,
        Kind::PromoteFree,
        Kind::ConfigSign,
        Kind::RootWindow,
        Kind::BuildInstall,
    ];

    /// The word the daemon uses for this kind in a request.
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Kind::SerialSend => "serial_send",
            Kind::PromoteFree => "promote_free",
            Kind::ConfigSign => "config_sign",
            Kind::RootWindow => "root_window",
            Kind::BuildInstall => "build_install",
        }
    }

    /// The kind for a word from the daemon, or `None` for anything else.
    #[must_use]
    pub fn from_wire(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.wire_name() == name)
    }

    /// The OpenSSH signature namespace for this kind. The send and
    /// configuration namespaces are the ones the brain already checks
    /// (`sawbones-serial-send`, `sawbones-config`). The allowed-signers file
    /// lists each key for exactly one of these.
    #[must_use]
    pub const fn namespace(self) -> &'static str {
        match self {
            Kind::SerialSend => "sawbones-serial-send",
            Kind::PromoteFree => "sawbones-promote-free",
            Kind::ConfigSign => "sawbones-config",
            Kind::RootWindow => "sawbones-root-window",
            Kind::BuildInstall => "sawbones-build-install",
        }
    }

    /// The label of this kind's key, so the owner can tell the keys apart.
    #[must_use]
    pub const fn key_label(self) -> &'static str {
        match self {
            Kind::SerialSend => "sawbones-key-serial-send",
            Kind::PromoteFree => "sawbones-key-promote-free",
            Kind::ConfigSign => "sawbones-key-config",
            Kind::RootWindow => "sawbones-key-root-window",
            Kind::BuildInstall => "sawbones-key-build-install",
        }
    }

    /// The fixed words that open the prompt. Written here, never by the
    /// agent. Capitals and no punctuation the display could misread.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Kind::SerialSend => "SEND OR SETTLE ON A SERIAL PORT",
            Kind::PromoteFree => "PROMOTE A PORT OR COMMAND TO FREE",
            Kind::ConfigSign => "SIGN THE BENCH CONFIGURATION",
            Kind::RootWindow => "OPEN A ROOT WINDOW ON THE BRAIN",
            Kind::BuildInstall => "INSTALL A BUILD",
        }
    }

    /// Whether a request of this kind names a serial port, and so carries a
    /// power flag and a mark. The energy line of #325 is replaced by these.
    #[must_use]
    pub const fn names_a_port(self) -> bool {
        matches!(self, Kind::SerialSend | Kind::PromoteFree)
    }
}
