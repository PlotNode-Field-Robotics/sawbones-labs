//! DS18B20 probes through the kernel's `w1_therm` driver.
//!
//! Sources (read on 2 December 2026):
//!
//! - <https://raw.githubusercontent.com/torvalds/linux/master/Documentation/w1/slaves/w1_therm.rst>:
//!   `temperature` is millidegrees Celsius and may be empty during a bulk
//!   conversion; `w1_slave` returns two lines, the first with nine hex bytes,
//!   a CRC and `YES` or `NO`, the second with the retained bytes and
//!   `t=<millidegrees>`; with the right `features` bit the driver reports a
//!   conversion error for the 85.00 degree power-up value.
//! - <https://raw.githubusercontent.com/torvalds/linux/master/drivers/w1/slaves/w1_therm.c>:
//!   family code 0x28 is bound to the DS18B20 operations (the GX20MH01 shares
//!   it); a failed conversion or CRC through `temperature` returns zero bytes
//!   (an empty file); the hwmon path returns `-EIO` on a CRC failure.
//!
//! What is NOT a reading:
//!
//! - A `w1_slave` first line ending `NO`, or whose CRC does not match the nine
//!   bytes (checked again here with the Dallas CRC-8): malformed.
//! - An empty `temperature` file: malformed (the kernel's way of saying the
//!   conversion or CRC failed).
//! - `85000`, the value a DS18B20 holds at power-up before its first
//!   conversion: rejected. A probe really at exactly 85.000 degrees is dropped
//!   as well; that is the price of never reporting the power-up value, and the
//!   neighbouring polls show the difference.
//! - Anything outside the part's -55 to 125 degree range: malformed.
//!
//! The 1-Wire id (`28-` and twelve hex digits, the directory name) is the
//! serial. It is kept in `Identity::serial` as outside text and nowhere else:
//! not in the instrument id (default ids are `ds18b20-0`, `ds18b20-1`, ...),
//! not in provenance (`broker` is the operator's label), not in error text.
//! A counterfeit or a GX20MH01 shares the family code, so the model is
//! recorded only as the family.

use std::sync::Arc;

use sawbones_instrument::sysfs::SysfsDir;
use sawbones_instrument::{Clock, Health, Identity, Instrument, InstrumentError, InstrumentKind};
use sawbones_reading::{Ident, Observation, WorldText};

use sawbones_instrument::vocab::{quantity, unit};

use crate::core::{malformed, parse_int, utf8, world, Core};
use crate::decimal::milli_to_decimal;
use crate::discover::is_ds18b20_dir_name;

/// Channel of the probe's reading (`<id>/probe`).
pub const CHANNEL_PROBE: &str = "probe";

/// The value a DS18B20 holds at power-up, in millidegrees. Never a reading.
pub const POWER_ON_MILLI: i64 = 85_000;

/// The part's measuring range in millidegrees (datasheet, to verify).
pub const RANGE_MILLI: (i64, i64) = (-55_000, 125_000);

/// Default stated bound on a reading's age: a 12-bit conversion takes up to
/// 750 ms (datasheet, to verify) and the driver converts on read.
pub const DS18B20_UNCERTAINTY_NS: u64 = 1_000_000_000;

/// Which attribute a [`Ds18b20`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Ds18b20Source {
    /// `temperature`, and `w1_slave` only if `temperature` does not exist
    /// (older kernels).
    #[default]
    Auto,
    /// Only `temperature`.
    Temperature,
    /// Only `w1_slave`, which carries the CRC verdict.
    W1Slave,
}

/// One DS18B20 probe. One reader per `28-*` directory.
pub struct Ds18b20 {
    core: Core,
    source: Ds18b20Source,
}

