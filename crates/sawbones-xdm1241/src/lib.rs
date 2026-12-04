//! # sawbones-xdm1241: PROVISIONAL
//!
//! The read-only reader for the OWON XDM1241 bench multimeter (and its mains
//! sibling, the XDM1041), built on `sawbones-instrument`. The meter talks
//! SCPI-style text over a CH340 USB serial chip at 115200 8N1.
//!
//! **Status.** Written from OWON's programming manual and community notes
//! before the meter arrived. **It has not been run against a real meter.**
//! Every fact about the meter's behaviour is marked "to verify" next to its
//! source in [`protocol`] and [`reader`].
//!
//! ## What is here
//!
//! - [`Xdm1241`]: implements `Instrument` (identify, poll, health) and
//!   `Configurable` (function, range, rate). It is handed a `Link` and a
//!   `Clock`; it never opens a device and never reads the system clock.
//!   It sends only fixed commands from this crate, and nothing outside it
//!   can reach the link mutably (#323).
//! - [`protocol`]: the command words and pure, panic-free parsers over raw
//!   bytes ([`parse_idn`], [`parse_function`], [`parse_measurement`] and
//!   friends), ready for fuzz targets.
//! - [`number`]: [`scientific_to_plain`], an exact, float-free converter
//!   from `5.0123E+00` to `5.0123`, bounded against hostile exponents.
//! - [`sim`]: [`SimMeter`], a simulated meter implementing `Link`, for host
//!   and end-to-end tests, driven mid-session through a [`SimControl`].
//!
//! ## Observations
//!
//! A poll gives `<id>/primary` and, when the sub display is on,
//! `<id>/secondary`, with source ids built by `vocab::source_id`. The
//! quantity and unit come from `sawbones_instrument::vocab`:
//!
//! | Function | Quantity | Unit | Unit basis |
//! | --- | --- | --- | --- |
//! | DC volts, diode test | `volt_dc` | `V` | declared by source |
//! | AC volts | `volt_ac` | `V` | declared by source |
//! | DC, AC current | `curr_dc`, `curr_ac` | `A` | declared by source |
//! | resistance, continuity | `res` | `Ω` | declared by source |
//! | capacitance | `cap` | `F` | declared by source |
//! | frequency, period | `freq`, `period` | `Hz`, `s` | declared by source |
//! | temperature | `temp` | `°C` if the operator set it, else none | inferred from name, else unknown |
//!
//! The basis is `DeclaredBySource` only because the meter answers `FUNC?`
//! and the function fixes the unit. Temperature is different: the meter can
//! show °C, °F or K and cannot be asked which, so the unit comes from
//! [`Settings::temp_unit`]. Continuity and diode test drive a test current;
//! the function is kept typed in [`PollReport`] so the host can class it.
//! An overload is never a value: no observation is made and
//! [`Xdm1241::last_poll`] reports it. Observations carry no trust tier.
//!
//! ## Identity
//!
//! The first poll identifies the meter if the host has not. `*IDN?` is asked
//! again every [`Settings::identity_check_every`] polls and after any failed
//! call, before readings are served. A changed identity latches: health reads
//! `Faulted` and every later call returns `IdentityChanged`.

//! ## What is not here
//!
//! Opening the serial port (the host does that), the meter's on-board
//! logging, maths modes, the 4-wire and RTD settings, and anything that acts
//! on the thing under test. Changing the function to resistance,
//! continuity, diode, capacitance or a current function is classed
//! `AppliesStimulus`; the host decides whether to allow it.

#![forbid(unsafe_code)]

pub mod number;
pub mod protocol;
pub mod reader;
pub mod sim;

pub use number::{scientific_to_plain, NumberError, SciNumber};
pub use protocol::{
    parse_ack, parse_auto, parse_function, parse_idn, parse_measurement, parse_range, parse_rate,
    Function, Idn, Measurement, Model, ParseError, Rate,
};
pub use reader::{ChannelStatus, PollReport, Settings, TempUnit, Xdm1241, DIAL_MOVED};
pub use sim::{Effect, EffectCause, SetFault, SimControl, SimMeter};
