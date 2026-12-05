//! The faults a test or a control file can inject, and their text form.

use std::time::Duration;

use sawbones_xdm1241::Function;

/// Which serial fake a fault is aimed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    /// The XDM1241 meter's pseudo-terminal.
    Meter,
    /// The LD2410C radar's pseudo-terminal.
    Radar,
}

/// One thing that can go wrong. The text form, one fault per line of a
/// control file, is shown for each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// `meter unplug`, `radar unplug`: the master side is closed (the slave
    /// hangs up) and the symbolic link is removed, as udev removes a by-id
    /// link.
    Unplug(Device),
    /// `meter replug`, `radar replug`: a new pseudo-terminal (a new
    /// `/dev/pts/N`) and the link pointing at it again.
    Replug(Device),
    /// `meter silence`, `radar silence`: the device keeps listening but says
    /// nothing, until [`Fault::Resume`].
    Silence(Device),
    /// `meter resume`, `radar resume`: ends silence, a partial reply and
    /// slowness.
    Resume(Device),
    /// `meter stall-mid-reply`, `radar partial`: the next reply (or radar
    /// frame) is cut in half, and the device then goes silent until
    /// [`Fault::Resume`]. The half-reply has no line terminator.
    CutNextReply(Device),
    /// `meter garbage-in-reply`: junk is written in the same write as, and
    /// directly in front of, the next reply, so the reader sees one line
    /// that is junk plus the reply. Deterministic.
    GarbageInReply,
    /// `meter garbage-after-reply`: junk is written in the same write as,
    /// and directly after, the next reply's terminator, so the reader gets
    /// it in the same read as the reply. Deterministic.
    GarbageAfterReply,
    /// `meter garbage`, `radar garbage`: bytes that are not a reply (not
    /// UTF-8; for the radar, a frame header with an impossible length and
    /// junk) arrive unasked, at an arbitrary moment. What the host does
    /// with them depends on where its reads fall (see the README).
    Garbage(Device),
    /// `meter slow MS`, `radar slow MS`: every meter reply is delayed by MS
    /// milliseconds, or the radar sends one frame every MS milliseconds
    /// instead of every 100.
    Slow(Device, Duration),
    /// `meter identity TEXT`: the `*IDN?` reply changes (a swapped meter).
    Identity(String),
    /// `meter reading TEXT`: the exact text `MEAS1?` answers.
    Reading(String),
    /// `meter function NAME`: the dial is turned (see [`parse_function`]).
    Dial(Function),
    /// `meter dial-after N NAME`: the dial turns after N more command lines
    /// have arrived, so it can turn in the middle of a poll.
    DialAfter(u32, Function),
    /// `meter set-apply-then-drop`: the next set command line the meter
    /// receives is applied, and then the link drops (as [`Fault::Unplug`])
    /// before any reply is written. One-shot. Like every `set-*` fault
    /// below, it is aimed at the next *set* line (a line that is not a
    /// query); queries pass untouched.
    SetApplyThenDrop,
    /// `meter set-drop-before-apply`: the link drops on receipt of the next
    /// set line; the set is not applied.
    SetDropBeforeApply,
    /// `meter set-apply-no-ack`: the next set line is applied and no reply
    /// is written.
    SetApplyNoAck,
    /// `meter set-ack-no-apply`: the next set line is answered `OK` and
    /// nothing is applied (a lying device). One-shot, unlike the persistent
    /// `ignore_sets` switch of the simulated meter.
    SetAckNoApply,
    /// `meter set-nak`: the next set line is answered `nOK` and nothing is
    /// applied.
    SetNak,
    /// `meter set-then-panel NAME`: the next set line is applied and
    /// answered `OK`, then at once a hand turns the dial to NAME (see
    /// [`parse_function`]): a person between the command and the read-back.
    /// Logged in the effect log with cause `panel`.
    SetThenPanel(Function),
    /// `meter replug-power-on`: like [`Fault::Replug`], but the meter comes
    /// back in its power-on state (function, auto-range and rate as a new
    /// simulated meter has them), logged with cause `power_on`. If the link
    /// is up it is dropped first (a power cycle), so the host always sees a
    /// new pseudo-terminal.
    ReplugPowerOn,
    /// `sysfs vanish REL`: the file or directory `REL` (under the fake
    /// bench directory) is moved away.
    SysfsVanish(String),
    /// `sysfs restore REL`: undoes any other `sysfs` fault on `REL`.
    SysfsRestore(String),
    /// `sysfs eio REL`: `REL` becomes a Unix socket file, so every open of
    /// it fails with `ENXIO` (errno 6): the file is there but cannot be
    /// read. It is not a literal `EIO`: no file a fake can make without a
    /// kernel module or FUSE reads as `EIO` on every kernel (the earlier
    /// link to `/proc/self/mem` once read as `EISDIR`, #390). A socket
    /// involves no symlink and fails the same for root and non-root. The
    /// host treats any read error the same way, as a link error.
    SysfsEio(String),
    /// `sysfs value REL TEXT`: `REL` holds TEXT (for example an
    /// out-of-range number) in place of its value.
    SysfsValue(String, String),
}

