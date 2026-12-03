# sawbones-brain

A read-only view of the S.A.W. bench computer's own health (Raspberry Pi CM4 on a Waveshare CM4-IO-BASE-B): SoC temperature, fan controller, under-voltage and throttle flags, RTC, kernel and board, and a USB inventory with a sourced VID:PID table.

**Status: provisional, never run on the real board.** Every fact comes from a cited kernel or Raspberry Pi source, and what the real board does beyond that is marked "to verify" in the crate docs. Run `cargo doc -p sawbones-brain --open` for the source table.

It cannot write: it reads files under an injectable `/sys` root and `/proc` root, runs no command and opens no socket. A test scans the source for anything that could.
