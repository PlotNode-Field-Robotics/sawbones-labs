# The reading store

The persistent store for readings (phase A of `docs/triage-ax-design.md`, section 18). It is a module of `sawbones-mvp-host`, owned by the daemon's bench thread alone: no lock, no thread of its own, nothing shared. **PROVISIONAL**, like the host; nothing here has run on the real bench.

## What it keeps

Every reading the host releases (`Host::release`, the point where the host stamps a reading with its tier), through `host::ReadingRecorder`:

| Field | What |
| --- | --- |
| series | instrument id, `source_id`, quantity, unit: all host-validated names (`Ident`, `Unit`) |
| version | per series, 1 for the first reading, then one more each time; never reused |
| value | the exact decimal text (`DecimalValue`) |
| tier | the `Trust` the host gave it (`Measured` or `Unverified` today) |
| freshness | `Fresh`, `Stale` or `Future` at recording: age against the instrument's stale bound on the host clock |
| `recorded_at`, `received_at` | the host clock when stored; when the host received the value |
| time quality | host receive, retained, or source clock |
| identity | the first 8 bytes of a SHA-256 over instrument kind, model, serial and firmware text; 0 if none is pinned |

**Not stored, so never returned:** the model, serial and firmware text, the raw payload, the provenance topic and broker, the port path. A test searches the bytes on disk for them.

## Where

`<state dir>/readings/rs-<first record number, 20 digits>.seg`. Wired in `daemon::real_host`, so both the daemon and `saw-bench --state-dir` get it. If it cannot open, the host says so on stderr and serves without it, as it does for the outbox. `tools.rs` is untouched: no tool output changes in this piece.

