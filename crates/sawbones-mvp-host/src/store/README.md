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
| identity | the first 8 bytes of a SHA-256 over a fixed code for the instrument kind, and the model, serial and firmware text; 0 if none is pinned |

**The identity fingerprint is unkeyed.** Anyone who can guess a serial number can confirm it. It must become a keyed HMAC with a per-store key before any tool returns it. Today nothing returns it. The text reaches the hash through `WorldText::digest_into` in `sawbones-reading`, so this crate never calls `as_untrusted_str` and `redteam/as_untrusted_str.allow` is unchanged.

**Not stored, so never returned:** the model, serial and firmware text, the raw payload, the provenance topic and broker, the port path. A test searches the bytes on disk for them.

## Where

`<state dir>/readings/rs-<first record number, 20 digits>.seg`. Wired in `daemon::real_host`, so both the daemon and `saw-bench --state-dir` get it. If it cannot open, the host says so on stderr and serves without it, as it does for the outbox. `tools.rs` is untouched: no tool output changes in this piece.

**The fence.** `ReadingStore::open` refuses unless the state directory is a real directory (not a link) of the daemon's user with no group or other bit; makes `readings/` with mode 0700; and then runs the daemon's own `peer::check_state_tree` on it (owner, mode, no links, no special files, no ACL). Segments are made 0600 with `O_NOFOLLOW` and `create_new`; every read opens with `O_NOFOLLOW` and checks the file again (regular, the daemon's, no group or other bit). The daemon's periodic tree check covers the store like any other state file. The front end and the agent principals' users have no way in: the directory is 0700, the same bar as the latch record. `peek_versions` (a read-only look at the version counters, used by the fakes test while the daemon writes) has exactly the same fence as `open`, except that it creates nothing. A test checks both. The test `tests/store_agent_uid.rs` proves that with real user ids, where the CI job runs it as root (see below).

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
- The cost: a small index kept in memory, built at open, with nothing added to the format. Per segment and series it holds the first and last version, the first and last time, the offset of the first record and the offset of every 128th record. A read skips segments that cannot match, starts at the first record or the nearest mark at or before `after_version`, steps over other series' frames by their length, and checks the CRC of every frame it passes (other series' too, so damage that appears after open stops the read and is counted in `unreadable_bytes`, never skipped silently) but decodes only the frames it returns. `latest` is answered from memory. Paging through a series is linear, not quadratic.

## Bounds

