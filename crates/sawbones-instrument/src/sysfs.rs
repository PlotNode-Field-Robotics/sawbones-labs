//! Reading attribute files the kernel exposes under `/sys`.
//!
//! Every sysfs reader takes its directory as a path, so tests point it at a
//! temporary directory laid out like the real one.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::InstrumentError;

/// Most bytes read from one attribute file. Real attributes are a line.
pub const ATTR_MAX_BYTES: u64 = 4096;

/// One device directory under `/sys` (or a test directory shaped like one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SysfsDir {
    dir: PathBuf,
}

impl SysfsDir {
    /// Wraps a directory. Nothing is read yet.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// Whether an attribute file exists.
    pub fn has(&self, attr: &str) -> bool {
        self.dir.join(attr).is_file()
    }

    /// Reads an attribute as raw bytes, at most [`ATTR_MAX_BYTES`]. A missing
    /// file or directory is [`InstrumentError::Absent`]; a read error (the
    /// kernel returns one when the device stops answering) is
    /// [`InstrumentError::Io`]. Error text names `attr` only, never the
    /// directory. `attr` must be a plain file name.
    pub fn read_bytes(&self, attr: &str) -> Result<Vec<u8>, InstrumentError> {
        if attr.is_empty() || attr.contains(['/', '\\']) || attr == "." || attr == ".." {
            return Err(InstrumentError::Unsupported(
                "attribute name is not a plain file name",
            ));
        }
        let path = self.dir.join(attr);
        // Error text names the attribute only, never the full path: a sysfs
        // path can contain a device serial (a 1-Wire id). The caller knows
        // which directory it asked.
        // Only a regular file is read. Opening a FIFO would block forever
        // and opening a device node can have effects; real attributes are
        // regular files (#323).
        let kind = fs::metadata(&path).map_err(|e| map_io(attr, &e))?;
        if !kind.is_file() {
            return Err(InstrumentError::Io(format!("{attr}: not a regular file")));
        }
        let file = fs::File::open(&path).map_err(|e| map_io(attr, &e))?;
        let mut bytes = Vec::new();
        file.take(ATTR_MAX_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|e| map_io(attr, &e))?;
        Ok(bytes)
    }

    /// Reads an attribute as text with surrounding whitespace removed.
    /// Invalid UTF-8 is [`InstrumentError::Malformed`].
    pub fn read_trimmed(&self, attr: &str) -> Result<String, InstrumentError> {
        let bytes = self.read_bytes(attr)?;
        match String::from_utf8(bytes) {
            Ok(text) => Ok(text.trim().to_owned()),
            Err(e) => Err(InstrumentError::Malformed(
                sawbones_reading::WorldText::from_bytes_lossy(
                    e.as_bytes(),
                    crate::RAW_TEXT_MAX_BYTES,
                ),
            )),
        }
    }

    /// Reads an attribute as a signed integer, which is how hwmon and IIO
    /// report raw values (millivolts, milliamps, millidegrees).
    pub fn read_i64(&self, attr: &str) -> Result<i64, InstrumentError> {
        let text = self.read_trimmed(attr)?;
        text.parse().map_err(|_| {
            InstrumentError::Malformed(sawbones_reading::WorldText::new(
                &text,
                crate::RAW_TEXT_MAX_BYTES,
            ))
        })
    }
}

fn map_io(attr: &str, e: &io::Error) -> InstrumentError {
    if e.kind() == io::ErrorKind::NotFound {
        InstrumentError::Absent(attr.to_owned())
    } else {
        InstrumentError::Io(format!("{attr}: {}", e.kind()))
    }
}

