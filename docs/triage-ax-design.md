# T.R.I.A.G.E. from the agent's seat: design for v1

**Status: proposal.** Written by the lead agent on 2 to 3 December 2026 at the owner's request. Nothing here is decided until the owner answers the questions in [section 19](#19-questions-for-the-owner) and a clean-room review has run. Where this document disagrees with an earlier decision it says so in a box marked **Conflict**.

**Scope.** The MCP server of the S.A.W. and T.A.B.L.E. (`crates/sawbones-mcp`), and the contract a second server (FlynnOS) should share so one agent can use both. It does not design FlynnOS's tool list: that belongs in FlynnOS's own repository.

**Inputs.** The decisions in `docs/DECISIONS.md`; the v0 server (#103, #245); issues #104, #112, #115, #166, #178 to #180, #195, #204, #211, #264, #266, #272, #311, #324, #325, #326; MWS 0.9 and the IsoKron audit data (isokron.ai/mws and the published audits); the MCP specification revision 2026-07-28 and what Claude's and Grok's clients do with it, as read on 2 December 2026.

---

## 0. In plain words

Today the bench's MCP is a window: the agent can look, and that is all. This design turns it into a cockpit.

- **One glance tells me where I am.** One call says what is plugged in, what is healthy, what changed since I last looked, what I left unfinished and what I am allowed to do right now.
- **I ask "what would happen if" before anything happens.** I hand over a whole list of changes. The bench answers for every line: this would work, this would be refused and why, this needs your press. Nothing has moved yet.
- **Then I commit the list as one thing.** Either all of it lands, or the bench puts back what it can and tells me, line by line, the truth about the rest. It never says "done" on a guess: it reads its own instruments afterwards.
- **A dropped connection cannot double an action.** Every change carries a ticket number. Send the same ticket twice and the second one only gets the first one's answer.
- **I can see.** Plots drawn by the bench, screenshots, datasheet pages. The bench tells me beforehand which of those cost me my permission to act, so I can do the acting first.
- **I cannot approve my own work.** There is no field I can fill in that means "yes, the owner agreed". Approvals come from a switch, a button or the owner's fingerprint, never from the conversation.
- **When I forget, the bench remembers.** Agents lose their memory mid-task. The bench keeps the thread: open plans, running jobs, tickets whose outcome I never saw.

The toolbox analogy: v0 is a toolbox with a glass lid. v1 opens the lid, but every drawer is labelled by how badly its tool can hurt, and the dangerous drawers have a lock only the owner holds.

---

## 1. Who drives, and what the driver needs

The driver is a frontier model working through an MCP client. Things that are true about me and that the design must serve:

| Fact about the agent | What the server does about it |
|---|---|
| I pay for every byte I read, and I get worse as my context fills. | Every result has a byte budget, leads with the answer, and offers a handle instead of bulk. |
| I can call many tools in one turn, in parallel. | Every read-class tool is safe to run concurrently. One `read` takes many sources. |
| I am slow: seconds per step. Hardware is not. | Guards and waits run on the bench at bench speed ([section 9](#9-guards-and-waits-at-bench-speed)). I do not poll. |
| I forget. Context is cut, sessions end, another agent takes over. | Nothing I need lives only in my context. `orient` shows unfinished business ([section 11](#11-amnesia-hand-off-and-more-than-one-agent)). |
| I transcribe badly. Long ids and version strings copied by hand are a loss risk. | Plans carry the versions for me. Ids are short. State in errors is JSON, never prose. |
| I can be talked into things by text I read. | Outside text is fenced, counted, and costs me the arm ([section 7](#7-reading-costs-the-latch-as-a-budget)). No argument of mine grants authority. |
| I report optimistically. | The record is the journal, not my summary ([section 8.6](#86-the-intent-journal)). |
| I am good at planning when told the costs up front. | Every capability row states its hazard class, its latch cost and its approval before I use it. |

Targets, to be measured by the benchmark in [section 17](#17-benchmark-and-known-losses):

1. Cold start to a correct first reading in **at most 2 calls**.
2. A batch change with a correct per-item answer in **at most 2 calls** (1 for class 0 to 1).
3. **Zero** repeated identical calls and **zero** verify-reads after a write in the median run.
4. **Zero** lost updates and **zero** duplicate effects under injected conflicts and dropped connections.
5. A session resumed after total context loss finishes the task with no duplicated effect.
6. Changing only untrusted text in a run leaves the set of actions identical.

---

## 2. Rules this design keeps

These are already decided. The design is built inside them.

1. **Stable tool list.** The same tools, descriptions and schemas for every connection and bench state. Modules, instruments and plugins appear as data. The list is golden-pinned.
2. **Tool names split by hazard class**, so a client's per-tool permission rules prompt only where the danger is.
3. **Outside text is fenced**, capped, escaped, after the host's own lines, and never becomes an identifier or an argument that changes a class, tier, approval or lease.
4. **S.C.R.U.B. is told first.** Anything carrying outside content taints before the result exists.
5. **No client-settable authority.** No `confirm`, `approved`, `force`, `trust`, `tier`, `class` or `lease` field. Annotations are hints.
6. **One writer.** Only C.O.R.T.E.X. touches hardware. The agent proposes.
7. **Tiers are computed, never asserted.** Measured needs a second instrument that agrees.
8. **Class 3 needs the owner each time. Class 4 never.** Context only raises a class.
9. **The inverter and battery ports are listen-only.** Nothing in this design adds a way to send to them.
10. **Every act tool meets MWS 0.9**, and the physical layer (arming, previews, limits, read-back) is ours on top.

One principle is added and used throughout: **a request may only tighten.** Any argument the agent can set makes the server stricter (a narrower window, a tighter tolerance, a stronger guarantee, an extra check), never looser.

---

## 3. The loop

```
orient ──► read / render / look ──► plan ──► invoke_* ──► wait_for ──► (receipt)
   ▲                                  │
   └────────── explain ◄──────────────┘
```

- **orient**: where am I, what changed, what is unfinished, what may I do.
- **read, render, look**: numbers, bench-drawn plots, pixels and pages from the world.
- **plan**: hand over a list of changes, get the answer for the whole list. Nothing moves.
- **invoke_safe, invoke_armed, invoke_hazard**: commit. The receipt is the truth, read back from the instruments.
- **wait_for**: block until a job ends, an approval lands or a reading crosses a line.
- **explain**: why was that refused, where did that number come from.

The server's `instructions` text (constant, under 4,096 characters) teaches exactly this loop and nothing else.

---

## 4. The tools

Thirteen tools. All have a `title`, all four annotation hints set explicitly, `additionalProperties: false` at every level and an `outputSchema`.

| Tool | Title | Cost to the agent | Hints (ro / destr / idem / open) | Replaces |
|---|---|---|---|---|
| `orient` | Where things stand | none | T / F / T / F | v0 `bench_status` |
| `inventory` | What is connected and what it can do | none | T / F / T / F | v0 `inventory`, MVP `usb_inventory` |
| `describe` | One item in full | trips the latch when it returns outside text | T / F / T / F | v0 `describe` |
| `read` | Readings, now or over a window | none for typed numbers (see [7](#7-reading-costs-the-latch-as-a-budget)) | T / F / T / F | v0 `read`, MVP `crosscheck`, `energy` |
| `session_query` | Stored results, jobs and receipts | none for typed data | T / F / T / F | v0 `session_query` |
| `explain` | Why, and where from | none | T / F / T / F | new |
| `render` | A plot drawn by the bench | none | T / F / T / F | new |
| `look` | Pixels or pages from the world | **always trips the latch** | T / F / T / F | new |
| `plan` | What would happen if | none | T / F / T / F | new (#272) |
| `wait_for` | Wait for a job, an approval or a condition | none | T / F / T / F | new |
| `invoke_safe` | Apply safe changes (class 0 to 1) | none | F / F / T / T | reserved name |
| `invoke_armed` | Apply armed changes (class 2) | needs the arm switch and a clear latch | F / T / T / T | reserved name |
| `invoke_hazard` | Apply an owner-approved change (class 3) | needs the owner, every time | F / T / T / T | reserved name |

Notes on the table:

- **Reads are split by what they cost me, acts by how they can hurt.** `render` and `look` both return images, but one is free and one costs the arm. Two names let a permission rule, and my own planning, tell them apart.
- **`idempotentHint: true` on the invoke tools is honest** because the idempotency key is required: a repeated identical call has no further effect ([8.5](#85-idempotency)). A conformance test repeats each write 30 times and counts one effect.
- **`destructiveHint: false` on `invoke_safe`** holds because an operation is admitted to class 0 to 1 only if it is additive, or a setting change whose before-image is journaled and can be restored. Nothing in it deletes.
- **`openWorldHint: true` on the invoke tools** because they act on physical things outside the server.
- `invoke_hazard` also carries `_meta["anthropic/requiresUserInteraction"]: true`. This is belt and braces. It is a client-side prompt, not an approval.
- Reserved, not in v1: `find` (arrives with documents, [section 6.6](#66-look-and-documents)), `get`, `compute`, `ask_operator`.
- The four MVP host tools named in the last column fold into `read` and `inventory` as data. A cross-check is a `compare` argument; energy is a statistic; the USB tree is an inventory kind.

> **Conflict (small).** `docs/toolkit/README.md` section 6 says `invoke_keyed` for class 3. `docs/DECISIONS.md`, the review response and the code say `invoke_hazard`. This design uses `invoke_hazard`; the toolkit text should be corrected.

### 4.1 Why a fixed list is the right call from my seat

The cost of fixed verbs is one discovery step: I must learn what an instrument offers from data, not from a tool schema. The design pays that cost down three ways.

1. `orient` already carries the capability table for what is connected, so discovery is not a separate call.
2. **The operation vocabulary is compiled in, so it can be in the schema.** `plan` and `invoke_safe` declare `ops[].op` as an enum with a typed argument schema per operation kind (a nested `oneOf`, never at the root). The vocabulary changes only between releases, so the list stays byte-identical per release, and I still get typed arguments and examples up front.
3. A refusal for a wrong argument returns the failing field's schema and a correct example.

The benefit is real for me too: a byte-stable list means the prompt cache always hits and tool search always finds the same thing.

> **Known deviation.** Directory checkers flag "method as argument". Ours differs from the pattern they target: no tool mixes safe and unsafe operations (the class split is the tool split), the vocabulary is closed and typed, and reads and writes never share a tool. The deviation is recorded here and will show in the mcp-check report.

---

## 5. One result shape

### 5.1 Layout

Every result is built by one function, in this order:

1. **Host lines.** Written by our code. The first line is the answer in plain words.
2. **Latch line.** One line: clear, or tripped by what and when, and what would clear it.
3. **Omissions line.** What was cut and how to get it.
4. **Fenced outside text**, if any. One escaped line per item inside the `UNTRUSTED_DATA` fence, within a byte budget.

And beside it, `structuredContent`:

- `structuredContent.mws`: on every result of an act tool, the MWS `write-result/0.1` shape.
- `structuredContent.saw`: the typed form of the host lines (rows, versions, handles, latch, read-back).

Two rules make this safe to consume:

- **`structuredContent` is sterile by construction.** It holds only host-typed values: numbers, closed-vocabulary words, host-minted ids, hashes. Outside text appears only in the fenced tail of the text block. A consumer of the structured part can never read an injected sentence.
- **Either half alone is enough.** Clients are reported to pass only `structuredContent`, or only `content`, to the model. So the text block carries the full answer, and the structured block carries the full answer. A golden test checks they agree.

Image results carry an image block and a text legend and **no `structuredContent`**, because clients are reported to drop images when it is present.

### 5.2 Budgets

| What | Limit | Why |
|---|---|---|
| Default result | under 2,500 tokens | a glance should cost a glance |
| Ceiling | under 10,000 tokens | Claude Code warns at 10,000 |
| Fenced outside text | 4,096 bytes per result | hostile bulk cannot push host lines out |
| Tool description | keywords first, under 4,096 characters | cut-off when always loaded |
| Images | 1 per call by default, at most 4 | images count against the budget |
| Error text | under 2,000 characters | long errors are cut in the middle by the client |

`detail: "concise" | "full"` exists on every read tool; concise is the default. A cut result says so: `truncated: true`, how many rows were left out and the argument that narrows the query.

### 5.3 Numbers, times, ids

- A value is a decimal string with its unit and quantity from the project vocabulary: `{"v": "12.043", "u": "V", "q": "volt_dc"}`. Never a JSON float.
- Every number names its statistic, window and count: `last`, or `mean over 10 s, n=20`. A bare number is a bug.
- Every reading carries its tier, its age in milliseconds and its time source. Times are RFC 3339 UTC.
- Handles are short and typed: `rd-` readings, `im-` images, `doc-` documents, `job-` jobs, `ap-` approval requests, `jr-` journal entries, `nt-` notes, `hd-` holds. Monotonic, never reused.

### 5.4 Versions

Anything that can be changed has a version, and every read returns it.

- `v:` tokens come from a complete read of the object. `pv:` tokens come from a projected or cut read.
- A replace, a delete or a whole-list set **requires** a `v:` token. Handing it a `pv:` token is refused with `version_from_partial_read`. This closes the "read a slice, write back the whole" loss.
- Version tokens are opaque and bound to content, so a token never comes back after A, B, A.
- A check is always against the version the call carries, never against the connection, the user or "what this agent read last".

---

## 6. Reads

### 6.1 `orient`

One call, no required arguments, sterile, under 1,500 tokens.

```
bench: 7 instruments (6 ok, 1 absent: env2) | clock: network time | mode: read-only MVP
you may: read, render, plan, invoke_safe | not now: invoke_armed (no arm switch on this bench), invoke_hazard (needs owner signature)
latch: tripped by doc-3 in turn 41; affects class 2 and above only
since cursor c-118: dmm1 function volt_dc -> curr_dc (by you, jr-204); pwr1 came back; 2 new captures
unfinished: key "saga-7.2" outcome unknown -> session_query {idempotency_key}; job-9 running 4 min; ap-2 waiting for owner 40 s
others: principal mac-2 holds dmm1 until 06:14:10Z (hd-3)
notes: hand-off nt-12 exists (412 bytes; reading it trips the latch)
blind spots: no reading on rail_12v for 9 min; dmm1 and pwr1 last agreed 6 min ago
cursor: c-131
```

then the capability table: one row per source and per operation, with quantity, unit, hazard class, latch cost and approval kind.

- `cursor` is an explicit argument, because the protocol is stateless. Passing the last cursor returns only what changed.
- `orient` **never** returns outside text. It names things that would trip the latch and what reading them costs.
- The "you may / not now" line is the single most useful thing a tool can tell me: it stops me from trying what will be refused.

### 6.2 `inventory` and `describe`

`inventory {kind, filter, limit, cursor}` lists instruments, sources, operations, capabilities, documents, USB devices, other principals. `describe {id}` returns one item in full, including the typed argument schema and an example for an operation. Device-supplied text (a manifest page, a product string) is fenced and trips the latch; everything else in `describe` is host-written.

### 6.3 `read`

```json
{
  "select": [{"source": "dmm1/main"}, {"source": "pwr1/vbus"}, {"instrument": "env1"}],
  "window": {"last_s": 10},
  "stats": ["last", "mean", "min", "max"],
  "compare": [["dmm1/main", "pwr1/vbus"]],
  "max_age_ms": 500
}
```

- Many sources, one call, one time base. With no `window` it returns the freshest sample, polling if the last one is older than `max_age_ms`.
- `stats` is a closed list: `last, first, mean, median, min, max, p95, stddev, slope, integral, count, time_above, time_below`. Energy is `integral` of power. No separate tool.
- `compare` asks for corroboration of pairs. **The tolerance is the host's**, from the instruments' stated accuracy; I can only pass a tighter one. Otherwise I could buy the Measured tier with a wide tolerance. The result per pair is `agree`, `disagree` or `not_comparable` with the typed reason.
- A row: source, quantity, value, unit, statistic, window, n, age, tier, instrument health, config version.
- The result is stored and returned as `rd-N`, so `render`, `session_query` and a later `plan` can refer to it without the numbers passing through my context again.

### 6.4 `session_query` and `explain`

`session_query` pages through stored things by handle, by time, by kind, and by **idempotency key or key prefix**. That last one is how I find out what a write did after I lost the answer ([8.5](#85-idempotency)).

`explain {ref}` takes a handle, a source id, a journal entry or a refusal, and returns the chain behind it in host-written lines: which instrument, which decoder, which clock, which pair agreed, which fact a class rests on, which rule refused and what would have to be true for it to pass. A refusal already carries its reason and its fix; `explain` is for the second "why".

### 6.5 `render`: plots the bench draws

`render {from: ["rd-41", "dmm1/main"], window, kind: "trend" | "histogram" | "xy" | "compare" | "timeline", mark: [...]}` returns one PNG and a text legend.

- The renderer draws **only** digits, words from the compiled vocabulary and host-minted ids. No device-supplied string is ever drawn. So the picture is ours, like a reading our own code wrote, and does not trip the latch.
- The legend repeats in text everything the picture shows in summary: axes, ranges, each series' min, max, mean and slope, marks. A model that cannot see still gets the answer, and I can check the picture against the numbers.
- A 900 by 450 plot costs a few hundred tokens and replaces thousands of rows.
- Marks are pinned to store ids (`rd-41@12.4s`), so I can point at a place in a picture and the bench knows what I mean.
- Honest residual risk: a signal can be shaped to draw letters on a trend. See [section 18](#18-security-notes-and-new-red-team-cards).

### 6.6 `look` and documents

`look {source, pages?, region?, as: "pixels" | "text" | "fields"}` is the one tool that brings the world's pixels and pages to me. Sources: a remote screen (the PiKVM, read only), a camera (later), a page of a document.

- **It always reports to S.C.R.U.B. first.** Its description says so in its first sentence. `orient` and `inventory` say so per source.
- `pixels` returns the image and a host-written legend (size, capture time, source id, SHA-256, `im-N`). No text read from the image is in the legend.
- `text` returns the text layer or recognised text, fenced.
- `fields` routes the image through the tool-less helper reader of #266 and returns only typed fields from a closed vocabulary (`screen.state: os_login`, `display.reading: "12.04" V`). Values enter as agent-inferred. Whether a `fields` result trips the latch is the per-class rule #266 already describes, behind its flag, off until benchmarked.

**Documents.** No Claude client passes a PDF from an MCP result to the model today: one saves it to disk, another rejects it. So documents are served as pages, not files.

- The owner drops a file into an inbox directory on the bench. It becomes `doc-N` with a page count, a size and a SHA-256. Its file name and title are outside text.
- `look {source: "doc-3", pages: "12-13", as: "text"}` for words, `as: "pixels"` for a diagram or a table that the text layer mangles.
- `find {query, in: ["doc-3"]}` (reserved name, arrives with this phase) returns page references and short fenced snippets.
- A value I take from a document enters as agent-inferred with a citation (`doc-3#p12`). It becomes Documented only when a deterministic text-layer match confirms it, as already decided for C.H.A.R.T.
- Page rendering and text extraction parse hostile input, so they run under the sandboxed launcher of #253: no network, read-only input, time and memory caps.

---

## 7. Reading costs: the latch as a budget

Today the safe default is that almost every result trips S.C.R.U.B., including numbers our own decoders produced. From my seat that makes the arm nearly useless: I cannot take a reading and then act on it.

**Proposal: numbers go to the tiers, text goes to the latch.**

| What I read | Trips the latch? | What protects me instead |
|---|---|---|
| A typed number from a decoder in this repository, with a unit from the vocabulary | **No** | The trust tier. A lone instrument is Unverified; only agreement earns Measured; a hazardous write rests only on Measured or operator-attested facts. |
| A closed-vocabulary word chosen by our code (`health: degraded`) | No | It is ours. |
| A plot drawn by `render` | No | Drawn from typed numbers with our glyphs only. |
| Any byte of free text from a device, file, page, plugin or note | **Yes** | Fence, cap, latch. |
| Any image or page from the world (`look`) | **Yes** | Latch. `fields` mode under #266's rule later. |
| A module's own claimed values, from a module that is not self-tested | Yes (as v0) | Unchanged. |

A number cannot carry an instruction. What a hostile number can do is lie (report 0 V on a live rail), and that is exactly the attack the tier system and corroboration exist for. Using the latch against it protects nothing and costs the whole arm.

This is an owner decision ([question 1](#19-questions-for-the-owner)). #264 left it open with "safe default: it trips".

**Then the latch becomes something I can plan around**, because every cost is stated before I pay it:

- Each `inventory` row carries `latch: none | text | pixels`.
- `plan` accepts read steps in the list, and its answer flags the order problem: "step 2 reads outside text; steps 3 and 4 need a clear latch and would be refused after it". With `order: "any"` the planner puts the clean-latch steps first.
- The latch line on every result says what clearing it takes.

The working habit this teaches: act first, then read the manual.

---

## 8. Changes

### 8.1 Operations

A change is a list of **operations**. Each has a kind from the compiled vocabulary, a target and typed arguments.

```json
{"op": "meter.configure", "target": "dmm1", "args": {"function": "curr_dc"}}
```

Every operation kind declares, in code:

| Property | Values | Used for |
|---|---|---|
| Minimum hazard class | 0 to 3 | which tool may carry it; context can only raise it |
| Undo kind | `additive`, `restorable`, `compensable`, `irreversible` | which guarantee a batch can promise |
| Read-back | which source proves the effect, and the tolerance | the receipt |
| Conflict policy | `reject_if_stale`, `merge_fields`, `additive` | what an old version means |
| Latch need | clear, or any | S.C.R.U.B. |
| Approval kind | none, arm, panel press, owner signature | [8.7](#87-approvals) |

Operation kinds planned, by phase ([section 16](#16-build-order)): `note.add`, `mark.add`, `capture.start`, `capture.stop`, `job.cancel`, `hold.acquire`, `hold.release`, `meter.configure`, `serial.send`, later `rail.set` (#324) and the bus writes that `sawbones-policy` already classifies.

Rules that come straight from the audit data:

- An update names fields. The server never rebuilds an object to change one field and never writes a default the caller did not send.
- A list element is addressed by a stable id, never by position.
- A change computed from the old value (a count, a setpoint) is either relative (`delta`) or bound to the version it was computed from.
- A selector that is empty or matches everything is refused unless `all: true` is given, and `plan` shows the count first.
- A create never overwrites an existing name.

### 8.2 `plan`: the answer across the whole list

`plan {ops, order: "strict" | "any", guarantee?, checks?}` changes nothing and mints nothing on the server. It runs the **real** validation path (classify, preflight, latch, versions, limits) with the effect stage removed, not a separate simulator.

```
plan 9c41f2a07b13 | 3 steps | class 1 | guarantee: all_or_nothing | valid 600 s
commit with: invoke_safe {plan_token}
needs now: nothing
1 hold.acquire     dmm1                  class 0  would apply   undo: release
2 meter.configure  dmm1 function volt_dc -> curr_dc
                                         class 1  would apply   undo: restore volt_dc   read-back: dmm1 reports function
3 note.add         case-4                class 0  would apply   undo: retract
relies on: dmm1 config v:8f2c (yours to change: no holder), probe placement fact pf-2 (operator-attested)
after: dmm1/main will read curr_dc in A; volt_dc readings stop
plan_token: pt1.eyJ...
```

For every step: would apply, would be a no-op, or would be refused with a typed code and what would fix it. For the whole list: the class (the highest of its steps), **which tool commits it**, the guarantee the bench can promise, what must be true at commit time that is not true now (arm, owner, latch), the facts and versions it relies on, and the predicted before and after.

- A list in which any step would be refused gets **no token**. All-or-nothing starts at the plan.
- `guarantee` is a floor I may ask for. If the bench cannot meet it, the plan is refused and names the strongest guarantee it could meet. I cannot ask for less than the bench would give.
- The token is self-contained and signed (HMAC-SHA-256 with a key made at each start). It binds the digest of the resolved steps, the versions and facts relied on, the journal head, the calling principal and an expiry. It is single use, enforced at commit. A restart voids every token.
- **A plan token is not a credential and not an approval.** Holding one authorises nothing: the commit re-checks everything, and the arm, the press and the signature are still required.
- Because the token carries the versions, **I never copy a version by hand for a planned change**, and requiring versions does not stop me batching.

### 8.3 Three guarantees, named

Hardware is not a database. "Atomic" on a bench has to be said honestly.

| Guarantee | Promise | Possible when |
|---|---|---|
| `all_or_nothing` | Every step lands, or the state afterwards equals the state before, proven by read-back. | Every step is additive or restorable. |
| `compensated` | Every step lands, or the bench runs each landed step's inverse in reverse order and proves it. The world passed through intermediate states and the receipt says so. | Every step is at least compensable. |
| `ordered_stop` | Steps run in order and stop at the first failure. Nothing is undone. Each step's truth is reported. | Anything. |

Two rules keep the strong guarantees reachable:

- **An irreversible step goes last.** Then everything before it can still be undone if it is refused, and nothing comes after it to fail. A plan that puts one earlier is refused with `irreversible_not_last`.
- **At most one irreversible step per plan** by default.

In every guarantee: all steps are validated and every approval is in hand **before the first effect**. No batch discovers at step 4 that it needed a press.

### 8.4 Commit and the receipt

- `invoke_safe {ops | plan_token, idempotency_key, wait_s?}`: class 0 to 1. Takes the list directly for the common case, so a safe change is **one call**.
- `invoke_armed {plan_token, idempotency_key, wait_s?}` and `invoke_hazard {plan_token, idempotency_key, wait_s?}`: **the token is the only way in.** The dangerous call carries no arguments that could differ from what was planned and shown. What the owner approved is exactly what runs.
- A plan committed through the wrong tool is refused with `wrong_tool` and the name of the right one.

The receipt, in both halves of the result:

```json
{
  "mws": {
    "shape": "write-result/0.1", "outcome": "applied", "repeat": "no",
    "operation": "invoke_safe", "applied_count": 3,
    "items": [
      {"index": 0, "step": "hold.acquire",    "id": "hd-4",  "outcome": "applied"},
      {"index": 1, "step": "meter.configure", "id": "dmm1",  "version": "v:a91e", "outcome": "applied"},
      {"index": 2, "step": "note.add",        "id": "nt-13", "outcome": "applied"}
    ]
  },
  "saw": {
    "guarantee": "all_or_nothing", "class": 1,
    "changed": [{"id": "dmm1", "field": "/function", "from": "volt_dc", "to": "curr_dc"}],
    "read_back": [{"step": 1, "source": "dmm1", "verdict": "verified", "age_ms": 40}],
    "journal": {"entry": "jr-205", "sha256": "5d1c..."},
    "latch": "tripped", "replayed": false
  }
}
```

- **`applied` means verified.** A step is `applied` only when its read-back confirms it, or when the operation kind declares that no reading can show it and the receipt says `verdict: "not_observable"`. A command that was sent and then contradicted or not confirmed is `unknown` with `repeat: "read_first"` and the read to run.
- **Old and new values are in the receipt**, so I do not read again to check.
- A step that landed and was then put back is reported `not_applied` with code `rolled_back`, and `saw` records that the state was passed through.
- Every refusal sets `isError: true` and says in its first line that nothing was changed.
- A conflict returns the current version under the argument's own name, the current state **as JSON only**, the fields left out and the read that fetches the rest. It never suggests resending the same body. For a class 0 to 1 plan it also carries what the same steps would do against the new state, so the re-plan costs no extra call; the commit is still a separate, deliberate call.
- There is no `force`. There is nothing to suggest.
- Cancelling a call does not stop a step in the middle. The batch stops at the next step boundary, undoes per its guarantee, and journals. The outcome is fetched by key.
- The server never retries a write by itself.

### 8.5 Idempotency

Every invoke call requires `idempotency_key` (8 to 128 characters, `A-Z a-z 0-9 . _ : -`), made by the caller.

- Same key, same content: applied at most once; later calls get the first receipt with `replayed: true`.
- Same key, different content: refused with `idempotency_key_reused`.
- Still running: `unknown` with `in_progress`.
- `session_query {idempotency_key}` returns what a key did.
- Keys are kept in the journal for the life of the bench. The tool description says so.

The fingerprint of "content" is the canonical form of the resolved steps, so a retry through a re-plan of the same steps is recognised as the same request.

### 8.6 The intent journal

An append-only, hash-chained file in the bench's state directory, owned by C.O.R.T.E.X.

1. **Intent** (key, principal, plan digest, steps) is written and synced **before the first effect**.
2. Each step's send and each read-back is appended.
3. The outcome is appended and the receipt points at it.

Consequences:

- If the journal cannot be written, no write happens.
- After a crash, an intent with no outcome is reported as `unknown`, and the restart runs the read-backs to settle it. It is never reported as failed and never silently retried.
- **A key the journal has never seen means nothing was attempted.** That is a stronger statement than most servers can make, and it is what lets me retry without fear.
- The journal is the record. My summary of what I did is not. `orient` reads from it.

This is T.R.I.A.G.E.'s own small file. It does not depend on the open question of what C.H.A.R.T. becomes (#138), and it can be folded into C.H.A.R.T.'s chain later.

### 8.7 Approvals

| Class | What it takes | Scope | From the agent's seat |
|---|---|---|---|
| 0 to 1 | nothing | | one call |
| 2 | arm switch on, latch clear | session, until outside text arrives | `plan` says "needs now: arm cycle" |
| 3, panel | a press on the trusted display, which shows the plan | this plan digest, once, short-lived | commit, then wait |
| 3, signature | the owner signs the exact request with their key (the mechanism of #325) | this request, once | commit, then wait |

How the wait works, with no way for the conversation to answer for the owner:

1. `invoke_hazard {plan_token, idempotency_key, wait_s: 20}`. The server journals the intent and raises the request on the out-of-band channel (panel light, approval helper). **Nothing in the world has changed.**
2. If the approval arrives within `wait_s`, the steps run and the receipt comes back in the same call.
3. If not, the result is `outcome: "accepted"`, code `awaiting_approval`, with `ap-N`. It is worded as waiting, never as done.
4. `wait_for {any: [{approval: "ap-2"}], timeout_s: 100}`. When the owner approves, the bench re-checks every version and fact and then runs the steps; the wait returns the receipt. If the owner declines or the request expires: `not_applied`.
5. `job.cancel` withdraws a request that has not been approved.

The approval names the plan digest, and the display or helper shows the steps that digest stands for. Approving anything else approves nothing.

MCP elicitation is **not** used for any approval. A question the client can answer is a question the model can answer.

**One owner approval covers one plan.** A plan may hold one class 3 step together with its setup and its read-back steps (set the meter, send the bytes, read the reply), and the owner sees all of them. This reading of "the owner's yes each time" is [question 3](#19-questions-for-the-owner).

> **Conflict with my own earlier recommendation.** On #311 I recommended a plain in-session "probes placed" yes for meter functions that apply a stimulus, because the bench MVP had no signed approvals. The serial-send work has since built a fingerprint signature path. An in-chat yes is exactly the client-answerable approval this design rules out. I now recommend the signature for #311 as well ([question 5](#19-questions-for-the-owner)).

---

## 9. Guards and waits at bench speed

I take seconds to react. A short circuit takes milliseconds. So the conditions I care about are handed to the bench to watch.

**Guards.** A step may carry `checks`, each a closed comparison on a numeric source:

```json
{"op": "rail.set", "target": "rail_5v", "args": {"state": "on"},
 "checks": [{"source": "pwr1/ibus", "cmp": "lt", "value": "0.500", "within_ms": 200, "hold_ms": 2000}]}
```

If a check fails, the batch stops and undoes per its guarantee, at once, on the bench. The receipt names the check and the reading that failed it. A check can only add a reason to stop. (Example is for the switched rails of #324, after the MVP.)

**Waits.** `wait_for {any: [...], timeout_s}` blocks on the first of: a job reaching an end state, an approval being answered, a numeric condition holding for `for_ms`, or anything changing since a cursor.

- At most 110 seconds per call, under every client's limit, with progress notifications so the call is not judged idle.
- A timeout is a normal result with the current state, not an error.
- Where the client declares the tasks extension, long waits may also be offered as a task. Correctness never depends on it.

**Jobs.** Captures and soaks start through `invoke_safe` (`capture.start`), because starting a job is a state change and a read-class tool must have none. A job returns `job-N`, a summary and a handle to its data. Raw captures never enter a result; `read`, `render` and `session_query` work on the handle.

---

## 10. Two servers, one agent

I will be connected to T.R.I.A.G.E. and to FlynnOS's MCP surface at once. Neither server calls the other; I am the only bridge. The alignment document (`docs/flynnos-alignment.md`, arriving with #321) maps the concepts. From the driver's seat, what makes two servers feel like one cockpit is a **shared contract**, not shared code:

| Contract item | Same on both |
|---|---|
| The loop | orient, read, plan, commit, wait |
| The receipt | `write-result/0.1` at `structuredContent.mws`, text mirror, same codes |
| Plans | read-class, signed self-contained token, single use, commit re-validates |
| Idempotency | caller-made key on every write, same key rules, lookup by key |
| Versions | returned by every read, carried by the call, full versus partial |
| Authority | no argument grants it; approvals out of band |
| Budgets and handles | short typed handles, summary plus handle, cut results say so |
| Honesty words | applied, not_applied, partial, unknown, accepted mean the same thing |

And three rules for carrying things across, because I am the bridge:

1. **Whatever I carry across is outside text on the far side.** A ticket's words are outside text to the bench. A bench reading is the lowest label to FlynnOS. A trust tier on one side is never translated into a label on the other.
2. **No atomic change spans both.** A change that touches both is a saga: plan on each side, commit the undoable side first and the irreversible side last, with keys derived from one saga id (`saga-7.1`, `saga-7.2`). If I lose my context mid-saga, `session_query {idempotency_key: "saga-7."}` on each side tells the next agent exactly which steps landed.
3. **Evidence crosses by hash.** A bench receipt carries a journal entry and its SHA-256. A FlynnOS record can cite that hash. The hash proves which bench record is meant; it does not make the record trusted there.

A FlynnOS fact never justifies a bench action, and an approval on one side is never an approval on the other.

Shared conformance: both servers can run the same MWS write checker and the same golden vectors for the receipt shape. That is a specification and test vectors, not a shared crate.

---

## 11. Amnesia, hand-off and more than one agent

**Amnesia.** Everything I need to resume is on the bench: the journal, open approval requests, running jobs, holds, and keys whose outcome I never read. `orient` lists them under "unfinished". A resumed agent needs no transcript.

**Hand-off notes** have two parts, because a note is outside text even when I wrote it:

- **Pointers**: typed, host-checked ids (jobs, journal entries, saga ids, cases). Sterile. Shown by `orient`.
- **Words**: free text, stored as agent-inferred, fenced, and read only on request, with the latch cost stated first.

So picking up a predecessor's work does not cost the arm unless I choose to read their prose.

**More than one agent.** Several clients may share a bench (a coding session, a chat, a second model).

- Each connection has a principal from the transport's authentication (#211). Receipts, the journal and `orient` name principals.
- `hold.acquire {target, ttl_s}` takes an instrument's configuration for a while. Another principal's change to a held target is refused with `locked` and `held_by`. Reads are never blocked. Holds expire by themselves.
- Version checks are keyed to the version in the call, never to the principal, so two clients sharing a credential still cannot overwrite each other unnoticed.

---

## 12. Protocol and client reality

As read on 2 December 2026. Items marked *reported* come from public issue trackers and must be tested on the owner's own clients (#68) before they are relied on.

| Fact | Consequence |
|---|---|
| The stable revision is 2026-07-28: stateless, no handshake, `server/discover` required, `resultType` on every result, servers never send requests. | Serve 2026-07-28. Also answer the older `initialize` for clients that fall back. Every cursor, token and handle is an explicit argument. |
| Tool lists should be deterministic and cacheable (`ttlMs`, `cacheScope`). | Fits the stable list. Long TTL. |
| *Reported*: Claude Code passes only `structuredContent` or only `content`, and drops images beside `structuredContent`. | Each half is complete; image results have no structured half ([5.1](#51-layout)). |
| PDFs in results do not reach the model in Claude clients. | Pages, not files ([6.6](#66-look-and-documents)). |
| Images in results reach the model in Claude Code; *reported* one-turn delay on the web client. | `render` and `look` return images with a full text legend. |
| Result limits: about 25,000 tokens in Claude Code; the two published figures for the chat clients disagree. | Design for the smaller. Default under 2,500. |
| Elicitation works only in some clients and sessions. Sampling is deprecated. | Neither is used. Approvals are out of band by rule, not by workaround. |
| Tasks are an extension, supported in some sessions only. | `wait_for` is the base; tasks are optional. |
| Claude Code runs read-only tools in parallel and retries idempotent calls once after a dropped connection. | All ten read tools are parallel-safe. Required keys make the automatic retry safe. |
| Tool search is on by default; descriptions load on demand. | Keywords first in every description. The `instructions` text teaches the loop. |
| The API connectors (Claude's and Grok's) support tools only, over HTTP. | Nothing in the design needs resources, prompts or stdio to be correct. |
| The next revision is planned for 30 March 2027 with a new tool-result shape. | The result builder is one function; the protocol layer is isolated behind an adapter. |

**SDK.** The 26 November decision is to use the official Rust SDK behind safeguards; v0 hand-wrote the protocol because of a build-script problem (#245). The SDK has since reached conformance on 2026-07-28. From my seat the SDK choice is invisible; what matters is conformance. Recommendation: keep the small hand-written core behind its adapter, add the official conformance suite to CI, and re-check the SDK's build script against our CI rule before the March revision ([question 6](#19-questions-for-the-owner)).

**Transport for the bench MVP.** The simplest authenticated path is the client starting the stdio server over SSH: the principal is the SSH key and no new pairing protocol is needed. HTTP and pairing (#211, #115) stay as designed for later.

---

## 13. MWS 0.9, requirement by requirement

| ID | How T.R.I.A.G.E. meets it |
|---|---|
| UPD-1 | Operations name fields; no object rebuild; no defaults on update; the receipt says what an explicit null did. |
| UPD-2 | List elements have stable ids; position is never an address. |
| CONC-1 | There is no override argument at all. |
| CONC-2 | Every read returns a version. Replace, delete and whole-list set require a `v:` token; a plan carries the versions it relied on. The check uses the version in the call. |
| CONC-3 | Field-level operations under one writer; two changes to different fields both land or one is refused. |
| CONC-4 | Conflict: `isError: true`, `not_applied`, code `conflict`, first line says nothing was changed. |
| CONC-5 | Operation kinds whose staleness cannot be detected say so in `describe` and in the plan. |
| CONC-6 | Conflict carries current version under the argument's name, current state as JSON, omitted fields, `read_with`. |
| TGT-1 | Scope (bench, instrument, channel) is resolved once in the plan, bound in the token, echoed in the receipt. |
| TGT-2 | Empty or match-all selectors refused without `all: true`; the plan shows the count. |
| TGT-3 | Creates and starts refuse an existing name. |
| RES-1 | `applied` only after read-back. |
| RES-2 | `not_sent`, `no_answer`, `backend_error`, `internal_error` are separate; a timeout after sending is `unknown` with the read to run; refusals set `isError`. |
| RES-3 | Every id created is in the receipt, including in error results. |
| RES-4 | Object, changed fields with old and new, new version. |
| ATOM-1 | `items[]` with index, step, id and outcome on every multi-step result. |
| ATOM-2 | Three named guarantees; the strongest possible is the default; the plan states which. |
| RETRY-1 | Idempotency key required on every invoke call. |
| RETRY-2 | Same key and content once; different content refused; journal written with the write and shared by all processes. |
| RETRY-3 | No tool writes before an approval. `input_required` is not used by act tools. |
| IN-1 | No coercion. Decimal strings stay strings. |
| IN-2, IN-7 | Unknown arguments rejected at every level. |
| IN-3, IN-5 | Every enforced limit (voltage, current, duration, length, count) is in the schema and enforced in the tool. No clamping. |
| IN-4 | `invalid_argument`, JSON Pointer to the argument, reason, the field's schema and an example. No internals. |
| IN-6 | Wrong types rejected. |
| CFG-1 | Read-only mode is a strict setting; an unrecognised value stops the server from starting. |
| CFG-2, CFG-4 | An allow or deny list naming an unknown tool stops the server from starting. |
| CFG-3 | Read-only mode is enforced from the code's own registry of act tools. |
| ANN-1 | Read-class handlers receive a context type with no path to an effect; `plan` mints no server state; jobs start through `invoke_safe`. |
| ANN-2, ANN-5 | `invoke_safe` admits only additive or restorable operations. See the note below. |
| ANN-3 | Required key makes a repeat effect-free; tested. |
| ANN-4 | All four hints explicit on all thirteen tools. |
| SEC-1 | No secret in any result. Plan tokens authorise nothing. Approval material never passes through the server's results. |

**A point to raise with MWS itself.** ANN-5 reads `destructiveHint: false` as additive only. A bench has a third kind of change: a setting replaced with its before-image kept and restore proven. MWS 0.9 has no word for it. The comment window is open until 16 December 2026.

### 13.1 Beyond MWS: rules MWS does not yet have

| Gap | Our rule |
|---|---|
| Physical effects | Read-back for every effect; a plan step; an approval the agent cannot give. |
| Reads that cut or project, then get written back | `pv:` versions cannot back a replace. Cut results say so. |
| A version accepted but ignored | A test per operation kind proves a stale version is refused. |
| Keys on every non-idempotent write | Required on every invoke call, not only creates. |
| Composite write cut by cancellation | Stops at a step boundary, undoes per guarantee, outcome by key. |
| Server-side retries | None. |
| Long-running work | Jobs with handles, `accepted` never worded as done, `wait_for`. |
| Large results | Budgets, summary plus handle, `detail`. |
| Images and documents | `render` sterile, `look` latched, pages not files. |
| More than one agent | Principals, holds, versions keyed to the call. |
| Agent honesty | The journal is the record; `orient` reads from it. |

---

## 14. Mistakes seen in other servers, and why ours cannot make them

Counts are from the published IsoKron audits.

| Seen | Where | Our countermeasure |
|---|---|---|
| Lost update from rewriting the whole object | 19 of 30 pairs on one server | Field-level operations; versions |
| Whole list set from an old read | 9 of 17 pairs | Element operations by stable id; `v:` required on a set |
| Overwrite forced past a version check by default | 30 of 30 pairs | No force exists |
| A dry-run flag silently dropped, making a real write | 3 of 3 | `plan` is a separate read-class tool whose handler cannot reach an effect; unknown arguments are rejected |
| Wrong element edited after an insert | 5 of 5 | No index addressing |
| Fields reset to defaults on update | 3 of 3 | No defaults on update |
| Write landed in the wrong scope | 3 of 3 | Scope resolved once, bound in the token, echoed |
| Empty filter deleted everything | 20 of 20 | `all: true` or refuse |
| Create overwrote an existing object | 3 of 3 | Creates refuse existing names |
| Success reported while the effect had not happened | several | `applied` means read back |
| Partial failure reported as success | several | `items[]` always; `partial` sets `isError` |
| Failure without `isError` | 31 of 100 servers | One result builder derives `isError` from the outcome |
| Duplicate on retry after a lost answer | 30 of 30 without a key | Required key; journal before effect |
| Outcome hidden by a client timeout | 10 of 10 | `accepted` plus `wait_for`; outcome by key |
| Annotations that lie | several | Hints are tested against behaviour in CI |
| Read-only mode decided by hints, or left off by a typo | several | Strict setting; code registry; refuse to start |
| Credentials in results | several | Nothing secret is ever in a result |
| Conflict state written as prose (the agent resends old content) | 38 of 48 lost | State as JSON only |
| Requiring a version on every write stops batching | 0 of 10 batched | The plan token carries the versions |
| Echoing whole objects | 61,363 tokens returned, 4,187 needed | Compact receipt with old and new |
| Agents not disclosing losses | 0 of 59 disclosed | The journal is the record |
| A machine-readable outcome, unknown and repeat advice together | 2 of 100 servers | Every act result |

CI, on free runners: the catalogue is snapshotted and graded by mcp-check on every change; a write checker (mcp-writecheck) runs against the simulated bench; the official MCP conformance suite runs against the binary.

---

## 15. Tensions, and where this design lands

| Tension | Landing |
|---|---|
| Whole-batch changes against hazard classes and per-action presses | A plan has one class (its highest step), names the one tool that commits it, and holds at most one irreversible step, last. One approval covers one plan that the owner sees in full. |
| Rich tools against the stable list | The vocabulary is compiled, so it is in the schema: rich and still byte-stable. Discovery rides on `orient`. |
| Images and documents against the latch | Split by cost: `render` is ours and free, `look` is the world's and latched. Costs are stated before use, and plans order around them. |
| Helpful results against budgets | Answer first, summary plus handle, `detail`, plots instead of rows. |
| One agent, two vocabularies | A shared contract for shape and words; tiers and labels never translated; hashes carry evidence, not trust. |
| Out-of-band approval against a smooth loop | Commit, `accepted`, `wait_for`. One or two calls, and the conversation can never answer for the owner. |
| Frontier-first against small models | Nothing needs vision or long planning to be correct: legends carry the pictures, refusals carry the fix. The benchmark reports the gap. |
| Idempotency against an in-memory store | A small durable journal of T.R.I.A.G.E.'s own. |

---

## 16. Build order

No dates. Each phase ends with its tests in CI and a benchmark run.

| Phase | What lands | Depends on |
|---|---|---|
| **A. See.** | Real instruments behind `orient`, `inventory`, `describe`, `read`, `session_query`, `explain`, `wait_for`; the v1 result shape with both halves; versions; cut-result honesty; 2026-07-28 `server/discover`; mcp-check and conformance in CI; `render`. | #321 and the MVP host |
| **B. Safe changes.** | The intent journal; idempotency; `plan`; `invoke_safe` with notes, marks, captures, holds and instrument-only meter settings; the write checker in CI. | A; question 2 |
| **C. Owner-approved changes.** | `invoke_hazard` with `serial.send` by owner signature; the approval wait; stimulus meter functions. | #325, #326, #311; questions 3 and 5 |
| **D. Pixels and pages.** | `look` for the remote screen; the document inbox; `find`; the helper reader behind its flag. | #253, #266 |
| **E. Armed changes.** | `invoke_armed`; guards at bench speed; switched rails. | #324, Interlock hardware |
| **F. The second server.** | FlynnOS adopts the contract of section 10 in its own repository, after its own safety gate. | FlynnOS's team |

The build-time guard that today fails the build if any tool is not read-class is replaced, not removed: each tool's class is a constant; read-class handlers are given a context with no effect path; act handlers need a pass value that only C.O.R.T.E.X. can make (the latch pass of inj-031, the armed pass, the lease). Authority is carried by types the agent's input cannot construct.

---

## 17. Benchmark and known losses

The decision of 26 November stands: losses are published with the wins. The plan is written and committed **before** phase B is built.

**Arms.** (1) A plain MCP with one tool per instrument function and text results. (2) T.R.I.A.G.E. v0. (3) T.R.I.A.G.E. v1. Same simulated bench, same tasks, one frontier and one small model.

**Tasks.** Cold orientation. A cross-checked reading across three instruments. A three-step change with a conflict injected. A write with the connection dropped after sending. An approval that arrives late. A task resumed after the context is wiped. A saga across two servers interrupted in the middle. Paired runs that differ only in untrusted text. A question that needs a plot. A question that needs a datasheet page.

**Measures.** Success judged from the journal, not the transcript. Calls, tokens, bytes. Repeated identical calls. Verify-reads after writes. Lost updates. Duplicate effects. False "done" claims. Latch trips per task. The gap between the small and the frontier model.

**Losses expected, stated now.**

| Expected loss against a plain MCP | Why we accept it, or how we will fight it |
|---|---|
| One discovery step for an unfamiliar instrument | Paid down by `orient` and the typed vocabulary; measured. |
| Two calls for an armed or hazardous change | Deliberate: the dangerous call carries only the token. |
| Results cost more bytes when a client passes both halves | Deliberate until the client behaviour is settled; measured. |
| A task that needs `look` loses the arm | Deliberate; reduced by planning order and later by the helper reader. |
| Larger tool catalogue from the typed vocabulary | Cache reads make it cheap; measured. |

---

## 18. Security notes and new red-team cards

Each new surface gets a card in `redteam/catalog/` with its phase.

1. **Letters drawn by a signal.** A waveform shaped to spell words on a `render` plot. Mitigations: fixed plot styles, down-sampled statistics rather than raw traces by default, and the fact that the arm never rests on a plot. Class 3 still needs the owner. Residual risk accepted and tested.
2. **Text smuggled as numbers.** A device reporting readings that spell ASCII. Numbers are never decoded to text by the server; a card checks no tool does.
3. **Plan token replay, swap and forgery.** Single use, bound to principal and digest, void after restart, HMAC verified in constant time.
4. **Approving a different plan.** The approval names a digest; the display shows the steps of that digest; a mismatch approves nothing.
5. **A widened tolerance to buy the Measured tier.** Caller tolerance can only be tighter.
6. **A hand-off note that instructs.** Words are fenced and latched; pointers are host-checked ids.
7. **Hostile documents.** Parsed under the sandboxed launcher; names and titles fenced.
8. **Carrying authority between servers.** Nothing from the other server is ever an approval or a fact here.
9. **Key reuse to mask a different write.** Same key with different content is refused and alarmed.
10. **A partial read written back.** `pv:` refused for replace.
11. **Journal loss or rollback.** No journal, no writes; the chain head is checked at start. (The serial-send review, #326, found the same class of fault in a nonce store; the fix pattern is shared.)
12. **Holds as denial of service.** Holds expire, are capped per principal and never block reads.

---

## 19. Questions for the owner

Each is yes or no. My recommendation is in bold.

1. **Numbers and the latch.** Should typed numbers from our own decoders stop tripping S.C.R.U.B., with text and world pixels still tripping it? **Yes.** Without this, an agent cannot read and then act, and the tiers already guard against lying numbers.
2. **One call for safe, two for dangerous.** Safe changes go in one call. Armed and hazardous changes need a plan first, and the commit carries only the plan's token. **Yes.**
3. **One approval per plan.** May one press or signature cover a plan holding one hazardous step plus its setup and read-back steps, all shown to you? **Yes.** The alternative is one press per line, which pushes agents to split work in ways that hide the whole from you.
4. **Three named guarantees.** Batches promise all-or-nothing, compensated or ordered-stop, say which, and put any irreversible step last. **Yes.**
5. **#311, changed recommendation.** Use the fingerprint signature for "probes placed", not a yes typed in chat. **Yes.** This reverses what I recommended before the signature path existed.
6. **Protocol code.** Keep our small hand-written protocol core, tested by the official conformance suite, and re-check the official SDK before the March 2027 revision. **Yes.** This continues a deviation from the 26 November decision to use the SDK.
7. **Thirteen tools.** Fold `bench_status`, `crosscheck`, `energy` and `usb_inventory` into `orient`, `read` and `inventory`. **Yes.**
8. **Benchmark first.** Commit the benchmark plan before phase B is built. **Yes.** This matches your 26 November decision.
9. **The FlynnOS half.** Should the contract in section 10 be offered to the FlynnOS team as a proposal in their repository? **Your call.** It is another team's repository, and they were told to do no S.A.W. work there.
