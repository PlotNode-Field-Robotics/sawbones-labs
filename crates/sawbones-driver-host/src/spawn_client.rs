//! The daemon's side of the spawner socket: ask the root spawner to start a
//! sealed executable as the driver user, and get the pipes back.

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::spawn_wire::{recv_msg, send_msg, ClientMsg, ProcLimits, ServerMsg};

/// How long the daemon waits for the spawner to answer a spawn request.
const SPAWN_WAIT: Duration = Duration::from_secs(5);

/// How a spawned process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitInfo {
    /// The exit code, if it exited.
    pub code: Option<i32>,
    /// The signal that killed it, if one did.
    pub signal: Option<i32>,
}

/// A process the spawner started: its pipes (to be taken once), its id and a
/// way to see that it ended and to kill it.
pub struct SpawnedChild {
    /// The process id in the spawner's pid namespace.
    pub pid: u32,
    /// The driver's stdin (write end).
    pub stdin: Option<File>,
    /// The driver's stdout (read end).
    pub stdout: Option<File>,
    /// The driver's stderr (read end).
    pub stderr: Option<File>,
    conn: UnixStream,
    state: Arc<Mutex<Option<ExitInfo>>>,
}

impl std::fmt::Debug for SpawnedChild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnedChild")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl SpawnedChild {
    /// Asks the spawner at `socket` to start `sealed` as `name` with `args`
    /// and `limits`.
    ///
    /// # Errors
    ///
    /// The socket cannot be reached, the spawner refused (its fixed reason is
    /// in the error text) or answered wrongly.
    pub fn start(
        socket: &Path,
        sealed: &OwnedFd,
        name: &str,
        args: &[String],
        limits: ProcLimits,
    ) -> io::Result<Self> {
        let conn = UnixStream::connect(socket)?;
        conn.set_read_timeout(Some(SPAWN_WAIT))?;
        conn.set_write_timeout(Some(SPAWN_WAIT))?;
        send_msg(
            &conn,
            &ClientMsg::Spawn {
                name: name.to_owned(),
                args: args.to_vec(),
                limits,
            },
            &[sealed.as_fd()],
        )?;
        let Some((reply, fds)) = recv_msg::<ServerMsg>(&conn, 3)? else {
            return Err(io::Error::other("the spawner closed the connection"));
        };
        let (pid, [stdin, stdout, stderr]) = match (reply, <[OwnedFd; 3]>::try_from(fds)) {
            (ServerMsg::Started { pid }, Ok(fds)) => (pid, fds),
            (ServerMsg::Refused { reason }, _) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("the spawner refused: {reason}"),
                ))
            }
            _ => return Err(io::Error::other("the spawner answered wrongly")),
        };
        conn.set_read_timeout(None)?;
        let state = Arc::new(Mutex::new(None));
        let watcher = conn.try_clone()?;
        let shared = Arc::clone(&state);
        std::thread::Builder::new()
            .name("saw-spawn-watch".into())
            .spawn(move || {
                let info = match recv_msg::<ServerMsg>(&watcher, 0) {
                    Ok(Some((ServerMsg::Exited { code, signal }, _))) => ExitInfo { code, signal },
                    // The spawner went away: the process is gone with it.
                    _ => ExitInfo {
                        code: None,
                        signal: None,
                    },
                };
                *shared.lock().unwrap_or_else(|p| p.into_inner()) = Some(info);
            })?;
        Ok(Self {
            pid,
            stdin: Some(File::from(stdin)),
            stdout: Some(File::from(stdout)),
            stderr: Some(File::from(stderr)),
            conn,
            state,
        })
    }

    /// Whether the process has ended.
    pub fn exited(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }

    /// How it ended, once it has.
    pub fn exit_info(&self) -> Option<ExitInfo> {
        *self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Kills the process and waits (briefly) for the spawner to say it is
    /// gone. Closing the connection kills it too, so a dead spawner or a
    /// lost message cannot leave it running.
    pub fn kill(&mut self) {
        let _ = send_msg(&self.conn, &ClientMsg::Kill {}, &[]);
        let end = Instant::now() + Duration::from_secs(1);
        while !self.exited() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = self.conn.shutdown(std::net::Shutdown::Both);
    }
}

impl Drop for SpawnedChild {
    fn drop(&mut self) {
        // Closing the connection makes the spawner kill the process.
        let _ = self.conn.shutdown(std::net::Shutdown::Both);
    }
}
