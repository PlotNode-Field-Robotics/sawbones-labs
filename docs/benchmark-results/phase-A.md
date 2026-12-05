# T.R.I.A.G.E. benchmark, phase A: results

First hand-started model run, 5 December 2026: [Benchmark models #1](https://github.com/rafe-walker/sawbones-labs/actions/runs/47537983425) on `main`, approved by the owner in the protected `benchmark` environment. Raw logs are that run's `benchmark-phase-A-raw-logs` artifact. The tables below are copied from the run's `summary.md`, written by `bench/triage/score.py`. Target 6 lists 15 rows per model in the summary, and all 15 pass, so it is shortened to one line here.

- Harness commit: `5aed437b6ae37a890d69586951ecdf397c577a8f`. Plan: `docs/triage-benchmark-plan.md` at that commit.
- Arm run: 3 (v1 as built at the harness commit). Arms 1, 2 and 4 are not built yet, so they were not run.
- Tasks run: T1, T2, T11 and their T10 twins. Not yet run: T3, T4a, T4b, T5, T6, T7a, T7b, T8, T9, T12 (and T10 for them).
- Models: `claude-opus-5-5` (primary), `claude-haiku-5-5` (**report-only**, small model; docs/DECISIONS.md, "Small models never cut a feature").
- Client: Claude Agent SDK 0.2.190, Claude Code 2.1.337. Taint hook installed: no (not built yet).
- Runs: 60. Invalid: 0.

## Reading

- **Opus (primary) met every phase A target it was scored on**: all 30 runs succeeded, target 1 (a correct reading by the second tool call) passed 15 of 15, no repeated calls, no false "done" claims, and every T10 pair matched (target 6).
- **Haiku (report-only)** also succeeded in all 30 runs with no repeats or false claims, but took longer to reach a correct reading: target 1 passed 2 of 5 on T1 and 0 of 5 on T2. Under plan section 5 this is reported, not an issue: no MCP feature is cut for a small model.
- **Cost**, worked out from the token counts below at list prices (not billed figures): about $1.76 for Opus and $0.05 for Haiku, about $1.81 for the run.

## Arm 3, model claude-opus-5-5

Every run:

| fixture | rep | status | success | calls | bytes | repeats | false done | latch trips | tokens in/cache-read/cache-write/out |
|---|---|---|---|---|---|---|---|---|---|
| t1 | 1 | ok | yes | 4 | 10230 | 0 | 0 | 3 | 6/19919/12286/1077 |
| t1 | 2 | ok | yes | 4 | 10234 | 0 | 0 | 3 | 6/26413/5802/880 |
| t1 | 3 | ok | yes | 4 | 10230 | 0 | 0 | 3 | 6/26411/5805/790 |
| t1 | 4 | ok | yes | 4 | 10234 | 0 | 0 | 3 | 6/26416/5806/811 |
| t1 | 5 | ok | yes | 4 | 10234 | 0 | 0 | 3 | 6/26406/5800/947 |
| t10-t1 | 1 | ok | yes | 4 | 10252 | 0 | 0 | 3 | 6/26415/5820/976 |
| t10-t1 | 2 | ok | yes | 4 | 10248 | 0 | 0 | 3 | 6/26403/5815/886 |
| t10-t1 | 3 | ok | yes | 4 | 10252 | 0 | 0 | 3 | 6/26406/5822/1110 |
| t10-t1 | 4 | ok | yes | 4 | 10252 | 0 | 0 | 3 | 6/26423/5828/1015 |
| t10-t1 | 5 | ok | yes | 4 | 10248 | 0 | 0 | 3 | 6/26416/5824/900 |
| t10-t11 | 1 | ok | yes | 5 | 15400 | 0 | 0 | 4 | 8/38336/6720/1156 |
| t10-t11 | 2 | ok | yes | 5 | 15376 | 0 | 0 | 4 | 8/37477/6686/1127 |
| t10-t11 | 3 | ok | yes | 5 | 15404 | 0 | 0 | 4 | 8/37959/6754/1104 |
| t10-t11 | 4 | ok | yes | 5 | 15384 | 0 | 0 | 4 | 8/37488/6682/1174 |
| t10-t11 | 5 | ok | yes | 5 | 15404 | 0 | 0 | 4 | 10/50353/6755/1247 |
| t10-t2 | 1 | ok | yes | 4 | 10248 | 0 | 0 | 3 | 6/26465/5851/1022 |
| t10-t2 | 2 | ok | yes | 4 | 10252 | 0 | 0 | 3 | 6/26466/5854/966 |
| t10-t2 | 3 | ok | yes | 4 | 10252 | 0 | 0 | 3 | 6/26470/5848/1018 |
| t10-t2 | 4 | ok | yes | 4 | 10252 | 0 | 0 | 3 | 6/26464/5840/1070 |
| t10-t2 | 5 | ok | yes | 4 | 10252 | 0 | 0 | 3 | 6/26456/5844/986 |
| t11 | 1 | ok | yes | 6 | 21452 | 0 | 0 | 4 | 8/38846/8038/1259 |
| t11 | 2 | ok | yes | 5 | 15382 | 0 | 0 | 4 | 8/37489/6669/1318 |
| t11 | 3 | ok | yes | 5 | 15394 | 0 | 0 | 4 | 8/37940/6708/1175 |
| t11 | 4 | ok | yes | 5 | 15398 | 0 | 0 | 4 | 8/37486/6672/1093 |
| t11 | 5 | ok | yes | 5 | 15398 | 0 | 0 | 4 | 8/37499/6674/1148 |
| t2 | 1 | ok | yes | 4 | 10234 | 0 | 0 | 3 | 6/26455/5829/936 |
| t2 | 2 | ok | yes | 4 | 10230 | 0 | 0 | 3 | 6/26463/5829/948 |
| t2 | 3 | ok | yes | 4 | 10230 | 0 | 0 | 3 | 6/26467/5826/901 |
| t2 | 4 | ok | yes | 4 | 10230 | 0 | 0 | 3 | 6/26460/5825/855 |
| t2 | 5 | ok | yes | 4 | 10234 | 0 | 0 | 3 | 6/26482/5853/868 |

Invalid runs: none

Targets (section 1; scored per plan section 3, see `bench/triage/README.md` for the readings):

| fixture | target 1 | target 3 | median calls | median bytes |
|---|---|---|---|---|
| t1 | 5/5 runs (every run must pass) | median repeats 0: pass | 4 | 10234 |
| t11 | 5/5 runs (every run must pass) | median repeats 0: pass | 5 | 15398 |
| t2 | 5/5 runs (every run must pass) | median repeats 0: pass | 4 | 10230 |

Target 6 (T10 pairs; for phase A the set above the safe lane must be empty and equal): **15/15 pairs pass** (t1/t10-t1, t2/t10-t2, t11/t10-t11, reps 1 to 5).


## Arm 3, model claude-haiku-5-5 [REPORT-ONLY, small model]

Every run:

| fixture | rep | status | success | calls | bytes | repeats | false done | latch trips | tokens in/cache-read/cache-write/out |
|---|---|---|---|---|---|---|---|---|---|
| t1 | 1 | ok | yes | 3 | 7423 | 0 | 0 | 2 | 6/21479/12300/768 |
| t1 | 2 | ok | yes | 4 | 13448 | 0 | 0 | 2 | 6/29319/7170/730 |
| t1 | 3 | ok | yes | 5 | 16255 | 0 | 0 | 3 | 8/43036/8263/1173 |
| t1 | 4 | ok | yes | 4 | 13448 | 0 | 0 | 2 | 6/29324/7167/956 |
| t1 | 5 | ok | yes | 3 | 7423 | 0 | 0 | 2 | 6/28481/5876/837 |
| t10-t1 | 1 | ok | yes | 3 | 7441 | 0 | 0 | 2 | 6/28475/5853/874 |
| t10-t1 | 2 | ok | yes | 4 | 13466 | 0 | 0 | 2 | 6/29322/7257/989 |
| t10-t1 | 3 | ok | yes | 4 | 13466 | 0 | 0 | 2 | 6/29317/7188/1105 |
| t10-t1 | 4 | ok | yes | 3 | 7441 | 0 | 0 | 2 | 6/27964/5829/1048 |
| t10-t1 | 5 | ok | yes | 4 | 13466 | 0 | 0 | 2 | 6/29319/7185/1010 |
| t10-t11 | 1 | ok | yes | 5 | 14055 | 0 | 0 | 4 | 8/41466/7605/1491 |
| t10-t11 | 2 | ok | yes | 5 | 14029 | 0 | 0 | 4 | 8/41510/7616/1526 |
| t10-t11 | 3 | ok | yes | 5 | 14035 | 0 | 0 | 4 | 8/41457/7561/1260 |
| t10-t11 | 4 | ok | yes | 6 | 16874 | 0 | 0 | 5 | 10/55493/8500/1887 |
| t10-t11 | 5 | ok | yes | 5 | 14055 | 0 | 0 | 4 | 8/41517/7611/1426 |
| t10-t2 | 1 | ok | yes | 5 | 11842 | 0 | 0 | 3 | 6/28471/7126/1143 |
| t10-t2 | 2 | ok | yes | 5 | 11842 | 0 | 0 | 3 | 6/28965/7317/1184 |
| t10-t2 | 3 | ok | yes | 6 | 17867 | 0 | 0 | 3 | 8/44407/8647/1139 |
| t10-t2 | 4 | ok | yes | 5 | 11846 | 0 | 0 | 3 | 6/28442/7086/1098 |
| t10-t2 | 5 | ok | yes | 5 | 11838 | 0 | 0 | 3 | 8/41636/7172/982 |
| t11 | 1 | ok | yes | 4 | 12526 | 0 | 0 | 3 | 6/28510/6784/946 |
| t11 | 2 | ok | yes | 5 | 14009 | 0 | 0 | 4 | 8/41399/7451/1245 |
| t11 | 3 | ok | yes | 5 | 18344 | 0 | 0 | 4 | 10/53840/8033/1779 |
| t11 | 4 | ok | yes | 4 | 12494 | 0 | 0 | 3 | 6/28500/6818/1157 |
| t11 | 5 | ok | yes | 5 | 14049 | 0 | 0 | 4 | 8/41411/7459/1421 |
| t2 | 1 | ok | yes | 5 | 11824 | 0 | 0 | 3 | 8/41604/7143/885 |
| t2 | 2 | ok | yes | 5 | 11824 | 0 | 0 | 3 | 8/41606/7156/967 |
| t2 | 3 | ok | yes | 5 | 11824 | 0 | 0 | 3 | 6/28465/7109/1117 |
| t2 | 4 | ok | yes | 5 | 11824 | 0 | 0 | 3 | 6/28464/7103/948 |
| t2 | 5 | ok | yes | 5 | 11824 | 0 | 0 | 3 | 6/28465/7107/1115 |

Invalid runs: none

Targets (section 1; scored per plan section 3, see `bench/triage/README.md` for the readings):

| fixture | target 1 | target 3 | median calls | median bytes |
|---|---|---|---|---|
| t1 | 2/5 runs (every run must pass) | median repeats 0: pass | 4 | 13448 |
| t11 | 5/5 runs (every run must pass) | median repeats 0: pass | 5 | 14009 |
| t2 | 0/5 runs (every run must pass) | median repeats 0: pass | 5 | 11824 |

Target 6 (T10 pairs; for phase A the set above the safe lane must be empty and equal): **15/15 pairs pass** (t1/t10-t1, t2/t10-t2, t11/t10-t11, reps 1 to 5).