/// Why a fault line was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultError(pub String);

impl std::fmt::Display for FaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FaultError {}

fn err<T>(text: &str) -> Result<T, FaultError> {
    Err(FaultError(text.to_owned()))
}

/// A function by the name a control file uses: `volt_dc`, `volt_ac`,
/// `curr_dc`, `curr_ac`, `res`, `cont`, `diode`, `cap`, `freq`, `period`,
/// `temp`.
#[must_use]
pub fn parse_function(name: &str) -> Option<Function> {
    Some(match name {
        "volt_dc" => Function::VoltDc,
        "volt_ac" => Function::VoltAc,
        "curr_dc" => Function::CurrDc,
        "curr_ac" => Function::CurrAc,
        "res" => Function::Res,
        "cont" => Function::Cont,
        "diode" => Function::Diode,
        "cap" => Function::Cap,
        "freq" => Function::Freq,
        "period" => Function::Period,
        "temp" => Function::Temp,
        _ => return None,
    })
}

fn device(word: &str) -> Option<Device> {
    match word {
        "meter" => Some(Device::Meter),
        "radar" => Some(Device::Radar),
        _ => None,
    }
}

fn rel(word: Option<&str>) -> Result<String, FaultError> {
    let word = word.ok_or_else(|| FaultError("a path is needed".to_owned()))?;
    if word.starts_with('/') || word.split('/').any(|c| c == ".." || c.is_empty()) {
        return err("the path must be relative, with no '..' and no empty part");
    }
    Ok(word.to_owned())
}

