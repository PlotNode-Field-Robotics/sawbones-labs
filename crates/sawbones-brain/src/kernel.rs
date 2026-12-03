//! The kernel release and the board model, from `/proc`.
//!
//! Both are text the system reports about itself. They are kept as
//! [`WorldText`]; the only thing parsed out of them is the kernel's
//! `(major, minor)`, by [`parse_kernel_release`], which works on the raw
//! string before it is wrapped.

use std::path::Path;

use sawbones_instrument::sysfs::SysfsDir;
use sawbones_instrument::{InstrumentError, RAW_TEXT_MAX_BYTES};
use sawbones_reading::WorldText;
use serde::{Deserialize, Serialize};

use crate::{Note, Piece, Problem};

/// A Linux kernel version, major then minor. Ordered the way versions are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct KernelVersion {
    /// Major number (the `6` in `6.12.47`).
    pub major: u32,
    /// Minor number (the `12` in `6.12.47`).
    pub minor: u32,
}

impl KernelVersion {
    /// Whether this version is `major.minor` or newer.
    pub fn at_least(self, major: u32, minor: u32) -> bool {
        self >= KernelVersion { major, minor }
    }

    /// Whether the mainline kernel of this version carries the in-kernel
    /// rtw88 driver for the RTL8812AU (the ALFA AWUS036AC adapter).
    ///
    /// Checked from primary sources: `rtw88/rtw8812au.c` exists in the
    /// kernel tag v6.13 and not in v6.12
    /// (<https://github.com/torvalds/linux/blob/v6.13/drivers/net/wireless/realtek/rtw88/rtw8812au.c>).
    /// The Raspberry Pi tree has it from `rpi-6.13.y`, not in `rpi-6.12.y`.
    /// Whether the driver works on this adapter, and whether it can do
    /// monitor mode, is **to verify** on the bench.
    pub fn has_in_kernel_rtl8812au_driver(self) -> bool {
        self.at_least(RTW88_RTL8812AU_MIN_KERNEL.0, RTW88_RTL8812AU_MIN_KERNEL.1)
    }
}

/// First kernel version with the in-kernel rtw88 RTL8812AU driver.
pub const RTW88_RTL8812AU_MIN_KERNEL: (u32, u32) = (6, 13);

/// Most digits accepted in one version number. Real ones have one or two.
const MAX_VERSION_DIGITS: usize = 6;

/// Parses `(major, minor)` from a kernel release string such as
/// `6.12.47+rpt-rpi-v8` or `6.13.0-rc1`.
///
/// The string must start with `major.minor` (ASCII digits, no sign, no
/// leading dot), and what follows the minor number must be the end of the
/// string or one of `. - + _ ~`. The whole string must be printable ASCII with
/// no spaces and at most 256 bytes. Anything else is `None`: a release string
/// is outside text and a wrong guess here would pick the wrong driver advice.
pub fn parse_kernel_release(release: &str) -> Option<KernelVersion> {
    let release = release.trim();
    // Real release strings are printable ASCII without spaces. Control
    // characters, spaces or non-ASCII anywhere mean this is not one.
    if release.len() > 256 || !release.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let (major, rest) = take_digits(release)?;
    let rest = rest.strip_prefix('.')?;
    let (minor, rest) = take_digits(rest)?;
    match rest.chars().next() {
        None | Some('.' | '-' | '+' | '_' | '~') => Some(KernelVersion { major, minor }),
        Some(_) => None,
    }
}

fn take_digits(s: &str) -> Option<(u32, &str)> {
    let end = s.bytes().take_while(u8::is_ascii_digit).count();
    if end == 0 || end > MAX_VERSION_DIGITS {
        return None;
    }
    Some((s[..end].parse().ok()?, &s[end..]))
}

/// What the brain says about itself: kernel and board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrainInfo {
    /// `/proc/sys/kernel/osrelease`, exactly as the kernel wrote it.
    pub kernel_release: Option<WorldText>,
    /// `(major, minor)` parsed from the release, if it parses.
    pub kernel: Option<KernelVersion>,
    /// `/proc/device-tree/model` (for example a Compute Module 4 model
    /// string), with the trailing NUL the device tree adds removed.
    pub board_model: Option<WorldText>,
}

