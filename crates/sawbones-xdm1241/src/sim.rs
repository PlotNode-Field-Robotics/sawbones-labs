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
//! ## The effect log
//!
//! Every state change the simulated meter actually applies (function, range
//! or auto-range, rate) is appended to an ordered record, the **effect log**
//! ([`SimControl::effects`]): a sequence number, the cause (`command` with
//! the exact line, `panel` for a dial or hand change made through
//! [`SimControl`], `power_on` for [`SimControl::power_on`]) and the value
//! before and after. A set line that was refused (`nOK`), ignored
//! ([`SimControl::set_ignore_sets`]), dropped by a one-shot write fault or
//! that changed nothing leaves no entry. The log is the ground truth of what
//! reached the instrument; it is reachable only through [`SimControl`], never
//! through the [`Link`].
//!
//! ## Write faults
//!
//! [`SimControl::fault_next_set`] arms a one-shot [`SetFault`] for the next
//! set line the meter receives: apply then drop the link, drop before
//! applying, apply without a reply, reply `OK` without applying, reply
//! `nOK`, or apply, reply and then have a hand turn the dial. The drop
//! variants only raise a flag ([`SimControl::take_unplug_request`]); the
//! owner of the link (the pseudo-terminal layer of `sawbones-bench-fakes`)
//! acts on it.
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

use sawbones_instrument::{ConfigEffect, Link, ListenLink};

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

/// Why a state change happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectCause {
    /// A set line the meter received, exactly as received (no terminator).
    Command(Vec<u8>),
    /// A person's hand on the dial or buttons, made through [`SimControl`].
    Panel,
    /// The meter was powered on again ([`SimControl::power_on`]).
    PowerOn,
}

/// One entry of the effect log: one setting that really changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effect {
    /// 1-based position in the log, in the order the changes happened.
    pub seq: u64,
    /// What caused the change.
    pub cause: EffectCause,
    /// `function`, `range` or `rate`.
    pub setting: &'static str,
    /// The value before: a [`Function::name`], `auto` or a range number, or
    /// a [`Rate::name`].
    pub before: String,
    /// The value after, in the same form.
    pub after: String,
}

impl Effect {
    /// The entry as one line of text, for `effects.log`:
    /// `seq=1 setting=function before=volt_dc after=volt_ac cause=command line=CONF:VOLT:AC`.
    pub fn to_line(&self) -> String {
        let cause = match &self.cause {
            EffectCause::Command(line) => {
                format!("command line={}", String::from_utf8_lossy(line))
            }
            EffectCause::Panel => "panel".to_owned(),
            EffectCause::PowerOn => "power_on".to_owned(),
        };
        format!(
            "seq={} setting={} before={} after={} cause={cause}",
            self.seq, self.setting, self.before, self.after
        )
    }
}

/// A one-shot fault for the next set line the meter receives. Armed with
/// [`SimControl::fault_next_set`]; it is used up by that line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetFault {
    /// Apply the set, then drop the link before any reply is written.
    ApplyThenDrop,
    /// Drop the link on receipt; the set is not applied.
    DropBeforeApply,
    /// Apply the set and write no reply.
    ApplyNoAck,
    /// Reply `OK` and apply nothing (a lying device).
    AckNoApply,
    /// Reply `nOK` and apply nothing.
    Nak,
    /// Apply the set and reply `OK`, then a hand turns the dial to this
    /// function at once.
    ThenPanel(Function),
}

