//! The wire between the daemon and the root spawner (#534, step 2a).
//!
//! One connection serves one driver process. The daemon sends one
//! [`ClientMsg::Spawn`] with the sealed executable attached as one
//! descriptor (`SCM_RIGHTS`); the spawner answers [`ServerMsg::Started`] with
//! the three pipe ends attached (the driver's stdin, stdout and stderr), or
//! [`ServerMsg::Refused`]. Later the daemon may send [`ClientMsg::Kill`], and
//! the spawner sends [`ServerMsg::Exited`] when the process ends. If the
//! connection closes, the spawner kills the process.
//!
//! Messages are a 4-byte big-endian length (at most [`MAX_MESSAGE_BYTES`])
//! and JSON that refuses unknown fields. Descriptors travel with the first
//! bytes of a message and nowhere else.

use std::io::{self, IoSlice, IoSliceMut, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;

use rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Largest message body, in bytes. A request is a few hundred bytes.
pub const MAX_MESSAGE_BYTES: usize = 4096;

/// Most descriptors a message may carry (the reply carries three).
pub const MAX_FDS: usize = 3;

pub use crate::config::ProcLimits;

/// A message from the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientMsg {
    /// Start a driver. Exactly one descriptor is attached: the sealed
    /// executable.
    Spawn {
        /// The driver's `argv[0]`, matching `[a-z0-9_.]{1,32}`.
        name: String,
        /// Arguments: printable ASCII without spaces, each 1 to 128 bytes.
        args: Vec<String>,
        /// The limits asked for; the spawner refuses any over its ceiling.
        limits: ProcLimits,
    },
    /// Kill the process now.
    Kill {},
}

/// A message from the spawner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerMsg {
    /// The process runs. Three descriptors are attached: the driver's stdin
    /// (write end), stdout (read end) and stderr (read end).
    Started {
        /// The process id in the spawner's pid namespace.
        pid: u32,
    },
    /// Not started. Fixed text, never the daemon's own words back.
    Refused {
        /// Why.
        reason: String,
    },
    /// The process ended.
    Exited {
        /// The exit code, if it exited.
        code: Option<i32>,
        /// The signal, if it was killed by one.
        signal: Option<i32>,
    },
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_owned())
}

