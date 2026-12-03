//! [`SimMeter`]: a simulated XDM1241 that implements [`Link`], for host and
//! end-to-end tests. Nothing here touches a device.
//!
//! It is a small state machine built from the same sources as the reader
//! (see [`crate::protocol`]), so it shares their **unverified** assumptions;
//! it is a test double, not evidence of how the real meter behaves.
//!
//! | Input line | Reply |
//! |---|---|
//! | `*IDN?` | the identity string |
//! | `FUNC?`, `FUNC1?` | the main function word, for example `VOLT DC` |
//! | `FUNC2?` | the sub display's function word, or `NONe` |
//! | `MEAS?`, `MEAS1?` | the main reading text |
//! | `MEAS2?` | the sub reading text, or `NONe` |
//! | `RANGE?`, `RANGE1?` | the main range, for example `50 mV` or `500 Ω` in GB2312 |
//! | `AUTO?`, `AUTO1?` | `1` or `0` |
//! | `RATE?` | `S`, `M` or `F` |
//! | `CONF:...` for a known function | `OK`; function changes, auto-range on |
//! | `AUTO` | `OK`; auto-range on |
//! | `RANGE <n>` in the function's table | `OK`; that range, auto-range off |
//! | `RATE S`/`L`/`M`/`F` | `OK`; rate changes |
//! | any other line without `?` | `nOK` |
//! | any other query, `*RST` | nothing: the real meter stays silent |
//!
//! Switches: [`SimControl::set_old_firmware`] answers every set line with
//! `OK` three times, valid or not, as firmware 25052021 did
//! (<https://github.com/TheHWcave/OWON-XDM1041>);
//! [`SimControl::set_ignore_sets`] acknowledges set commands and changes
//! nothing; [`SimControl::silence_next`] drops the replies to the next lines.
//! Replies end in CR LF.
//!
//! ## Driving the simulator mid-session
//!
//! A test hands the [`SimMeter`] to the reader and keeps a [`SimControl`]
//! from [`SimMeter::control`]. The two share one state, so the test can turn
//! the dial, change a reading, swap the meter's identity, script silence and
//! read what the meter received, all without any way to reach the reader's
//! link. The control handle changes the simulated meter's state only; it has
//! no method that sends a command line to the meter.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use sawbones_instrument::{Link, ListenLink};

use crate::protocol::{Function, Rate};

/// Longest command line the simulator buffers before discarding it.
const MAX_INPUT_LINE: usize = 256;

/// The synthetic identity a fresh simulator reports. Not a real unit's.
pub const SIM_IDN: &str = "OWON,XDM1241,00000001,V4.3.0,3";

/// A simulated XDM1241. See the module documentation for its behaviour.
///
/// Cloning gives a second link onto the same simulated meter.
#[derive(Debug, Clone, Default)]
pub struct SimMeter {
    state: Arc<Mutex<SimState>>,
}

/// A handle onto a [`SimMeter`]'s state, for a test to keep while the
/// reader owns the meter. It sets what the meter will answer and reads what
/// it received. It never sends a line to the meter.
#[derive(Debug, Clone)]
pub struct SimControl {
    state: Arc<Mutex<SimState>>,
}

#[derive(Debug)]
struct SimState {
    idn: Vec<u8>,
    function: Function,
    secondary: Option<Function>,
    auto_range: bool,
    range: u8,
    rate: Rate,
    primary_reply: Vec<u8>,
    secondary_reply: Vec<u8>,
    old_firmware: bool,
    ignore_sets: bool,
    silent_lines: u32,
    /// Command lines still to arrive before the dial turns to this function.
    turn_after: Option<(u32, Function)>,
    /// Command lines still to arrive before the sub display changes.
    turn_secondary_after: Option<(u32, Option<Function>)>,
    input: Vec<u8>,
    output: VecDeque<u8>,
    received: Vec<Vec<u8>>,
}