impl BrainInfo {
    /// Reads the kernel release and board model under `proc_root`. A missing
    /// file is `None` plus a [`Note`], not an error; any other failure is `None` and goes
    /// into `problems`.
    pub(crate) fn read(
        proc_root: &Path,
        problems: &mut Vec<Problem>,
        notes: &mut Vec<Note>,
    ) -> Self {
        let mut kernel_release = None;
        let mut kernel = None;
        let kdir = SysfsDir::new(proc_root.join("sys").join("kernel"));
        match kdir.read_bytes("osrelease") {
            Ok(bytes) => {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    kernel = parse_kernel_release(text);
                }
                kernel_release = Some(WorldText::from_bytes_lossy(
                    trim_ascii_end(&bytes),
                    RAW_TEXT_MAX_BYTES,
                ));
            }
            Err(InstrumentError::Absent(_)) => notes.push(Note::Unavailable(Piece::KernelRelease)),
            Err(e) => problems.push(Problem::new(Piece::KernelRelease, e)),
        }

        let mut board_model = None;
        let ddir = SysfsDir::new(proc_root.join("device-tree"));
        match ddir.read_bytes("model") {
            Ok(bytes) => {
                // Device-tree strings end in a NUL byte; nothing after the
                // first NUL is part of the model.
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                board_model = Some(WorldText::from_bytes_lossy(
                    trim_ascii_end(&bytes[..end]),
                    RAW_TEXT_MAX_BYTES,
                ));
            }
            Err(InstrumentError::Absent(_)) => notes.push(Note::Unavailable(Piece::BoardModel)),
            Err(e) => problems.push(Problem::new(Piece::BoardModel, e)),
        }
        Self {
            kernel_release,
            kernel,
            board_model,
        }
    }
}

fn trim_ascii_end(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    &bytes[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(major: u32, minor: u32) -> Option<KernelVersion> {
        Some(KernelVersion { major, minor })
    }

    #[test]
    fn parses_real_looking_release_strings() {
        assert_eq!(parse_kernel_release("6.12.47+rpt-rpi-v8"), v(6, 12));
        assert_eq!(parse_kernel_release("6.13.0-rc1"), v(6, 13));
        assert_eq!(parse_kernel_release("6.13-rc1"), v(6, 13));
        assert_eq!(parse_kernel_release("6.1.31-v8+\n"), v(6, 1));
        assert_eq!(parse_kernel_release("5.10"), v(5, 10));
        assert_eq!(parse_kernel_release("  6.6.62 "), v(6, 6));
        assert_eq!(parse_kernel_release("10.200.3"), v(10, 200));
    }

    #[test]
    fn rejects_anything_that_is_not_major_dot_minor() {
        for bad in [
            "",
            "6",
            "6.",
            ".6.1",
            "6.x",
            "x.6",
            "-6.1",
            "+6.1",
            "6..1",
            "6.1rc1",
            "6.1 x",
            "6.12.1\u{1b}[31m",
            "6.12.1\nx",
            "6.12.1\u{e9}",
            "6 .1",
            "six.one",
            "6.1\u{0}",
            "1234567.1",
            "6.1234567",
            "６.１",
        ] {
            assert_eq!(parse_kernel_release(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn versions_compare_as_versions_not_as_text() {
        assert!(v(6, 9) < v(6, 13));
        assert!(v(6, 13) < v(7, 0));
        assert!(v(6, 13).unwrap().at_least(6, 13));
        assert!(v(6, 14).unwrap().at_least(6, 13));
        assert!(!v(6, 12).unwrap().at_least(6, 13));
        assert!(v(7, 0).unwrap().at_least(6, 13));
        assert!(!v(5, 99).unwrap().at_least(6, 0));
    }

    #[test]
    fn the_rtl8812au_driver_boundary_is_6_13() {
        assert!(!v(6, 12).unwrap().has_in_kernel_rtl8812au_driver());
        assert!(v(6, 13).unwrap().has_in_kernel_rtl8812au_driver());
        assert!(v(6, 14).unwrap().has_in_kernel_rtl8812au_driver());
        assert!(!v(5, 15).unwrap().has_in_kernel_rtl8812au_driver());
    }
}
