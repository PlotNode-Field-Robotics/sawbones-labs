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
//!   It sends only fixed commands from this crate.
//! - [`protocol`]: the command words and pure, panic-free parsers over raw
//!   bytes ([`parse_idn`], [`parse_function`], [`parse_measurement`] and
//!   friends), ready for fuzz targets.
//! - [`number`]: [`scientific_to_plain`], an exact, float-free converter
//!   from `5.0123E+00` to `5.0123`, bounded against hostile exponents.
//! - [`sim`]: [`SimMeter`], a simulated meter implementing `Link`, for host
//!   and end-to-end tests.
//!
//! ## Observations
//!
//! A poll gives `<id>/primary` and, when the sub display is on,
//! `<id>/secondary`. The quantity is the function (`volt_dc`, `volt_ac`,
//! `curr_dc`, `curr_ac`, `res`, `cont`, `diode`, `cap`, `freq`, `period`,
//! `temp`) and the unit its SI symbol, declared by the source. Temperature
//! has no unit: the meter can show °C, °F or K and cannot be asked which.
//! An overload is never a value: no observation is made and
//! [`Xdm1241::last_poll`] reports it. Observations carry no trust tier.
//!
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
pub use reader::{ChannelStatus, PollReport, Settings, Xdm1241};
pub use sim::SimMeter;