**The fence.** `ReadingStore::open` refuses unless the state directory is a real directory (not a link) of the daemon's user with no group or other bit; makes `readings/` with mode 0700; and then runs the daemon's own `peer::check_state_tree` on it (owner, mode, no links, no special files, no ACL). Segments are made 0600 with `O_NOFOLLOW` and `create_new`; every read opens with `O_NOFOLLOW` and checks the file again (regular, the daemon's, no group or other bit). The daemon's periodic tree check covers the store like any other state file. The front end and the agent principals' users have no way in: the directory is 0700, the same bar as the latch record. The test `tests/store_agent_uid.rs` proves that with real user ids, where the CI job runs it as root (see below).

## Format

A segment is a run of frames: `len` (u16 LE, 1 to 512), CRC-32 of `len` and the body (u32 LE), the body (a kind byte and little-endian fields). Three kinds:

- **header**, first in every segment: magic `SAWRS1`, version, store id, first record number, creation time;
- **series definition**: a segment-local index, the series' version counter, the four names;
- **data**: the series index, version, the two times, identity, tier, freshness, time quality, value text.

A definition is written the first time a series is used in a segment, in the same `write` as its first data record, so every segment can be read alone. When the oldest segment is about to be deleted, any series whose only definition is in it is defined again in the newest segment first, carrying its counter, so **a version is never reused**, even for a series whose every reading rolled away (test `a_series_keeps_counting...`).

A reader stops at the first frame it cannot accept (short, length 0 or over 512, CRC wrong, a body that does not decode into valid types, a second header). It never looks for the next frame, so a damaged frame cannot be read as another valid one.

### Why this and not SQLite or a library

- Nothing to add: no new crate. The only dependency edge added is `sha2` (already in the tree through `sawbones-export`, same version and features) for the identity fingerprint. The CRC is 20 lines.
- SQLite is not in the dependency tree. Adding it means a C build script (`cc`) on a path that runs as the daemon, a new entry in `deny.toml`'s `[bans.build]` and `ci/build-code-allowlist.txt`, and `unsafe` FFI under a workspace that forbids `unsafe_code`. A write-ahead log would also give less control over what a power cut leaves, not more.
- The data is append-only, per-series ordered and small. An append-only segmented file with checksums is the simplest thing whose failure modes can be listed and tested byte by byte (the torn-write test cuts a record at every offset). The outbox already uses the same shape.
- The cost: no index. A range query reads the segments that overlap it (at most one MiB each, skipped by per-segment time bounds kept in memory), and `latest` is answered from memory. At the default budget (64 MiB) a full scan is a few tens of milliseconds on a Pi; if a tool needs more, an index per segment is a later addition that does not change the format.

## Bounds

- **Size:** `max_bytes` (default 64 MiB) over all segments; `segment_bytes` (default 1 MiB, at least 4096). A new segment is started when the next record would pass `segment_bytes`; then the oldest closed segments are deleted while the total is over `max_bytes`. The newest segment is never deleted. The total can pass `max_bytes` by at most about one segment. At most 4096 segments (the daemon's tree check looks at 200,000 entries).
- **Age:** optional `max_age`, default **off**. A closed segment whose newest record was *recorded* longer ago than that is deleted. It is off because the clock can step: a brain that boots with a wrong clock and then gets network time sees time jump forward by years, and an age budget would delete the history the moment it did. If it is turned on, that is the hazard. (The size budget has no such failure.)
- **Sync:** the active segment is `fdatasync`ed at most once per `sync_every` (default one second), at the first record or tick after the interval, and when a segment is closed. **A power cut loses at most about that long of readings, never corrupts what is there.** A process crash loses nothing that was written (the kernel has it). Every record is one `write` of its whole frame(s).

## Crash safety

On open, every segment is read once to rebuild the version counters and the newest reading of each series. A **torn tail** of the newest segment is cut off and counted (`torn_tails`, `torn_bytes`), when what follows the last good frame is: all zeros; a frame that runs past the end of the file; or a last frame that ends exactly at the end of the file and fails its CRC. Anything else wrong (a bad frame with more bytes behind it, a segment with no good header, a bad frame in a closed segment) is **damage**: counted in `damaged_bytes`, never read, never repaired; the file is left as it is, and appends go to a new segment. Reads report the bytes they could not read.

A write that fails (full disk) is counted and returned, drops the file handle and marks the store for recovery: the next record looks at the newest segment again, cuts whatever the failed write left, and carries on. In-memory versions move only after a successful write.

**Known limit:** a bit flip in the last few hundred bytes of the newest segment that makes a frame's length run past the end of the file looks like a torn write and is treated as one: those last records are cut and counted as torn.

## Read API

All answers come with the store id (a wiped store has a new one, so a version from the old store is never taken for one of this) and the version they are complete as of.

- `latest()`, `latest_of(&SeriesKey)`, `series()`: from memory.
- `range(&RangeQuery)`: one series, receive time in `[from, to)`, in version order; `as_of_version` ("as of version N"), `after_version` and `limit` (at most 10,000) for paging; `truncated` and `next_after` say how to continue.
- `downsample(&DownsampleQuery)`: fixed-width buckets of one series (at most 4096): count, first, last, min, max as the exact stored text, and the mean as an `f64` for drawing (the tool formats it). Empty buckets are left out.

Rows hold numbers, enums and the host's own names. `Rows::unreadable_bytes` is the damage a read ran into.

## What is verified, and what is not

Run in CI and locally: unit tests (frame round trip, every bit flip refused, every truncation, rollover, carry-forward, age budget, restart, paging, downsampling, torn write at every byte offset, zero fill, damage, failed-write recovery, the fence against modes, links and another owner, no device text on disk); `crates/sawbones-bench-fakes/tests/store_daemon.rs` (the real daemon on the fake bench, SIGKILL, a torn tail left by hand, restart, versions continue, files 0600/0700); `crates/sawbones-mvp-host/tests/store_agent_uid.rs` (user id 65534 refused at every step, with a positive control; it checks only when run as root with `SAW_STORE_ROOT_TESTS=1`, which the CI job `store, agent user id` does under `sudo`).

**Not verified:** an actual power cut (a killed process cannot tear a `write`; the torn tail in the daemon test is made by hand, and the torn-write unit test cuts a copy of the file); behaviour on the real SD card, its wear and its write speed; ACLs on the store (the tree check looks for them; no test creates one); the read cost at the full 64 MiB on a Pi; the daemon running as its own service user with an agent principal on the same machine (the uid test uses root and `setpriv` as stand-ins).
