//! `saw-bench front`: the thin front end, started once per connection (this
//! is what `ssh brain saw-bench front` runs).
//!
//! It connects to the daemon's socket and copies bytes both ways between the
//! socket and its own stdin and stdout, in fixed 16 KiB pieces, so its memory
//! does not depend on what either side sends. It reads no configuration,
//! opens no device and no state file, parses nothing, and needs no group but
//! the one that reaches the socket. It is trusted for nothing: the daemon
//! decides who is asking from the socket's peer credentials, so a front end
//! that lies, or is replaced by any other program run by the same user, gains
//! nothing it did not have.
//!
//! It ends when either side closes. If the client closes its input first, it
//! tells the daemon (a half close), lets the reply to the last request come
//! through and exits 0. If the daemon closes first (restart, refusal, a cut
//! connection), it writes one fixed line to stderr and exits 3, so the MCP
//! client sees the process end and a reason. If the last thing the daemon
//! sent was its fixed "replaced by a newer connection of the same user" line,
//! it exits 5 with its own stderr line instead. It never invents a protocol
//! message on stdout.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// Bytes copied at a time, each way.
pub const PIECE: usize = 16 * 1024;
/// After the client closes its input, how long the daemon has to finish
/// answering before the front end gives up.
pub const DRAIN_AFTER_EOF: Duration = Duration::from_secs(10);
/// The exit status when the daemon ended the connection.
pub const EXIT_DAEMON_CLOSED: i32 = 3;
/// The exit status when the socket could not be reached.
pub const EXIT_NO_SOCKET: i32 = 4;
/// The exit status when the daemon closed this connection because the same
/// user opened a newer one and this was its longest idle.
pub const EXIT_REPLACED: i32 = 5;
/// What is written to stderr when this connection was replaced.
pub const REPLACED: &str =
    "saw-bench front: this connection was closed because the same user opened a newer one (it was the longest idle); start the client again if it is still wanted\n";
/// What is written to stderr when the daemon closed the connection.
pub const DAEMON_CLOSED: &str =
    "saw-bench front: the bench daemon closed the connection (it may have restarted, or refused this user); start the client again\n";
/// What is written to stderr when the socket cannot be reached.
pub const NO_SOCKET: &str =
    "saw-bench front: cannot reach the bench daemon's socket (is it running, and is this user in the socket's group?)\n";

/// Why a relay ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The client closed its input and the daemon finished.
    ClientClosed,
    /// The daemon closed while the client was still there.
    DaemonClosed,
    /// The daemon closed it with its fixed "replaced by a newer connection"
    /// line as the last thing it sent.
    Replaced,
    /// The client stopped reading its output.
    ClientGone,
}

/// Connects to `socket`.
///
/// # Errors
///
/// The connect error.
pub fn connect(socket: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(socket)
}

