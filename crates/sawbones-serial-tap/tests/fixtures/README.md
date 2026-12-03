# Test fixtures

**Synthetic. Not captured from any real device.** Every byte in these files is invented.

Real captures are raw site recordings. They never go in this directory or anywhere else in this public repository. A host that records a real line writes it outside any git work tree.

Each file here is made by a function in [`src/synthetic.rs`](../../src/synthetic.rs), and `tests/fixture.rs` checks that the file still matches its function byte for byte. To change a fixture, change the function, run the tests once with `SAWBONES_REGENERATE_FIXTURES=1`, and commit both. Every file name starts with `synthetic-` and every header label contains `synthetic`; a test checks both.

The format is the crate's capture format: one header line, then one line per chunk with integer nanoseconds and lower-case hex.

## `synthetic-eg4-rs485.jsonl`

Made by `fixture_eg4_rs485`. A Modbus master polling unit 1 at 9600 8N1, both directions heard, as on a two-wire RS485 line. The register numbers follow the community map named in the repo research; the values are invented.

| Part | Why it is there |
| --- | --- |
| A read of holding registers 201 to 234 every second, 12 times | A poll series with a one-second period |
| A read of registers 100 to 101 after each, request and response in one chunk | Two frames in one chunk |
| Second 3: no response | A missing response |
| Second 5: the response arrives in three chunks 16 ms apart | A frame split across chunks, as a USB adapter delivers it |
| Second 6: an illegal-address exception (code 2) | An exception response |
| Second 7: one bit flipped in the response | A bad CRC: the bytes stay unframed |
| Second 9: three bytes of line noise | Unframed bytes before a frame |

## `synthetic-jbd-rs485.jsonl`

Made by `fixture_jbd_rs485`. A host reading pack status (function `0x78`, start `0x1000`) from packs 1 and 2 every two seconds, in the JBD UP-series framing. Pack 2 never answers. Pack 1's 64-byte payloads are invented and do not decode to plausible values; responses arrive in 62-byte chunks.