impl Default for SimState {
    fn default() -> Self {
        Self {
            idn: SIM_IDN.as_bytes().to_vec(),
            function: Function::VoltDc,
            secondary: None,
            auto_range: true,
            range: 1,
            rate: Rate::Slow,
            primary_reply: b"0.0000E+00".to_vec(),
            secondary_reply: b"0.0000E+00".to_vec(),
            old_firmware: false,
            ignore_sets: false,
            silent_lines: 0,
            turn_after: None,
            turn_secondary_after: None,
            input: Vec::new(),
            output: VecDeque::new(),
            received: Vec::new(),
        }
    }
}

fn lock(state: &Mutex<SimState>) -> MutexGuard<'_, SimState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SimMeter {
    /// A meter on DC volts, auto-range, slow rate, sub display off, reading
    /// `0.0000E+00`, identity [`SIM_IDN`], current firmware.
    pub fn new() -> Self {
        Self::default()
    }

    /// A control handle onto this meter's state. Keep it before handing the
    /// meter to a reader.
    pub fn control(&self) -> SimControl {
        SimControl {
            state: Arc::clone(&self.state),
        }
    }
}

impl SimControl {
    /// Sets the `*IDN?` reply, for example to swap the meter mid-session.
    pub fn set_identity(&self, idn: &[u8]) {
        lock(&self.state).idn = idn.to_vec();
    }

    /// Sets the exact text `MEAS1?` answers (without terminator), for
    /// example `5.0123E+00` or `1E+9` for an overload.
    pub fn set_primary_reply(&self, reply: &[u8]) {
        lock(&self.state).primary_reply = reply.to_vec();
    }

    /// Turns the sub display on with `function` and the exact text `MEAS2?`
    /// answers, or off with `None`.
    pub fn set_secondary(&self, secondary: Option<(Function, &[u8])>) {
        let mut s = lock(&self.state);
        match secondary {
            Some((f, reply)) => {
                s.secondary = Some(f);
                s.secondary_reply = reply.to_vec();
            }
            None => s.secondary = None,
        }
    }

    /// Turns the dial: changes the main function as the front panel would.
    pub fn set_function(&self, function: Function) {
        lock(&self.state).set_function(function);
    }

    /// Turns the dial to `function` once `lines` more command lines have
    /// arrived, so a test can turn it in the middle of a poll.
    pub fn turn_dial_after(&self, lines: u32, function: Function) {
        lock(&self.state).turn_after = Some((lines, function));
    }

    /// Changes the sub display's function (or turns it off) once `lines`
    /// more command lines have arrived. The `MEAS2?` reply is unchanged.
    pub fn change_secondary_after(&self, lines: u32, secondary: Option<Function>) {
        lock(&self.state).turn_secondary_after = Some((lines, secondary));
    }

    /// Old firmware: every set line answers `OK` three times, even nonsense.
    pub fn set_old_firmware(&self, on: bool) {
        lock(&self.state).old_firmware = on;
    }

    /// Acknowledge set commands as usual but change nothing.
    pub fn set_ignore_sets(&self, on: bool) {
        lock(&self.state).ignore_sets = on;
    }

    /// Give no reply at all to the next `lines` command lines.
    pub fn silence_next(&self, lines: u32) {
        lock(&self.state).silent_lines = lines;
    }

    /// The main function.
    pub fn function(&self) -> Function {
        lock(&self.state).function
    }

    /// Whether auto-range is on.
    pub fn auto_range(&self) -> bool {
        lock(&self.state).auto_range
    }

    /// The 1-based range number.
    pub fn range_number(&self) -> u8 {
        lock(&self.state).range
    }

    /// The reading rate.
    pub fn rate(&self) -> Rate {
        lock(&self.state).rate
    }

    /// Every command line received, in order, without terminators.
    pub fn received(&self) -> Vec<Vec<u8>> {
        lock(&self.state).received.clone()
    }

    /// How many command lines have been received.
    pub fn received_count(&self) -> usize {
        lock(&self.state).received.len()
    }

    /// Whether every line received is one of `allowed`.
    pub fn received_only(&self, allowed: &[&[u8]]) -> bool {
        lock(&self.state)
            .received
            .iter()
            .all(|l| allowed.iter().any(|a| a == &l.as_slice()))
    }
}

