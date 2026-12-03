//! A source scan: this crate reads files and nothing else.

use std::fs;
use std::path::Path;

fn source_files() -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "rs") {
            let text = fs::read_to_string(&p).unwrap();
            // Only the shipped code: stop at the unit-test module.
            let shipped = text.split("#[cfg(test)]").next().unwrap().to_owned();
            out.push((
                p.file_name().unwrap().to_string_lossy().into_owned(),
                shipped,
            ));
        }
    }
    out
}

#[test]
fn no_shipped_code_can_write_run_or_read_the_clock() {
    let banned = [
        "fs::write",
        "File::create",
        "OpenOptions",
        "create_dir",
        "remove_file",
        "remove_dir",
        "fs::rename",
        "fs::copy",
        "set_permissions",
        "Command::new",
        "TcpStream",
        "UdpSocket",
        "SystemTime",
        "UtcNanos::now",
        "SystemClock",
        "as_untrusted_str",
        "unsafe ",
        "f64",
        "f32",
        "todo!",
        "unimplemented!",
    ];
    for (file, text) in source_files() {
        // Doc comments may mention a banned word; code may not.
        for (n, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap();
            for word in banned {
                assert!(
                    !code.contains(word),
                    "{file}:{} uses `{word}`: {line}",
                    n + 1
                );
            }
        }
    }
}

#[test]
fn the_only_sysfs_access_is_through_the_bounded_reader_or_directory_listing() {
    for (file, text) in source_files() {
        for (n, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap();
            // `fs::read(` and `read_to_string` are unbounded reads.
            assert!(
                !code.contains("fs::read(") && !code.contains("read_to_string"),
                "{file}:{} reads a file without a bound: {line}",
                n + 1
            );
        }
    }
}