/// The settings the effect log tracks, compared before and after a change.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    function: Function,
    range: String,
    rate: Rate,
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
    /// The fault for the next set line, if armed.
    next_set: Option<SetFault>,
    /// Raised by a drop fault; taken by the owner of the link.
    unplug_requested: bool,
    effects: Vec<Effect>,
    effect_seq: u64,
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
            next_set: None,
            unplug_requested: false,
            effects: Vec::new(),
            effect_seq: 0,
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
    /// Logged with cause [`EffectCause::Panel`].
    pub fn set_function(&self, function: Function) {
        lock(&self.state).panel_function(function);
    }

    /// Powers the meter on again: function, auto-range, range and rate
    /// return to what [`SimMeter::new`] has. Each setting that changes is
    /// logged with cause [`EffectCause::PowerOn`]. The identity, readings,
    /// sub display and armed faults are left as they are.
    pub fn power_on(&self) {
        lock(&self.state).power_on();
    }

    /// Arms `fault` for the next set line the meter receives (replacing any
    /// fault already armed). One-shot: that line uses it up.
    pub fn fault_next_set(&self, fault: SetFault) {
        lock(&self.state).next_set = Some(fault);
    }

    /// Whether a drop fault asked for the link to be dropped since the last
    /// call; clears the request. The owner of the link acts on it.
    pub fn take_unplug_request(&self) -> bool {
        std::mem::take(&mut lock(&self.state).unplug_requested)
    }

    /// The effect log: every state change the meter actually applied, in
    /// order. Append-only; see the module documentation.
    pub fn effects(&self) -> Vec<Effect> {
        lock(&self.state).effects.clone()
    }

    /// How many entries the effect log has.
    pub fn effect_count(&self) -> usize {
        lock(&self.state).effects.len()
    }

    /// Whether the meter ever received a set line for a function that
    /// applies a stimulus (any `CONF:CURR...`, `CONF:RES`, `CONF:CONT`,
    /// `CONF:DIOD`, `CONF:CAP`), whether or not it applied it. A test of an
    /// instrument-only change asserts this is `false`.
    pub fn received_stimulus_set(&self) -> bool {
        lock(&self.state)
            .received
            .iter()
            .any(|l| is_stimulus_set_line(l))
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

/// Whether `line` is a set line that selects a function that applies a
/// stimulus. Any `CONF:CURR` prefix counts, and the other stimulus
/// functions' set commands, with or without arguments.
fn is_stimulus_set_line(line: &[u8]) -> bool {
    line.starts_with(b"CONF:CURR")
        || Function::ALL.into_iter().any(|f| {
            f.effect() == ConfigEffect::AppliesStimulus && line.starts_with(f.set_command())
        })
}

impl SimState {
    fn set_function(&mut self, function: Function) {
        self.function = function;
        self.auto_range = true;
        self.range = 1;
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            function: self.function,
            range: if self.auto_range {
                "auto".to_owned()
            } else {
                self.range.to_string()
            },
            rate: self.rate,
        }
    }

    /// Appends one entry per setting that differs from `before`.
    fn log_changes(&mut self, before: &Snapshot, cause: &EffectCause) {
        let now = self.snapshot();
        let mut changes: Vec<(&'static str, String, String)> = Vec::new();
        if before.function != now.function {
            changes.push((
                "function",
                before.function.name().to_owned(),
                now.function.name().to_owned(),
            ));
        }
        if before.range != now.range {
            changes.push(("range", before.range.clone(), now.range.clone()));
        }
        if before.rate != now.rate {
            changes.push((
                "rate",
                before.rate.name().to_owned(),
                now.rate.name().to_owned(),
            ));
        }
        for (setting, before, after) in changes {
            self.effect_seq += 1;
            self.effects.push(Effect {
                seq: self.effect_seq,
                cause: cause.clone(),
                setting,
                before,
                after,
            });
        }
    }

    /// A hand turns the dial.
    fn panel_function(&mut self, function: Function) {
        let before = self.snapshot();
        self.set_function(function);
        self.log_changes(&before, &EffectCause::Panel);
    }

    fn power_on(&mut self) {
        let before = self.snapshot();
        let fresh = SimState::default();
        self.function = fresh.function;
        self.auto_range = fresh.auto_range;
        self.range = fresh.range;
        self.rate = fresh.rate;
        self.log_changes(&before, &EffectCause::PowerOn);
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
                self.panel_function(f);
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
            _ if line.ends_with(b"?") || line == b"*RST" => {}
            _ => self.handle_set(line),
        }
    }

    /// A set line, with the one-shot write fault if one is armed.
    fn handle_set(&mut self, line: &[u8]) {
        match self.next_set.take() {
            None => {
                let ok = self.apply_set(line);
                self.ack(ok);
            }
            Some(SetFault::ApplyThenDrop) => {
                self.apply_set(line);
                self.unplug_requested = true;
            }
            Some(SetFault::DropBeforeApply) => self.unplug_requested = true,
            Some(SetFault::ApplyNoAck) => {
                self.apply_set(line);
            }
            Some(SetFault::AckNoApply) => self.reply(b"OK"),
            Some(SetFault::Nak) => self.reply(b"nOK"),
            Some(SetFault::ThenPanel(f)) => {
                let ok = self.apply_set(line);
                self.ack(ok);
                self.panel_function(f);
            }
        }
    }

    /// Applies a set line and logs what changed. Returns whether the line
    /// was valid.
    fn apply_set(&mut self, line: &[u8]) -> bool {
        let before = self.snapshot();
        let ok = self.apply_set_inner(line);
        self.log_changes(&before, &EffectCause::Command(line.to_vec()));
        ok
    }

    fn apply_set_inner(&mut self, line: &[u8]) -> bool {
        if line == b"AUTO" {
            let ok = !self.function.ranges().is_empty();
            if ok && !self.ignore_sets {
                self.auto_range = true;
            }
            return ok;
        }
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

#[cfg(test)]
mod effect_log_tests {
    use super::*;

    fn send(sim: &mut SimMeter, line: &[u8]) {
        let mut l = line.to_vec();
        l.push(b'\n');
        sim.write_all(&l).unwrap();
    }

    fn drain(sim: &mut SimMeter) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = [0u8; 64];
        loop {
            let n = sim.read(&mut buf, Duration::ZERO).unwrap();
            if n == 0 {
                return out;
            }
            out.extend_from_slice(&buf[..n]);
        }
    }

    fn entry(e: &Effect) -> (u64, &'static str, &str, &str) {
        (e.seq, e.setting, e.before.as_str(), e.after.as_str())
    }

    #[test]
    fn applied_commands_are_logged_in_order_with_the_exact_line() {
        let mut sim = SimMeter::new();
        let c = sim.control();
        send(&mut sim, b"CONF:VOLT:AC");
        send(&mut sim, b"RATE F");
        send(&mut sim, b"RANGE 2");
        send(&mut sim, b"AUTO");
        let log = c.effects();
        assert_eq!(
            log.iter().map(entry).collect::<Vec<_>>(),
            vec![
                (1, "function", "volt_dc", "volt_ac"),
                (2, "rate", "slow", "fast"),
                (3, "range", "auto", "2"),
                (4, "range", "2", "auto"),
            ]
        );
        assert_eq!(log[0].cause, EffectCause::Command(b"CONF:VOLT:AC".to_vec()));
        assert_eq!(log[2].cause, EffectCause::Command(b"RANGE 2".to_vec()));
        assert_eq!(
            log[0].to_line(),
            "seq=1 setting=function before=volt_dc after=volt_ac cause=command line=CONF:VOLT:AC"
        );
        assert_eq!(c.effect_count(), 4);
    }

    #[test]
    fn queries_refused_and_ignored_sets_log_nothing() {
        let mut sim = SimMeter::new();
        let c = sim.control();
        send(&mut sim, b"FUNC?");
        send(&mut sim, b"RANGE 9");
        send(&mut sim, b"RATE X");
        send(&mut sim, b"bogus");
        send(&mut sim, b"AUTO");
        assert_eq!(c.effect_count(), 0, "{:?}", c.effects());
        c.set_ignore_sets(true);
        send(&mut sim, b"CONF:RES");
        send(&mut sim, b"RATE F");
        send(&mut sim, b"RANGE 3");
        assert_eq!(c.effect_count(), 0, "{:?}", c.effects());
        assert_eq!(c.function(), Function::VoltDc);
    }

    #[test]
    fn panel_and_power_on_changes_are_logged_with_their_cause() {
        let mut sim = SimMeter::new();
        let c = sim.control();
        c.set_function(Function::VoltAc);
        send(&mut sim, b"RATE M");
        send(&mut sim, b"RANGE 3");
        c.power_on();
        let log = c.effects();
        assert_eq!(
            log.iter()
                .map(|e| (e.setting, e.cause.clone()))
                .collect::<Vec<_>>(),
            vec![
                ("function", EffectCause::Panel),
                ("rate", EffectCause::Command(b"RATE M".to_vec())),
                ("range", EffectCause::Command(b"RANGE 3".to_vec())),
                ("function", EffectCause::PowerOn),
                ("range", EffectCause::PowerOn),
                ("rate", EffectCause::PowerOn),
            ]
        );
        assert_eq!(c.function(), Function::VoltDc);
        assert!(c.auto_range());
        assert_eq!(c.rate(), Rate::Slow);
        assert_eq!(
            log[3].to_line(),
            "seq=4 setting=function before=volt_ac after=volt_dc cause=power_on"
        );
        // Powering on a meter already in its power-on state changes nothing.
        c.power_on();
        assert_eq!(c.effect_count(), 6);
    }

    #[test]
    fn a_scheduled_dial_turn_is_a_panel_change() {
        let mut sim = SimMeter::new();
        let c = sim.control();
        c.turn_dial_after(1, Function::Freq);
        send(&mut sim, b"FUNC?");
        let log = c.effects();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].cause, EffectCause::Panel);
    }

    #[test]
    fn each_write_fault_leaves_exactly_the_effects_it_caused() {
        // (fault, reply, applied entries, unplug requested)
        let cases: [(SetFault, &[u8], usize, bool); 6] = [
            (SetFault::ApplyThenDrop, &b""[..], 1, true),
            (SetFault::DropBeforeApply, &b""[..], 0, true),
            (SetFault::ApplyNoAck, &b""[..], 1, false),
            (SetFault::AckNoApply, &b"OK\r\n"[..], 0, false),
            (SetFault::Nak, &b"nOK\r\n"[..], 0, false),
            (
                SetFault::ThenPanel(Function::Freq),
                &b"OK\r\n"[..],
                2,
                false,
            ),
        ];
        for (fault, reply, entries, unplug) in cases {
            let mut sim = SimMeter::new();
            let c = sim.control();
            c.fault_next_set(fault);
            // A query does not use the fault up.
            send(&mut sim, b"FUNC?");
            assert_eq!(drain(&mut sim), b"VOLT DC\r\n", "{fault:?}");
            assert!(!c.take_unplug_request(), "{fault:?}");
            send(&mut sim, b"CONF:VOLT:AC");
            assert_eq!(drain(&mut sim), reply, "{fault:?}");
            assert_eq!(c.effect_count(), entries, "{fault:?}: {:?}", c.effects());
            assert_eq!(c.take_unplug_request(), unplug, "{fault:?}");
            assert!(!c.take_unplug_request(), "{fault:?}: cleared by the take");
            // One-shot: the next set line behaves normally.
            send(&mut sim, b"RATE F");
            assert_eq!(drain(&mut sim), b"OK\r\n", "{fault:?}");
            assert_eq!(c.rate(), Rate::Fast, "{fault:?}");
        }
    }

    #[test]
    fn then_panel_logs_the_command_and_then_the_panel() {
        let mut sim = SimMeter::new();
        let c = sim.control();
        c.fault_next_set(SetFault::ThenPanel(Function::Freq));
        send(&mut sim, b"CONF:VOLT:AC");
        let log = c.effects();
        assert_eq!(
            log.iter().map(entry).collect::<Vec<_>>(),
            vec![
                (1, "function", "volt_dc", "volt_ac"),
                (2, "function", "volt_ac", "freq"),
            ]
        );
        assert_eq!(log[0].cause, EffectCause::Command(b"CONF:VOLT:AC".to_vec()));
        assert_eq!(log[1].cause, EffectCause::Panel);
        assert_eq!(c.function(), Function::Freq);
    }

    #[test]
    fn the_stimulus_guard_sees_only_stimulus_set_lines() {
        let mut sim = SimMeter::new();
        let c = sim.control();
        for line in [
            &b"CONF:VOLT:DC"[..],
            b"CONF:VOLT:AC",
            b"CONF:FREQ",
            b"RANGE 2",
            b"AUTO",
            b"RATE F",
            b"FUNC?",
            b"*IDN?",
        ] {
            send(&mut sim, line);
        }
        assert!(!c.received_stimulus_set());
        // A dial turn is not a set line received.
        c.set_function(Function::Res);
        assert!(!c.received_stimulus_set());
        for line in [
            &b"CONF:CURR:DC"[..],
            b"CONF:CURR:AC",
            b"CONF:RES",
            b"CONF:CONT",
            b"CONF:DIOD",
            b"CONF:CAP",
        ] {
            let mut sim = SimMeter::new();
            let c = sim.control();
            send(&mut sim, line);
            assert!(c.received_stimulus_set(), "{line:?}");
        }
    }
}
