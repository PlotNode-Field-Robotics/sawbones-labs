//! Typed consent for every operation that acts on the network (convention 8,
//! issue #323).
//!
//! Three operations here do more than read:
//!
//! | Operation | Effect | Consent |
//! | --- | --- | --- |
//! | `ethtool --cable-test` | takes the link down while it runs | [`Disruption::link_down`] |
//! | `iperf3 -c` | sends traffic at a host, up to a stated rate for a stated time | [`Disruption::traffic`] |
//! | `iw dev <if> scan` and `scan passive` | triggers a radio scan; `scan` sends probe requests | [`Disruption::radio_transmit`] |
//!
//! A [`Disruption`] cannot be built except through those constructors, each of
//! which names what happens. It is **not** `Clone` or `Copy`: every acting call
//! takes one by value, so one decision covers one call. The command builders
//! ([`crate::cable::cable_test_command`], [`crate::iperf::IperfRequest::command`],
//! [`crate::wifi::scan_command`]) check it against the command they are about
//! to build, so a consent for one interface does not cover another, and a
//! consent for one target does not cover another. A runner cannot be handed an
//! acting command line without passing through that check.
//!
//! Passive reads take no consent: sysfs link state, `ethtool -S`,
//! `iw ... scan dump` and `iw list`.
//!
//! Whether to grant a consent is the host's decision (approvals, hazard
//! classes). This module only makes the request unmistakable and checks that
//! it matches.

use thiserror::Error;

use sawbones_instrument::InstrumentError;

use crate::args::{Interface, Target, TestSeconds, UdpMbit};

/// What a [`Disruption`] allows, for the host to class it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DisruptionEffect {
    /// Takes an interface's link down.
    LinkDown,
    /// Sends traffic at a host.
    Traffic,
    /// Triggers a radio scan, which may transmit.
    RadioTransmit,
}

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    LinkDown {
        interface: Interface,
        management_link_ok: bool,
    },
    Traffic {
        target: Target,
        max_mbit: UdpMbit,
        seconds: TestSeconds,
    },
    RadioTransmit {
        interface: Interface,
    },
}

/// The owner's decision that one acting operation may run, and exactly which.
///
/// Built only through [`Disruption::link_down`],
/// [`Disruption::link_down_on_management_link`], [`Disruption::traffic`] and
/// [`Disruption::radio_transmit`]. Not `Clone`.
#[derive(Debug, PartialEq, Eq)]
pub struct Disruption(Kind);

impl Disruption {
    /// Consent to take `interface`'s link down for a cable test. Refused for
    /// the interface the host named as the brain's management link; use
    /// [`Disruption::link_down_on_management_link`] for that one.
    pub fn link_down(interface: Interface) -> Self {
        Self(Kind::LinkDown {
            interface,
            management_link_ok: false,
        })
    }

    /// Consent to take `interface`'s link down **even though it carries the
    /// brain's own management link**. The host's session over that link drops
    /// while the test runs.
    pub fn link_down_on_management_link(interface: Interface) -> Self {
        Self(Kind::LinkDown {
            interface,
            management_link_ok: true,
        })
    }

    /// Consent to send traffic to `target` at no more than `max_mbit` for no
    /// more than `seconds`. A TCP test must carry a rate limit at or under
    /// `max_mbit`; a UDP test's offered rate must be at or under it.
    pub fn traffic(target: Target, max_mbit: UdpMbit, seconds: TestSeconds) -> Self {
        Self(Kind::Traffic {
            target,
            max_mbit,
            seconds,
        })
    }

    /// Consent to trigger a scan on `interface`. Covers `scan passive` as well
    /// as `scan`: whether a passive scan transmits nothing on every channel is
    /// not verified, so both take this consent.
    pub fn radio_transmit(interface: Interface) -> Self {
        Self(Kind::RadioTransmit { interface })
    }

    /// What this consent allows.
    pub fn effect(&self) -> DisruptionEffect {
        match self.0 {
            Kind::LinkDown { .. } => DisruptionEffect::LinkDown,
            Kind::Traffic { .. } => DisruptionEffect::Traffic,
            Kind::RadioTransmit { .. } => DisruptionEffect::RadioTransmit,
        }
    }

