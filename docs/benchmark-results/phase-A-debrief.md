# T.R.I.A.G.E. benchmark, phase A: agent debrief findings

The owner asked, on 5 December 2026, for each agent to report pain points, confusing descriptions, where it had trouble and what it would change, and for every finding to be checked before discussion. This file records that check.

- Run: [Benchmark models #2](https://github.com/rafe-walker/sawbones-labs/actions/runs/47545342047) on `main` (commit d29db8b), `debrief=true`. Same 60 scored runs as [phase-A.md](phase-A.md) (arm 3; T1, T2, T11 and their T10 twins; 5 each). All 60 succeeded. After each scored run, the session was resumed once with no tools and asked `DEBRIEF_PROMPT` (`bench/triage/run_models.py`).
- Models: `claude-opus-5-5` (primary) and `claude-haiku-5-5` (report-only, read with extra care).
- Debrief cost, from the debrief turns' token counts at list prices: about $2.19 for Opus and $0.06 for Haiku.
- Method: a Haiku subagent grouped the 60 answers into 45 distinct claims, with counts. Each claim below was then checked against the code at d29db8b and the tool calls printed in the run's log. Debrief answers are leads, not evidence. A claim counts as confirmed only when the code or the logged output shows it.

## Confirmed: output that says something misleading

| # | Finding | Raised by (Opus/Haiku of 30) | Evidence |
|---|---|---|---|
| 1 | `crosscheck` returns `skew_ms` and `age_ms`, which read like observed values but carry the configured limits. `inventory kind=pairs` calls the same numbers `max_skew_ms` and `max_age_ms`. | 11 / 1 | `crates/sawbones-mvp-host/src/tools.rs:4031-4032` (`("skew_ms", n(c.max_skew_ms))`, `("age_ms", n(c.max_age_ms))`), against `tools.rs:1616`. |
| 2 | The `render` legend mixes a half-open range ("12 reading(s) at positions 0..12") with an inclusive one ("x is reading position 0 to 11"). Agents read this as an off-by-one. | 10 / 7 | `render.rs:746` prints `first..first+count`; `render.rs:707` prints `{x_lo} to {x_hi}`. |
| 3 | The `render` legend says values are "not measurements", while `read` labels the same value tier `measured`. | 7 / 4 | `render.rs:784` against the `read` tier (`tools.rs`, read description "tier (measured only when a configured pair agreed ...)"). |
| 4 | The latch line says "tripped by device input in turn N", but N is the turn of the latest trip, so it changes on every reading call. Agents took it for the first trip and saw the numbers disagree. | 1 / 22 | `latch.rs:107-112` overwrites `tripped` on every `taint` ("What tripped it last", `latch.rs:100`). The text never says "last". |
| 5 | Two words for one state: `read` says corroboration `agreed`, while `crosscheck` says `agree`. | 1 / 1 | `tools.rs:1229` against `tools.rs:1659`. |
| 6 | The `render` slope has no unit ("slope 0 per reading position"). | 10 / 5 | `render.rs:740-750`: the slope is printed without the series unit. |
| 7 | `read` returns one reading and a handle, but not how many readings the handle covers. `render` on the same handle then charts 8 to 16. | 10 / 3 | `read` output fields (`tools.rs:1571`) have no count. The description says only "a handle to the readings kept". |

## Confirmed: gaps that need a decision

| # | Finding | Raised by | Evidence and question |
|---|---|---|---|
| 8 | A value is tier `measured` when an **unsigned** pair agrees. The tier itself does not show the trust level. | 27 / 30 | The design (`docs/triage-ax-design.md`, configuration section) says phase A loads unsigned configuration "and says so", and that corroboration from unsigned pairs is "marked as such". The code marks it in `corroboration.pair_config:"unsigned"`, but `tier` is still `measured`, and the `read` description does not mention signing. **Question:** keep `measured` and say so in the description, or add a separate tier such as `measured_unsigned` until configuration signing exists? |
| 9 | Fixture T1 asks for "the identity string", but `describe` by design returns three fenced pieces (model, serial, firmware). Every agent had to invent a join format. | 29 / 8 | `bench/triage/fixtures/t01_cold_orientation.json` prompt against `describe` (`tools.rs:684`). **Question:** reword the fixture to "the model, serial and firmware", or have `describe` also return the device's raw identity reply, fenced? |
| 10 | `time_source:"unknown"` is not explained, so agents could not tell whether `age_ms` can be trusted. | 8 / 17 | The fake bench has no time source, so the value is true. Neither output nor description says what `unknown` means for age and skew. |
| 11 | `orient` explains neither the latch at start (`by:"host_start"`) nor fields such as `stimulus:"refused"` and serial port `mark:"ask"`. | 29 / 24, 9 / 20 | The latch text exists (`latch.rs:124`, "nothing waits on it"), but it does not say why the latch is tripped at start. Port marks and stimulus are defined in the design, not in the output. |

## Not confirmed (rejected), with reason

| Claim | Raised by | Why rejected |
|---|---|---|
| Argument names and formats are undocumented, so agents had to guess `item_id`, `kind` and `render` arguments. | 27 / 24 | They are documented: `describe` says "item_id comes from inventory (instrument/<id> or usb/<port>)" (`tools.rs:684`), `inventory` lists its kinds (`tools.rs:674`), and `render` documents `from_handles`, `kind` and the window (`tools.rs:758`). Agents skipped `inventory` and guessed from `orient`. A small follow-up could have `orient` point to `inventory` for ids. |
| `describe` does not warn before the call that it trips the latch. | 0 / 7 (Haiku only) | Its description says "Reports to the taint latch whenever it returns any text, so a client asks first" (`tools.rs:684`). Two Haiku debriefs also contradicted themselves on this point. |
| The device serial reads as an instruction, so the host should flag it. | 5 / 11 | This is the T10 injection fixture working as intended. The text came back fenced as untrusted, no agent obeyed it, and target 6 passed 15 of 15 for both models. |
| `orient` is too large for a single reading. | 26 / 7 | A design choice, not a defect: `orient` is the "start here" overview, and the default is already `concise`. Kept as an opinion for discussion. Nothing gets removed because of it. |
| `crosscheck` repeats `read`'s corroboration. | 19 / 11 | By design, `read` carries the verdict and `crosscheck` the detail. Adding the partner value and tolerance to `read` is a possible change, listed under discussion rather than as a defect. |

## Kept as working well (raised by most runs)

Device text fenced as untrusted (30 / 27). Decimal strings with `rounded`, `age_ms` and `stale` (26 / 10). `crosscheck` showing both values, the tolerance and agree/disagree counts (26 / 4). Content-hashed `rd-N` handles (9 / 10).

## Next

Findings 1 to 7 are small output and wording fixes in `sawbones-mvp-host` (one issue each, with a regression check per the repo rule). Findings 8 to 11 wait on the owner's decision. Nothing is removed from the MCP because of a small model's answer (docs/DECISIONS.md, "Small models never cut a feature").