impl SimState {
    fn set_function(&mut self, function: Function) {
        self.function = function;
        self.auto_range = true;
        self.range = 1;
    }

    fn reply(&mut self, text: &[u8]) {
        self.output.extend(text);
        self.output.extend(b"\r\n");
    }

    fn ack(&mut self, ok: bool) {
        if self.old_firmware {
            for _ in 0..3 {
                self.reply(b"OK");
            }
        } else if ok {
            self.reply(b"OK");
        } else {
            self.reply(b"nOK");
        }
    }

    /// The range label as the meter shows it, ohm and micro signs in GB2312.
    fn range_label(&self) -> Vec<u8> {
        let ranges = self.function.ranges();
        let Some(name) = ranges.get(usize::from(self.range).saturating_sub(1)) else {
            return b"NONe".to_vec();
        };
        let digits_end = name
            .bytes()
            .position(|b| !b.is_ascii_digit())
            .unwrap_or(name.len());
        let mut out = name.as_bytes()[..digits_end].to_vec();
        out.push(b' ');
        let rest = &name[digits_end..];
        let (prefix, unit): (&str, &[u8]) = match rest.strip_suffix("Ohm") {
            Some(p) => (p, b"\xa6\xb8"),
            None => {
                let (p, u) = rest.split_at(rest.len().saturating_sub(1));
                (p, u.as_bytes())
            }
        };
        if prefix == "u" {
            out.extend_from_slice(b"\xa6\xcc");
        } else {
            out.extend_from_slice(prefix.as_bytes());
        }
        out.extend_from_slice(unit);
        out
    }

    /// Counts a received line against the scheduled dial turns.
    fn tick_scheduled(&mut self) {
        if let Some((n, f)) = self.turn_after {
            if n <= 1 {
                self.turn_after = None;
                self.set_function(f);
            } else {
                self.turn_after = Some((n - 1, f));
            }
        }
        if let Some((n, f)) = self.turn_secondary_after {
            if n <= 1 {
                self.turn_secondary_after = None;
                self.secondary = f;
            } else {
                self.turn_secondary_after = Some((n - 1, f));
            }
        }
    }

    fn handle(&mut self, line: &[u8]) {
        self.received.push(line.to_vec());
        self.tick_scheduled();
        if self.silent_lines > 0 {
            self.silent_lines -= 1;
            return;
        }
        let word = |f: Option<Function>| -> Vec<u8> {
            f.map_or(b"NONe".to_vec(), |f| f.reply_word().as_bytes().to_vec())
        };
        match line {
            b"*IDN?" => {
                let idn = self.idn.clone();
                self.reply(&idn);
            }
            b"FUNC?" | b"FUNC1?" => self.reply(&word(Some(self.function))),
            b"FUNC2?" => self.reply(&word(self.secondary)),
            b"MEAS?" | b"MEAS1?" => {
                let r = self.primary_reply.clone();
                self.reply(&r);
            }
            b"MEAS2?" => {
                let r = if self.secondary.is_some() {
                    self.secondary_reply.clone()
                } else {
                    b"NONe".to_vec()
                };
                self.reply(&r);
            }
            b"RANGE?" | b"RANGE1?" => {
                let r = self.range_label();
                self.reply(&r);
            }
            b"AUTO?" | b"AUTO1?" => self.reply(if self.auto_range { b"1" } else { b"0" }),
            b"RATE?" => self.reply(self.rate.reply_letter().as_bytes()),
            b"AUTO" => {
                let ok = !self.function.ranges().is_empty();
                if ok && !self.ignore_sets {
                    self.auto_range = true;
                }
                self.ack(ok);
            }
            _ if line.ends_with(b"?") || line == b"*RST" => {}
            _ => {
                let ok = self.apply_set(line);
                self.ack(ok);
            }
        }
    }