    /// Checks a link-down consent against the interface about to be tested
    /// and the host's management interface, if it named one.
    pub(crate) fn authorise_link_down(
        &self,
        interface: &Interface,
        management: Option<&Interface>,
    ) -> Result<(), ConsentError> {
        match &self.0 {
            Kind::LinkDown {
                interface: allowed,
                management_link_ok,
            } => {
                if allowed != interface {
                    return Err(ConsentError::WrongInterface);
                }
                if management == Some(interface) && !management_link_ok {
                    return Err(ConsentError::ManagementLink);
                }
                Ok(())
            }
            _ => Err(ConsentError::WrongEffect),
        }
    }

    /// Checks a traffic consent against the run about to be built. `rate` is
    /// the offered UDP rate or the TCP limit, if the request has one.
    pub(crate) fn authorise_traffic(
        &self,
        target: &Target,
        seconds: TestSeconds,
        rate: Option<UdpMbit>,
    ) -> Result<(), ConsentError> {
        match &self.0 {
            Kind::Traffic {
                target: allowed,
                max_mbit,
                seconds: max_seconds,
            } => {
                if allowed != target {
                    return Err(ConsentError::WrongTarget);
                }
                if seconds.get() > max_seconds.get() {
                    return Err(ConsentError::TooLong);
                }
                match rate {
                    None => Err(ConsentError::RateNotLimited),
                    Some(r) if r.get() > max_mbit.get() => Err(ConsentError::RateTooHigh),
                    Some(_) => Ok(()),
                }
            }
            _ => Err(ConsentError::WrongEffect),
        }
    }

    /// Checks a radio consent against the interface about to be scanned.
    pub(crate) fn authorise_radio(&self, interface: &Interface) -> Result<(), ConsentError> {
        match &self.0 {
            Kind::RadioTransmit { interface: allowed } => {
                if allowed == interface {
                    Ok(())
                } else {
                    Err(ConsentError::WrongInterface)
                }
            }
            _ => Err(ConsentError::WrongEffect),
        }
    }
}

/// Why a consent did not cover a command. Fixed text; carries nothing a tool
/// printed. Not a fault of the instrument: it does not count against health.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ConsentError {
    /// No consent was given for an operation that needs one.
    #[error("this operation needs a consent and none was given")]
    Missing,
    /// The consent is for a different kind of operation.
    #[error("the consent is for a different operation")]
    WrongEffect,
    /// The consent names a different interface.
    #[error("the consent names a different interface")]
    WrongInterface,
    /// The consent names a different target.
    #[error("the consent names a different target")]
    WrongTarget,
    /// The run is longer than the consent allows.
    #[error("the run is longer than the consent allows")]
    TooLong,
    /// The run has no rate limit, so its rate is not bounded.
    #[error("the run has no rate limit")]
    RateNotLimited,
    /// The run's rate is above the consent's.
    #[error("the run's rate is above the consent's")]
    RateTooHigh,
    /// The interface carries the brain's management link and the consent does
    /// not say it may go down.
    #[error("the interface carries the management link and the consent does not cover it")]
    ManagementLink,
}