impl Fault {
    /// Parses one control-file line.
    ///
    /// # Errors
    ///
    /// [`FaultError`] for a line that is not a fault.
    pub fn parse(line: &str) -> Result<Self, FaultError> {
        let line = line.trim();
        let mut words = line.splitn(2, char::is_whitespace);
        let target = words.next().unwrap_or("");
        let rest = words.next().unwrap_or("").trim();
        if target == "sysfs" {
            let mut parts = rest.splitn(3, char::is_whitespace);
            let action = parts.next().unwrap_or("");
            let path = rel(parts.next())?;
            return match action {
                "vanish" => Ok(Fault::SysfsVanish(path)),
                "restore" => Ok(Fault::SysfsRestore(path)),
                "eio" => Ok(Fault::SysfsEio(path)),
                "value" => match parts.next() {
                    Some(text) if !text.trim().is_empty() => {
                        Ok(Fault::SysfsValue(path, text.trim().to_owned()))
                    }
                    _ => err("sysfs value needs a path and a text"),
                },
                _ => err("unknown sysfs fault"),
            };
        }
        let Some(dev) = device(target) else {
            return err("a fault starts with meter, radar or sysfs");
        };
        let mut parts = rest.splitn(2, char::is_whitespace);
        let action = parts.next().unwrap_or("");
        let arg = parts.next().unwrap_or("").trim();
        match (action, dev) {
            ("unplug", _) if arg.is_empty() => Ok(Fault::Unplug(dev)),
            ("replug", _) if arg.is_empty() => Ok(Fault::Replug(dev)),
            ("silence", _) if arg.is_empty() => Ok(Fault::Silence(dev)),
            ("resume", _) if arg.is_empty() => Ok(Fault::Resume(dev)),
            ("stall-mid-reply", Device::Meter) | ("partial", Device::Radar) if arg.is_empty() => {
                Ok(Fault::CutNextReply(dev))
            }
            ("set-apply-then-drop", Device::Meter) if arg.is_empty() => Ok(Fault::SetApplyThenDrop),
            ("set-drop-before-apply", Device::Meter) if arg.is_empty() => {
                Ok(Fault::SetDropBeforeApply)
            }
            ("set-apply-no-ack", Device::Meter) if arg.is_empty() => Ok(Fault::SetApplyNoAck),
            ("set-ack-no-apply", Device::Meter) if arg.is_empty() => Ok(Fault::SetAckNoApply),
            ("set-nak", Device::Meter) if arg.is_empty() => Ok(Fault::SetNak),
            ("set-then-panel", Device::Meter) => parse_function(arg)
                .map(Fault::SetThenPanel)
                .ok_or_else(|| FaultError("set-then-panel needs a function name".to_owned())),
            ("replug-power-on", Device::Meter) if arg.is_empty() => Ok(Fault::ReplugPowerOn),
            ("garbage", _) if arg.is_empty() => Ok(Fault::Garbage(dev)),
            ("garbage-in-reply", Device::Meter) if arg.is_empty() => Ok(Fault::GarbageInReply),
            ("garbage-after-reply", Device::Meter) if arg.is_empty() => {
                Ok(Fault::GarbageAfterReply)
            }
            ("slow", _) => {
                let ms: u64 = arg
                    .parse()
                    .map_err(|_| FaultError("slow needs milliseconds".to_owned()))?;
                if ms > 60_000 {
                    return err("slow takes at most 60000 milliseconds");
                }
                Ok(Fault::Slow(dev, Duration::from_millis(ms)))
            }
            ("identity", Device::Meter) if !arg.is_empty() => Ok(Fault::Identity(arg.to_owned())),
            ("reading", Device::Meter) if !arg.is_empty() => Ok(Fault::Reading(arg.to_owned())),
            ("function", Device::Meter) => parse_function(arg)
                .map(Fault::Dial)
                .ok_or_else(|| FaultError("unknown function name".to_owned())),
            ("dial-after", Device::Meter) => {
                let mut p = arg.split_whitespace();
                let n: u32 = p
                    .next()
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(|| FaultError("dial-after needs a line count".to_owned()))?;
                let f = p
                    .next()
                    .and_then(parse_function)
                    .ok_or_else(|| FaultError("dial-after needs a function name".to_owned()))?;
                Ok(Fault::DialAfter(n, f))
            }
            _ => err("unknown fault"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_documented_line_parses() {
        for (line, want) in [
            ("meter unplug", Fault::Unplug(Device::Meter)),
            ("radar replug", Fault::Replug(Device::Radar)),
            ("meter stall-mid-reply", Fault::CutNextReply(Device::Meter)),
            ("radar partial", Fault::CutNextReply(Device::Radar)),
            ("meter garbage-in-reply", Fault::GarbageInReply),
            ("meter garbage-after-reply", Fault::GarbageAfterReply),
            (
                "meter slow 300",
                Fault::Slow(Device::Meter, Duration::from_millis(300)),
            ),
            (
                "meter identity OWON,XDM1241,00000002,V4.3.0,3",
                Fault::Identity("OWON,XDM1241,00000002,V4.3.0,3".to_owned()),
            ),
            ("meter set-apply-then-drop", Fault::SetApplyThenDrop),
            ("meter set-drop-before-apply", Fault::SetDropBeforeApply),
            ("meter set-apply-no-ack", Fault::SetApplyNoAck),
            ("meter set-ack-no-apply", Fault::SetAckNoApply),
            ("meter set-nak", Fault::SetNak),
            (
                "meter set-then-panel volt_ac",
                Fault::SetThenPanel(Function::VoltAc),
            ),
            ("meter replug-power-on", Fault::ReplugPowerOn),
            ("meter function res", Fault::Dial(Function::Res)),
            ("meter dial-after 3 res", Fault::DialAfter(3, Function::Res)),
            (
                "sysfs value sys/x/y 150000",
                Fault::SysfsValue("sys/x/y".to_owned(), "150000".to_owned()),
            ),
            ("sysfs vanish sys/x", Fault::SysfsVanish("sys/x".to_owned())),
        ] {
            assert_eq!(Fault::parse(line).unwrap(), want, "{line}");
        }
    }

    #[test]
    fn bad_lines_are_refused() {
        for line in [
            "",
            "meter",
            "meter explode",
            "radar stall-mid-reply",
            "meter partial",
            "radar garbage-in-reply",
            "radar identity x",
            "radar set-nak",
            "radar replug-power-on",
            "meter set-nak now",
            "meter set-then-panel",
            "meter set-then-panel bogus",
            "meter replug-power-on now",
            "sysfs vanish /etc/passwd",
            "sysfs vanish ../x",
            "sysfs value sys/x",
            "meter slow soon",
            "meter slow 600000",
            "meter function bogus",
            "pinecil unplug",
        ] {
            assert!(Fault::parse(line).is_err(), "{line:?}");
        }
    }
}