/// Finds every directory directly under `class_dir` whose `name` attribute
/// equals `name`, sorted by path. For hwmon, `class_dir` is
/// `/sys/class/hwmon` and `name` is the driver's name (`powerz`, `sht4x`).
/// A missing `class_dir` gives an empty list.
pub fn find_by_name(class_dir: &Path, name: &str) -> Vec<SysfsDir> {
    let Ok(entries) = fs::read_dir(class_dir) else {
        return Vec::new();
    };
    let mut found: Vec<SysfsDir> = entries
        .filter_map(Result::ok)
        .map(|e| SysfsDir::new(e.path()))
        .filter(|d| d.read_trimmed("name").is_ok_and(|n| n == name))
        .collect();
    found.sort_by(|a, b| a.dir.cmp(&b.dir));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sawbones-sysfs-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_trimmed_text_and_integers() {
        let root = scratch("read");
        fs::write(root.join("name"), "powerz\n").unwrap();
        fs::write(root.join("in0_input"), "5012\n").unwrap();
        fs::write(root.join("curr1_input"), "-250\n").unwrap();
        let dir = SysfsDir::new(&root);
        assert!(dir.has("name"));
        assert_eq!(dir.read_trimmed("name").unwrap(), "powerz");
        assert_eq!(dir.read_i64("in0_input").unwrap(), 5012);
        assert_eq!(dir.read_i64("curr1_input").unwrap(), -250);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_attribute_is_absent_and_junk_is_malformed() {
        let root = scratch("missing");
        fs::write(root.join("in0_input"), "five volts\n").unwrap();
        let dir = SysfsDir::new(&root);
        assert!(matches!(
            dir.read_i64("in9_input"),
            Err(InstrumentError::Absent(_))
        ));
        assert!(matches!(
            dir.read_i64("in0_input"),
            Err(InstrumentError::Malformed(_))
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn regression_323_only_a_regular_file_is_read() {
        let root = scratch("kinds");
        fs::create_dir_all(root.join("a_directory")).unwrap();
        let dir = SysfsDir::new(&root);
        assert!(matches!(
            dir.read_bytes("a_directory"),
            Err(InstrumentError::Io(_))
        ));
        // A FIFO with no writer would block an open forever. It must be
        // refused without being opened.
        let made = std::process::Command::new("mkfifo")
            .arg(root.join("a_fifo"))
            .status()
            .is_ok_and(|s| s.success());
        if made {
            assert!(matches!(
                dir.read_bytes("a_fifo"),
                Err(InstrumentError::Io(_))
            ));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_attribute_name_cannot_walk_out_of_the_directory() {
        let dir = SysfsDir::new(scratch("walk"));
        for bad in ["../secret", "a/b", "..", "", "a\\b"] {
            assert!(
                matches!(dir.read_bytes(bad), Err(InstrumentError::Unsupported(_))),
                "{bad}"
            );
        }
        fs::remove_dir_all(dir.path()).unwrap();
    }

    #[test]
    fn finds_devices_by_driver_name_in_path_order() {
        let class = scratch("class");
        for (n, name) in [
            ("hwmon0", "cpu_thermal"),
            ("hwmon2", "powerz"),
            ("hwmon1", "powerz"),
        ] {
            fs::create_dir_all(class.join(n)).unwrap();
            fs::write(class.join(n).join("name"), format!("{name}\n")).unwrap();
        }
        let found = find_by_name(&class, "powerz");
        let names: Vec<_> = found
            .iter()
            .map(|d| d.path().file_name().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["hwmon1", "hwmon2"]);
        assert!(find_by_name(&class.join("nope"), "powerz").is_empty());
        fs::remove_dir_all(class).unwrap();
    }

    #[test]
    fn errors_name_the_attribute_and_never_the_directory() {
        // A directory named like a 1-Wire device (synthetic id).
        let root = scratch("28-00000000feed");
        fs::create_dir_all(root.join("a_directory")).unwrap();
        let dir = SysfsDir::new(&root);
        let missing = dir.read_bytes("temperature").unwrap_err();
        assert_eq!(missing, InstrumentError::Absent("temperature".to_owned()));
        let not_file = dir.read_bytes("a_directory").unwrap_err();
        assert_eq!(
            not_file,
            InstrumentError::Io("a_directory: not a regular file".to_owned())
        );
        let gone = SysfsDir::new(root.join("vanished")).read_bytes("w1_slave");
        assert_eq!(gone, Err(InstrumentError::Absent("w1_slave".to_owned())));
        for e in [missing, not_file, gone.unwrap_err()] {
            assert!(!e.to_string().contains("feed"), "{e}");
            assert!(!e.to_string().contains('/'), "{e}");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