- **Size:** `max_bytes` (default 64 MiB) over all segments; `segment_bytes` (default 1 MiB, at least 4096). A new segment is started when the next record would pass `segment_bytes`; then the oldest closed segments are deleted while the total is over `max_bytes`. The newest segment is never deleted. The total can pass `max_bytes` by at most about one segment without a sync thread, and by at most about three with one (the rollover barrier, below). At most 4096 segments (the daemon's tree check looks at 200,000 entries).
- **Age:** optional `max_age`, default **off**. A closed segment whose newest record was *recorded* longer ago than that is deleted. It is off because the clock can step: a brain that boots with a wrong clock and then gets network time sees time jump forward by years, and an age budget would delete the history the moment it did. If it is turned on, that is the hazard. (The size budget has no such failure.)
- **Sync:** the active segment is `fdatasync`ed at most once per `sync_every` (default one second), at the first record or tick after the interval. Without a sync thread a segment is also synced when it is closed; with the sync thread (the daemon) closing a segment does not sync it: the next job syncs it by path. **A power cut loses at most about `sync_every` plus one sync of readings, never corrupts what is there.**
- **Rollover barrier.** The store keeps, per segment, how many bytes a sync that returned success covered and whether a directory sync has covered its entry; nothing else sets them (opening or recovering a file claims nothing). **The oldest segment is unlinked only when every series it defines has a definition in a later segment whose entry and definition are both covered** (a series whose only definition is in the oldest is first defined again in the newest segment). A definition in a later segment carries a counter above every version in the oldest one, so a cut after the unlink cannot make a version restart (tests `a_power_cut_just_after_a_rollover_never_restarts_a_series` and `regression_377_every_unlink_follows_the_sync_of_what_it_depends_on`, which rebuilds at every unlink the disk a cut would leave from a log of the syncs that really returned). This applies to every unlink, with or without a carry-forward. Without a sync thread the sync is made then and there. With one, the unlink waits for the sync thread's next jobs, judged by what they covered, not by whether one is in flight; once the store is more than two segments over `max_bytes` while waiting, the sync is made on the calling thread (a pause), so the total stays within `max_bytes` plus about three segments (`regression_377_continuous_recording_rolls_over_within_budget`, continuous recording with jobs of 0, 20 and 500 ms). A failed sync keeps the old segment. A process crash loses nothing that was written (the kernel has it). Every record is one `write` of its whole frame(s).

**Served versions are durable versions.** The read API (`latest`, `series`, `range`, `downsample`) only shows a version once the sync that covers it has completed. The trade-off: a reading is visible to a tool up to `sync_every` (default 1 s) after it was recorded, plus, with the sync thread, the time the sync takes and one tick (the answer is taken at the next record or tick). In return a version that a tool has seen never comes back after a power cut with a different value, or not at all (test `a_version_is_served_only_once_it_is_synced_and_then_survives_a_cut`). A reopen syncs every segment (by path, so a damaged newest segment with no open file is included) and the store directory before showing anything; if that fails, nothing is shown until a later sync succeeds. Nothing is ever marked durable without a sync of the file that holds it: after a failed write or sync the file is recovered (re-read, torn tail cut, reopened) first, then synced, then marked; a segment whose sync failed at rollover is synced by path before anything is shown again. (A kernel that drops dirty pages after a failed `fsync` and then reports success on the next one cannot be told apart from a good sync here.) Versions are still handed out at record time; a cut loses the unsynced ones, and the counter then reissues those numbers to readings nobody was shown.

**Syncs that keep failing stop appends.** After eight failed syncs in a row (none succeeding between), `record` refuses with `SyncStalled` (counted in `refused_appends`) instead of growing the disk while nothing can be made durable or rolled away. Each refused call first retries the sync, at most once per `sync_every`; the first success lifts the refusal. A segment file that has gone missing while the store still lists it is never credited as synced (it stays on the retry list and counts as a failure); only a segment the store itself rolled away is dropped from the list (test `regression_386_*`).

**The size backstop waits on the calling thread.** When the store is more than two segments over `max_bytes` while the sync thread has not yet covered what an unlink depends on, `wait_sync` blocks the calling (bench) thread until the sync thread answers. That is intended: it keeps the total within `max_bytes` plus about three segments, at the cost of a pause on a slow disk.

A counter at its maximum refuses (`SeriesFull`) instead of repeating, and a stored record with that version is treated as damage.

**The bench thread never waits for the disk.** The daemon starts the store with `start_background_sync`: syncs are made by a thread of their own, one job at a time (a queue of one). The bench thread, at each record and tick, hands over what is due (the file, the closed segments not yet synced, the directory when an entry is new) and takes the answer without waiting; what a job covers is decided when it is sent, and a version is shown only after the job that holds it has finished successfully (a failed job shows nothing, sets recovery pending, and recovery then syncs again). Rolling the oldest segment away is likewise split over ticks: a later tick unlinks once the sync thread has covered what the unlink depends on (the rollover barrier above). Header and directory syncs of a new segment, and the directory sync after an unlink, go to the sync thread too. Still on the calling thread, because they are rare: opening, `flush`, `Drop`, the recovery after a failed write, and the rollover backstop. `flush` and `Drop` wait for the job in flight first, so a disk stuck in an uninterruptible wait holds up shutdown until the service manager stops the process. Why: with the sync made on the bench thread, a disk whose sync takes longer than `sync_every` made every record sync again, and the unprivileged CI job answered two calls in two seconds (`many_calls_from_two_connections...`); a test that injects a slow sync (`recording_and_ticking_never_wait_for_a_slow_sync`) and a run of that daemon test with every sync of the store held for 1, 1.5 and 3 seconds (an `LD_PRELOAD` shim, not in the repo) now answer hundreds of calls. Without a sync thread (unit tests, a failed thread start) everything is synced on the calling thread, as before.

## Crash safety

On open, every segment is read once to rebuild the version counters and the newest reading of each series. A **torn tail** of the newest segment is cut off and counted (`torn_tails`, `torn_bytes`), when what follows the last good frame is: all zeros; a frame that runs past the end of the file; or a last frame that ends exactly at the end of the file and fails its CRC. Anything else wrong (a bad frame with more bytes behind it, a segment with no good header, a bad frame in a closed segment) is **damage**: counted in `damaged_bytes`, never read, never repaired; the file is left as it is, and appends go to a new segment. Reads report the bytes they could not read.

A failed directory sync when a segment is started does not stop appends: the entry is marked unsynced and the next sync retries it, and the segment's data is not served until it succeeds.

A write that fails (full disk) is counted and returned, drops the file handle and marks the store for recovery: the next record looks at the newest segment again, cuts whatever the failed write left, and carries on. In-memory versions move only after a successful write.

**Known limit:** a bit flip in the last few hundred bytes of the newest segment that makes a frame's length run past the end of the file looks like a torn write and is treated as one: those last records are cut and counted as torn.

## Read API

All answers come with the store id (a wiped store has a new one, so a version from the old store is never taken for one of this) and the version they are complete as of.

- `latest()`, `latest_of(&SeriesKey)`, `series()`: from memory.
- `range(&RangeQuery)`: one series, receive time in `[from, to)`, in version order; `as_of_version` ("as of version N"), `after_version` and `limit` (at most 10,000) for paging; `truncated` and `next_after` say how to continue. `oldest_version` is the oldest version still held and `gap` is true when the page starts later than the version after `after_version`, that is, when a rollover removed versions the caller had not read. When every row of the series has rolled away, `gap` is true and `oldest_version` is the newest version plus one (nothing is held; everything before it is gone), also when no `after_version` was given.
- `downsample(&DownsampleQuery)`: fixed-width buckets of one series (at most 4096): count, first, last, min, max as the exact stored text (compared as exact decimals, not as `f64`), and the mean as an `Option<f64>` for drawing, computed as a running mean so it cannot overflow (`None` if it still is not finite). Empty buckets are left out.

Rows hold numbers, enums and the host's own names. `Rows::unreadable_bytes` is the damage a read ran into.

## Retention and cost

About 53 bytes per reading on average with these names, so about 19,700 readings per MiB and about 1.26 million readings in the default 64 MiB. The store is shared by all series, so plan retention for the busiest instrument, not the average.

The LD2410 reader has **8** series (`presence`, `moving`, `stationary`, `moving_distance`, `stationary_distance`, `detection_distance`, `moving_energy`, `stationary_energy`). At one frame every 50 ms that is 8 x 20 = **160 readings a second**. Its records are smaller than the average: the three flags (`presence`, `moving`, `stationary`) are 48-byte frames, the distances (`m.cc`) about 51 bytes and the energies about 49, so about 49.5 bytes a reading:

- 64 MiB is 67,108,864 bytes, so about 67,108,864 / 49.5 = 1.36 million readings;
- 1.36 million / 160 per second = about 8,500 s, **about 2.35 hours** for the radar alone;
- at the 53-byte average (1.26 million readings) it is about 7,900 s, about 2.2 hours.

So the radar alone fills the store in **about 2.2 to 2.4 hours**. One series on its own at 20 readings a second, if it were the only one, would last about 17.5 to 18.8 hours (1.26 to 1.36 million / 20 per second).

Measured on a full 64 MiB store, optimised build, **x86 build machine; the Pi will be slower and has not been measured** (`tests/store_scan_cost.rs`, run with `SAW_STORE_SCAN=1`):

| | before the index | after |
| --- | --- | --- |
| last page (10 rows) | 237 ms | 0.08 ms |
| first page (10,000 rows) | 4.6 ms | 3.5 ms |
| paging all 621,281 rows of one series in 63 pages | 7.9 s | 0.16 s |
| downsample of 3,939 buckets | 279 ms | 193 ms |
| open (reads every segment once) | 248 ms | 310 ms |

Open is slower than before the index because it builds the index and syncs every segment and the directory. The figures after round 3 (reads now check every frame's CRC, including other series' frames) are within noise of these: paging all rows 0.20 s, last page 0.05 ms, downsample 0.23 s, open 0.30 s.

## What is verified, and what is not

Run in CI and locally: unit tests (frame round trip, every bit flip refused, every truncation, rollover, carry-forward, age budget, restart, paging, downsampling, torn write at every byte offset, zero fill, damage, failed-write recovery, the fence against modes, links and another owner, no device text on disk); `crates/sawbones-bench-fakes/tests/store_daemon.rs` (the real daemon on the fake bench, SIGKILL, a torn tail left by hand, restart, versions continue, files 0600/0700); `crates/sawbones-mvp-host/tests/store_agent_uid.rs` (user id 65534 refused at every step, with a positive control; it checks only when run as root with `SAW_STORE_ROOT_TESTS=1`, which the `ci.yml` test job (shard 2) does under `sudo`, from the nextest archive).

Added in round 2: the cut inside the rollover and sync windows (emulated by copying the files as a cut would leave them), index against a full listing, paging gaps, directory-sync failure, counter at maximum, exact decimals and the mean, and the `peek_versions` fence.

**Not verified:** an actual power cut (a killed process cannot tear a `write`; the torn tail in the daemon test is made by hand, and the torn-write unit test cuts a copy of the file); behaviour on the real SD card, its wear and its write speed; ACLs on the store (the tree check looks for them; no test creates one); the read cost at the full 64 MiB on a Pi (only x86 is measured); the daemon running as its own service user with an agent principal on the same machine (the uid test uses root and `setpriv` as stand-ins).