impl From<ConsentError> for InstrumentError {
    fn from(e: ConsentError) -> Self {
        InstrumentError::Unsupported(match e {
            ConsentError::Missing => "this operation needs a consent and none was given",
            ConsentError::WrongEffect => "the consent is for a different operation",
            ConsentError::WrongInterface => "the consent names a different interface",
            ConsentError::WrongTarget => "the consent names a different target",
            ConsentError::TooLong => "the run is longer than the consent allows",
            ConsentError::RateNotLimited => "the run has no rate limit",
            ConsentError::RateTooHigh => "the run's rate is above the consent's",
            ConsentError::ManagementLink => {
                "the interface carries the management link and the consent does not cover it"
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i(n: &str) -> Interface {
        Interface::new(n).unwrap()
    }
    fn t(n: &str) -> Target {
        Target::new(n).unwrap()
    }
    fn secs(n: u16) -> TestSeconds {
        TestSeconds::new(n).unwrap()
    }
    fn mbit(n: u16) -> UdpMbit {
        UdpMbit::new(n).unwrap()
    }

    #[test]
    fn effects_are_reported() {
        assert_eq!(
            Disruption::link_down(i("eth0")).effect(),
            DisruptionEffect::LinkDown
        );
        assert_eq!(
            Disruption::link_down_on_management_link(i("eth0")).effect(),
            DisruptionEffect::LinkDown
        );
        assert_eq!(
            Disruption::traffic(t("192.0.2.5"), mbit(10), secs(5)).effect(),
            DisruptionEffect::Traffic
        );
        assert_eq!(
            Disruption::radio_transmit(i("wlan1")).effect(),
            DisruptionEffect::RadioTransmit
        );
    }

    #[test]
    fn link_down_covers_only_its_interface() {
        let c = Disruption::link_down(i("eth0"));
        assert_eq!(c.authorise_link_down(&i("eth0"), None), Ok(()));
        assert_eq!(
            c.authorise_link_down(&i("eth1"), None),
            Err(ConsentError::WrongInterface)
        );
    }

    #[test]
    fn the_management_link_needs_the_explicit_consent() {
        let plain = Disruption::link_down(i("eth0"));
        assert_eq!(
            plain.authorise_link_down(&i("eth0"), Some(&i("eth0"))),
            Err(ConsentError::ManagementLink)
        );
        // A different management interface does not block this one.
        assert_eq!(
            plain.authorise_link_down(&i("eth0"), Some(&i("wlan0"))),
            Ok(())
        );
        let explicit = Disruption::link_down_on_management_link(i("eth0"));
        assert_eq!(
            explicit.authorise_link_down(&i("eth0"), Some(&i("eth0"))),
            Ok(())
        );
        // The explicit consent still names one interface.
        assert_eq!(
            explicit.authorise_link_down(&i("eth1"), Some(&i("eth0"))),
            Err(ConsentError::WrongInterface)
        );
    }

    #[test]
    fn traffic_is_bounded_by_target_time_and_rate() {
        let c = Disruption::traffic(t("192.0.2.5"), mbit(100), secs(10));
        let ok = |target: &str, s: u16, r: Option<u16>| {
            c.authorise_traffic(&t(target), secs(s), r.map(mbit))
        };
        assert_eq!(ok("192.0.2.5", 10, Some(100)), Ok(()));
        assert_eq!(ok("192.0.2.5", 1, Some(1)), Ok(()));
        assert_eq!(
            ok("192.0.2.6", 10, Some(100)),
            Err(ConsentError::WrongTarget)
        );
        assert_eq!(ok("192.0.2.5", 11, Some(100)), Err(ConsentError::TooLong));
        assert_eq!(
            ok("192.0.2.5", 10, Some(101)),
            Err(ConsentError::RateTooHigh)
        );
        assert_eq!(ok("192.0.2.5", 10, None), Err(ConsentError::RateNotLimited));
    }

    #[test]
    fn radio_covers_only_its_interface() {
        let c = Disruption::radio_transmit(i("wlan1"));
        assert_eq!(c.authorise_radio(&i("wlan1")), Ok(()));
        assert_eq!(
            c.authorise_radio(&i("wlan0")),
            Err(ConsentError::WrongInterface)
        );
    }

    #[test]
    fn a_consent_for_one_effect_never_covers_another() {
        let link = Disruption::link_down(i("eth0"));
        let traffic = Disruption::traffic(t("192.0.2.5"), mbit(10), secs(5));
        let radio = Disruption::radio_transmit(i("eth0"));
        assert_eq!(
            link.authorise_traffic(&t("192.0.2.5"), secs(5), Some(mbit(10))),
            Err(ConsentError::WrongEffect)
        );
        assert_eq!(
            link.authorise_radio(&i("eth0")),
            Err(ConsentError::WrongEffect)
        );
        assert_eq!(
            traffic.authorise_link_down(&i("eth0"), None),
            Err(ConsentError::WrongEffect)
        );
        assert_eq!(
            traffic.authorise_radio(&i("eth0")),
            Err(ConsentError::WrongEffect)
        );
        assert_eq!(
            radio.authorise_link_down(&i("eth0"), None),
            Err(ConsentError::WrongEffect)
        );
        assert_eq!(
            radio.authorise_traffic(&t("192.0.2.5"), secs(5), Some(mbit(10))),
            Err(ConsentError::WrongEffect)
        );
    }

    #[test]
    fn every_refusal_maps_to_a_fixed_unsupported_text() {
        for e in [
            ConsentError::Missing,
            ConsentError::WrongEffect,
            ConsentError::WrongInterface,
            ConsentError::WrongTarget,
            ConsentError::TooLong,
            ConsentError::RateNotLimited,
            ConsentError::RateTooHigh,
            ConsentError::ManagementLink,
        ] {
            match InstrumentError::from(e) {
                InstrumentError::Unsupported(text) => assert_eq!(text, e.to_string()),
                other => panic!("{other:?}"),
            }
        }
    }
}
