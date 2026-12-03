# The S.A.W. and FlynnOS: how they stay aligned

**Status: design document, written 2 December 2026. Nothing in it is decided unless a line names its source.** Every idea of ours is marked **proposal**. Settled things name where they were settled: a Sawbones entry in [DECISIONS.md](DECISIONS.md), or a FlynnOS decision id such as D-090. FlynnOS's design repository is private, so FlynnOS decision ids here are pointers only, and every FlynnOS point is a short summary in our own words. The owner alone decides.

> **Decided since this was written (2 December 2026, the owner's answers).**
> - **Question 3 is YES:** the S.A.W. writes its readings in the export format from section 5 from day one, kept on the bench until FlynnOS collects them. The format stays a proposal in detail (field list, codes); the decision is to write it now.
> - **Questions 1, 2, 4 and 5 are still open.**
> - **Serial sending (a related decision, 2 December):** serial ports are general-purpose, and sending needs a forced approval for each exact message, reusing FlynnOS's fingerprint approval approach. The inverter and battery ports stay listen-only. This changes the section 4g text below that says the bench MVP has no approvals: for serial sending, it now has one, and the approval path is a host job, not built yet.
> - **Rank 1 in section 6 is done:** the clock states its time source.
> - **The bench host is `crates/sawbones-mvp-host`.** (`crates/sawbones-bench` is the benchmark crate, not the host.)
> - **Example identifiers** in section 5 now use the reader vocabulary (`xdm1241/primary`, `volt_dc`; see [bench-mvp-conventions.md](bench-mvp-conventions.md)).

**Who this is for.** Every later agent working on the S.A.W. reads this before touching readings, time, storage, approvals or anything that leaves the bench. Section 8 holds the questions for the owner.

**Scope rule (FlynnOS D-073).** FlynnOS keeps S.A.W.-specific work out of its own repositories for now. Designing the two to work together is allowed. So every change proposed here lands in `sawbones-labs`, and nothing here asks for work in a FlynnOS repository.

## 1. The short version

FlynnOS is the house. It runs on one small always-on box at home (ARCADE, a Raspberry Pi CM4 with 2 GB in a Home Assistant Yellow) and keeps one ledger, written in ink by one building manager (the TRON kernel). Nobody else holds the pen. The S.A.W. is a doctor's bag of instruments that visits the house and goes out into the field. It measures things and writes down what it saw in its own notebook. It never writes in the house ledger. When it gets home, it hands its notes in at the door, through a delivery driver (a LIGHT CYCLE connector). The house files them on its lowest shelf ("outside data"), whatever the bag thought of them, and keeps the bag's own opinion on the note as a sticky label it reads but never trusts. The tools in the bag stay the bag's; the house's job is to remember.

## 2. Concept map

| Sawbones part | What it is today | FlynnOS counterpart | Relationship | Source |
| --- | --- | --- | --- | --- |
| S.A.W. (the pack, and today the bench MVP) | The portable bench; for now a read-only bench on a spare CM4 | A data source behind one connector (LIGHT CYCLE); in the field, a node with an offline outbox (RUNNER) | Feeds | FlynnOS layer model (D-028); outbox and single writer (D-019 item 30); placement is a **proposal** |
| T.A.B.L.E. | The fixed Maker's bench at home | None. It is a place on the home network | Independent | Sawbones DECISIONS, 26 November |
| C.O.R.T.E.X. | The single Rust supervisor; the only thing that powers, identifies and reads instruments | None inside FlynnOS. TRON is FlynnOS's only writer, for its own ledger only | Independent: each is the single writer of its own world | Sawbones project document; D-019 item 30 |
| T.R.I.A.G.E. | The S.A.W.'s MCP server (v0: stdio, simulated bench, read tools only) | FlynnOS's MCP surface (planned for stage 7, after App Safety) | Independent: two servers, one client may use both | `crates/sawbones-mcp`; D-022 |
| C.H.A.R.T. | The planned equipment knowledge store (not built; #138 open) | The one knowledge store, a core module (SECTOR), planned for stage 8 | **Replaced by**, on FlynnOS's side: one store, Sawbones joins later as a module or reaches it through MCP tools (D-021). Sawbones has not decided this yet | D-021; ROADMAP P0.5 |
| N.E.R.V.E. | The module protocol between the brain and its built modules | None | Independent | Sawbones DECISIONS, 26 November |
| S.C.R.U.B. | The taint latch: outside bytes stop commands until a person re-arms | The "outside" stamp: outside data can never make an agent act (rule P5, App Safety idea AS-1) | Same idea, different mechanism | Sawbones DECISIONS, 26 November; FlynnOS rules P5 |
| Interlock | The physical-safety layer, on its own microcontroller | Named by FlynnOS as the physical-safety layer it may use later | Same thing, owned by Sawbones | Sawbones project document; D-003 |
| Readings and observations | `Observation` (no tier, built by readers) and `Reading` (tier stamped by the host only) | Entries in a separate, thinnable lane for noisy readings; the forever log keeps only segment hashes | Feeds | `crates/sawbones-reading`; D-070 |
| Trust tiers (5) | Measured, operator-attested, documented, agent-inferred, unverified | Provenance labels (5), stamped by the kernel, lowest wins | Mapped, not the same (section 4a) | `Trust` in `reading.rs`; D-068, D-090 |
| Hazard classes (0 to 4) | Observe, touch-safe, bounded, hazardous, not offered | Action classes for agent actions (App Safety idea AS-2) | Parallel. FlynnOS's side is parked, not decided | Sawbones project document; FlynnOS App Safety is parked |
| Plugins | Sandboxed Wasm plugins under a host in the S.A.W. | Plugins (ISOs): signed cartridges, own plugins built native in CI, an interpreter for network, private-read or outside-author plugins | Independent: same principle, different runtime | ROADMAP P0.3; D-028, D-030, D-082 |
| Bench MVP instruments | XDM1241 meter, KM003C power meter, sysfs sensors, serial taps | None | Feed through the S.A.W. | [bench-mvp-parts.md](bench-mvp-parts.md) |
| PiKVM field module | A whole PiKVM V4 Mini in the pack: screen read, and actions behind approvals | A planned PiKVM connector (LIGHT CYCLE, stage 10), with physical actions behind App Safety | Overlapping, independent: two plans for the same kind of device | Sawbones DECISIONS, 2 December; D-022 |

## 3. Where the S.A.W. plugs in

Three paths, all **proposals**. None needs FlynnOS work now.

| Path | How it works | Why |
| --- | --- | --- |
| A. Connector | A FlynnOS LIGHT CYCLE process on ARCADE pulls the S.A.W.'s exported observations over the home network and hands them to TRON as noisy-lane entries. | Connectors are separate processes that only hand things over (D-028). The S.A.W. never writes FlynnOS storage. |
| B. MCP | Claude talks to T.R.I.A.G.E. for live bench work and to FlynnOS's MCP surface for tickets and knowledge. Neither server calls the other. | Keeps the two write paths apart. FlynnOS's MCP surface reads through its read-only query API (BEAM) and writes only through TRON. |
| C. Offline outbox | Away from home, the S.A.W. keeps every export entry in its own append-only outbox. Back home, path A collects the outbox; replays are harmless because each entry carries an idempotency key. | FlynnOS devices already queue commands this way and ARCADE accepts or rejects each one (D-019 item 30). |

What exists on each side, by FlynnOS stage (stages from D-022; stages 7 to 12 are still fluid there):

| When | FlynnOS side | S.A.W. side | What the S.A.W. can do |
| --- | --- | --- | --- |
| Now (FlynnOS stage 1, the Build Gate, nearly complete) | Gate tooling only. No kernel, no ledger, no connectors, no MCP surface. | Reading and instrument contracts; T.R.I.A.G.E. v0 on a simulated bench; readers being written; no store, no outbox, no export. | Work alone. Write the export envelope (section 5) to a local outbox, so the data is in the right shape before anyone can take it. |
| FlynnOS stages 3 to 5 (ledger, rules, home box) | The ledger format and ARCADE exist. | Same. | Nothing new. The export format can be tested against FlynnOS's public twin approach on free arm64 runners, since both boxes are CM4-class aarch64. |
| App Safety (a hard stop before stage 7) | Decides action classes, approvals at runtime, node authentication. | Interlock and hazard classes exist in design. | Sections 4g and 4h get their real answers here. |
| Stage 7 (tickets, MCP surface, Mac outbox) | MCP surface, RUNNER outbox. | T.R.I.A.G.E. on the real bench. | Path B: Claude uses both. Bench work can be tracked as FlynnOS tickets. |
| Stage 8 (knowledge store) | The one store. | C.H.A.R.T. decision due (#138). | Equipment facts go into FlynnOS's store, if the owner agrees (question 2). |
| Stage 10 (connectors) | LIGHT CYCLES. | Export outbox. | Path A: observations arrive at ARCADE. |
| Stage 11 (field link) | ESP32 and LoRa outbox transport. | Remote mode over LoRa is a S.A.W. idea too. | Path C over radio. One radio protocol, not two, is a **proposal** for that time. |
| Stage 12 (expand) | "Sawbones via MCP" and module levels are listed there. | | Whatever is decided then. |

## 4. The seams

### a. Trust labels

| | |
| --- | --- |
| FlynnOS decided | The kernel stamps a label on every ledger fact from who is calling, never from what the caller claims. Order, lowest first: outside (web, sensors, device readings), AI guess, researched, from a document, confirmed by the owner (signed card only). Anything derived takes the lowest label of its inputs (D-068, D-090). Device readings are outside data (D-090). |
| Sawbones does today | The host stamps one of five tiers. An instrument-measured value is the **highest** tier, above the owner's word. Only measured or operator-attested facts can justify a write to hardware (project document). A lone instrument stays unverified; two agreeing instruments earn measured (`corroborate`). |
| The gap | The two scales run in different directions at the top. A Sawbones "measured" value lands on FlynnOS's **lowest** label. Owner-attested in Sawbones is not a signed FlynnOS card. |
| Proposal | Every S.A.W. entry arrives at FlynnOS label **outside**, whatever its tier. The Sawbones tier travels beside it as an information-only field (`tier` in section 5), which FlynnOS may show and may filter on but never uses to raise a label. Nothing is lost, and no Sawbones tier can raise a FlynnOS label. The table shows each tier. |

| Sawbones tier | FlynnOS label on arrival | What would raise it in FlynnOS | Kept as |
| --- | --- | --- | --- |
| Measured | outside | Nothing automatic. Only the owner's signed card can make a fact "confirmed" | `tier = 4` |
| Operator-attested | outside | The owner re-confirms it in FlynnOS with a signed card | `tier = 3` |
| Documented | outside | A FlynnOS document import, with the document's hash | `tier = 2` |
| Agent-inferred | outside | Nothing: the S.A.W. sends observations, not agent conclusions | `tier = 1` |
| Unverified | outside | Nothing | `tier = 0` |

Inside the S.A.W. nothing changes: its own tier still decides what may justify an action on the bench (Interlock, later).

### b. Who writes

| | |
| --- | --- |
| FlynnOS decided | One writer: ARCADE's kernel alone appends to the ledger. Devices and connectors send; they never write (D-019 item 30, D-028). |
| Sawbones does today | C.O.R.T.E.X. is the single writer for the bench. Readers return observations; only host code builds a `Reading`. |
| The gap | None in principle. The two single writers must stay separate. |
| Proposal | The S.A.W. only **sends** (its outbox). It never opens, writes or holds credentials for FlynnOS storage. FlynnOS decides what to accept, and a refusal is a normal answer the S.A.W. logs, not an error to retry forever. |

### c. One knowledge store

| | |
| --- | --- |
| FlynnOS decided | One knowledge store. Sawbones joins it later as a module or uses it through MCP tools, with no second store (D-021). It is planned for stage 8. |
| Sawbones does today | C.H.A.R.T. is designed as its own per-node hash chain plus a file folder, with an MCP tool set (project document). It is not built. Whether it starts as a bare chain is open (#138). |
| The gap | Two designs for the same job. If both get built, the owner's equipment knowledge splits in two. |
| Proposal | The bench MVP builds **no** knowledge store. It keeps only (1) the outbox of export entries and (2) the raw local capture files it needs to debug its readers, both on the bench. Manuals, register maps, quirks, case files and attested facts wait for the owner's answer on question 2. If he says yes, C.H.A.R.T.'s good ideas (decimal strings, chain-position order, re-checkable facts, contested values) are offered to FlynnOS's store design as input, not built twice. |

### d. Record size and the noisy-readings lane

| | |
| --- | --- |
| FlynnOS decided | Every record is as small as it can be while still doing its job (R8, D-021). Sensor readings go to a separate lane that can be thinned; the forever log keeps only each closed segment's hash (D-070). |
| Sawbones does today | `Reading::canonical_json` carries the full provenance: endpoint, topic and up to 256 bytes of raw payload. A typical reading is several hundred bytes. |
| The gap | Too big, and it carries operator configuration and outside text that FlynnOS has no use for. |
| Proposal | The export envelope (section 5) is about 85 bytes for a typical reading and at most 263. The full `Reading` stays on the bench. Polling rate matters more than size: ten channels once a second is about 70 MB a day even at 85 bytes. So the exporter sends on change, plus a heartbeat entry at a set interval. The exact rule is a **proposal** for the exporter's design. |

### e. Time

| | |
| --- | --- |
| FlynnOS decided | The kernel never reads a clock. The caller passes a time and says where it came from. Record time never goes backwards: if a new time is earlier, the kernel uses the last time and flags it. The sequence number, not the time, is the order (D-013, D-071). |
| Sawbones does today | Time is injected through the `Clock` trait. Times are nanoseconds since 1970 (`UtcNanos`). Each observation says how far its time can be trusted (`TimestampQuality`). C.H.A.R.T.'s rule is "order by chain position, not by clock". The CM4 carrier has a real-time clock; the bench has no GNSS. |
| The gap | A `Clock` does not say what it is (RTC, network time, GNSS). Nothing stops an exported time going backwards when the clock is stepped. |
| Proposal | Add a stated time source to the `Clock` trait, as a method with a default of "unknown", so existing readers do not break. The exporter keeps its own per-node sequence as the order, never lowers the exported receive time below the last one, and sets a flag when it had to hold it. FlynnOS's own clamp still applies on arrival. |

### f. Untrusted text

| | |
| --- | --- |
| FlynnOS decided | Outside data is data, never instructions; it is stamped "outside" and cannot make an agent act (rule P5; App Safety ideas AS-1 and AS-15). Its public privacy gate never prints a matched value. |
| Sawbones does today | Outside text is kept only as `WorldText`, bounded and fenced when shown. Nothing may call `as_untrusted_str()` outside an allow-list. Outside text never goes into error strings, logs or panics. S.C.R.U.B. trips when outside text reaches the agent. |
| The gap | If raw device text crossed into FlynnOS, it would become a new path for instructions hidden in device replies. |
| Proposal | The export envelope carries **no** `WorldText` at all, so no free text crosses. It carries only fields the S.A.W. parsed and checked: identifiers from the `[A-Za-z0-9_./-]` set, decimal text, a unit symbol (checked against the unit rule in section 5) and fixed codes. Even these still arrive as outside data in FlynnOS. A test in `sawbones-redteam` keeps the exporter off the `as_untrusted_str()` allow-list. |

### g. Approvals and physical actions

| | |
| --- | --- |
| FlynnOS decided | One approval format for every kind of yes (D-067). Runtime approvals for actions belong to App Safety, which is parked and is a hard stop before stage 7 (D-022). The approval format uses P-256 keys. FlynnOS agents may keep interfaces compatible with the S.A.W., and build nothing S.A.W.-specific for now (D-073). |
| Sawbones does today | Hazard classes 0 to 4. Interlock enforces physical effects on its own chip. Approvals use Ed25519 keys (`sawbones-approvals`). The bench MVP switches nothing on the thing under test; on 2 December the owner added approval for serial sending only (each exact message, by fingerprint). Apart from that it has no approvals. Its PiKVM field module plan lists typing, clicks, power and virtual drives as "with approval". |
| The gap | Two approval systems with different keys and formats. And the bench MVP's PiKVM lines need approvals that do not exist on the bench MVP. (The serial-sending approval of 2 December is one narrow case and is not built yet.) |
| Proposal | (1) The bench MVP uses the PiKVM to read the screen only; no keyboard, mouse, power or drive action until an approval path exists (question 4). (2) The S.A.W.'s hazard classes stay Sawbones' own; how they map to FlynnOS action classes waits for App Safety. (3) FlynnOS never drives a S.A.W. action through readings: a FlynnOS label-outside fact cannot justify a bench action, and the Interlock never trusts FlynnOS. (4) If the two approval systems ever meet, the S.A.W. adds P-256 verification rather than FlynnOS adding Ed25519, because FlynnOS has settled on one hash and one key type for everything (D-072, D-067). |

### h. Identity, idempotency and replay

| | |
| --- | --- |
| FlynnOS decided | Each device outbox entry carries an idempotency key made on the device and the version it was based on. On reconnect ARCADE judges each entry in order against its state at that moment, and accepts or refuses with a reason (D-019 item 30). Node authentication and replay protection belong to App Safety. |
| Sawbones does today | `source_id` is `<instrument_id>/<channel>`. `Identity` holds the device's model, serial and firmware as `WorldText`. There is no node id, no sequence and no key. |
| The gap | Without a node id and a sequence, a replayed outbox cannot be de-duplicated, and a gap cannot be seen. Device serials are private and must not become the identity. |
| Proposal | A random 16-byte node id made on first start and kept on the bench, never taken from a hardware serial. A per-node sequence that is gap-free and never reused. The idempotency key is the SHA-256 of a tag, the node id and the sequence (section 5), so replaying the same outbox gives the same keys. A receiver that sees a known key with different content refuses it and raises an alarm. Signing entries waits for App Safety. |

### i. Privacy

| | |
| --- | --- |
| FlynnOS decided | The public repos hold code and tests only. A public privacy gate scans every push (VINs, card numbers, coordinates, phone numbers, emails, public IP addresses, image location data, known key formats, plus a private identifier list that never leaves the owner's machine). Fixtures are synthetic but shaped like real data (R1, P14, D-093). Public requirement text names no amounts, places, makes or people (D-076). |
| Sawbones does today | A written rule: nothing private in the repo, fixtures synthetic and labelled so. No privacy scanner runs in Sawbones CI. Sawbones docs name makes and prices freely, which is fine for Sawbones. |
| The gap | Arrival day (8 to 12 December) brings real captures: `*IDN?` replies with serial numbers, hwmon paths, network names. Only a written rule stands between those and a public commit. |
| Proposal | (1) Every fixture uses obviously fake serials and endpoints, and says "synthetic" in a comment. (2) Raw captures stay on the bench and never enter the repo; a reader test is built from a hand-written synthetic copy. (3) The export envelope carries no serial, endpoint, topic or raw payload. (4) Sawbones runs FlynnOS's public privacy gate in its own CI (question 5). That touches `.github/`, a protected path, so it needs the `guards-change` label. The public FlynnOS repo has no licence file at commit 68fa22f, so reuse needs the owner's say-so or a licence there. (5) Sawbones text that may one day become FlynnOS requirement text gets scrubbed of makes and places first (D-076). |

### j. Toolchain and supply chain

| Item | FlynnOS (public `software` repo, commit 68fa22f) | Sawbones (`ab80361`) | Matters? |
| --- | --- | --- | --- |
| Rust toolchain | 1.97.0 | 1.97.0 | Same |
| Edition | 2024, `rust-version = 1.97` | 2021 | No for a dependency (editions mix per crate). Yes for copying code across |
| Dependency licences | cargo-deny, permissive list | cargo-deny, the same list plus Apache-2.0 with the LLVM exception (Wasmtime) | Small |
| Audits | cargo-vet required on dependency changes (RECTIFIER, D-021) | No cargo-vet. A typosquat check and a build-code allow-list instead | Yes, for any shared crate |
| Build scripts and proc macros | Any new or changed one needs a signed owner card (D-061, D-101); the kernel has none at all | Allowed by name through `deny.toml` and `ci/build-code-allowlist.txt` | Yes: a shared crate with `serde` derive needs a card on FlynnOS's side |
| Git dependencies | Denied | Denied | Neither can depend on the other by git |
| Action pinning | Full SHA with a version comment | Full SHA with a version comment | Same |
| Hashes and keys | SHA-256 everywhere (D-072); P-256 approvals | SHA-256 in places; BLAKE3 and Ed25519 in the C.H.A.R.T. design; Ed25519 approvals | Yes, for anything that crosses |
| Licence | No licence file found | Apache-2.0 | Code can flow from Sawbones to FlynnOS today, not the other way |

**Shared crates: not now (proposal).** D-073 rules out S.A.W.-specific work in FlynnOS's repos, both sides deny git dependencies, neither publishes to crates.io, and FlynnOS would have to audit and approve the crate. The shared thing is the **specification plus golden test vectors** (section 5): the S.A.W. ships them, and FlynnOS can write its own decoder against the same bytes when it is ready. If a shared crate is wanted later, it should have no dependencies and no build script, use only SHA-256, and be published under Apache-2.0.

### k. Naming

| Word | In Sawbones | In FlynnOS | Proposal |
| --- | --- | --- | --- |
| MCP | The protocol | Alone, in capitals, it means Claude, the lead agent; the protocol is "MCP surface" | In this repo MCP keeps meaning the protocol. Say "FlynnOS's MCP surface" for theirs |
| Module | A built hardware instrument (the module standard) | A core module (SECTOR); "module levels" | Say "hardware module" in shared text |
| Plugin | A Wasm plugin in the S.A.W. | A plugin cartridge (ISO) | Say "S.A.W. plugin" or "FlynnOS plugin" |
| Envelope | `sawbones-mcp`'s tool result builder | FlynnOS's ledger record and approval formats | Call ours the "export envelope" |
| Recognizer | IsoKron's parser idea, planned for C.H.A.R.T. | FlynnOS's disagreement-hunting robot | Avoid the bare word in shared text |
| Runner | A GitHub Actions runner | RUNNER, the offline outbox | Say "outbox" for the outbox |
| LoRa | The radio | The radio (and LORA, an unrelated FlynnOS tool) | Write the radio as "LoRa" |
| Trust tier / label | Five tiers | Five labels | "Tier" for Sawbones, "label" for FlynnOS, never mixed |

The S.A.W.'s body-themed names and FlynnOS's TRON-themed names stay as they are. What FlynnOS calls its S.A.W. connector is FlynnOS's choice.

## 5. The export envelope `saw-obs/1` (proposal)

One entry is one observation, as the S.A.W.'s host stamped it. It is built only by host code, from a `Reading`.

**Encoding.** Binary, fields in this exact order, integers big-endian and fixed width, no floats, no padding, no trailing bytes. A string field is one length byte then that many bytes: ASCII for `src`, `qty` and `val`, UTF-8 for `unit`. There is exactly one valid encoding of any entry: a decoder re-encodes what it read and refuses the entry if the bytes differ.

| # | Field | Type | Bytes | Meaning |
| --- | --- | --- | --- | --- |
| 1 | `v` | u8 | 1 | Format version, 1 for this table |
| 2 | `node` | 16 bytes | 16 | Random node id made on first start. Never a hardware serial |
| 3 | `seq` | u64 | 8 | Per-node sequence: gap-free, never reused. This is the order |
| 4 | `t_rx` | i64 | 8 | When the host received the value, nanoseconds since 1970 UTC. Never lower than the previous entry's |
| 5 | `t_dev` | i64 | 8 | The source's own timestamp in nanoseconds, or the minimum i64 for "none" |
| 6 | `tq` | u8 | 1 | Time quality: 0 host receive, 1 retained replay, 2 source clock |
| 7 | `t_unc_ms` | u32 | 4 | Stated time uncertainty in milliseconds; the maximum u32 for "unknown" |
| 8 | `tsrc` | u8 | 1 | The host clock's stated source: 0 unknown, 1 real-time clock, 2 network time, 3 GNSS. Codes chosen to line up with FlynnOS's stated time sources (D-071) |
| 9 | `flags` | u8 | 1 | Bit 0: `t_rx` was held at the previous value because the clock went back. Other bits must be 0 |
| 10 | `tier` | u8 | 1 | Sawbones tier, information only: 0 unverified, 1 agent-inferred, 2 documented, 3 operator-attested, 4 measured |
| 11 | `ub` | u8 | 1 | Unit basis: 0 unknown, 1 inferred from the name, 2 declared by the source |
| 12 | `tr` | u8 | 1 | Transport: 0 MQTT, 1 serial, 2 sysfs, 3 Bluetooth Low Energy, 4 HTTP, 5 command |
| 13 | `src` | string, at most 64 | 1 + n | `source_id`, `<instrument_id>/<channel>` |
| 14 | `qty` | string, at most 64 | 1 + n | `quantity` |
| 15 | `val` | string, at most 64 | 1 + n | The value as exact decimal text (`DecimalValue`) |
| 16 | `unit` | string, at most 16 bytes | 1 + n | Unit symbol, UTF-8, following `sawbones_reading::Unit`'s own rule (below); length 0 means "not known" |

**Sizes.** The fixed part is 51 bytes. The largest entry is 263 bytes (the unit cap is 16 bytes, not 16 characters). A typical meter reading (`xdm1241/primary`, `volt_dc`, `3.3012`, `V`) is 84 bytes: 51 fixed, plus 16, 8, 7 and 2 for the four strings. The golden vectors are the authority for exact sizes; see them if this line and a vector ever disagree.

**The `unit` field and the `tier` byte.**
- `unit` follows `sawbones_reading::Unit`'s own rule: 1 to 16 bytes of UTF-8 with no whitespace, control characters or angle brackets (zero length means "not known"). It is not the ASCII identifier set, because the project's units include the degree sign and the ohm sign (`°C`, `Ω`). `src`, `qty` and `val` stay ASCII from the identifier set (`val` is decimal text).
- `tier` is an explicit map (0 unverified, 1 agent-inferred, 2 documented, 3 operator-attested, 4 measured), not a cast of the `Trust` enum, which is declared highest first (`Measured` is the first variant).

**Keys and digests.** Each hash input starts with a tag, the way FlynnOS's do (D-072), and every hash is SHA-256.
- Idempotency key: SHA-256 of `saw/obs-key/1`, then `node`, then `seq`. It is not stored in the entry; anyone can recompute it.
- Entry digest: SHA-256 of `saw/obs/1`, then the entry bytes. Same key with a different digest means refuse and alarm.

**Outbox file (proposal).** A file of entries, each preceded by a two-byte length. When a file is closed, the S.A.W. writes the SHA-256 of `saw/seg/1` and the whole file beside it, so a receiver can check a segment arrived whole. Signing the segment waits for App Safety.

**Versioning.** A decoder refuses any `v` it does not know, any unknown code, any set reserved flag bit, any `src`, `qty` or `val` outside the identifier character set, any `unit` that breaks the unit rule above, any string over its cap, and any trailing byte. A change to any field is a new `v`. Old entries are converted on read, never rewritten.

**Left out on purpose.**

| Left out | Why |
| --- | --- |
| Raw payload, topic, endpoint (`broker`) | Outside text and operator configuration. They stay in the full `Reading` on the bench |
| Device identity text (model, serial, firmware) | Serial numbers are private; identity is outside text |
| Any `WorldText` | No free text crosses (section 4f). A raw-bytes digest would need readers to hash bytes at parse time; that can come later as a new field |
| A FlynnOS label | FlynnOS stamps its own (D-068) |
| Signatures and node authentication | App Safety decides those |
| Health counters, corroboration details, statistics | Later, as their own small kinds, if wanted |
| A FlynnOS kind number | Adding a kind is FlynnOS's data-layout change, behind the owner's card (D-008) |

**Golden vectors.** The S.A.W. publishes a handful of synthetic entries with their exact bytes, keys and digests in the repo. Those bytes are the contract.

## 6. Ranked code changes in `sawbones-labs`

| Rank | What | Where | Why | Risk | Owner decision first? |
| --- | --- | --- | --- | --- | --- |
| 1 | **Done** (2 December: `Clock::source`, default `Unknown`). Add a stated time source to `Clock`, as a method with a default of "unknown" | `crates/sawbones-instrument/src/clock.rs` | Seam 4e; every reader being written now uses this trait | Low: a default method breaks no reader | No |
| 2 | Export envelope encoder and decoder with golden vectors and hostile-input tests; no `WorldText` field, no new dependency (`sha2` is already in the tree) | New crate `crates/sawbones-export` (PROVISIONAL) | Section 5; seams 4a, 4d, 4f, 4h | Low: new crate, two-way door | No longer: question 3 was answered yes on 2 December |
| 3 | Node id (random, first start) and per-node sequence, kept in local state | Bench host, `crates/sawbones-mvp-host` | Seam 4h | Low | No |
| 4 | Append-only outbox writer with segment hashes and the monotonic time hold | Bench host (`crates/sawbones-mvp-host`) | Seams 4b, 4e; path C | Medium: file handling on a power-cut bench | No |
| 5 | Fixture rule in practice: synthetic serials and endpoints, marked "synthetic", in every reader test; no raw capture committed | Each reader crate's tests | Seam 4i; arrival day is 8 to 12 December | Low | No |
| 6 | A `sawbones-redteam` test that the exporter is not on the `as_untrusted_str()` allow-list and that the export type holds no `WorldText` | `crates/sawbones-redteam` | Seam 4f | Low | No |
| 7 | Mark the PiKVM action lines "not on the bench MVP" and keep the screen-read line only | [bench-mvp-capabilities.md](bench-mvp-capabilities.md), [bench-mvp-parts.md](bench-mvp-parts.md) | Seam 4g: no approval path exists | Low | Yes (question 4) |
| 8 | Mark the 25 November brain row and the "bench Yellow" store row as superseded by the 2 December allocation; record the outcome of this document's questions | [DECISIONS.md](DECISIONS.md), [project-document.md](project-document.md) | Section 7, item 4 | Low | Yes, for the content |
| 9 | Park C.H.A.R.T. work (#138) for the bench MVP | ROADMAP P0.5 | Seam 4c | Medium: changes the P0.5 plan | Yes (question 2) |
| 10 | Run FlynnOS's public privacy gate in Sawbones CI | `.github/workflows/` (protected: `guards-change` label and the clean-room reviewer) | Seam 4i | Medium: new CI step; licence needed | Yes (question 5) |

Not proposed: moving Sawbones to the 2024 edition, adding cargo-vet, or switching C.H.A.R.T.'s planned Ed25519 or BLAKE3. None is needed for the bench MVP, and each is better decided once a shared crate or a shared store is actually wanted.

## 7. Conflicts to point out

Stated neutrally. Each is an earlier decision that today's direction touches.

1. **D-073 and "seamless".** FlynnOS keeps S.A.W. work out of its repos for now, and designing for compatibility is allowed. Everything above respects that. But FlynnOS can only *accept* S.A.W. data once it builds a connector, a noisy-lane source class and a new record kind, and each of those is FlynnOS work behind the owner's card (D-008) and after App Safety (D-022). So "seamless" is reachable on the S.A.W. side now, and on FlynnOS's side only when D-073 is revisited.
2. **FlynnOS records Sawbones as on hold (D-007, D-021).** That predates the bench MVP order of 2 December. FlynnOS's notes about Sawbones may be stale on that point.
3. **One knowledge store.** FlynnOS decided one store with Sawbones joining it (D-021). Sawbones' design still has C.H.A.R.T. as its own per-node store, and #138 is open. The two cannot both stand as written.
4. **Which compute module goes where.** Sawbones' 2 December record: the spare Yellow keeps its own CM4 as the FlynnOS brain; one spare PiKVM V4 Mini gives its CM4 to the S.A.W. brain; the other stays whole as the PiKVM field module. FlynnOS's stage 5 hardware item puts a CM4 into the Yellow, and its design describes the source of that CM4 differently. Sawbones' own 25 November row (the Yellow to the fixed bench) and the project document's "bench Yellow" store line also still read as current. The owner may want to confirm one allocation for both projects.
5. **Brain choice for P1.** The bench MVP runs on a CM4 with 2 GB; P1.1 still names a Pi 5 and decides between them. ARCADE is also a CM4 with 2 GB. No conflict yet, but a shared aarch64 target is a reason to note when P1.1 is decided.
6. **What "measured" is worth.** In Sawbones, measured is the top tier and can justify a hardware write. In FlynnOS, a device reading is the lowest label and outside data can never make an agent act (D-090, rule P5). Both hold as long as FlynnOS never drives bench actions from S.A.W. readings.
7. **PiKVM actions "with approval" on a bench with no approvals.** The bench MVP has no approvals apart from the narrow serial-sending one of 2 December (Sawbones DECISIONS), but its capability list offers PiKVM typing, power and drives "with approval". FlynnOS also plans a PiKVM connector whose physical actions wait for App Safety.
8. **Keys and hashes.** FlynnOS uses SHA-256 everywhere and P-256 for approvals (D-072, D-067). Sawbones uses Ed25519 for approvals and plans Ed25519 and BLAKE3 for C.H.A.R.T. Nothing breaks today; it matters the day an approval or a chain crosses.
9. **Two radio plans.** FlynnOS's field link (stage 11) and the S.A.W.'s remote mode both plan ESP32-class boards over LoRa.

## 8. Questions for the owner

At most five, each a yes or no.

1. **Should every S.A.W. reading enter FlynnOS on its lowest shelf ("outside"), with the S.A.W.'s own tier kept beside it as a note FlynnOS reads but never trusts?** Recommendation: **yes.** It matches D-090 and loses nothing.
2. **Should the bench MVP skip building C.H.A.R.T., so FlynnOS's one knowledge store holds equipment facts later?** Recommendation: **yes.** One store, as D-021 says; the bench keeps only its own outbox and debug captures until then.
3. **Should the S.A.W. write its readings in the small export format from section 5 now, kept on the bench until FlynnOS can collect them?** **Answered YES by the owner, 2 December 2026.** Recommendation was: **yes.** The data is in the right shape from day one, and the format is cheap to change before anyone else reads it.
4. **On the bench MVP, should the PiKVM only watch the screen, with no typing, clicking, power or virtual drives until an approval path exists?** Recommendation: **yes.** The bench MVP has no approvals, and those are actions on a real computer.
5. **Should Sawbones run FlynnOS's public privacy checker in its own CI (it needs your OK to reuse it, since that repo has no licence file yet)?** Recommendation: **yes.** Real device captures arrive next week, and today only a written rule keeps serial numbers out of the public repo.
