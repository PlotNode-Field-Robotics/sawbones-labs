//! The daemon's line reader (the one parser of bytes from a socket a hostile
//! peer controls): any bytes, in any sized pieces, give lines no longer than
//! the cap, never hold more than the cap, never panic, and agree with
//! `sawbones_mcp::read_message` on the same bytes.
#![no_main]

use std::io::{self, BufReader, Cursor, Read};

use libfuzzer_sys::fuzz_target;
use sawbones_mvp_host::frame::{Event, LineReader, MAX_LINE};

/// A reader that returns its bytes in pieces of the sizes the input chose.
struct Pieces<'a> {
    data: &'a [u8],
    sizes: &'a [u8],
    n: usize,
}

impl Read for Pieces<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.data.is_empty() {
            return Ok(0);
        }
        let want = 1 + usize::from(self.sizes[self.n % self.sizes.len()]) * 37;
        self.n += 1;
        let k = want.min(out.len()).min(self.data.len());
        out[..k].copy_from_slice(&self.data[..k]);
        self.data = &self.data[k..];
        Ok(k)
    }
}

fuzz_target!(|input: &[u8]| {
    let Some((head, data)) = input.split_first_chunk::<4>() else {
        return;
    };
    let mut reader = LineReader::new(Pieces {
        data,
        sizes: head,
        n: 0,
    });
    let mut got = Vec::new();
    loop {
        let event = reader.read_event().expect("an in-memory read cannot fail");
        assert!(reader.buffered() <= MAX_LINE, "held more than the cap");
        match event {
            Event::Line(l) => {
                assert!(l.len() <= MAX_LINE, "a line over the cap");
                got.push(Some(l));
            }
            Event::TooLong => got.push(None),
            Event::Idle => panic!("an in-memory reader never times out"),
            Event::Eof => break,
        }
    }
    // The MCP server's own reader, on the same bytes.
    let mut input = BufReader::new(Cursor::new(data));
    let mut buf = Vec::new();
    let mut want = Vec::new();
    while let Some(too_long) = sawbones_mcp::read_message(&mut input, &mut buf).unwrap() {
        want.push((!too_long).then(|| buf.clone()));
    }
    assert_eq!(got, want, "the daemon's reader and the MCP reader disagree");
});
