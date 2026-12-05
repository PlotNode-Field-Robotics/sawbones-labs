# Naming: from "bench" to S.A.W.

The owner chose on 5 December 2026 to drop "bench" from the S.A.W.'s names ([DECISIONS.md](DECISIONS.md), "No more bench in names"). The S.A.W. is a portable tool, and the T.A.B.L.E. is a separate product to come. This file is the map from old names to new ones and the order the change lands in. Until a stage has merged, the old name is still the real one.

"bench" meant two things in this repository: the S.A.W. unit itself (the hardware and its daemon), and a benchmark. Both go. The unit takes S.A.W. names; benchmarks take `perf`, or "benchmark" written out in full.

## What does not change

- Names already built on `sawbones` or `saw-`: the crate prefix, the MCP server name and its `mcp__sawbones__` tool prefix, the `sawbones` user, `/run/sawbones`, `/var/lib/sawbones`, `/dev/sawbones/*`, `saw-ctl`, `saw-obs`, `saw-maint-boot`.
- History: dated rows in DECISIONS.md, `docs/REGRESSIONS.md`, rows in `docs/regressions/`, review records, research notes, and the names of existing `regression_<issue>_*` tests. A regression test keeps its name so its row still finds it.
- "benchmark" spelled out, as in `benchmark-models.yml`, `docs/benchmark-results/` and `docs/triage-benchmark-plan.md`.

## The unit

| Old | New | Kind |
|---|---|---|
| `saw-bench` (binary, `daemon` and `front`) | `sawd` (`sawd daemon`, `sawd front`) | binary |
| `saw-fake-bench` | `sawd-fake` | test binary |
| `saw-bench.toml` | `saw.toml` | config file |
| `saw-bench.service` | `sawd.service` | systemd unit |
| `/run/sawbones/saw-bench.sock` | `/run/sawbones/sawd.sock` | socket |
| `99-sawbones-bench.rules` | `99-sawbones.rules` | udev rules |
| `bench_id` (signed), `--bench-id` | `unit_id`, `--unit-id` | config key, flag |
| canonical signed text `v2` | `v3` with `unit_id`; `v2` refused | signed format |
| `bench_max_volts` | `max_volts` | config key |
| `no_bench_id`, `other_bench` | `no_unit_id`, `other_unit` | refusal codes |
| `SAW_BENCH_BIN`, `SAW_BENCH_*`, `BENCH_*` test variables | `SAWD_BIN`, `SAWD_*` | environment |
| `sawbones-bench-fakes` | `sawbones-fakes` | crate (test only) |
| `BenchConfig`, `BenchView`, `BenchCtx`, `BenchOnly`, `SimBench`, `FakeBench`, `OtherBench`, `NoBenchId` and the like | `UnitConfig`, `UnitView`, `UnitCtx`, `UnitOnly`, `SimUnit`, `FakeUnit`, `OtherUnit`, `NoUnitId` | Rust names |
| `bench_temp` (sim pair) | `unit_temp` | sim pair |
| `docs/bench-mvp-*.md` | `docs/saw-mvp-*.md` | docs |
| `docs/bench-core-*.md` | `docs/saw-core-*.md` | docs |
| `ci/bench-mvp-bins.txt`, `ci/bench_mvp_bins.py`, `ci/smoke_saw_bench.py` and their tests | `ci/saw-mvp-bins.txt`, `ci/saw_mvp_bins.py`, `ci/smoke_sawd.py` | CI |
| "the bench", "bench MVP" in prose, tool text and crate descriptions | "the S.A.W.", "the S.A.W. MVP" | words |

No real configuration has been signed yet (the hardware arrives 8 to 12 December), so the signed format moves to `v3` with no reader for `v2`. If a `v2` file exists by the time stage 3 lands, the stage keeps a `v2` reader instead.

## Benchmarks

| Old | New |
|---|---|
| `sawbones-bench` (instruction counts) | `sawbones-perf` |
| `ci/bench.py`, `ci/bench_baseline.json` | `ci/perf.py`, `ci/perf_baseline.json` |
| `.github/workflows/bench.yml` (workflow `Benchmarks`, artifact `bench-baseline`) | `.github/workflows/perf.yml` (workflow `Perf`, artifact `perf-baseline`) |
| `sawbones_bench_measure` (the counted function) | `sawbones_perf_measure` |
| `bench/triage/` and `fakebench.py` | `benchmark/triage/` and `fake_unit.py` |

## Order

Several pull requests touch the daemon, its config and its docs (#518, #520, #521, #523, #525, #526, #530 on 5 December), so the rename lands in stages that stay out of their files:

1. This map, and the DECISIONS.md rows. Docs only.
2. Instruction-count benchmarks (`sawbones-bench`, `ci/bench*`, `bench.yml`). No open pull request touches them. Protected paths, so `guards-change` and a clean-room review. Done in #531's second pull request. `bench/triage/` moves in stage 3 instead, because #530 edits a file that links to it and its fake runs `saw-fake-bench`.
3. The unit: binaries, config, signed format, services, Rust names, docs and words. It waits until the pull requests above have merged, then lands as one change, with `guards-change` and a clean-room review.