    /// Applies a set line. Returns whether the line was valid.
    fn apply_set(&mut self, line: &[u8]) -> bool {
        if let Some(f) = Function::ALL.into_iter().find(|f| f.set_command() == line) {
            if !self.ignore_sets {
                self.set_function(f);
            }
            return true;
        }
        if let Some(n) = line.strip_prefix(b"RANGE ") {
            let valid = match n {
                [d @ b'1'..=b'9'] => {
                    let n = d - b'0';
                    (usize::from(n) <= self.function.ranges().len()).then_some(n)
                }
                _ => None,
            };
            if let Some(n) = valid {
                if !self.ignore_sets {
                    self.range = n;
                    self.auto_range = false;
                }
                return true;
            }
            return false;
        }
        let rate = match line {
            b"RATE S" | b"RATE L" => Some(Rate::Slow),
            b"RATE M" => Some(Rate::Medium),
            b"RATE F" => Some(Rate::Fast),
            _ => None,
        };
        if let Some(r) = rate {
            if !self.ignore_sets {
                self.rate = r;
            }
            return true;
        }
        false
    }
}

impl ListenLink for SimMeter {
    fn read(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        let mut s = lock(&self.state);
        let n = buf.len().min(s.output.len());
        for (slot, b) in buf.iter_mut().zip(s.output.drain(..n)) {
            *slot = b;
        }
        Ok(n)
    }
}

