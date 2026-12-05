//! `saw-fake-bench --dir DIR [--poll-ms N]`: the OS-level fake bench.
//!
//! Creates the fake bench under DIR (see the crate README), prints the
//! command that runs the real host against it, then follows `DIR/control`:
//! every line appended to it is a fault (`meter unplug`, `sysfs vanish
//! sys/...`; the full list is in the README). Each line is answered in
//! `DIR/control.log` with `ok LINE` or `error LINE: WHY`. The line `quit`
//! stops the process and removes the serial links.
//!
//! `DIR/effects.log` is the simulated meter's effect log, one line per state
//! change the meter actually applied, appended in order (never rewritten), so
//! a harness outside this process can read what really reached the
//! instrument. It is created empty at start. The host does not read it.
//!
//! Signals are not used: this crate holds no `unsafe` and has no signal
//! crate to use. SIGTERM or SIGINT ends the process without cleanup; the
//! links are then left dangling, which a real unplug would also do.

#[cfg(target_os = "linux")]
fn main() {
    use std::fs;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::path::PathBuf;
    use std::time::Duration;

    use sawbones_bench_fakes::{FakeBench, Fault, Options};

    const USAGE: &str = "usage: saw-fake-bench --dir DIR [--poll-ms N]";
    let mut dir: Option<PathBuf> = None;
    let mut options = Options::default();
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("--dir") => dir = args.next().map(PathBuf::from),
            Some("--poll-ms") => {
                match args
                    .next()
                    .and_then(|v| v.to_str().and_then(|v| v.parse().ok()))
                {
                    Some(n) => options.poll_ms = n,
                    None => {
                        eprintln!("{USAGE}");
                        std::process::exit(2);
                    }
                }
            }
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let Some(dir) = dir else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    let bench = match FakeBench::create(&dir, &options) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("saw-fake-bench: {e}");
            std::process::exit(1);
        }
    };
    let control = dir.join("control");
    let log = dir.join("control.log");
    let effects_log = dir.join("effects.log");
    if let Err(e) = fs::write(&control, b"")
        .and_then(|()| fs::write(&log, b""))
        .and_then(|()| fs::write(&effects_log, b""))
    {
        eprintln!("saw-fake-bench: {e}");
        std::process::exit(1);
    }
    println!(
        "ready: saw-bench --config {} --state-dir {}",
        bench.config_path().display(),
        bench.state_dir().display()
    );
    let _ = std::io::stdout().flush();
    let mut offset = 0u64;
    let mut pending = String::new();
    let mut effects_written = 0usize;
    loop {
        flush_effects(&bench, &effects_log, &mut effects_written);
        if let Ok(mut f) = fs::File::open(&control) {
            if f.seek(SeekFrom::Start(offset)).is_ok() {
                let mut text = String::new();
                if let Ok(n) = f.read_to_string(&mut text) {
                    offset += n as u64;
                    pending.push_str(&text);
                }
            }
        }
        while let Some(end) = pending.find('\n') {
            let line: String = pending.drain(..=end).collect();
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line == "quit" {
                // Entries from the last moments must reach the file too.
                flush_effects(&bench, &effects_log, &mut effects_written);
                return;
            }
            let answer = match Fault::parse(line) {
                Ok(fault) => match bench.inject(&fault) {
                    Ok(()) => format!("ok {line}\n"),
                    Err(e) => format!("error {line}: {}\n", e.kind()),
                },
                Err(e) => format!("error {line}: {e}\n"),
            };
            if let Ok(mut f) = fs::OpenOptions::new().append(true).open(&log) {
                let _ = f.write_all(answer.as_bytes());
            }
            flush_effects(&bench, &effects_log, &mut effects_written);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Appends the effect log entries not yet written to `path`, one line each,
/// one write per entry. The count advances past an entry only when its
/// write worked, so a failed write is retried and no entry is skipped. A
/// write that fails partway (a full disk) can leave a cut line before the
/// retried one; a reader treats a line that does not parse as damage.
#[cfg(target_os = "linux")]
fn flush_effects(
    bench: &sawbones_bench_fakes::FakeBench,
    path: &std::path::Path,
    written: &mut usize,
) {
    use std::io::Write;

    let effects = bench.meter_effects();
    if effects.len() <= *written {
        return;
    }
    let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(path) else {
        return;
    };
    for e in &effects[*written..] {
        let mut line = e.to_line();
        line.push('\n');
        if f.write_all(line.as_bytes()).is_err() {
            return;
        }
        *written += 1;
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("saw-fake-bench needs Linux pseudo-terminals");
    std::process::exit(1);
}