/// Copies between `socket` and the given streams until either side closes.
///
/// `input` is read on its own thread; the calling thread copies the other
/// way. The two buffers are one [`PIECE`] each.
///
/// # Errors
///
/// An error setting up the relay. Errors while copying end the relay and
/// are reported as [`Ended`].
pub fn relay<I, O>(socket: UnixStream, mut input: I, mut output: O) -> io::Result<Ended>
where
    I: Read + Send + 'static,
    O: Write,
{
    let mut to_daemon = socket.try_clone()?;
    let mut from_daemon = socket.try_clone()?;
    let client_eof = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&client_eof);
    let closer = socket.try_clone()?;
    std::thread::Builder::new()
        .name("front-in".to_owned())
        .spawn(move || {
            let mut piece = vec![0u8; PIECE];
            loop {
                match input.read(&mut piece) {
                    Ok(0) => {
                        flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        // Half close: the daemon still answers what it has.
                        let _ = closer.shutdown(Shutdown::Write);
                        return;
                    }
                    Ok(n) => {
                        if to_daemon.write_all(&piece[..n]).is_err() {
                            return;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        let _ = closer.shutdown(Shutdown::Both);
                        return;
                    }
                }
            }
        })?;
    let mut piece = vec![0u8; PIECE];
    // The last bytes the daemon sent, to tell its one fixed closing line from
    // anything else. Not a parse: a byte comparison of the tail, and only the
    // exit status depends on it.
    let line = crate::daemon::CLOSED_FOR_NEWER.as_bytes();
    let mut tail: Vec<u8> = Vec::with_capacity(line.len() + 2);
    let mut eof_seen_at: Option<Instant> = None;
    from_daemon.set_read_timeout(Some(Duration::from_millis(500)))?;
    loop {
        if client_eof.load(std::sync::atomic::Ordering::SeqCst) {
            let since = *eof_seen_at.get_or_insert_with(Instant::now);
            if since.elapsed() > DRAIN_AFTER_EOF {
                let _ = socket.shutdown(Shutdown::Both);
                return Ok(Ended::ClientClosed);
            }
        }
        match from_daemon.read(&mut piece) {
            Ok(0) => {
                let _ = socket.shutdown(Shutdown::Both);
                return Ok(if client_eof.load(std::sync::atomic::Ordering::SeqCst) {
                    Ended::ClientClosed
                } else if ends_with_line(&tail, line) {
                    Ended::Replaced
                } else {
                    Ended::DaemonClosed
                });
            }
            Ok(n) => {
                tail.extend_from_slice(&piece[..n]);
                if tail.len() > line.len() + 2 {
                    let cut = tail.len() - (line.len() + 2);
                    tail.drain(..cut);
                }
                if output
                    .write_all(&piece[..n])
                    .and_then(|()| output.flush())
                    .is_err()
                {
                    let _ = socket.shutdown(Shutdown::Both);
                    return Ok(Ended::ClientGone);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => {
                let _ = socket.shutdown(Shutdown::Both);
                return Ok(Ended::DaemonClosed);
            }
        }
    }
}

/// Whether the daemon's last bytes were exactly `line` and a newline, on a
/// line of its own (the start of the stream or just after a newline).
fn ends_with_line(tail: &[u8], line: &[u8]) -> bool {
    let n = line.len() + 1;
    if tail.len() < n || !tail.ends_with(b"\n") || !tail[tail.len() - n..].starts_with(line) {
        return false;
    }
    tail.len() == n || tail[tail.len() - n - 1] == b'\n'
}

/// Runs the front end on this process's stdio and returns its exit status.
#[must_use]
pub fn run(socket: &Path) -> i32 {
    let Ok(stream) = connect(socket) else {
        let _ = io::stderr().write_all(NO_SOCKET.as_bytes());
        return EXIT_NO_SOCKET;
    };
    match relay(stream, io::stdin(), io::stdout().lock()) {
        Ok(Ended::ClientClosed) => 0,
        Ok(Ended::ClientGone) => 0,
        Ok(Ended::Replaced) => {
            let _ = io::stderr().write_all(REPLACED.as_bytes());
            EXIT_REPLACED
        }
        Ok(Ended::DaemonClosed) | Err(_) => {
            let _ = io::stderr().write_all(DAEMON_CLOSED.as_bytes());
            EXIT_DAEMON_CLOSED
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_fixed_closing_line_on_a_line_of_its_own_counts() {
        let line = crate::daemon::CLOSED_FOR_NEWER.as_bytes();
        let mut ok = line.to_vec();
        ok.push(b'\n');
        assert!(ends_with_line(&ok, line));
        let mut after = b"{\"id\":1}\n".to_vec();
        after.extend_from_slice(&ok);
        assert!(ends_with_line(
            &after[after.len() - (line.len() + 2)..],
            line
        ));
        // Inside another line (outside text cannot start a line of its own
        // with these bytes, but the check does not rely on that): not it.
        let mut inside = b"x".to_vec();
        inside.extend_from_slice(&ok);
        assert!(!ends_with_line(&inside, line));
        // Not newline-terminated, or followed by anything: not it.
        assert!(!ends_with_line(line, line));
        let mut more = ok.clone();
        more.extend_from_slice(b"{}\n");
        assert!(!ends_with_line(
            &more[more.len() - (line.len() + 2)..],
            line
        ));
    }
}
