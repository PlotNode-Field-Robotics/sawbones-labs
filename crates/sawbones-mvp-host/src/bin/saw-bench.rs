//! `saw-bench`: the bench MVP host.
//!
//! ```text
//! saw-bench --sim                         the simulated bench, MCP on stdio
//! saw-bench --config FILE [--state-dir DIR]   real instruments, MCP on stdio
//! saw-bench --config FILE [--state-dir DIR] --headless   poll only, no MCP
//! ```
//!
//! Nothing but MCP messages is written on stdout; errors go to stderr. In
//! live mode a thread reads stdin, so the poll loop runs between messages.

use std::io::{self, BufReader, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use sawbones_instrument::{Clock, SystemClock};
use sawbones_mcp::{read_message, serve, too_long_reply, Server};
use sawbones_mvp_host::config;
use sawbones_mvp_host::outbox::{OutboxSink, StatedClock};
use sawbones_mvp_host::readers::real_opener_in;
use sawbones_mvp_host::sim::SimWorld;
use sawbones_mvp_host::{Bench, Host};

const USAGE: &str =
    "usage: saw-bench --sim | saw-bench --config FILE [--state-dir DIR] [--headless]";

/// The longest the loop sleeps between instrument polls.
const MAX_WAIT: Duration = Duration::from_millis(1000);

#[derive(Debug, Default)]
struct Args {
    sim: bool,
    config: Option<PathBuf>,
    state_dir: Option<PathBuf>,
    headless: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = std::env::args_os().skip(1);
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--sim") => a.sim = true,
            Some("--headless") => a.headless = true,
            Some("--config") => a.config = Some(it.next().ok_or(USAGE)?.into()),
            Some("--state-dir") => a.state_dir = Some(it.next().ok_or(USAGE)?.into()),
            _ => return Err(USAGE.to_owned()),
        }
    }
    match (a.sim, &a.config) {
        (true, None) if !a.headless && a.state_dir.is_none() => Ok(a),
        (false, Some(_)) => Ok(a),
        _ => Err(USAGE.to_owned()),
    }
}

fn fail(message: &str) -> ! {
    eprintln!("saw-bench: {message}");
    std::process::exit(1)
}

fn main() {
    let args = parse_args().unwrap_or_else(|usage| {
        eprintln!("{usage}");
        std::process::exit(2)
    });
    if args.sim {
        let world = SimWorld::new().unwrap_or_else(|e| fail(&format!("sim tree: {}", e.kind())));
        let bench = Bench::sim(world).unwrap_or_else(|e| fail(&e.to_string()));
        let mut server = Server::with_backend(bench);
        let stdin = io::stdin();
        let stdout = io::stdout();
        if let Err(e) = serve(&mut server, BufReader::new(stdin.lock()), stdout.lock()) {
            fail(&e.kind().to_string());
        }
        return;
    }
    let path = args.config.unwrap_or_else(|| fail(USAGE));
    let config = config::load(&path).unwrap_or_else(|e| fail(&e.to_string()));
    if let Some(dir) = &args.state_dir {
        if !dir.is_dir() {
            fail("--state-dir is not a directory");
        }
    }
    if args.state_dir.is_none()
        && config
            .instruments
            .iter()
            .any(|i| i.kind == config::Kind::SerialTap)
    {
        fail("a serial_tap instrument needs --state-dir: its capture files go there");
    }
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let stated = StatedClock::new(Arc::clone(&clock), config.time_source);
    let heartbeat = Duration::from_secs(config.heartbeat_s);
    let mut host = Host::new(config, Arc::clone(&clock), |c| {
        real_opener_in(c, Arc::clone(&clock), args.state_dir.clone())
    });
    // The export outbox, in the state directory. If it cannot open, the
    // bench still serves readings and bench_status says the outbox is off.
    if let Some(dir) = &args.state_dir {
        match OutboxSink::open(dir, stated, heartbeat) {
            Ok(sink) => host.set_sink(Box::new(sink)),
            Err(e) => eprintln!("saw-bench: {e}; serving without the outbox"),
        }
    }
    if args.headless {
        loop {
            host.tick();
            std::thread::sleep(wait(&host));
        }
    }
    live(Server::with_backend(Bench::live(host)));
}

/// How long until the next instrument is due, at most [`MAX_WAIT`].
fn wait(host: &Host) -> Duration {
    let Some(due) = host.next_due() else {
        return MAX_WAIT;
    };
    let ns = due.nanos_since(host.now()).max(0);
    Duration::from_nanos(u64::try_from(ns).unwrap_or(0)).min(MAX_WAIT)
}

/// Serves MCP on stdio while ticking the host between messages.
fn live(mut server: Server<Bench>) {
    let (tx, rx) = mpsc::channel::<Option<Vec<u8>>>();
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut input = BufReader::new(stdin.lock());
        let mut buf = Vec::new();
        loop {
            match read_message(&mut input, &mut buf) {
                Ok(Some(false)) => {
                    if tx.send(Some(buf.clone())).is_err() {
                        return;
                    }
                }
                Ok(Some(true)) => {
                    if tx.send(None).is_err() {
                        return;
                    }
                }
                Ok(None) | Err(_) => return,
            }
        }
    });
    let stdout = io::stdout();
    let mut out = stdout.lock();
    loop {
        server.backend_mut().host_mut().tick();
        let timeout = wait(server.backend().host());
        let message = match rx.recv_timeout(timeout) {
            Ok(m) => m,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let reply = match message {
            Some(line) => server.handle(&line),
            None => Some(too_long_reply()),
        };
        if let Some(reply) = reply {
            let written = out
                .write_all(reply.as_bytes())
                .and_then(|()| out.write_all(b"\n"))
                .and_then(|()| out.flush());
            if written.is_err() {
                return;
            }
        }
    }
}