/// Whether `s` is a legal argument: 1 to 128 bytes of printable ASCII
/// without spaces.
pub fn valid_arg(s: &str) -> bool {
    (1..=128).contains(&s.len()) && s.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// Sends `msg` with `fds` attached to its first bytes.
///
/// # Errors
///
/// A message over [`MAX_MESSAGE_BYTES`], more than [`MAX_FDS`] descriptors,
/// or an error from the socket.
pub fn send_msg<T: Serialize>(
    stream: &UnixStream,
    msg: &T,
    fds: &[BorrowedFd<'_>],
) -> io::Result<()> {
    if fds.len() > MAX_FDS {
        return Err(bad("too many descriptors"));
    }
    let body = serde_json::to_vec(msg).map_err(|_| bad("message cannot be encoded"))?;
    if body.is_empty() || body.len() > MAX_MESSAGE_BYTES {
        return Err(bad("message is empty or over the limit"));
    }
    let mut buf = Vec::with_capacity(4 + body.len());
    buf.extend_from_slice(&(body.len() as u32).to_be_bytes());
    buf.extend_from_slice(&body);
    let mut sent = 0;
    let mut first = true;
    while sent < buf.len() {
        let n = if first && !fds.is_empty() {
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
            let mut cmsg = SendAncillaryBuffer::new(&mut space);
            if !cmsg.push(SendAncillaryMessage::ScmRights(fds)) {
                return Err(bad("descriptors do not fit"));
            }
            sendmsg(
                stream,
                &[IoSlice::new(&buf[sent..])],
                &mut cmsg,
                SendFlags::NOSIGNAL,
            )
        } else {
            sendmsg(
                stream,
                &[IoSlice::new(&buf[sent..])],
                &mut SendAncillaryBuffer::default(),
                SendFlags::NOSIGNAL,
            )
        };
        match n {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => sent += n,
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
        }
        first = false;
    }
    Ok(())
}

/// Receives one message and the descriptors that came with it. `Ok(None)` is
/// a clean end of the connection between messages.
///
/// # Errors
///
/// A length of zero or over [`MAX_MESSAGE_BYTES`], a body that is not the
/// message type (an unknown field included), more than `max_fds`
/// descriptors, truncated ancillary data, or an error from the socket.
pub fn recv_msg<T: DeserializeOwned>(
    stream: &UnixStream,
    max_fds: usize,
) -> io::Result<Option<(T, Vec<OwnedFd>)>> {
    let mut fds: Vec<OwnedFd> = Vec::new();
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < header.len() {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
        let mut cmsg = RecvAncillaryBuffer::new(&mut space);
        let r = match recvmsg(
            stream,
            &mut [IoSliceMut::new(&mut header[got..])],
            &mut cmsg,
            RecvFlags::CMSG_CLOEXEC,
        ) {
            Ok(r) => r,
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
        };
        // Take every descriptor first, so that none leaks on an error below.
        for m in cmsg.drain() {
            if let RecvAncillaryMessage::ScmRights(received) = m {
                fds.extend(received);
            }
        }
        if r.flags.contains(ReturnFlags::CTRUNC) {
            return Err(bad("ancillary data was truncated"));
        }
        if r.bytes == 0 {
            return if got == 0 && fds.is_empty() {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        got += r.bytes;
    }
    if fds.len() > max_fds {
        return Err(bad("more descriptors than this message may carry"));
    }
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > MAX_MESSAGE_BYTES {
        return Err(bad("message length is zero or over the limit"));
    }
    let mut body = vec![0u8; len];
    Read::read_exact(&mut &*stream, &mut body)?;
    let msg = serde_json::from_slice(&body).map_err(|_| bad("not a valid message"))?;
    Ok(Some((msg, fds)))
}

/// The descriptors of one message as borrows, for [`send_msg`].
pub fn borrow_all(fds: &[OwnedFd]) -> Vec<BorrowedFd<'_>> {
    fds.iter().map(AsFd::as_fd).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write as _;

    fn pair() -> (UnixStream, UnixStream) {
        UnixStream::pair().unwrap()
    }

    #[test]
    fn a_message_and_its_descriptor_arrive_together() {
        let (a, b) = pair();
        let (r, w) = rustix::pipe::pipe().unwrap();
        let msg = ClientMsg::Spawn {
            name: "owon.xdm".into(),
            args: vec!["--sim".into()],
            limits: ProcLimits::default(),
        };
        send_msg(&a, &msg, &[w.as_fd()]).unwrap();
        let (got, mut fds): (ClientMsg, _) = recv_msg(&b, 1).unwrap().unwrap();
        assert_eq!(got, msg);
        assert_eq!(fds.len(), 1);
        // The descriptor is the pipe's write end.
        let mut out = File::from(fds.remove(0));
        out.write_all(b"hi").unwrap();
        drop(out);
        drop(w);
        let mut text = String::new();
        File::from(r).read_to_string(&mut text).unwrap();
        assert_eq!(text, "hi");
    }

    #[test]
    fn a_clean_close_is_none_and_a_cut_message_is_an_error() {
        let (a, b) = pair();
        drop(a);
        assert!(recv_msg::<ClientMsg>(&b, 0).unwrap().is_none());
        let (mut a, b) = pair();
        a.write_all(&[0, 0]).unwrap();
        drop(a);
        assert!(recv_msg::<ClientMsg>(&b, 0).is_err());
    }

    #[test]
    fn lengths_fields_and_descriptor_counts_are_checked() {
        for header in [0u32, (MAX_MESSAGE_BYTES as u32) + 1] {
            let (mut a, b) = pair();
            a.write_all(&header.to_be_bytes()).unwrap();
            assert!(recv_msg::<ClientMsg>(&b, 0).is_err(), "{header}");
        }
        // An unknown field is refused, not ignored.
        let (mut a, b) = pair();
        let body = br#"{"op":"kill","extra":1}"#;
        a.write_all(&(body.len() as u32).to_be_bytes()).unwrap();
        a.write_all(body).unwrap();
        assert!(recv_msg::<ClientMsg>(&b, 0).is_err());
        // More descriptors than the message may carry.
        let (a, b) = pair();
        let (r, w) = rustix::pipe::pipe().unwrap();
        send_msg(&a, &ClientMsg::Kill {}, &[r.as_fd(), w.as_fd()]).unwrap();
        assert!(recv_msg::<ClientMsg>(&b, 1).is_err());
    }

    #[test]
    fn send_refuses_too_many_descriptors_and_long_messages() {
        let (a, _b) = pair();
        let (r, w) = rustix::pipe::pipe().unwrap();
        let four = [r.as_fd(), w.as_fd(), r.as_fd(), w.as_fd()];
        assert!(send_msg(&a, &ClientMsg::Kill {}, &four).is_err());
        let long = ClientMsg::Spawn {
            name: "x".repeat(MAX_MESSAGE_BYTES),
            args: vec![],
            limits: ProcLimits::default(),
        };
        assert!(send_msg(&a, &long, &[]).is_err());
    }

    #[test]
    fn arguments_are_plain_words() {
        assert!(valid_arg("--mode"));
        assert!(valid_arg("a=b"));
        for bad in ["", "a b", "a\nb", "é", &"x".repeat(129)] {
            assert!(!valid_arg(bad), "{bad:?}");
        }
    }
}
