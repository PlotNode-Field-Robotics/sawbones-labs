# CI redesign: fast and smart

Status, 2026-12-05: PR 1 (#441: cache keys, save on main only), PR 2 (#480:
build once: one `ci.yml` with `quick`, `build`, `test` x2 from the nextest
archive, `arm64`, `embedded`, `bench sim` and the `ci-ok` gate; `bench-mvp.yml`
is gone) and PR 3 (#485: the `changes` job, so `ci-ok` always reports and
docs-only PRs pass) have landed, on top of the quick trim in #440 (push only on
main, install test and coverage skipped on drafts, superseded PR runs
cancelled). A merge queue needs an organisation, so on this personal repository
#463 stays open; `main-red.yml` (#487) opens a `main-red` issue when CI on main
fails and closes it on the next green run. The repository rule that requires
`ci-ok` on `main` (no up-to-date requirement) is set in the repository settings,
not in a file. Ledger rows moved to one file per issue (#492) so parallel PRs no
longer conflict in `docs/REGRESSIONS.md`. Tier 3 (nightly) is not built yet.
Nothing here weakens a security or correctness
gate: CodeQL, the guards-change cold review, conformance and the regression
guard all still run before every merge.

## Docs-only changes (#484)

CI always runs and always reports `ci-ok`; it has no `paths-ignore`, because a
pull request that starts no run would leave the required check missing and hang
the merge queue. A first job, `changes`, classifies the diff
(`ci/ci_changes.py`). On a docs-only PR (only `docs/**`, `research/**` or
`README.md`) the code jobs are skipped and `ci-ok` passes. Anything else, or
any failure to diff, runs everything. `ci-ok` is the one check that matters for
merging. The diff uses `--no-renames`, so code moved into `docs/` still counts as
code. The classifier runs from the PR's own checkout, so a PR could change it;
`ci/` is a protected path, which brings the `guards-change` label and the
clean-room review.

## Where the time goes today

Measured from the Actions API on 2026-12-04 (about 1,000 runs, plus the job
timings of the last 120 successful runs).

| Measure | Today |
| --- | --- |
| Workflows started per push | about 16 (before #440, twice that on PR branches) |
| Jobs started per PR push | about 34 |
| Sum of median job times per push | about 35 runner-minutes |
| Hours per day at the 20-job limit | about 2 |
| Jobs cancelled by a newer push | 30% |
| PR time to green | p50 about 11 min, p90 18 min |
| Queue wait when 15 or more jobs run | median 1.5 min, p90 9 min, worst 22 min |

The longest single jobs when warm are CodeQL for Rust (6.6 min), coverage
(5.1 min) and fmt+clippy+test on each arch (3.9 min). The arm64 install test is
2.5 min warm but 17 to 38 min on its slow runs.

What that means: **no single job is slow; we start too many jobs.** About 25 of
the 34 jobs check out the repo, install the toolchain, restore a cache and
compile the workspace on their own. Each of those costs a runner slot and
about a minute of fixed overhead before it does anything, and together they
fill the 20-slot limit, so every PR waits in a queue.

Four specific wastes:

1. **The workspace is compiled about 15 times per push.** ci.yml (check x2,
   docs, coverage, test-keys, firmware, sample-plugin) and bench-mvp.yml
   (crates, unprivileged, root tests, store uid, sim smoke, brain binaries,
   install, MCP conformance, mcp-check) each build their own copy.
2. **Every job saves its own Rust cache, on every PR branch.** rust-cache keys
   by job by default and saves on PR refs, where nothing else can read it. With
   18 cache-saving steps times every open PR, the repo's 10 GB cache limit
   is almost certainly evicting main's caches, which would explain the 17 to
   38 min cold runs. (The cache API is not reachable from this session, so this
   is inferred from the timings, not seen directly.)
3. **Some jobs repeat others.** "tests as an unprivileged user" runs crates the
   workspace test already runs as the same runner user. "bench crates" repeats
   part of the workspace test.
4. **Cheap checks each take a whole runner.** typos, zizmor, links, standards,
   build-artifacts, systemd-unit, typosquats and deploy-scripts each take a
   runner slot and its startup for a 5 to 20 second check.

## What the best projects do

From the workflow files of ruff, uv, tokio, deno, nushell, bevy and rust-lang,
the GitHub docs, and the nextest, rust-cache and test-selection literature
(Meta's predictive test selection, Google TAP, the guppy determinator).

- **One required gate.** ruff and uv end CI with a `required-checks-passed` job
  that runs `if: always()` and passes only if every needed job succeeded or was
  deliberately skipped. Deno calls it "ci status", tokio "basics". A skipped job
  then never blocks a merge, and an agent checks one status.
- **Decide what changed, once.** ruff and deno start with a `determine_changes`
  job that diffs against the merge base and outputs flags (code, docs, deploy,
  workflows). Heavy jobs gate on those flags. Main always runs everything.
- **Build once, test many.** cargo-nextest can archive the compiled tests in
  one job and run them in others with no compilation (`nextest archive`, then
  `run --archive-file --partition slice:k/n`). Depot measured nextest alone at
  about 35% faster than `cargo test` on Zed.
- **Cache only from main.** ruff sets `save-if: github.ref == 'refs/heads/main'`
  and a `shared-key` per job family; nushell caches dependencies only
  (`cache-workspace-crates: false`). PRs read main's cache and never write.
- **Smaller debug info.** ruff and bevy set `CARGO_PROFILE_DEV_DEBUG` to
  `line-tables-only` or 0 in CI, which shrinks target dirs, caches and link
  time.
- **Tiers.** Fast checks on every push, the full suite before merge, the
  exhaustive work (fuzz, mutation, benchmarks, external links) nightly. Draft
  PRs skip the expensive tier (nushell, deno).
- **Merge queues** (bors for rust-lang, GitHub's queue elsewhere) test the exact
  merge result. GitHub's queue is only offered to organisation-owned repos, so
  it is out of reach while this repo is under a personal account.
- **Affected-only tests** (Meta, Google TAP, guppy's determinator) pay off for
  large monorepos. For our 31 crates, coarse path groups get most of the gain;
  the determinator is a later option.

## The design

### Tier 1: every PR push (target: green in under 5 min, 8 to 10 jobs)

One workflow, `ci.yml`, in this order:

1. **changes** (about 10 s): diff against the merge base and output `rust`,
   `firmware`, `deploy`, `workflows`, `docs`. A change to `Cargo.lock`,
   `rust-toolchain.toml`, `.cargo/`, `ci/` or `.github/` sets everything.
2. **quick** (one job, no cargo build): fmt, typos, zizmor/actionlint, the
   internal link check, standards, typosquats, build-artifacts, systemd-unit,
   deploy-scripts. About 1 min instead of 9 runners.
3. **build** (x86, the critical path): clippy on all targets, rustdoc, then
   `cargo nextest archive` for the workspace. Uploads the archive and the
   saw-bench binary.
4. **test x86** (2 shards from the archive, no compiling), with the root and
   second-user tests run from the same archive under `sudo` in shard 2.
5. **arm64** (one job): clippy, build and test on the Pi's CPU family.
6. **embedded** (one job, when `firmware` or `rust`): no_std builds, the
   trust-root image, the test-key scan and the wasm sample plugin, sharing one
   cache.
7. **bench sim** (from the build job's binary): sim smoke, MCP conformance and
   mcp-check.
8. **ci-ok**: the aggregate gate. Agents merge only when it is green.

The separate `protected-paths` and `regression-guard` workflows stay as they
are, because they must react to label and PR-body edits.

### Tier 2: ready for review and main (the merge gate)

Everything in tier 1, plus CodeQL, coverage and the arm64 install test.
`ci-ok` on a ready PR needs these too, so nothing reaches main without them.
CodeQL also keeps its weekly scan.

### Tier 3: nightly and weekly

Fuzz, mutants, Scorecard, external link check and the Pi OS VM test (also on
PRs that touch its files, as now). A failing nightly opens an issue.

### Caching and build settings

- rust-cache with a `shared-key` per job family (x86, arm64, embedded),
  `save-if` on main only, `cache-workspace-crates: false`.
- `CARGO_PROFILE_DEV_DEBUG=line-tables-only` and `CARGO_INCREMENTAL=0` in CI.
- cargo-nextest installed by `taiki-e/install-action` (pinned by SHA), with a
  `ci` profile for JUnit output and one retry that reports flakes rather than
  hiding them. Doctests run with `cargo test --doc` in the build job.
- sccache and the mold linker are left out: Depot measured sccache slower on a
  cold cache and mold no faster on a large Rust workspace. Revisit with numbers.

### Expected result

| Measure | Today | Target |
| --- | --- | --- |
| Jobs per PR push | about 34 | 8 to 10 |
| Runner-minutes per push | about 35 | about 15 |
| Workspace compiles per push | about 15 | 3 (x86, arm64, embedded) |
| PR push to green, p50 | 11 min | under 5 min |
| Ready PR to green, p50 | 11 min plus | under 10 min (CodeQL bound) |
| Time at the 20-job limit | about 2 h/day | near zero |

These are estimates from the warm job timings above; each rebuild PR reports
its measured before and after.

## How it lands

Three PRs, each with its own finish line and measurements, each touching
protected paths so each gets the `guards-change` label and the clean-room
review:

1. **Cache and gate.** Shared keys, save on main only, smaller debug info, and
   the `ci-ok` aggregate. Lowest risk, likely the biggest single win on the
   slow cold runs.
2. **Build once.** nextest archive, the x86 shards, the root and second-user
   tests from the archive, the bench sim jobs on the built binary, the quick
   job, the embedded job. Removes the duplicate jobs listed above, keeping
   every test that runs today (CI counts the tests before and after).
3. **Changes and tiers.** The `changes` job, tier 2 on ready-for-review, tier 3
   nightly with issue on failure, and a `docs/` note on how to read CI.

Later options, not in this plan: the guppy determinator for per-crate selection,
moving the repo to an organisation for GitHub's merge queue, and a CI metrics
job that tracks p50/p90 time to green and queue time weekly.

## Sources

- GitHub Actions limits: https://docs.github.com/en/actions/reference/limits
- Caching scope: https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching
- Required checks and skipped jobs: https://docs.github.com/en/pull-requests/collaborating-with-pull-requests/collaborating-on-repositories-with-code-quality-features/troubleshooting-required-status-checks
- Merge queue: https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/configuring-pull-request-merges/managing-a-merge-queue
- ruff CI: https://github.com/astral-sh/ruff/blob/main/.github/workflows/ci.yaml
- uv CI: https://github.com/astral-sh/uv/blob/main/.github/workflows/ci.yml
- tokio CI: https://github.com/tokio-rs/tokio/blob/master/.github/workflows/ci.yml
- nushell CI: https://github.com/nushell/nushell/blob/main/.github/workflows/ci.yml
- nextest partitioning and archives: https://nexte.st/book/partitioning and https://nexte.st/book/reusing-builds
- rust-cache: https://github.com/Swatinem/rust-cache
- Depot on faster Rust CI builds: https://depot.dev/blog/guide-to-faster-rust-builds-in-ci
- Meta predictive test selection: https://engineering.fb.com/2018/11/21/developer-tools/predictive-test-selection/
- guppy determinator: https://docs.rs/crate/determinator/latest