impl Link for SimMeter {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut s = lock(&self.state);
        for &b in bytes {
            if b == b'\n' {
                let mut line = std::mem::take(&mut s.input);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                s.handle(&line);
            } else if s.input.len() < MAX_INPUT_LINE {
                s.input.push(b);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(sim: &mut SimMeter, line: &[u8]) -> Vec<u8> {
        let mut l = line.to_vec();
        l.push(b'\n');
        sim.write_all(&l).unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 16];
        loop {
            let n = sim.read(&mut buf, Duration::ZERO).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        out
    }

    #[test]
    fn flat_queries_answer_and_hierarchical_ones_stay_silent() {
        let mut sim = SimMeter::new();
        assert_eq!(
            ask(&mut sim, b"*IDN?"),
            format!("{SIM_IDN}\r\n").into_bytes()
        );
        assert_eq!(ask(&mut sim, b"FUNC?"), b"VOLT DC\r\n");
        assert_eq!(ask(&mut sim, b"FUNC2?"), b"NONe\r\n");
        assert_eq!(ask(&mut sim, b"MEAS2?"), b"NONe\r\n");
        assert_eq!(ask(&mut sim, b"AUTO1?"), b"1\r\n");
        assert_eq!(ask(&mut sim, b"RATE?"), b"S\r\n");
        assert_eq!(ask(&mut sim, b"RANGE1?"), b"50 mV\r\n");
        for silent in [
            &b"MEAS:VOLT:DC?"[..],
            b"SYST:ERR?",
            b"CONF?",
            b"*RST",
            b"VAL1?",
        ] {
            assert!(ask(&mut sim, silent).is_empty(), "{silent:?}");
        }
    }

    #[test]
    fn sets_answer_ok_or_nok() {
        let mut sim = SimMeter::new();
        let c = sim.control();
        assert_eq!(ask(&mut sim, b"CONF:RES"), b"OK\r\n");
        assert_eq!(c.function(), Function::Res);
        assert_eq!(ask(&mut sim, b"RANGE 6"), b"OK\r\n");
        assert_eq!(ask(&mut sim, b"RANGE1?"), b"50 M\xa6\xb8\r\n");
        assert!(!c.auto_range());
        assert_eq!(ask(&mut sim, b"RANGE 7"), b"nOK\r\n");
        assert_eq!(ask(&mut sim, b"RANGE 0"), b"nOK\r\n");
        assert_eq!(ask(&mut sim, b"RANGE 12"), b"nOK\r\n");
        assert_eq!(ask(&mut sim, b"AUTO"), b"OK\r\n");
        assert!(c.auto_range());
        assert_eq!(ask(&mut sim, b"RATE F"), b"OK\r\n");
        assert_eq!(c.rate(), Rate::Fast);
        assert_eq!(ask(&mut sim, b"RATE X"), b"nOK\r\n");
        assert_eq!(ask(&mut sim, b"bogus"), b"nOK\r\n");
        assert_eq!(ask(&mut sim, b"CONF:CONT"), b"OK\r\n");
        assert_eq!(ask(&mut sim, b"AUTO"), b"nOK\r\n");
        assert_eq!(ask(&mut sim, b"CONF:CAP"), b"OK\r\n");
        assert_eq!(ask(&mut sim, b"RANGE 3"), b"OK\r\n");
        assert_eq!(ask(&mut sim, b"RANGE1?"), b"5 \xa6\xccF\r\n");
    }

    #[test]
    fn old_firmware_says_ok_three_times_to_anything() {
        let mut sim = SimMeter::new();
        let c = sim.control();
        c.set_old_firmware(true);
        assert_eq!(ask(&mut sim, b"nonsense"), b"OK\r\nOK\r\nOK\r\n");
        assert_eq!(c.function(), Function::VoltDc);
        assert_eq!(ask(&mut sim, b"CONF:FREQ"), b"OK\r\nOK\r\nOK\r\n");
        assert_eq!(c.function(), Function::Freq);
    }

    #[test]
    fn ignore_sets_and_silence() {
        let mut sim = SimMeter::new();
        let c = sim.control();
        c.set_ignore_sets(true);
        assert_eq!(ask(&mut sim, b"CONF:RES"), b"OK\r\n");
        assert_eq!(c.function(), Function::VoltDc);
        c.silence_next(2);
        assert!(ask(&mut sim, b"*IDN?").is_empty());
        assert!(ask(&mut sim, b"FUNC?").is_empty());
        assert_eq!(ask(&mut sim, b"FUNC?"), b"VOLT DC\r\n");
        assert_eq!(c.received().len(), 4);
        assert!(c.received_only(&[b"CONF:RES", b"*IDN?", b"FUNC?"]));
        assert!(!c.received_only(&[b"*IDN?", b"FUNC?"]));
    }

    #[test]
    fn readings_and_overlong_input() {
        let mut sim = SimMeter::new();
        let c = sim.control();
        c.set_primary_reply(b"1E+9");
        c.set_secondary(Some((Function::Freq, b"5.0000E+01")));
        assert_eq!(ask(&mut sim, b"MEAS1?"), b"1E+9\r\n");
        assert_eq!(ask(&mut sim, b"FUNC2?"), b"FREQ\r\n");
        assert_eq!(ask(&mut sim, b"MEAS2?"), b"5.0000E+01\r\n");
        c.set_secondary(None);
        assert_eq!(ask(&mut sim, b"MEAS2?"), b"NONe\r\n");
        let long = vec![b'A'; 1000];
        assert_eq!(ask(&mut sim, &long), b"nOK\r\n");
        assert_eq!(c.received().last().map(Vec::len), Some(MAX_INPUT_LINE));
    }
}

#[cfg(test)]
mod control_tests {
    use super::*;

    fn send(sim: &mut SimMeter, line: &[u8]) {
        let mut l = line.to_vec();
        l.push(b'\n');
        sim.write_all(&l).unwrap();
    }

    #[test]
    fn a_scheduled_dial_turn_lands_after_the_given_lines() {
        let mut sim = SimMeter::new();
        let c = sim.control();
        c.turn_dial_after(2, Function::Res);
        c.change_secondary_after(1, Some(Function::Freq));
        send(&mut sim, b"FUNC2?");
        assert_eq!(c.function(), Function::VoltDc);
        send(&mut sim, b"FUNC?");
        assert_eq!(c.function(), Function::Res);
        assert_eq!(c.received_count(), 2);
        let mut buf = [0u8; 64];
        let n = sim.read(&mut buf, Duration::ZERO).unwrap();
        // The sub display changed with the first line, the dial with the second.
        assert_eq!(&buf[..n], b"FREQ\r\nRES\r\n");
    }

    #[test]
    fn a_clone_and_its_control_share_one_meter() {
        let mut a = SimMeter::new();
        let mut b = a.clone();
        let c = a.control();
        send(&mut a, b"CONF:RES");
        send(&mut b, b"RATE F");
        assert_eq!(c.function(), Function::Res);
        assert_eq!(c.rate(), Rate::Fast);
        assert_eq!(c.received_count(), 2);
    }
}
