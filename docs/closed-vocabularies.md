# T.R.I.A.G.E. closed vocabularies for phase B

**Status: proposal, for review. This is the closed-vocabulary source that the phase B tools must match** (owner's decision 4, 3 December 2026, "Paper before phase B" in [`DECISIONS.md`](DECISIONS.md)). No change tool is built before this file is reviewed and merged. **A later change to any list here is a design change**: it goes through the design document and the owner, not through a code edit. The design is [`triage-ax-design.md`](triage-ax-design.md); this file adds no behaviour to it. Where a list is silent, the design is silent, and the cell says **open: owner question**.

Tracked in #442. The benchmark plan is separate (#444).

## How to read this file

- Six lists (and, since 4 December, the codes of `plan` in list 7), one per item the design names in section 9.1 ("The closed vocabularies are a deliverable, not a detail") and section 18 (phase B).
- Each list has a short intro, a table of every allowed value, and an "Anything else" paragraph that says how a value off the list is refused.
- Every row cites the design section it comes from ("D" means `triage-ax-design.md`; "S" means [`serial-send.md`](serial-send.md)). A row marked "code" comes from the crate named in the cell, because the design points at it.
- **open: owner question** means the design leaves the value open. Nothing was invented. All of them are collected in the last section.
- "Gaps with the code on main" lists where today's code disagrees with the design. The lists follow the design.

## Refusal shape, used by every list

Every refusal below uses the one shape the design already sets. It is stated once here.

- The result has `isError` set. Its outcome is `not_applied`. The first line says in plain words that nothing was changed. The key is released, so a retry may use the same key (D 9.4, D 9.5, D 16).
- It carries a typed code from a closed list, and the failing field's schema with one correct example (D 5.2, D 9.4).
- Error text is under 2,000 characters (D 6.2). It holds host-written text only. It never repeats the refused value back as outside text (D 6.1).
- A list of operations in which any step would be refused gets no plan id (D 9.2).
- The refusal is journaled with the principal and its latch state (D 9.6, D 9.7.1).
- The codes the design already names are `version_required`, `version_from_partial_read`, `wrong_tool`, `irreversible_not_last`, `idempotency_key_reused`, `replan_after_clear`, `bucket_budget_spent`, `awaiting_approval`, `approval_declined`, `approval_expired`, `not_permitted`, `locked` and `held` (D 6.4, D 7.3, D 9.4, D 9.5, D 13). **The code name for a value that is not on a list below is open: owner question** (see question 1). Where a code is already fixed by `docs/serial-send.md`, the cell names it.

---

## 1. Operator instructions and their `expect` forms

**What it is for.** `operator.request {instruction, expect, timeout_s}` asks the person at the bench to do one thing, and completes when a reading becomes plausible. It starts a job (D 9.8). On the bench MVP the vocabulary is probe placement only, and nothing that changes energy.

### 1a. Instruction kinds

| Kind (what it asks) | Arguments | Text the host shows | Unit | Bounds | Source |
|---|---|---|---|---|---|
| Put a probe on a named node | `node`: a node name from the owner-signed configuration | Built by the host from the vocabulary and the node name, never written by the agent. Exact wording: **open: owner question** | none | `node` must be a configured node that has a bench-owned source able to read it | D 9.8 |
| Take a probe off | `node`: as above | As above | none | As above | D 9.8 |

- The machine spellings of the two kinds are `probe_on` and `probe_off` (built in #450 as the lead's reading of question 1; open to the owner's veto). The design names the two acts and no identifiers. For `probe_off` the band says where the hand-held source should read once the probe is off the node; it follows the same rules as `probe_on`, so it cannot be an open-circuit band.
- Nothing else is on the list. Turning a supply to a value, raising a load, wiring a meter in series and changing a meter's function are not in the vocabulary (D 9.8, red-team card 21 in D 20).
- Each control's allowed values would come from the owner-signed configuration (D 9.8). There are no controls on the MVP vocabulary.
- The host adds one fixed line after the meter has been on a current function: check which jack the lead is in (D 9.8, D 9.1).
- The text is shown to the person through the agent's chat, because the bench MVP has no display at the bench (D 9.8). That is a stated residual.

### 1b. Arguments common to both kinds

| Argument | Type | Unit | Bounds or allowed values | Meaning | Source |
|---|---|---|---|---|---|
| `instruction` | one kind from 1a | none | exactly the two kinds above | The one thing the person is asked to do | D 9.8 |
| `expect` | one comparison from 1c | per source | see 1c | When the request counts as done | D 9.8, D 7.3 |
| `timeout_s` | integer | s | 1 to 600 (built in #450; lead's reading of question 8) | How long the job waits for the reading to move into the band | D 9.8 |

### 1c. `expect` forms

The form is the closed comparison of `read` and `checks`: `{"source": ..., "cmp": ..., ...}`. It returns pass, fail or unknown and is recorded with the readings (D 7.3, D 11).

| Field | Type | Unit | Bounds or allowed values | Meaning | Source |
|---|---|---|---|---|---|
| `source` | source id, `<instrument>/<channel>` | the source's own | a bench-owned numeric source; the id is at most 64 bytes | What is read. A hand-held source is allowed (see 1d) | D 7.3, D 9.8, D 11; `docs/bench-mvp-conventions.md` section 1 |
| `cmp` | one word | none | a closed comparison with a band on both sides. The lead's reading is that only `between` fits, so the other `cmp` words of `read` and `checks` are not allowed here (**open: owner question**, question 2) | The comparison | D 9.8 |
| `low` | decimal string, `^-?(0\|[1-9][0-9]*)(\.[0-9]+)?$` | the source's quantity unit | the band must include neither zero nor the source's noise floor | Lower edge of the band | D 6.3, D 9.8 |
| `high` | decimal string, same grammar | the source's quantity unit | greater than `low` | Upper edge of the band | D 6.3, D 9.8 |

Rules that come with the form, all from D 9.8:

- The band must have two sides, and it must not include zero or the source's noise floor. An open circuit, or a probe lying on the bench, cannot satisfy it.
- The reading must move into the band after the request was made. A probe that already read in the band before the person did anything completes as `already_plausible`. That is a different outcome, and it says nothing was seen to change.
- A match is a plausibility check and nothing more. The result is recorded as a note with the reading as evidence. Its `rd-N` comes back with the job. It never backs a class, a pair or a tier, and it never makes a placement fact.
- `expect` is judged under the coverage rule of D 7.3: with less than the stated coverage (90% is proposed) the answer is `unknown`, never pass.

The full list of `cmp` words for `read` and `checks` is not closed in the design. The design shows `between` (D 7.3) and `lt` (D 11) in examples, and says only "a closed comparison". The full set is **open: owner question** (question 2). It does not change this list, which allows `between` alone.

Outcomes of the job, as the design names them: completed (reading moved into the band), `already_plausible`, and a timeout. A timeout is a normal result with the current state (D 11, for waits). Built in #450 as the words `completed`, `already_plausible`, `timed_out` and `cancelled` (a later step of its plan failed); the timeout word is the lead's reading, open to the owner's veto.

**Codes added by `operator.request` (#450):** `not_in_vocabulary` (an instruction or `cmp` not on the list), `bad_decimal`, `invalid_band` (`low` not below `high`), `timeout_out_of_range`, `no_such_node`, `source_not_on_node` (the node's source in the signed configuration is another), `band_reaches_noise` and `not_permitted` (the meter is on, or may be on, a stimulus function). The node, its one source, its noise floor and its placement come from the signed configuration's `[[node]]` sections; the agent writes none of them.

### 1d. Hand-held sources

| Item | Value | Source |
|---|---|---|
| How a source becomes hand-held | The owner-signed configuration marks its `[[node]]` `placement = "by_hand"` (built in #450) | D 9.8 |
| What it belongs to | No node. A `read` by node never returns it | D 9.8 |
| Label on every reading from it, in both halves of the result | `asked: <node> \| plausible at <time, RFC 3339 UTC> \| not verified` | D 9.8 |
| The label lapses when | the reading leaves the band; another request is made; a stated time passes. The stated time is 300 s in #450 (lead's reading, open to the owner's veto) | D 9.8 |
| Label for a stimulus measurement the person set up | `set up by the person \| wiring not verified` | D 9.8 |

### Anything else

An instruction kind, argument, `cmp` word or field that is not above is refused before any job starts, in the shape at the top of this file. The same goes for:

- a request while the meter is on a stimulus function (refused; D 9.1, D 9.8);
- a band that has one side, includes zero, or includes the noise floor (D 9.8);
- an `expect` on a source that is not bench-owned (D 7.3, D 11);
- a number that does not match the decimal grammar. The same grammar is enforced on input (D 6.3).

Nothing is guessed or corrected. The refusal returns the failing field's schema and one correct example (D 5.2).

---

## 2. `capture.start` arguments

**What it is for.** `capture.start` starts a job that outlives the connection. It belongs to the daemon and runs in the safe lane, and raw captures never enter a result (D 9.1, D 11). `capture.stop` and `job.cancel` act on the caller's own jobs only (D 9.1).

### 2a. Arguments

| Argument | Type | Unit | Bounds or allowed values | Meaning | Source |
|---|---|---|---|---|---|
| `target` | instrument id, at most 32 bytes, no `/` | none | a bench-owned instrument | What captures. An instrument that is already capturing is refused | D 9.1, D 11; `docs/bench-mvp-conventions.md` section 1 |
| `mode` | one word | none | two values: the meter's on-board log, or host polling. Their identifiers are **open: owner question** (suggestion: `onboard_log`, `host_poll`) | Where the samples come from | D 9.1, D 11 |
| `source` | source id or ids | the source's own | bench-owned. A source on a listen-only port serves what was heard | What is recorded | D 7.3, D 11 |
| `rate` | number | readings per second | **open: owner question.** Fixed points: the meter's log holds 1,000 points at up to 65 readings a second; host polling has "its own rate" with no stated bound | How fast samples are taken | D 11, `docs/bench-mvp-capabilities.md` section 1 |
| `duration` | integer | s | **open: owner question** | How long the capture runs. An eight-hour capture is expected to work (D 11) | D 11 |
| `stop_when` | list of conditions, see 2b | | counted with `mark_when`: at most four per job | Ends the capture with `ended: stop_condition` and the reading that caused it | D 11 |
| `mark_when` | list of conditions, see 2b | | as above | Adds a named time mark and carries on | D 11 |

The meter's setting `rate` (`slow`, `medium`, `fast`) is a different thing: it is `meter.configure`'s rate, not the capture's sampling rate (code: `sawbones-xdm1241`, `Rate`). Whether a capture sets it is **open: owner question** (part of question 3).

### 2b. Condition form (`stop_when` and `mark_when`)

The form is that of `checks` in D 11: a closed comparison on a bench-owned numeric source.

| Field | Type | Unit | Bounds or allowed values | Meaning | Source |
|---|---|---|---|---|---|
| `source` | source id | the source's own | bench-owned numeric only | What is watched | D 11 |
| `cmp` | one word | none | the `cmp` set of question 2. `lt` is shown in D 11's example | The comparison | D 11 |
| `value` | decimal string | the source's quantity unit | per the decimal grammar of D 6.3 | The threshold | D 11 |
| `within_ms` | integer | ms | at least the source's period plus latency, or it is refused at plan time. Upper bound **open: owner question** | How soon the condition must hold | D 11 |
| `hold_ms` | integer | ms | **open: owner question** | How long it must hold | D 11 |
| mark name (`mark_when` only) | text | none | The design says "a named time mark". Who names it, and the allowed characters, is **open: owner question** | The name on the time mark | D 11, D 9.1 (`timemark.add`) |

- The daemon evaluates conditions at the source's own rate (D 11).
- A condition can only stop a capture or add a mark. It switches nothing. A condition that turns a rail off belongs to phase E and the Interlock (D 11).
- A stale or absent sample counts as a failure of a check (D 11). Whether it also counts for `stop_when` is **open: owner question** (part of question 3).

### 2c. How a capture can end

| `ended` value | When | What is kept | Source |
|---|---|---|---|
| `stop_condition` | a `stop_when` held | everything up to the reading that caused it, shown with it | D 11 |
| `changed_at_panel` | the meter's function changed at the front panel | everything before that sample; nothing after is mixed in | D 9.1 |
| `instrument_lost` | the instrument was unplugged | as above. After a replug identity is checked again and the configuration version is new | D 9.1 |
| ended by duration or by `capture.stop` or `job.cancel` | the planned end, or the caller's own stop | the whole record | D 9.1, D 11. The word for a plain end is **open: owner question** (part of question 3) |

### 2d. What `plan` must show before the start

The achieved rate, the points that will be kept, and the shortest event that could be missed (D 11). A running job holds its instrument's configuration and stores the configuration version with each sample (D 9.1).

### Anything else

An argument, mode or condition word not above, a source that is not bench-owned, a non-numeric source, a fifth condition, a `within_ms` below the source's period plus latency, and a start on an instrument that already has a capture are refused before any effect, in the shape at the top of this file (D 9.1, D 11). Changing an instrument that a running capture depends on is refused with `locked` while the dependency lasts (D 9.1, D 13).

---

## 3. Serial framing

**What it is for.** These are the exact fields that a `free` named command is bound to, with its exact bytes and the owner's line. If any of them changes, the mark drops to `ask` and the command needs a new promotion (D 9.7.1). The same bytes at another speed or parity are other bytes on the wire (D 9.7.1, "Stated limits").

### 3a. Fields

| Field | Type | Unit | Bounds or allowed values | Meaning | Source |
|---|---|---|---|---|---|
| Encoding of the bytes | one of: a named command, or raw bytes | none | A named command is an exact byte string held in the owner-signed configuration with a name and the owner's line. Raw bytes are given as lower-case hex, 1 to 256 bytes (the port's own cap may be lower; default 64, from code: `sawbones-serial-send` `config.rs`) | What is sent. The approval shows hex and an escaped text rendering | D 9.7, D 9.7.1; S section 1 |
| Text escapes in the rendering | `\n`, `\r`, `\t`, `\\`, `\xHH` | none | exactly these | How the owner's display escapes text | S section 1 and approval display |
| Speed | integer | bit/s | any rate in 50 to 12,000,000 is accepted by the code; **the allowed set for a command or port is open: owner question** (S: "settings must be listed for that port") | Baud rate. Zero is never allowed (on Linux it means hang up) | S section 1; code: `sawbones-serial` `SerialSettings` |
| Data bits | integer | bits | 8 only | Fixed | code: `sawbones-serial` |
| Parity | one word | none | `N`, `E`, `O` | None, even, odd | S section 1 (`<baud>-8<N\|E\|O><1\|2>`); D 9.7.1 |
| Stop bits | integer | bits | 1 or 2 | The design's list of framing fields names no stop bits; the code and S bind them | S section 1; code (see Gaps) |
| Line ending | one word | none | **open: owner question.** The design binds it and gives no values (suggestion: none, `lf`, `cr`, `crlf`) | What the host appends to a named command's bytes, if anything | D 9.7.1 |
| End of reply | one rule | ms and bytes | The reply is read for a window or until a byte cap, whichever comes first (code and S). A rule that ends a reply on a line ending or a fixed count is **open: owner question** | When the host stops listening | D 9.7.1; S section 4 |
| Reply window | integer | ms | default 500; at most 10,000 (code: `MAX_REPLY_WINDOW` in `sawbones-serial-send` `config.rs`) | How long the reply is read for | S section 4, section 6 table; code: `sawbones-serial-send` |
| Reply size | integer | bytes | default 1,024; at most 4,096 | Most reply bytes kept. A reply cut short is flagged | S section 4; code |
| Reply handle | `sx-N` | none | minted per reply | The reply is stored as `sx-N`. It is read only through `describe`, which fences it and trips the latch. `explain` shows the handle, never the text | D 6.3, D 7.2, D 9.7.1 |
| Reply display on a promotion | hex and length | none | the escaped text sits behind an explicit act of the owner | | D 9.7.1 |

### 3b. What is never `free`, whatever the framing

- A break, or any change to a control line (DTR, RTS) (D 9.7.1).
- A port or command with power behind the wire (D 9.7.1).
- A port whose identity is not unique among the attached adapters (D 9.7.1).
- Any port on the `never` list (D 9.7.1, D 2).

### 3c. Limits that apply to every send

Per-port `min_interval` and `max_per_hour` apply to every send, `free` ones included (D 9.7.1). Defaults today are 2,000 ms and 30 per hour (code, S). Whether those are the design's values is **open: owner question** (part of question 5).

### Anything else

A setting not listed for the port is refused with `settings_not_allowed` (S section 3, check 4). A message over the cap is refused with `too_large` (check 5). A send on a `never` port is refused in code with a typed code before any plan exists (D 9.7.1; S: `listen_only`). A framing value that is not above is refused at plan time in the shape at the top of this file. For a `free` named command whose bytes, framing or owner's line has changed, the mark drops to `ask`, and the send then needs the owner's fingerprint (D 9.7.1).

---

## 4. The arguments of `intent.settle`

**What it is for.** After a crash or a timeout, an intent with no outcome is `unknown`. For a serial send nothing can be read back, so the daemon first settles it from its own journal: `settled_by_driver` if the drain was recorded, `not_sent` if the write never started. Only if neither can be shown does the port stay blocked until the owner settles it (D 9.6). `intent.settle` is that request. The daemon builds the only two choices from its journal. The agent may ask for the question to be put and supplies no text (D 9.6, D 22 "two choices built by the daemon", decision 6 in D 23).

### 4a. What the agent may pass

| Argument | Type | Bounds or allowed values | Meaning | Source |
|---|---|---|---|---|
| `target` | the port, or the journal entry `jr-N` of the unknown intent | must name a port with an unknown intent that neither the drain record nor the not-started record can settle | Which stuck send | D 9.6, D 6.3 |
| any text field | | none exists | The agent writes no part of the question | D 9.6, D 22 |

The exact argument names are **open: owner question** (part of question 1). The design names the operation and says the agent supplies no text.

### 4b. The two choices (the owner's answer, not the agent's)

| Choice | Recorded as | Meaning | Source |
|---|---|---|---|
| Assume it was sent | `owner_assumed_sent` | The owner brought the device to a known state first, and chooses to treat the send as having happened | D 9.6, D 23 decision 6 |
| Assume it was not sent | `owner_assumed_not_sent` | The same, treating it as not having happened | D 9.6, D 23 decision 6 |

- The answer is an assumption and never a fact about the wire. Every later receipt on that port carries it until a send gets a reply (D 9.6, D 15 RES-2, red-team card 36).
- The prompt asks the owner to bring the device to a known state first (reset it, or look), because a fingerprint cannot tell what a device consumed (D 9.6).
- Lane: signed. It is a new, narrow kind of owner approval, by fingerprint, with its own key and namespace (a serial send or settle; D 9.7, D 23 decisions 10 and 13). It applies to a port marked `free` as to any other (D 9.6).
- The request is an approval request like any other: one outstanding for the whole bench, 120 s, bench-wide rate limit. It counts against the slot (D 9.7).
- The settle of a stuck port stays the owner's fingerprint, for every port and mark (D 9.7.1).
- A new plan on a target that has an intent of unknown outcome is refused until that outcome is settled (D 9.2).

### Anything else

An `intent.settle` that carries any text, a third choice, or a target that has no unsettled unknown intent is refused in the shape at the top of this file. An approval that is declined or expires gives `approval_declined` or `approval_expired`, and the port stays blocked (D 9.4). A settle approved after a restart, or after a taint on the proposer's latch, is `not_permitted` (D 9.4, D 9.7).

---

## 5. How a job maps to its `rd-N`

**What it is for.** A job (`job-N`) is a capture or a wait on a person. `rd-N` is a stored set of readings with a content hash (D 6.3). A finished job's summary names the `rd-N` that holds its data, so the common case needs no further call (D 7.5, D 11).

| Question | Answer | Source |
|---|---|---|
| When is `rd-N` minted | When the job's readings are stored. For `operator.request` it comes back with the job, with no second call. For a capture, the summary of the finished job names it. Whether a capture that is still running already has an `rd-N` is **open: owner question** (question 4) | D 9.8, D 7.5, D 11 |
| Handle formats | `job-N` and `rd-N`, counters journaled, never reused, across restarts included | D 6.3 |
| What `rd-N` covers | The readings of the job's source or sources over the job's own window, with the configuration version stored with each sample. A capture ended by `changed_at_panel` or `instrument_lost` covers what was captured before and nothing after | D 9.1, D 11 |
| Content | A content hash. Raw captures never enter a result | D 7.3, D 11 |
| Life of `job-N` | Until ended, then as a record | D 6.3 |
| Life of `rd-N` | Until the store's stated retention, and it survives a restart. The retention figure is **open: owner question** (question 4). The store behind it is T.R.I.A.G.E.'s own while C.H.A.R.T. is undecided (D 21, #138) | D 6.3, D 21 |
| After retention | The handle says it has expired and serves nothing | code: `sawbones-mvp-host` `handles.rs` |
| Where each is shown | `wait_for` and `orient` | D 11 |
| Cited as evidence | Every `rd-N` cites its `saw-obs/1` key in the export outbox | D 10 |

### 5a. Summary statistics a job carries

The default six, beside its `rd-N`: `count`, `first`, `last`, `mean`, `min`, `max` (D 11). All are decimal strings in the source's quantity and unit (D 6.3), each with its coverage: samples expected, samples received and the longest gap (D 7.3).

The other statistics named for `read` are available on request through `read` on the `rd-N`, not in the default summary: `median`, `t_min`, `t_max`, `p95`, `stddev`, `slope`, `integral`, `time_above`, `time_below` (D 7.3).

A result carries statistics and at most 64 bucketed values per source (D 7.3). Past the per-principal hourly budget of bucketed values (512 is proposed in D 7.3), `read` refuses with `bucket_budget_spent`. The final figure for the budget is not decided by this file; D 7.3 says "proposed".

### Anything else

A handle that is not of the form `rd-N`, `job-N` or `sx-N`, or is unknown, or expired, is refused with a typed code in the shape at the top of this file. The code on `main` already refuses an expired `rd-N` (`WHY_EXPIRED` in `handles.rs`) and a malformed handle (`bad_handle` in `tools.rs`). A summary statistic that is not in the list above is refused.

---

## 6. What a promotion approval shows

**What it is for.** `port.propose_promotion` is a class 0 operation in the safe lane because it only asks. It changes no mark. The daemon raises the owner's approval from the port's card, never from text the agent wrote (D 9.1, D 9.7.1). **Promotion is the owner's alone.** This is the closed list of what is on the owner's display (D 9.7.1, D 9.7).

### 6a. Fields

| # | Field | Type | Meaning | Source |
|---|---|---|---|---|
| 1 | Kind of approval | fixed words written by the helper | Names the kind: promotion to `free`. Never written by the agent | D 23 decision 13, D 9.7 |
| 2 | Target | the port, or one named command on it | What would be freed | D 9.7.1 |
| 3 | Mark now | `ask` (or another mark) | The current mark | D 9.7.1 |
| 4 | Mark it would have | `free` | The mark after approval | D 9.7.1 |
| 5 | The port's power flag | `undeclared` (counts as powered), `none` or `behind` (#498) | Whether anything behind the port can switch, source or sink power. A port with power behind the wire cannot be `free` | D 9.7.1, D 9.7 |
| 6 | The date the power flag was declared | RFC 3339 UTC date | A dated statement, shown each time | D 9.7.1, D 9.7 |
| 7 | The date the current mark was set | RFC 3339 UTC date | As above | D 9.7 |
| 8 | Sends the owner approved | integer | From the port's card | D 9.7.1 |
| 9 | Sends the owner declined | integer | From the port's card | D 9.7.1 |
| 10 | Faults | count and kind | Any fault in the card | D 9.7.1 |
| 11 | Unplugged since the mark was set | yes or no | Whether the adapter was unplugged since | D 9.7.1, D 9.7 |
| 12 | What was sent | for a named command, its name and exact bytes in hex; for raw sends, the bytes in hex | From the card | D 9.7.1 |
| 13 | The owner's line | text written by the owner in the signed configuration | For a named command only. Never written by the agent | D 9.7, D 9.7.1 |
| 14 | Number of distinct payloads tested | integer | From the card | D 9.7.1 |
| 15 | What came back | hex and length of each reply. Escaped text sits behind an explicit act of the owner | | D 9.7.1 |
| 16 | A fixed line when the target is a port | "PORT: any bytes, including bytes never tested" | Freeing a port frees every byte sequence | D 9.7.1 |
| 17 | The proposer's latch state | clear, or tripped | Including "proposed while the latch was tripped by <taint>" when it was | D 9.1 |
| 18 | The framing of a named command | speed, parity, stop bits, line ending, end of reply (list 3) | A `free` named command is bound to it. Whether it is on the display is **open: owner question** (question 6) | D 9.7.1 |
| 19 | That approving takes effect at once, and the request's life | fixed words; 120 s | One fingerprint makes the mark take effect at once | D 9.7.1, D 9.7 |

Items 1 to 16 and 19 are in the design's list or its approval rules. Item 17 is from D 9.1. Item 18 is the only one the design does not place on the display.

### 6b. What is not on the display

- Any text written by the agent. HWS-APR-6 forbids a model-written summary (D 9.7).
- Note text (D 9.7).
- The escaped text of a reply, until the owner takes an explicit act (D 9.7.1).
- The USB path, vendor, product and serial number of the adapter. The mark is bound to them, but whether they are shown is **open: owner question** (question 6).

### 6c. Rules that go with a promotion

- It carries the proposer's taint sequence number and is refused if a newer taint has arrived on the proposer's latch since it was raised (D 9.1).
- After a decline, the same target cannot be proposed again until its card has changed, meaning a new owner-approved send (D 9.1).
- It is an operation that raises an owner approval: one outstanding request for the bench, 120 s, the bench-wide rate limit, and it never rides unseen in a batch (D 9.1, D 9.7).
- A promotion approved after a restart is void, and is never restored from storage (D 9.4).

### Anything else

A promotion that breaks a rule above is refused in the shape at the top of this file (`not_permitted`, `approval_declined` or `approval_expired` where the design names them). Also refused, before any approval is raised, with a typed code (**open: owner question**, question 1):

- a promotion of a port marked `never` (D 9.7.1);
- a promotion of a port with power behind its wire, or whose power flag is not declared (D 9.7, D 9.7.1);
- a promotion of a port whose identity is not unique (D 9.7.1);
- a promotion of a break or control-line change (D 9.7.1);
- a second request while one is outstanding (D 9.7).

There is no agent argument, field or tool path that moves a mark up (red-team card 37 in D 20). A configuration diff that adds `free` is refused (D 9.7.1).

---

## 7. Codes of `plan` (phase B, #448)

`plan` (D 9.2) refuses a list with one of these codes, in the refusal shape above. A list in which any step would be refused gets no plan id; each step carries its own code. Codes the design already names are marked D; the rest were added under the owner's decision of 4 December (question 1).

| Code | When | Source |
|---|---|---|
| `not_in_vocabulary` | The operation kind is not in the compiled vocabulary (today `note.add`, `timemark.add`, `hold.acquire`, `hold.release`). | this file, question 1 |
| `invalid_arguments` | A target or argument is malformed, an argument is not one the kind takes, or the list is empty or longer than 64. | code (`tools.rs`) |
| `version_required` | The kind's conflict policy is `reject_if_stale` and no `if_version` was sent. | D 9.4 |
| `version_conflict` | The `if_version` sent is not the target's current version. | added |
| `replan_after_clear` | The kind needs a clear latch and the principal's latch is tripped. | D 9.4 |
| `outcome_unknown` | The journal holds an intent of unknown outcome on the target; settle it first. | added (D 9.2) |
| `irreversible_not_last` | More than one irreversible step, or one that is not last. | D 9.3 |
| `guarantee_unavailable` | The floor asked for is stronger than the bench can meet, or is `compensated` (not built, so always refused, even when the list would get `all_or_nothing`); the refusal names the strongest. | added (D 9.2, 9.3) |
| `held` | The instrument is held by another principal. | D 13 |
| `bad_handle`, `no_such_handle` | A time mark names something that is not an `rd-N`, or one the principal cannot see. | code (`tools.rs`) |
| `no_such_instrument`, `no_such_hold` | The target is not an enrolled instrument, or not a live hold of the caller's (another principal's hold reads as none, so ids cannot be probed). | added |
| `conflicting_steps` | Two hold steps in one plan act on the same instrument; each step is judged against the bench as it is now. | added |
| `too_many_plans` | The principal already has 32 live plans. | added |
| `journal_unavailable` | `session_query {idempotency_key}` on a bench with no intent journal (stdio and simulated modes) or whose daemon could not open it at start; `plan` on a daemon that could not open it (it cannot see unsettled intents). | added (D 9.5, 9.6) |
| `no_such_plan`, `plan_expired` | At commit: the plan id is unknown, used, void after a restart or another principal's; or its 600 s passed. | added (D 9.2) |

Words of `plan`'s structured half (#501): a step's `verdict` is `would_apply`, `no_op` or `refused`, and its `code` is one of the codes above or null. A refusal carries `steps` with only `index`, `verdict` and `code` per step. A plan's `after` is a list of `records_added`, `holds_changed`, `settings_changed` and `settings_unchanged`.

## 8. Codes of `invoke_safe` (phase B, #449)

`invoke_safe` (D 9.4) answers a refusal before any effect with a receipt (`outcome: not_applied`, the code in `mws.code`) and leaves the key free. It reuses the codes of section 7 for what the planner finds (`version_required`, `version_conflict`, `held`, `no_such_hold`, `no_such_plan`, `plan_expired` and the rest), and adds these.

| Code | When | Source |
|---|---|---|
| `wrong_tool` | The plan or operation is above the safe lane (the refusal names the right tool), or `ops` holds two or more operations (it names `plan`). | D 9.4 |
| `idempotency_key_reused` | The key is bound to a different request (plan digest, or on the direct path the canonical operation and its `if_version`). | D 9.5 |
| `in_progress` | The key's intent has no outcome yet: `outcome: unknown`, `repeat: same_key`. | D 9.4 |
| `journal_unavailable` | The intent journal is not open or cannot be written (no intent, or no started marker, so no effect began); nothing was changed. | D 9.6, added |
| `not_in_this_phase` | The plan library declares the kind, and this build has no effect for it (today `timemark.add`). Reused from `explain`. | code (`tools.rs`), added |
| `store_full` | A hold or a note could not be kept (256 holds, 1000 notes). Under `all_or_nothing` the landed steps are put back (`rolled_back`). | added |

## Gaps with the code on main

Each is where today's code disagrees with the design. This file follows the design.

1. **`crates/sawbones-instrument/src/lib.rs`, `ConfigEffect`.** It has two values, `InstrumentOnly` and `AppliesStimulus`, and the design agrees on both. The gap is in the host: `crates/sawbones-mvp-host/src/tools.rs` and `host.rs` allow a stimulus function when the operator's file sets `allow_stimulus = true` ("allowed by the operator's file, each is logged"). The design says the agent never sets a function that applies a stimulus, with a CI test that every act tool refuses every such value (D 9.1). No opt-out is in the design.
2. **`crates/sawbones-instrument`, `Configurable`, and `crates/sawbones-xdm1241`.** The design's vocabulary for `meter.configure` is: `function` in `volt_dc`, `volt_ac`, `freq`, `period`, `temp`, plus `range` and `rate` (D 5.2, decision 11). The code's `function` setting accepts all eleven functions and classes each by `effect_of`; the five above are `InstrumentOnly`. The code does not carry the design's two tightenings: no range change while the dial is on a stimulus function, and no switching away from a current function (D 9.1; the second is a follow-up to #333). Host `configure` is not served as an MCP tool yet.
3. **`crates/sawbones-xdm1241`.** The meter's on-board logging is not implemented (the crate's "What is not here" says so). The design names it as a capture source (D 10, D 11, list 2).
4. **`crates/sawbones-serial-send/src/config.rs` and `request.rs`.** Framing in the code is baud, 8 data bits, parity, stop bits, a reply window and a reply byte cap. There is no line ending field and no end-of-reply rule other than the window and cap, though the design binds both to a `free` named command (D 9.7.1). The code has no named commands, no marks, no power flag and no `free` lane. It refuses any sendable port without `energy = "none"` (`ConfigError::EnergyNotDeclared`), which the design replaces (D 9.7). The design's framing list omits stop bits; the code and `serial-send.md` have them (list 3).
5. **`crates/sawbones-serial-send`, the request encoding.** The request carries an agent-written `purpose` line that the helper shows. The design removes it from the display (D 9.7, HWS-APR-6; #330).
6. **`crates/sawbones-mvp-host`.** The host has `rd-N` handles (`handles.rs`) and reserves the prefixes `jr-`, `pl-`, `ap-`, `job-`, `sx-`, `nt-`, `hd-`, `im-` and `doc-` for `explain` (`explain.rs`), but mints no `job-N`, `sx-N`, `jr-N`, `ap-N` or `pl-N`. It has no capture job, no `operator.request`, no `intent.settle` and no promotion. The host's read tool names today are the first, v0-style set (`bench_status`, `crosscheck` and others); the design folds them into `orient`, `read` and `inventory` in phase A (D 5, D 10).

---

## Open owner questions

Each is a yes or no question. The suggested answer is the lead's suggestion, not a decision.

1. **Answered 4 December: yes** (`DECISIONS.md`, "Refusal codes for phase B"); codes added since are in "Codes of `plan`" above. **Names of the typed refusal codes and arguments.** Should the phase B tools take their codes and argument names (for example `probe_on` and `probe_off` for the two operator instructions, `onboard_log` and `host_poll` for the capture modes, and one `not_in_vocabulary`-style code for any value not on a list) from this file once you approve it? *Suggestion: yes. The design fixes none of them; this file then fixes them.*
2. **The closed `cmp` set.** Should `cmp` be exactly `lt`, `le`, `gt`, `ge` and `between` for `read`, `checks`, `stop_when` and `mark_when`, with `between` alone allowed for `operator.request`? *Suggestion: yes. The design shows `lt` and `between`, and says "closed".*
3. **Capture limits.** Should these be fixed in this file before phase B: capture `rate` from 1 per second up to the instrument's own limit (65 a second for the meter's log), `duration` up to 8 hours, `within_ms` up to 60,000, `hold_ms` up to 60,000, the host-poll rate set by the driver's own period, a stale sample counting as a failed condition for `stop_when` as it does for `checks`, and the word `completed` for a capture that ends at its planned duration? *Suggestion: yes. They are the numbers the design's examples and the eight-hour capture imply. Please confirm or change them.*
4. **`rd-N` timing and retention.** Should a capture's `rd-N` be minted when the job ends (and for a running job, a read of the data so far gives its own `rd-N`), and should retention be 30 days? *Suggestion: yes to the timing, as D 11 says a finished job's summary names it. The 30 days is a placeholder for the owner's choice.*
5. **Serial limits.** Should the framing list allow only these speeds: 9,600, 19,200, 38,400, 57,600 and 115,200, always 8 data bits, parity `N`, `E` or `O`, stop bits 1 or 2, with `min_interval` of 2 s and `max_per_hour` of 30 as in the code's defaults? Each port would list the subset it uses. *Suggestion: yes. Other speeds are added by the owner's signed configuration.*
6. **Promotion display.** Should the promotion display also show a named command's framing (item 18) and the adapter's USB identity (vendor, product and serial, which stay on the owner's screen only)? *Suggestion: yes to the framing, because a `free` command is bound to it; yes to the identity, because the mark is bound to it.*
7. **Hand-held label lifetime.** Should the `asked:` label on a hand-held source lapse after 120 s, the same as an approval request? *Suggestion: yes. It is short and matches an existing limit.*
8. **Operator job timeout.** Should `timeout_s` for `operator.request` be 1 to 600 seconds? *Suggestion: yes.*
9. **Line ending values.** Should line ending be one of `none`, `lf`, `cr` and `crlf`, and should a reply end by a window and a byte cap only (line ending as an end of reply is not allowed on the MVP)? *Suggestion: yes. It matches the code and keeps the list short.*
10. **Network checks as capture kinds.** D 10 lists "network checks as capture kinds, each with its lane". Should these stay out of this file and get their own list in a later change? *Suggestion: yes. The design gives no values, and phase B's first tools do not need them.*