impl Ds18b20 {
    /// `dir` is `/sys/bus/w1/devices/28-xxxxxxxxxxxx` (list them with
    /// [`crate::discover_ds18b20`]). `endpoint` is the operator's label for
    /// the probe (for example `1-wire bus, probe 0`). It goes in the identity
    /// and in provenance, and it must not be the directory path: that path
    /// holds the probe's serial. `InvalidId` if `id` breaks the instrument
    /// id rules; see [`crate::ds18b20_default_id`] for the default ids.
    pub fn new(
        id: Ident,
        endpoint: impl Into<String>,
        dir: SysfsDir,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, InstrumentError> {
        Ok(Self {
            core: Core::new(id, endpoint, dir, clock, DS18B20_UNCERTAINTY_NS)?,
            source: Ds18b20Source::Auto,
        })
    }

    /// Chooses the attribute to read.
    pub fn with_source(mut self, source: Ds18b20Source) -> Self {
        self.source = source;
        self
    }

    /// Sets the stated bound on how old a reading may be on receipt.
    pub fn with_uncertainty_ns(mut self, uncertainty_ns: u64) -> Self {
        self.core.uncertainty_ns = uncertainty_ns;
        self
    }

    fn read_identity(&self) -> Result<Identity, InstrumentError> {
        let dir_name = self
            .core
            .dir
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();
        if !is_ds18b20_dir_name(&dir_name) {
            return Err(malformed(dir_name.as_bytes()));
        }
        // The kernel's `name` attribute is the same id. If it is there and
        // differs from the directory name, something is wrong.
        match self.core.read_attr("name") {
            Ok(raw) => {
                if utf8(&raw)?.trim() != dir_name {
                    return Err(malformed(&raw));
                }
            }
            Err(InstrumentError::Absent(_)) => {}
            Err(e) => return Err(e),
        }
        // The 1-Wire id is the serial and appears only here, as outside
        // text. It is not repeated in `claimed`, the endpoint, provenance,
        // error text or any source id.
        Ok(self.core.identity(
            None,
            Some(WorldText::new("w1-family-28", 32)),
            Some(world(&dir_name)),
        ))
    }

    fn read_temperature_attr(
        &self,
        now: sawbones_reading::UtcNanos,
    ) -> Result<Observation, InstrumentError> {
        let raw = self.core.read_attr("temperature")?;
        let milli = parse_int(&raw)?;
        self.milli_observation(now, milli, "temperature", &raw)
    }

    fn read_w1_slave(
        &self,
        now: sawbones_reading::UtcNanos,
    ) -> Result<Observation, InstrumentError> {
        let raw = self.core.read_attr("w1_slave")?;
        let milli = parse_w1_slave(&raw)?;
        self.milli_observation(now, milli, "w1_slave", &raw)
    }

    fn milli_observation(
        &self,
        now: sawbones_reading::UtcNanos,
        milli: i64,
        attr: &str,
        raw: &[u8],
    ) -> Result<Observation, InstrumentError> {
        if milli == POWER_ON_MILLI {
            return Err(InstrumentError::Rejected(WorldText::from_bytes_lossy(
                raw,
                sawbones_instrument::RAW_TEXT_MAX_BYTES,
            )));
        }
        if milli < RANGE_MILLI.0 || milli > RANGE_MILLI.1 {
            return Err(malformed(raw));
        }
        self.core.observation(
            now,
            (CHANNEL_PROBE, quantity::TEMP, unit::CELSIUS),
            &milli_to_decimal(milli),
            attr,
            raw,
        )
    }
}

impl Instrument for Ds18b20 {
    fn id(&self) -> &Ident {
        &self.core.id
    }

    fn kind(&self) -> InstrumentKind {
        self.core.kind
    }

    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        let now = self.core.now();
        let read = self.read_identity();
        self.core.settle_identity(now, read)
    }

    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        self.core.refuse_if_identity_changed()?;
        let identity = self.read_identity();
        let now = self.core.begin_poll(identity)?;
        let result = match self.source {
            Ds18b20Source::Temperature => self.read_temperature_attr(now),
            Ds18b20Source::W1Slave => self.read_w1_slave(now),
            Ds18b20Source::Auto => match self.read_temperature_attr(now) {
                Err(InstrumentError::Absent(_)) => self.read_w1_slave(now),
                other => other,
            },
        };
        self.core.finish(now, vec![result])
    }

    fn health(&self) -> Health {
        self.core.health()
    }
}

/// The Dallas/Maxim CRC-8 (polynomial x^8 + x^5 + x^4 + 1, reflected 0x8C)
/// over `data`. Over the first eight scratchpad bytes it gives the ninth.
pub fn crc8_maxim(data: &[u8]) -> u8 {
    let mut crc: u8 = 0;
    for &byte in data {
        let mut b = byte;
        for _ in 0..8 {
            let mix = (crc ^ b) & 1;
            crc >>= 1;
            if mix != 0 {
                crc ^= 0x8C;
            }
            b >>= 1;
        }
    }
    crc
}

/// Nine hex bytes at the start of a `w1_slave` line.
fn hex_bytes(tokens: &[&str]) -> Option<[u8; 9]> {
    if tokens.len() < 9 {
        return None;
    }
    let mut out = [0u8; 9];
    for (slot, token) in out.iter_mut().zip(tokens) {
        if token.len() != 2 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *slot = u8::from_str_radix(token, 16).ok()?;
    }
    Some(out)
}

/// Parses the two-line `w1_slave` form and returns millidegrees.
///
/// ```text
/// 72 01 4b 46 7f ff 0e 10 57 : crc=57 YES
/// 72 01 4b 46 7f ff 0e 10 57 t=23125
/// ```
///
/// The exact separator before `crc=` is from common usage and is not in the
/// kernel documentation read for this crate: to verify. This parser only
/// needs nine hex bytes, a `crc=XX` token and a final `YES` or `NO`.
pub fn parse_w1_slave(raw: &[u8]) -> Result<i64, InstrumentError> {
    let text = utf8(raw)?;
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let [first, second] = lines.as_slice() else {
        return Err(malformed(raw));
    };
    let t1: Vec<&str> = first.split_whitespace().collect();
    let t2: Vec<&str> = second.split_whitespace().collect();

    let bytes = hex_bytes(&t1).ok_or_else(|| malformed(raw))?;
    match t1.last() {
        Some(&"YES") => {}
        // NO is a failed CRC; anything else is not the format.
        _ => return Err(malformed(raw)),
    }
    let crc_token = t1
        .iter()
        .find_map(|t| t.strip_prefix("crc="))
        .ok_or_else(|| malformed(raw))?;
    let reported = u8::from_str_radix(crc_token, 16).map_err(|_| malformed(raw))?;
    let computed = crc8_maxim(&bytes[..8]);
    if reported != computed || bytes[8] != computed {
        return Err(malformed(raw));
    }

    hex_bytes(&t2).ok_or_else(|| malformed(raw))?;
    if t2.len() != 10 {
        return Err(malformed(raw));
    }
    let t = t2[9].strip_prefix("t=").ok_or_else(|| malformed(raw))?;
    parse_int(t.as_bytes()).map_err(|_| malformed(raw))
}
