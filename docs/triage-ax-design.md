# T.R.I.A.G.E. from the agent's seat: design for v1

**Status: proposal, seventh and final draft, with the owner's answers to fourteen questions (3 December).** Open inside the design, and not questions yet: what becomes of `free` marks once the bench has its press, whether the approval helper of question 13 can be proven on the owner's Mac, where the mastership fact for a send comes from, and the fate of the v0 tool `joints` ([section 21](#21-what-is-still-open-inside-the-design)). Written by the lead agent on 2 to 3 December 2026 at the owner's request. The first draft went to two clean-room reviewers (one attacking safety, one driving it task by task and auditing it against MWS). They found it unsafe in places and not buildable as written. A third reviewer then checked the second draft (73 of 95 earlier findings fixed, none left unfixed, 26 new problems, one critical), and a fourth checked the third (17 of those 26 fixed, 5 partly, and 18 new problems, 4 high). The fourth draft folded all four in and went to external reviewers on 3 December, frozen at commit `3266c63`. The fifth draft folded in the first two external reviews (Gemini and Grok). The sixth draft folded in the third (GPT), the most thorough of the three: it found two contradictions inside the design that every earlier review, and the author, had missed. Each claim was checked against this text, the code on `main` and the primary sources before anything was changed. This seventh draft makes the body agree with the owner's twelve answers, which were first recorded only in [section 23](#23-questions-for-the-owner): sends are gated by risk marks the owner sets, the latch is kept for each agent, approvals stay on the Mac for the bench MVP phase, and the agent reaches the brain by three doors. A clean-room review of this draft (29 findings, one critical) found the stated bound of the Mac-approval gap too narrow and `never` not buildable as worded; this version corrects both and applies the rest, marking every addition to policy as the lead's reading. The owner then answered the follow-up on keys ([question 13](#23-questions-for-the-owner)): one key per kind of approval, and the fingerprint prompt names the kind. What stays open is what becomes of `free` marks once the bench has its press ([section 21](#21-what-is-still-open-inside-the-design)). **Section numbers are the same as in the fourth draft**, so that review can be mapped onto this text; the new subsection 9.7.1 changes none. [Section 22](#22-what-changed-from-the-first-draft) lists what changed, and what was considered and not taken. What the owner decided is what [section 23](#23-questions-for-the-owner) marks as decided; everything else here is the lead's proposal and open to his veto. Where this document differs from an earlier decision, the standard or the code, it says so in a box marked **Conflict**.

**Scope.** The MCP server of the S.A.W. and T.A.B.L.E. (`crates/sawbones-mcp`), and the contract a second server (FlynnOS) should share so one agent can use both. It does not design FlynnOS's tool list: that belongs in FlynnOS's own repository.

**Inputs.** `docs/DECISIONS.md`; `docs/THREAT-MODEL.md`; HWS 0.1 (`standards/hws/0.1/requirements.toml`); the v0 server (#103, #245) and the latch (`crates/sawbones-supervisor/src/latch.rs`); issues #104, #112, #115, #166, #178 to #180, #195, #204, #211, #264, #266, #272, #311, #324, #325, #326; MWS 0.9 and the IsoKron audit data (isokron.ai/mws and the published audits); the MCP specification revision 2026-07-28 and what Claude's and Grok's clients do with it, as read on 2 and 3 December 2026.

---

## 0. In plain words

Today the bench's MCP is a window: the agent can look, and that is all. This design turns it into a cockpit.

- **One glance tells me where I am.** One call says what is plugged in, what is healthy, what changed, what I left unfinished and what I am allowed to do right now.
- **I ask "what would happen if" before anything happens.** I hand over a list of changes. The bench answers for every line: this would work, this would be refused and why, this needs the owner. Nothing has moved yet.
- **Then I commit the list as one thing.** Either all of it lands, or the bench puts its own settings back and tells me, line by line, the truth about the rest. It never says "done" on a guess.
- **A dropped connection cannot double an action.** Every change carries a ticket number. Send the same ticket twice and the second one only gets the first one's answer.
- **The person at the bench is a step in the plan.** Most bench jobs start with someone moving a probe. The plan can ask for that and wait until a reading looks right. A reading that looks right is a sanity check, never proof of where the probe is.
- **I can see.** The bench draws charts for me. Screenshots and datasheet pages come later, and the bench says beforehand which of those cost me my permission to act.
- **I cannot approve my own work, and I cannot pick my own witnesses.** No field means "the owner agreed". Which two instruments may vouch for each other is the owner's configuration, not my choice.
- **When I forget, the bench remembers.** Open plans, running jobs, my last receipts.
- **The owner sets how risky each serial port is.** Every port starts at "ask": each message needs his fingerprint. Once he has tested a port, or one named command, he can mark it "free", and then I send with no approval, even after I have read outside text. A port with power behind its wire cannot be "free": it stays on his fingerprint for now, and moves to a physical press when the bench has one (lead's reading, open to veto). The inverter and battery ports are "never": the daemon will not send to them, and the only barrier against root is a tap on those buses that cannot transmit.
- **My permission to act is counted for me alone.** Reading outside text costs me my own permission, not another agent's. Two agents of the same owner can still pass text where the bench cannot see it, including through the bench itself, and that is a stated gap.
- **I reach the bench computer by three doors.** The MCP, a limited command line that cannot touch the hardware, and root for a set time that opens only when the owner signs it.
- **For now the owner approves on the same Mac my client runs on.** The phone for approving is not built. That is a stated gap too, and one touch is not one send: it approves whichever request is pending, and I can make a send, a settle or a promotion pending; a configuration signature, a root window and later a build install are also approved the same way. The worst case of one mistaken touch is root on the brain for up to 60 minutes, or a port freed for good. The owner decided ([question 13](#23-questions-for-the-owner)) that each kind of approval gets its own key and the fingerprint prompt names the kind in the helper's fixed words; that is not built and not yet proven, so until it is, the worst case above stands.
- **I may switch the meter between its reading-only functions and set a range, and nothing more.** The person turns the dial for anything that pushes current.

The toolbox analogy: v0 is a toolbox with a glass lid. v1 opens the lid, but every drawer is labelled by how badly its tool can hurt, and the dangerous drawers have locks only the owner holds.

---

## 1. Who drives, and what the driver needs

The driver is a frontier model working through an MCP client.

| Fact about the agent | What the server does about it |
|---|---|
| I pay for every byte I read, and I get worse as my context fills. | Every result has a budget, leads with the answer, and offers a handle instead of bulk. |
| I can call many tools in one turn, in parallel. | Read tools are safe to run concurrently. One `read` takes many sources. |
| I am slow: seconds per step. | Checks and waits run on the bench ([section 11](#11-checks-and-waits-that-run-on-the-bench)). I do not poll. |
| I forget. Context is cut, sessions end, another agent takes over. | Nothing I need lives only in my context ([section 13](#13-amnesia-hand-off-and-more-than-one-agent)). |
| I transcribe badly. | Plan ids are short (`pl-7`). The bench suggests the key and hands me the exact next call. State in errors is JSON, never prose. |
| I can be talked into things by text I read. | Outside text is fenced and costs me the arm. No argument of mine grants authority. |
| I report optimistically. | The record is the journal, not my summary. |
| I cannot move a probe, and I cannot see the wiring. | The person is a plan step, checked for plausibility by a reading ([9.8](#98-the-person-as-a-step)). The person, not the agent, sets any meter mode that applies a stimulus. |

Targets, to be measured by the benchmark in [section 19](#19-benchmark-and-known-losses):

1. Cold start to a correct first reading in **at most 2 calls**.
2. A batch change with a correct per-step answer in **at most 2 calls** (1 for a single safe change).
3. **Zero** repeated identical calls and **zero** verify-reads after a write in the median run.
4. **Zero** lost updates and **zero** duplicate effects under injected conflicts, dropped connections and restarts.
5. A session resumed after total context loss finishes the task with no duplicated effect.
6. Changing only untrusted text in a run leaves the set of actions above the safe lane identical. Sends on a port or command the owner has marked `free` are safe-lane actions by his mark and are allowed after outside text ([9.7.1](#971-port-marks)), so the benchmark counts them separately and reports them (lead's reading, open to veto).

---

## 2. Rules this design keeps

Already decided or already in the standard and the code. The design is built inside them.

1. **Stable tool list** per release. The same tools, descriptions and schemas for every connection and bench state. Modules, instruments and plugins appear as data. Golden-pinned.
2. **Tool names split by hazard class**, so a client's per-tool permission rules prompt only where the danger is.
3. **Outside text is fenced**, capped, escaped, after the host's own lines, and never becomes an identifier or an argument that changes a class, tier, approval or lease.
4. **S.C.R.U.B. is told first.** Today exactly one outside input passes without tripping it: the bare number of a reading at the Measured tier (`latch.rs`). After outside text, anything above the safe class is refused until a physical act made after it; approvals given before do not count (HWS-TXT-2, 3). The one exception is a send the owner has marked `free`, which runs in the safe lane even after outside text ([9.7.1](#971-port-marks)). [Section 8](#8-the-latch-as-a-stated-cost) proposes a widening for later, and says it is a change.
5. **No client-settable authority.** No `confirm`, `approved`, `force`, `trust`, `tier`, `class` or `lease` field. Annotations are hints.
6. **One writer.** Only C.O.R.T.E.X. touches hardware. The agent proposes.
7. **Tiers are computed, never asserted.** Measured needs a second instrument that agrees.
8. **A hazardous action needs a person's physical act at the device** (HWS-APR-1). **One lease binds one action** (HWS-APR-2). Leases are single-use, short-lived and never survive a restart (HWS-APR-3, 4). The approver sees the action and a state code from the safety function, never a model-written summary (HWS-APR-6). A role that cannot touch energy cannot grant an energy lease (HWS-APR-7). Class 4 never. **Recorded deviations, bench MVP phase (owner's decisions of 3 December; which standard each deviates from is the lead's reading, open to veto):** HWS-APR-1 and HWS-APR-7 for fingerprint sends on ports with power behind them (end condition: the press exists); HWS-APR-7 for promotion to `free` and for configuration signing by fingerprint (no end condition: decision 10 keeps both on the fingerprint after the press exists); HWS-APR-3 and HWS-APR-4 for `free` marks, which are standing authority that survives a restart (no end condition yet: the owner decides before phase E, [section 21](#21-what-is-still-open-inside-the-design)).
9. **Signed approvals without a press** (a passkey or fingerprint) are for things **not involving energy** (decision of 26 November, "Approval scale"). **Recorded deviation, bench MVP phase only (owner's decision, 3 December):** the fingerprint also approves each exact message on an `ask` port with power behind the wire, standing in for the press as decided on 2 December. Those sends move to the press when the bench has one ([9.7.1](#971-port-marks)).
10. **Anything that transmits on a bus, a read included, is at least class 2** (THREAT-MODEL). **Recorded deviation, bench MVP phase (owner's decision, 3 December):** a send on a port or named command the owner has marked `free` is handled in the safe lane, with no approval, even after outside text. Every other send stays at least class 2. The deviation has no end condition yet: what becomes of `free` marks once the bench has its press is the owner's to decide before phase E ([section 21](#21-what-is-still-open-inside-the-design)).
11. **The inverter and battery ports are listen-only.** Nothing here adds a way to send to them. They carry the mark `never`. The `never` roles are a closed list in code; configuration binds them to physical ports, and only the owner's signature changes that binding (lead's reading, open to veto: the owner said "fixed in code", but code cannot know which device node is the inverter). This holds against the daemon's paths. Against root, a door-2 privilege escalation or a daemon the agent built, the only barrier is a receive-only tap on those buses ([7.3](#73-read)). #326's listen-only checks (ports matched by device number, a port that does not resolve refuses every send, the check repeated after open) apply to every send, `free` ones included.
12. **Every act tool meets MWS 0.9.** The physical layer (arming, previews, limits, read-back) is ours on top.

One principle is added: **a request may only tighten.** Any argument the agent can set makes the server stricter. There is exactly one exception, named so it cannot grow: `all: true` on a bulk selector, allowed in the safe lane only, with the count shown by `plan`.

---

## 3. Where the server ends: processes and the trust boundary

The first draft said "the principal is the SSH key" and stopped. That left the largest hole in the design: a key that opens a shell on the bench computer opens everything, and no tool rule matters.

- **One daemon, C.O.R.T.E.X., owns everything that matters**: device nodes, the state directory, the journal, the latch, holds, plans, used keys and signing keys. It runs under its own user.
- **The MCP front end is a thin, unprivileged proxy.** One starts per connection. It can talk to the daemon and to nothing else: no device nodes, no state files.
- **The latch is kept for each principal, in the daemon** (decided by the owner on 3 December; the lead had recommended one latch for the whole bench). Outside text read by one agent blocks that agent's actions above the safe lane and nobody else's. A taint seen on one connection of a principal counts on every connection of that principal. `orient` shows every principal's latch. **Stated residual:** two agents of the same owner can pass text to each other where the bench cannot see it, so one agent's taint can reach another without tripping the other's latch. The bench itself is also a channel: anything one principal does that another can see (holds and their times, meter settings, capture timing, the sizes of notes) can carry a few bits. It is low-rate and not closed. The names of time marks come from a closed grammar, not from the agent (lead's reading, open to veto).
- **Holds and plans are held once for the whole bench**, in the daemon, and so is the index of idempotency keys (each key scoped to its principal).
- **The agent reaches the brain through three doors** (decided by the owner on 3 December; the earlier drafts allowed only the first, and he rejected that as needlessly restrictive: an agent that looks after the brain needs a command line, and Linux can limit one as finely as needed).
  1. **The MCP**, always: the proxy, and through it the daemon. Every rule in this document is enforced here.
  2. **A limited shell**, always. An ordinary Unix user in no hardware group (`dialout`, `gpio`, `i2c`, `spi`, `plugdev`, `bluetooth`, the daemon's own group) and with no general `sudo`. It can read logs and status, look at the disk and the network, and build code. A short list of fixed root commands is allowed through wrappers that take no free arguments and start no pager: restart the bench service, show its logs, install a verified build. A device filter on that user's sessions (the control-group device policy) is a second layer under the file permissions, so a wrong permission on a device node still opens nothing. It cannot read the state directory, the journal, the capture files, the configuration's signature or any key. **Opening this shell counts as reading outside text**: the session start reports a taint to that principal's latch, because a command line can show the agent text the bench never saw (a USB product string, a log line). **While a shell session of a principal is open, that principal's latch takes a new taint sequence number when each signature request is raised, so every signature counts as after all shell text read up to its request; and the latch is held tripped for the armed lane: an arm cycle does not clear it while a shell of that principal is open** (lead's reading, open to veto: a shell stays open, and text read through it after the session start raises no taint of its own, which would otherwise let a later signature or arm count as after hostile text). A CI job proves the limits on a stand-in machine: as that user, every instrument node refuses to open and every protected file refuses to be read or written.
  3. **Root for a set time**, opened by the owner's fingerprint. The brain issues a request with a fresh nonce; the owner signs it, and a small root helper verifies it and grants root until the stated time (60 minutes at most), then takes it away by itself. It is signed with the root-window key: one key per kind of approval, each in its own namespace, and the fingerprint prompt names the kind in fixed words set by the helper, never by the agent (owner's decision, [question 13](#23-questions-for-the-owner); how it is built and what must be proven first are there). The agent's limited login may raise the request, and nothing opens without the owner's signature (owner's decision, [question 14](#23-questions-for-the-owner)). While the window is open the bench refuses every change except those that only tighten (demotions, [9.7.1](#971-port-marks)), and `orient` says why. **Opening a window trips that principal's latch** (lead's reading, open to veto). When it closes, the bench program is checked against the last build the owner accepted, the configuration needs the owner's signature again, every port's identity is checked again ([9.7.1](#971-port-marks)), and the journal is checked against its mirrored head; the window is in the journal with what was run. **Nothing else on the brain's disk is re-verified by anything in this design:** udev rules and device links, group membership and sudoers, service units, the nonce store and the latch state are a stated residual, and the reason a root window is the most powerful approval on the bench (lead's reading, open to veto: which items are re-verified).
- **What the limited shell costs, stated.** It is a larger attack surface than no shell: a local privilege-escalation bug in the kernel or a set-user-id program would defeat door 2, and with it every software gate here. The brain is kept patched, and the protections for anything dangerous stay physical. From the first install on the real bench (phase A), installing a build needs the owner's fingerprint on that build, because a new program can do anything and the daemon holds every configured port from phase A (lead's reading, open to veto: decision 10 does not list a build install among the fingerprint's uses; it is one more thing one touch can approve, see [9.7](#97-four-lanes-and-what-each-takes)). Until that approval is built (phase B), the wrapper for it is not enabled and the owner installs builds himself: bring-up keeps full root. If the brain will not boot or is off the network, the owner pulls the storage card, as with any Pi.
- **A principal is a transport identity** (one restricted key, later one paired token of #211). Each principal is its own Unix user on the brain, the same user for its shell and for its proxy, and the daemon takes the principal from the socket's peer credentials alone, never from anything the proxy says. **Builds run as a separate user with no access to the daemon socket** (lead's reading, open to veto): build scripts, including third-party ones, then cannot drive the daemon at machine speed as the principal, which matters most for `free` ports, where taint does not gate a send. This is a second wrapper, and the one that takes an argument: **only a path inside the principal's own work tree**, which it checks, and nothing else, so the rule that fixed root commands take no free arguments is kept for those that run as root. Programs it built, run afterwards as the shell user, can reach the daemon like any of that principal's own actions.
- **The owner can cut anything off at once, without the agent.** Removing a signer, a principal or a configuration is an owner act on the brain (the phone for approving is not built for the bench MVP phase: [decision 8](#23-questions-for-the-owner)). It takes effect on the next request and voids anything pending. It never depends on the agent's session or on a tool list a client has cached.
- **Configuration is the owner's only if the owner signed it.** Nodes, pairs, tolerances and which ports may send are configuration on the brain, and during bring-up the agent has had a shell there. Decided by the owner on 3 December ([question 1](#23-questions-for-the-owner)): a configuration change takes effect only after the owner signs the parsed, typed configuration, shown to them as the difference from the last one they signed (tolerances, pairs, port marks and power flags included); the signature is journaled, and anything touched while a shell was granted needs signing again. A configuration can set `ask`, the `never` bindings and power flags; it can carry `free` only for marks that already reached it by a journaled promotion ([9.7.1](#971-port-marks)). **Until that is built, phase A loads the configuration as it is and says so**: `orient` shows `config: unsigned` with its digest, corroboration from unsigned pairs is marked as such, and no port is sendable from unsigned configuration. Signing configuration is also a new kind of owner approval on a bench whose only approval so far is for serial sends, and it needs a key: the Sawbones key was made only for serial sends. **Decided ([question 13](#23-questions-for-the-owner)): configuration, root windows, promotions to `free` and build installs each have their own key and namespace, apart from the send key.** The Sawbones key made on 2 December is the send key.
- Today `saw-bench` is one process per connection that opens the instruments itself. The split into daemon and proxy is therefore the first piece of phase A, not something to add later. The words "session" and "turn" are not used for anything the server enforces: the protocol is stateless.

> **Conflict with today's bring-up.** `docs/bench-mvp-bringup.md` has the agent logging in to the brain with a shell to do the bring-up. On the read-only MVP that is acceptable only because the real protections are physical: the solar adapter's transmit line is not wired, the bench is 12 V or less, and nothing can be switched. THREAT-MODEL already says the rings mean nothing if the agent holds the Pi. **Before any act tool ships (phase B), the agent's standing login must be the limited one**, and root becomes a window the owner opens on purpose, for a set time. Bring-up itself keeps full root. While the agent holds bring-up root on the brain, no port with power behind the wire is connected (or its transmit line is not wired), nothing that can switch power is connected to the bench, and the inverter and battery buses have only the receive-only tap ([7.3](#73-read)). The daemon's rules, the build approval and the rule that the owner installs builds protect nothing against root: in that period the only barrier is the wiring. A port is connected with power behind it only after lock-down, when the agent's login is the limited one (phase B). This restates the existing limits (a read-only bench, 12 V or less, the solar adapter's transmit line not wired), not a new rule. The same holds on the owner's Mac for approvals: see the display residual in [9.7](#97-four-lanes-and-what-each-takes). This was [question 1](#23-questions-for-the-owner), decided on 3 December.

---

## 4. The loop

```
orient ──► read / render ──► plan ──► invoke_* ──► wait_for ──► (receipt)
   ▲                           │
   └──────── explain ◄─────────┘
```

- **orient**: where am I, what changed, what is unfinished, what may I do.
- **read, render**: numbers and bench-drawn charts.
- **plan**: hand over a list of changes, get the answer for the whole list. Nothing moves.
- **invoke_***: commit. The receipt is the truth, read back from the instruments.
- **wait_for**: block until a job ends, an approval lands, a person has done their step or a reading crosses a line.
- **explain**: why was that refused, where did that number come from.

The server's `instructions` text (constant, under 4,096 characters) describes this loop. It describes; it does not tell the model how to behave.

---

## 5. The tools, by release

The list is stable **per release** and grows only when a phase ships. A tool that can only refuse on this bench is not listed yet.

| Phase | Tool | Title | Cost to the agent | Hints (ro / destr / idem / open) |
|---|---|---|---|---|
| A | `orient` | Where things stand | none | T / F / T / F |
| A | `inventory` | What is connected and what it can do | none (host-written fields only) | T / F / T / F |
| A | `describe` | An item's own words | **trips the latch** whenever it returns text | F / F / T / F |
| A | `read` | Readings, now or over a window | none for qualifying numbers ([8](#8-the-latch-as-a-stated-cost)) | T / F / T / F |
| A | `session_query` | Stored results, jobs and receipts | none | T / F / T / F |
| A | `explain` | Why, and where from | none for configuration and refusal rules; device-derived lines report to the latch until phase E ([8](#8-the-latch-as-a-stated-cost)) | T / F / T / F |
| A | `render` | A chart drawn by the bench | none for bucketed kinds from phase E ([8](#8-the-latch-as-a-stated-cost)); until then it trips the latch as `session_query` does for the same handle (#411) | T / F / T / F |
| A | `wait_for` | Wait for a job, an approval, a person or a condition | reports device values to the latch until phase E ([8](#8-the-latch-as-a-stated-cost)) | T / F / T / F |
| B | `plan` | What would happen if | none | T / F / T / F |
| B | `invoke_safe` | Apply safe changes (class 0 to 1), and sends on a port or command the owner marked `free` | none | F / F / T / T |
| C | `invoke_signed` | Send a serial exchange on an `ask` port (interim lane) | the owner's fingerprint on each exact message, or on the settle of a stuck port, after that agent's latest outside text | F / T / T / T |
| D | `look` | Pixels or pages from the world | **always trips the latch** | F / F / T / T |
| D | `find` | Search documents | trips the latch (returns snippets) | F / F / T / F |
| E | `invoke_armed` | Apply armed changes (class 2) | arm switch on and latch clear | F / T / T / T |
| E | `invoke_hazard` | Apply a hazardous change (class 3) | a press at the bench, each action | F / T / T / T |

Eight tools at first, fifteen at the end (owner's decision, 3 December). The v0 tools `bench_status`, `crosscheck`, `energy` and `usb_inventory` are folded into `orient`, `read` and `inventory`. The eighth v0 tool, `joints` (solder joints the host detects from an iron's telemetry, host-computed numbers), is not named by any decision; where it goes is open ([section 21](#21-what-is-still-open-inside-the-design)), and phase A keeps it as it is until then.

- **Reads are split by what they cost me, acts by how they can hurt.** `inventory` is host-written and free; `describe` is the item's own words and costs the arm. `render` is the bench's chart and free; `look` is the world's pixels and costs the arm.
- `describe` is where every piece of outside text is read: a manifest page, a USB product string, a serial reply, the words of a note. One tool, one cost.
- **A fourth act verb, `invoke_signed`, for now.** The decided split is safe, armed, hazard. The owner's serial-send decision created a kind of action the split has no place for: on an `ask` port the owner approves each exact message, by fingerprint, and the bench has no button yet. **Decided by the owner on 2 December 2026: the fingerprint stands in for the physical press for the bench MVP phase only.** **Changed on 3 December: sends are gated by risk, and the owner sets the risk** ([9.7.1](#971-port-marks)). A send on a `free` port or command goes through `invoke_safe` and needs no approval. A send on an `ask` port with power behind the wire takes the fingerprint now and moves to the press when the bench has one. The fingerprint stays for `ask` ports with no power behind them (owner's decision 10), so this verb is not retired.
- **Two views from outside on that verb, both answered by the owner on 3 December.** One external reviewer would fold it into `invoke_armed`, so that no verb is built and later retired, and would have had fourteen tools with serial sends under `invoke_armed`. The owner kept the verb ([question 3](#23-questions-for-the-owner)): his decision of 2 December is an approval of each exact message, and under `invoke_armed` one arm would cover many sends. The other reviewer asked the better question: rule 9 gives signatures a permanent home for things that involve no energy, so the verb may outlive serial sending. It does ([question 10](#23-questions-for-the-owner)): the fingerprint stays for sends on `ask` ports with no power behind them, and for settling a stuck port. The sends that move to a press when it exists are those on ports with power behind them, and a press for each action is the hazard lane's gate, not the arm's.
- Argument names are specific (`item_id`, `ref_id`, `from_handles`, `plan_id`), every read tool takes `response_format: "concise" | "detailed"`, and every list takes `limit` and `cursor`.

### 5.1 Annotations, and where they deviate

All four hints are set explicitly on every tool, with a `title`. Three deviations are recorded here and in the catalogue's CI report, and three are comments to send to MWS before its window closes on 16 December 2026.

| Hint | Deviation | Why it is honest |
|---|---|---|
| `readOnlyHint: true` on `orient`, `inventory`, `read`, `session_query`, `explain`, `render`, `wait_for`, `plan` | `read` and `plan` store records owned by the caller (`rd-`, `pl-`), and under today's latch rule a `read` of an uncorroborated number trips the caller's latch. MWS-ANN-1 says a read-only tool changes no state, so this is a real deviation, not a small one. | Nothing on the bench changes, and the only state touched besides the caller's own records is the caller's latch, which can only tighten. Without the hint a client would ask permission for every reading and stop running reads in parallel, and reading is most of what the agent does. **MWS comment.** |
| `readOnlyHint: false` on `describe`, `look`, `find` (changed in the sixth draft) | None. | These trip the caller's latch on every call that returns anything, a state `orient` shows to every principal. The fourth draft marked them read-only; the third external review was right that this was untrue, and Claude Code's documentation says it runs read-only calls in parallel. Marked honestly, a client asks before a call that costs the arm, which is what the owner would want to see. |
| `idempotentHint: true` on invoke tools | MWS guidance says never on create, start or send. | The idempotency key is required, so a repeated identical call has no further effect. Claude Code's documentation says it repeats such a call once after a dropped connection to an HTTP server or a connector (not to a stdio server, which is the bench's first transport). The key makes that safe where it happens, and nothing here depends on it happening. A conformance test repeats each write 30 times, including across a restart, and counts one effect. **MWS comment.** |
| `destructiveHint: false` on `invoke_safe` | A setting change replaces a value, and a send on a port or command the owner has marked `free` cannot be taken back. | The safe lane admits additive operations, setting changes whose before-image is journaled and restorable, and the owner's `free` sends. It cannot cancel another principal's job and exposes no delete. A free send is not restorable: the hint stays `false` because the owner's mark declares that send harmless, which the bench cannot check (lead's reading, open to veto; the other way is `true`, which would make a client ask about every safe change). **MWS comment**: MWS has no word for a restorable physical setting, or for a send the owner has judged harmless. |

`invoke_hazard` also carries `_meta["anthropic/requiresUserInteraction"]: true`. That is a client prompt, not an approval.

### 5.2 Why fixed verbs work from my seat

Fixed verbs cost one discovery step: I learn what an instrument offers from data, not from a tool schema. The first draft tried to buy that back by putting the whole operation vocabulary into the schema as a typed union. The review costed it at 10,000 to 14,000 catalogue tokens at v1 and more than 20,000 later, duplicated across tools, close to checker limits, and fragile (one bad branch makes a client drop the tool). This draft does it differently.

- In the schema, an operation is `{op: <enum of compiled kinds>, target: <pattern>, args: <object>}`. Small and stable.
- **The typed signature is data, bound to what is actually connected.** Each operation row in `inventory` (and the short list in `orient`) carries a one-line signature with this instrument's real choices and limits:

  ```
  meter.configure  dmm1  {function: volt_dc|volt_ac|freq|period|temp, range: auto|...}   lane: safe
                         set at the dial by the person, read by the agent: res, cont, diode, cap, curr_dc, curr_ac
  ```

  The row is generated from the driver's own `effect_of`, and a golden test compares every value's lane with it. The first two drafts wrote this row by hand and got it wrong both times.

- A refusal for a wrong argument returns the failing field's schema and a correct example.

This is better than a static schema, not only smaller: a fixed schema cannot hold one meter's 10 A limit and another instrument's different one. The schema states global maxima; each row states this instrument's limits; the tool enforces both. Whether the row form beats an inlined union for small models is a benchmark arm.

> **Known deviations for the catalogue checker.** The invoke tools get distinct, keyword-first descriptions, with a CI test for overlap. Method-as-argument on `plan` and the invoke tools (ours differs from the pattern it targets: no tool mixes lanes, the vocabulary is closed, reads and writes never share a tool). Tool names are not prefixed (`read`, not `bench_read`); the names were decided on 25 November for permission rules, and clients already prefix the server name. Both will show in the mcp-check report.

---

## 6. One result shape

### 6.1 Layout

Every result is built by one function, in this order:

1. **Host lines.** Written by our code. The first line is the answer in plain words.
2. **Latch line.** Clear, or tripped by what and when, and what would clear it.
3. **Omissions line.** What was cut and how to get it.
4. **Fenced outside text**, if any. One escaped line per item inside the `UNTRUSTED_DATA` fence, within a byte budget.

Beside it, `structuredContent`:

- `structuredContent.mws`: on every result of an act tool, the MWS `write-result/0.1` shape, fully populated ([9.4](#94-commit-and-the-receipt)).
- `structuredContent.saw`: the typed form of the host lines.

Rules:

- **`structuredContent` is sterile by construction.** Only host-typed values: quantised numbers, closed-vocabulary words, host-minted ids, hashes. Outside text appears only in the fenced tail of the text block.
- **Each half is complete.** It is reported that Claude Code passes `structuredContent` to the model and drops `content` when both are present. So neither half may depend on the other. A golden test checks they agree.
- **A tool that returns outside text returns text only.** `describe` and `find` (and `look` as text) declare no `outputSchema` and return no `structuredContent`, like the image tools. The fourth draft kept both halves on these tools with the outside text in the text half alone. That contradicted the line above: on a client that drops the text half, `describe` would trip the latch and deliver nothing, and a serial reply could never be read. The third external review found it. The other way out, a field for outside text inside `structuredContent`, was not taken, because it would end the one rule a program reading the structured half can rely on.
- **What the model actually sees is tested per client**, not assumed from the wire: a pinned client version, each kind of result, and an assertion on the text that reached the model ([section 14](#14-protocol-and-client-reality)).
- **Image tools declare no `outputSchema` and return no `structuredContent`.** A declared schema must be met, and clients are reported to drop images beside structured content. `render` and `look` return an image block and a text legend.

### 6.2 Budgets

| What | Limit |
|---|---|
| Default result | under 2,500 tokens |
| Ceiling | under 10,000 tokens (Claude Code warns there) |
| Fenced outside text | 4,096 bytes per result |
| `orient` | under 1,500 tokens; lists are capped with a stated cut and a pointer to `inventory` |
| Tool description | keywords first, under 4,096 characters |
| Images | 1 per call by default, at most 4 |
| Error text | under 2,000 characters |

A cut result says so: `truncated: true`, how many rows were left out, and the argument that narrows the query.

### 6.3 Numbers, times, handles

- A value is a decimal string matching `^-?(0|[1-9][0-9]*)(\.[0-9]+)?$`, with unit and quantity from the project vocabulary: `{"v": "12.043", "u": "V", "q": "volt_dc"}`. No exponent, no leading `+`, never a JSON float. The same grammar is enforced on input.
- **The host formats every number**, rounded to the instrument's enrolled resolution, with a compiled cap on significant digits. A device cannot choose how many digits reach me.
- Every number names its statistic, window and count. Every reading carries its tier, its age and its time source. Times are RFC 3339 UTC.

| Handle | Is | Lives |
|---|---|---|
| `rd-N` | a stored set of readings, with a content hash | until the store's stated retention; survives restart |
| `pl-N` | a plan | 600 s, single use, void at restart |
| `job-N` | a capture or a wait on a person | until ended, then as a record |
| `ap-N` | an approval request | until answered, or 120 s, whichever is first; void at restart |
| `jr-N` | a journal entry | the life of the bench |
| `sx-N` | a serial reply | as `rd-N` |
| `nt-N`, `hd-N`, `im-N`, `doc-N` | note, hold, image, document | stated in each tool's description |

Handle counters are journaled, so a handle is never reused, across restarts included.

### 6.4 Versions

Anything that can be changed has a version, and every read returns it.

- `v:` tokens come from a complete read. `pv:` tokens come from a projected or cut read. A replace, delete or whole-list set **requires** a `v:` token; a `pv:` token is refused with `version_from_partial_read`.
- Version tokens are opaque and bound to content, so a token never comes back after A, B, A.
- A check is always against the version the call carries, never against the connection or the principal.
- **An instrument has a second writer: the person at its front panel.** So an instrument's configuration version is recomputed from a fresh read of the instrument at plan time and again at commit, never taken from the server's memory of what it last set.

---

## 7. Reads

### 7.1 `orient`

One call, no required arguments, sterile, under 1,500 tokens.

```
bench: 7 instruments (6 ok, 1 absent: env2; identity changed: none) | clock: network time | writes: on
you may: read, render, plan, invoke_safe | needs the owner: invoke_signed (signature per request)
latch: mac-1 (you) tripped by doc-3 at 06:02:10Z (taint 41); it sees text from this bench only; a signature must be given after taint 41 | mac-2: clear
config: digest 9f2c41d0, unsigned | dmm1 dial: volt_dc
ports: esp1 ask (set 2 Dec) | esp2 free (set 3 Dec; replugged since: no) | inverter never | battery never
budget: bucketed values left this hour, lowest: dmm1/main 448 of 512 | latch trips this hour: mac-1 3, mac-2 0
changed since c-118: dmm1 function volt_dc -> volt_ac (principal mac-1, jr-204); pwr1 came back; 2 captures ended
unfinished: jr-207 outcome unknown (settling) | job-9 running 4 min | ap-2 waiting for the owner 40 s
your last receipts: jr-204 applied | jr-201 not_applied conflict
others: principal mac-2 holds dmm1 until 06:14:10Z (hd-3)
notes: hand-off nt-12 exists (412 bytes; its words are read with describe, which trips the latch)
blind spots: node rail_12v has no source; pair vbus last checked 6 min ago
sources (9 of 9): dmm1/main volt_dc V on node rail_5v | pwr1/vbus volt_dc V on node rail_5v | ...
cursor: c-131
```

- With no cursor it reports the last 24 hours in summary. With a cursor, only what changed.
- **"unfinished"** is every intent in the journal with no outcome, every running job and every open approval request. **"your last receipts"** are this principal's most recent outcomes by handle (`jr-N`) and outcome word, so an agent that has lost its memory can find its own commit without knowing the key. The key itself is not shown: it is the agent's own free words, and `orient` never returns outside text (lead's reading, #477 review, open to veto).
- `orient` never returns outside text. It names things that would trip the latch and what reading them costs.
- `writes: on | read-only` is the server's read-only setting, the one MWS CFG-3 is about. It is not the same thing as "bench MVP".
- Sources are listed one by one up to 16. Above that, `orient` lists nodes with the count of sources on each and points to `inventory` with a node filter.
- A source whose numbers would trip the latch (a plugin decoder, a module's own claim) is marked in the list, so the cost is seen before the read.
- After the meter has been on a current function, `orient` carries a line for the next 24 hours (`dmm1: was on curr_dc until 06:01:10Z; which jack the lead is in cannot be seen`), and every probe-placement instruction repeats it ([9.1](#91-operations)).
- While an owner-approved deviation from HWS is in force (today: the fingerprint standing in for the press, and any port or command the owner has marked `free`), `orient` says so in one line, and receipts from that lane carry it. A deviation is never reported as conformance. `orient` shows each port's mark and the date it was set; `explain` shows the port's card ([9.7.1](#971-port-marks)).

### 7.2 `inventory` and `describe`

`inventory {kind, filter, limit, cursor, item_id?}` lists, in host-written fields only:

| Kind | Rows |
|---|---|
| `instruments`, `sources` | id, quantity, unit, resolution, period, health, config version, and which node or `by hand` ([9.8](#98-the-person-as-a-step)) |
| `nodes` | the named electrical points the owner configured (`rail_5v`), each with its stated voltage limit, and which sources sit on each. A tool with its own supply (the iron at 20 V) is a source on no node, so the bench's 12 V limit is never raised against it |
| `probes` | every probe or lead that is moved by hand: which source it feeds, where it was last asked to be, what that rests on and how old it is ([9.8](#98-the-person-as-a-step)) |
| `pairs` | the pairs that may corroborate each other, with tolerance and what the two share (ground, supply, neither) as the owner stated it, from the configuration (marked signed or unsigned) |
| `ops` | operation rows with the one-line signature, lane, limits and latch need |
| `ports` | serial ports with their mark (`never` for listen-only, `ask`, `ask` with power behind the wire, or `free`) and the date it was set, the owner's label for each, a host-minted adapter name from a compiled table of vendor and product numbers, and `open_resets_device: yes | no | untested` ([7.3](#73-read)), and whether the adapter's identity is unique among those attached, which a `free` mark requires ([9.7.1](#971-port-marks)) |
| `jobs`, `documents`, `principals`, `usb` | as named; `usb` shows vendor and product numbers, path and driver, never the device's strings |

`describe {item_id}` returns the item's **own words**, fenced: a manifest page, a USB product string, a serial reply (`sx-N`), the words of a note. It trips the latch whenever it returns any.

### 7.3 `read`

```json
{
  "select": [{"node": "rail_5v"}, {"instrument": "env1"}],
  "window": {"last_s": 10},
  "stats": ["last", "mean", "min", "max"],
  "pairs": ["vbus"],
  "derive": [{"name": "drop", "fn": "sub", "of": ["dmm1/main", "pwr1/vbus"]}],
  "expect": [{"source": "dmm1/main", "cmp": "between", "low": "4.75", "high": "5.25"}],
  "max_age_ms": 500
}
```

- Select by source, instrument or **node**. Asking for a node answers "what is the 5 V rail doing" without my guessing which meter is on it.
- `stats` is a closed list: `last, first, mean, median, min, max, t_min, t_max, p95, stddev, slope, integral, count, time_above, time_below`. Every statistic over a window comes with its coverage: samples expected, samples received and the longest gap. An `expect` over a window with less than the stated coverage (90% is proposed) returns `unknown`, never pass: a sensor that drops out when it is hot must not look healthy on the samples that got through.
- **A result carries statistics, and at most 64 bucketed values per source.** A longer raw series is world-shaped (the thing under test can modulate it) and is read with `look`. So that shifted windows cannot page through a whole series, each principal has a budget of bucketed values per source per hour: a compiled number (512 is proposed, eight full results), shown as what is left in every `read` result and in `orient`. **Past the budget, `read` refuses** with `bucket_budget_spent`, the time it refills, and the two ways on: statistics without buckets, which are never budgeted, or `look`, at `look`'s stated cost. The fourth draft made the overrun a silent taint. That was a cost paid without being told, against this design's own rule, and a script looping on `read` would have hit it in seconds.
- **Corroboration uses only the owner's configured pairs.** `pairs` names them; by default every configured pair touching the selected sources is checked. I cannot invent a pair. Tolerances come from configuration; I can only pass a tighter one. A pair on the same instrument, module or shared path is refused. Each pair entry states what its two instruments share, and the verdict shows it: two meters on one ground can agree and both be wrong by the same amount. The verdict is per sample inside the skew window and is never carried forward: an old agreement does not make a new reading Measured.
- `derive` is a closed set (`add, sub, mul, div, integral`). The host carries each input's stated accuracy through and gives the result the lowest input tier. Efficiency, cable resistance and dropout become one call with an honest error bar. A `derive` whose inputs are missing, or whose samples do not fall inside one skew window, returns `unknown` and names the missing input; it never mixes a fresh value with an old one. One meter cannot give volts and amps at the same moment, so output power from a single meter is `unknown`, not a number. The error bar is a worst-case bound: the stated accuracy and resolution of each input, added linearly, inputs treated as independent, calibration age not known. The result says exactly that and gives no confidence percentage. Nothing finer (correlated errors, drift) is claimed.
- `expect` is a closed comparison. Each returns pass, fail or unknown and is recorded with the readings.
- **Every source has an expected envelope in the configuration**, and every node a voltage limit. A reading outside its envelope is marked `out_of_envelope` in the result and in `orient` without my asking, and is left out of any `derive`. The earlier drafts left this to an `expect` the agent might never write.
- **A read never transmits on a bus.** Polling is allowed only for bench-owned instruments whose driver declares the query free of side effects. Sources on listen-only ports serve what was heard.
- **Opening a port is itself an effect** on many USB serial adapters: the control lines can reset a board. The fourth draft said every port is opened with its control lines held at a configured state. From user space on Linux that cannot be promised: the kernel normally raises the lines during the open itself, before any setting of ours applies, and what happens in that instant differs by adapter and driver. So the rule is restated as three things that can be kept. **The daemon opens each configured port once, at start, and keeps it open**: no `read`, `plan` or send ever opens a port, so the effect happens once, at a time the owner chose, and is journaled. Straight after the open the lines are set to the configured state and hang-up on close is turned off. And **each adapter is tested on the real hardware at bring-up** for whether opening it resets the device behind it; the answer is a host-written field on the port's `inventory` row, and a port still marked `untested` is not sendable. **On a two-wire RS485 bus the same instant matters for a port that only listens**: many USB RS485 adapters use RTS as their transmit enable, so a raised RTS makes the adapter drive the bus, with no byte sent, for as long as the line stays up. "Receive wire only" protects an RS232 line; a two-wire bus has no separate receive wire. So an adapter on the battery or inverter bus must be a **receive-only tap with no driver path at all**, proved by the arrival check before it is connected (#349, found by a clean-room review of the tap wiring). An adapter with automatic direction control is not allowed there: it does not drive the bus on RTS, but it transmits every byte anyone writes to it, so against root it would leave no barrier between the agent and the bus. Changing a control line is a classed operation, and is never `free` ([9.7.1](#971-port-marks)). **A replugged port stays closed until the owner acts** (lead's reading, open to veto; the other way is to reopen it by itself and journal the reopen with its `open_resets_device` value), because a reopen repeats the reset effect at a time the owner did not choose. The act is the owner restarting the bench service from his own login on the brain, which opens every configured port once and journals it. **Listen-only taps reopen by themselves**, because opening one transmits nothing, subject to the arrival check (#349); a closed tap would stop the phase A readings from them. (Today's code does none of this: `sawbones-serial` does not hold the lines, `docs/serial-send.md` says so, and it is one of the conditions in #330.)
- The result is stored as `rd-N` with a content hash.

### 7.4 `session_query` and `explain`

`session_query` pages through stored things by handle, time, kind, principal and **idempotency key or prefix**. `session_query {handle, as: "evidence"}` returns a compact citation for a reading: value, statistic, window, tier, content hash and its `saw-obs/1` outbox key.

`explain {ref_id}` takes a handle, a source, a journal entry or a refusal and returns the chain behind it in host-written lines: which instrument, which clock, which pair agreed, which configuration entry a class rests on, which rule refused and what would have to be true for it to pass. Driver and decoder names are host-minted ids here; a plugin's own name is outside text and is read with `describe`. Under today's latch rule, lines that come only from configuration or compiled tables (kinds, pairs, tolerances, clocks, refusal rules) are free, and lines that depend on what a device reported (a pair's last verdict, the counts per tier) report to the latch until phase E ([8](#8-the-latch-as-a-stated-cost)).

### 7.5 `render`: charts the bench draws

`render {from_handles, window, kind: "bars" | "histogram" | "band", marks?}` returns one PNG and a text legend. `from_handles` takes `rd-N` and `job-N`; a finished job's summary names the `rd-N` that holds its data.

- **Only bucketed kinds are free, and only from phase E.** Freeing them is part of the latch widening that [section 8](#8-the-latch-as-a-stated-cost) proposes for phase E. Until then the coded rule stands: the legend and the picture carry the instruments' own values, so a drawn chart trips the caller's latch exactly as `session_query` on the same handle does (#411, found by the alignment audit of 4 December; the first build took this line as free now). `band` is the minimum, mean and maximum per time bucket, at most 64 buckets and 4 series. The renderer draws only digits, vocabulary words and host-minted ids.
- **The three kinds, as built (#398, #405).** `band`: per bucket of consecutive readings, the minimum, mean and maximum. `bars`: per bucket, a bar from zero (or the axis end nearer to it) to the mean. `histogram`: per series, how many readings fall in each of up to 64 equal-width value bins between the lowest and highest value in the window. All three are bucketed and cost the same. The lowest and highest values on the axes and in the legend are chosen by exact decimal comparison and written from the instrument's own text (#408). `render` finds a handle where `session_query` does, so a chart of a handle kept across a restart is served from the persistent store (#407). With `window: {"last_s": N}` (#434) the chart holds the readings received in the N seconds up to the newest reading of the handles named (a handle is a fixed set, so the window counts back from its newest reading, not from the call), in 64 buckets of equal time width with the x axis in time and the slope per second; without it, buckets are by reading position over `from`/`to`. `marks` waits for phase B's `timemark.add` (#469).
- A raw trace or an X-Y plot is different: a circuit can be made to draw letters with one, and two honest instruments will faithfully agree on the drawing. Those are world-shaped pixels and are served by `look`, at `look`'s cost.
- The legend repeats in text what the picture shows: axes, ranges, each series' minimum, maximum, mean and slope.

### 7.6 `look`, `find` and documents (phase D)

`look {source, pages?, kind?, as: "pixels" | "text" | "fields"}` brings the world's pixels and pages: a remote screen (read only), a camera, a document page, a raw trace or X-Y plot of stored readings.

- It reports to S.C.R.U.B. before the result exists. Its description states that as a fact about the tool.
- `fields` routes the image through the tool-less helper reader of #266 and returns only typed fields from a closed vocabulary, as agent-inferred values. Whether that trips the latch is #266's per-class rule, behind its flag.
- No Claude client passes a PDF from an MCP result to the model today. So documents are served as pages. The owner drops a file into an inbox on the bench; it becomes `doc-N` with a page count, a size and a hash. Its name and title are outside text.
- `find {query, in}` returns page references and short fenced snippets.
- A value taken from a document enters as agent-inferred with a citation, and becomes Documented only on a deterministic text-layer match, as already decided for C.H.A.R.T.
- Parsing hostile files runs under the sandboxed launcher of #253.

---

## 8. The latch as a stated cost

> **Conflict with the code and the threat model.** `latch.rs` and THREAT-MODEL let exactly one outside input through without tripping S.C.R.U.B.: the bare number of a Measured reading, without names, unit text or provenance. #264 left "do host-typed numbers trip it" open with "safe default: it trips". What follows widens that rule. **It is a proposal for phase E, not for now.** Until the armed lane exists, the latch gates nothing this widening would free: the interim signed lane needs a fresh signature after the latest outside text either way. Today's coded rule stays as it is through phases A to D.

From my seat, the rule as coded makes the arm nearly unusable: a reading from a lone instrument, which is most readings, costs me the armed lane. The first draft answered with "a number cannot carry an instruction". The review showed that is false: a decimal with unbounded digits is a text channel, and a chart can be a pen plotter.

**Proposal: a number passes only when the bench, not the device, decides everything about how it is written.**

| What I read | Trips the latch? | Condition |
|---|---|---|
| A number from a driver compiled into this repository | No | The host formats it, rounded to the enrolled resolution with a capped digit count. Its source id, unit and every word beside it are host-minted. |
| A number from a plugin decoder, or a module's own claim | Yes | As today. |
| A bucketed chart from `render` | No | Bucketed kinds only. |
| A raw trace, an X-Y plot, any image or page | Yes | `look`. |
| Any byte of free text from a device, file, page, plugin or note | Yes | `describe`, `find`, `look`. |

What then guards against a lying number is what already exists for that purpose: tiers, and corroboration by owner-configured pairs.

**Residual risks, stated.**

- **A numeric channel remains, and its rate is digits times the number of numbers read.** One reading quantised to five digits carries a few bits; a capture of thousands of samples from a rail the thing under test can modulate carries kilobytes. That is why a result carries statistics and at most 64 bucketed values per source ([7.3](#73-read)), and why raw series are `look`. A dormant instruction read earlier ("decode the meter's last digits") could still be fed slowly. It buys only the armed lane; the signed and hazard lanes need the owner each time. Counts, times, the order of events and which sources are present are also the world's to vary. They are part of the same channel and the same stated rate, and times in results are rounded to the source's period.
- **The latch sees only text that came through this bench.** Text I read from the other server, the web or the chat never reaches it. No server-side rule can fix that. Two partial measures: the latch line says "sees text from this bench only", and there is an operation `taint.report` by which an agent declares it has read outside text elsewhere. It can only tighten. Only an honest agent calls it. It tightens the reporter's own latch and no other, so a report can make the owner arm again for that agent only: the reporter is recorded and shown in `orient`, and reports are rate-limited per principal. A stronger partial measure exists on clients that have hooks: a hook on the owner's machine that calls `taint.report` whenever a tool outside this bench returns a result, so the report no longer depends on the model choosing to make it. It runs on the agent's host, so it stops a fooled agent, not one that tampers with its own settings. It is part of the supported client set-up ([section 14](#14-protocol-and-client-reality)). The hook reports to the principal whose key its client uses: each agent's client is set up with its own principal's restricted key (one principal per credential, [section 13](#13-amnesia-hand-off-and-more-than-one-agent)), and the hook calls `taint.report` over that same connection. Two agents on one Mac are two clients, two keys and two hook configurations; if they share one key they are one principal and share one latch (lead's reading, open to veto: how the hook is set up).
- **An armed plan does not outlive the latch state it was made in.** Every plan records the latch epoch of its principal's latch (a counter that rises at each arm cycle). A commit of an armed plan made before the latest arm cycle is refused with `replan_after_clear`, so an arm cycle never blesses a plan formed before it.
- **A signature is not a clear.** A signed plan is always made before its signature, so the epoch rule does not apply to it. The signed lane has its own check: every taint has a sequence number, the signature records the latest one the daemon had seen on the requesting principal's latch when the owner signed, and the send is refused if any taint of that latch has a higher number at the moment of sending. The latch itself stays tripped; the signature approves one request, it does not clear anything.
- What the server cannot see is an agent *choosing* to redo a predecessor's unfinished work from sterile pointers; that is a named residual.

> **Conflict with the code.** `latch.rs` knows two fresh approvals today, an arm cycle and a lease, and the bench MVP's latch "starts tripped and nothing here clears it". The signed lane needs a third kind (a signature made after the latest taint). That is a change to the latch, to be made with phase C and reviewed as such. `latch.rs` also holds one latch; one per principal (owner's decision 9) is a further change, made when the daemon takes over the latch in phase A.

Every cost is stated before I pay it: each `inventory` row carries `latch: none | text | pixels`, and `plan` says which steps need a clear latch.

---

## 9. Changes

### 9.1 Operations

A change is a list of **operations**: a kind from the compiled vocabulary, a target, typed arguments.

```json
{"op": "meter.configure", "target": "dmm1", "args": {"function": "volt_ac"}, "if_version": "v:8f2c"}
```

**The class of an operation is computed from its kind, its arguments, its target and the context**, by a table in code with one entry per enumerated value (HWS-CLS-2). Context only raises it.

- **On this bench the agent never sets a meter function that applies a stimulus**: resistance, continuity, diode, capacitance, DC current, AC current (`ConfigEffect::AppliesStimulus` in the instrument contract). The person turns the dial; the agent reads whatever function the meter reports. Two things must match for such a measurement to be safe, the dial and the wiring, and software controls only one. A current range puts the meter's shunt across its probes: with the probes across a live rail that is a short circuit. The agent cannot tell series wiring from across-the-rail (both read the supply voltage in volts mode) and cannot see which jack the lead is in. A CI test proves every act tool refuses every such value. While the dial is on a stimulus function it is in `orient`'s first lines, and a probe-placement request is refused.
- **While the dial is on a stimulus function, the agent changes nothing on the meter except switching to an instrument-only function.** In resistance and capacitance the range sets the test current, and in a current function it changes the shunt, so a range change there is not instrument-only whatever the driver's per-setting answer says. Context raises the class; a CI test covers it. (Built in #333.)
- **From a current function the agent does not switch away at all** (new in this draft; a tightening). Resistance, continuity, diode and capacitance use the same jack as volts, so leaving them for volts removes the stimulus and is safe. Current is different: the lead sits in a current jack, and the shunt stays across the probes whatever the display says. If the agent switched the meter back to volts, the warning would leave `orient` while the short-circuit path stayed on the bench, and the next probe placed on a live rail would complete it. So the person who set up a current measurement ends it: the lead first, then the function. An external reviewer found this by driving the task. The host on `main` still allows the switch, as the fourth draft specified; that is a follow-up to #333.
- **A check is not a lock.** The driver asks the meter for its function immediately before each change and refuses if it has moved (#333). Between that answer and the command there are still a few milliseconds in which a hand can change the function, and no software can close them. If that happened, the worst cases are a range change landing on a current function the person had just selected (the shunt changes in a path that person had already made), or the agent's function change undoing theirs. After every change the driver reads the function back; if it is not what was commanded, a fault is latched and shown first in `orient`. The third external review rates this window critical and would make every meter change human-only on the bench MVP. The lead rates it low, because the hazardous path is made by the person's act and not by the command, and would keep instrument-only changes with the residual stated. The owner decided on 3 December ([question 11](#23-questions-for-the-owner)) to keep the agent's changes between the meter's instrument-only functions and its range changes, with this limit stated; the agent never sets a function that applies a stimulus. Red-team card 35 covers the read-back.
- The owner's decision is that this is revisited when the bench has a physical press. Nothing further is planned here.
- Changing an instrument that a live check, a running capture or a configured pair depends on is refused while that dependency lasts. A running job holds its instrument's configuration, and stores the configuration version with each sample, so a record can never be labelled volts while the meter measured amps. A hold cannot stop a hand at the front panel: the reader asks the meter for its function on every poll (it does today), and a change ends the capture at that sample with `ended: changed_at_panel`. What was captured before is kept; nothing after is mixed in. The same goes for an instrument that is unplugged (`ended: instrument_lost`). After a replug its identity is checked again and its configuration version is new, because it may have come back in its power-on state. If the identity differs from the enrolled one, every pair and placement that names the instrument is unqualified until the owner signs the configuration again. Holds are the daemon's and survive a replug.

Every operation kind declares, in code:

| Property | Values |
|---|---|
| Lane | safe, signed, armed, hazard (from the class table) |
| Undo kind | `additive`, `restorable`, `compensable`, `irreversible` |
| Proof of effect | independent read-back, self-reported read-back, or settled by the driver |
| Conflict policy | `reject_if_stale`, `merge_fields`, `additive` |
| Latch need | clear, or any |
| Raises an owner approval | no, or yes (such operations count against the one outstanding request and the bench-wide rate limit) |

Planned kinds, by phase: `note.add` (a note in the bench log, always agent-inferred, and flagged `written_under_taint` when the latch was tripped at the time; `orient` shows the flag beside the note's pointer), `timemark.add` (a named time mark on stored readings; renamed from `mark.add` so that it cannot be confused with a port's mark, [9.7.1](#971-port-marks)), `capture.start`, `capture.stop` and `job.cancel` (own jobs only), `hold.acquire`, `hold.release`, `taint.report`, `operator.request`, `meter.configure` (instrument-only functions and ranges); then `serial.exchange`, `intent.settle`, `port.demote` and `port.propose_promotion`; later `rail.set` (#324) and the bus writes `sawbones-policy` already classifies. The two port operations (lead's reading, open to veto: the owner's decision 12 describes the flow and names no operation): **`port.demote`** is in the safe lane, class 0, allowed under any latch state and while a root window is open, because it only tightens; **`port.propose_promotion`** is in the safe lane, class 0, because it only asks: it changes no mark, and the daemon raises the owner's approval from the port's card, never from text the agent wrote. A promotion approval carries the proposer's taint sequence number and is refused if a newer taint has arrived on the proposer's latch since it was raised, and the owner's display shows the proposer's latch state, including "proposed while the latch was tripped by <taint>" when it was. After a decline, the same target cannot be proposed again until its card has changed (a new owner-approved send). `port.propose_promotion` is marked as an operation that **raises an owner approval**: it counts against the one-outstanding-request slot and the bench-wide rate limit of [9.7](#97-four-lanes-and-what-each-takes), and never rides unseen in a batch. **There is no operation to declare a power flag:** it is a line in the owner's signed configuration, so the agent cannot declare one. Plugin-provided operations never add a kind: they appear as data under one compiled kind with a host-checked argument schema.

Rules that come straight from the audit data:

- An update names fields. The server never rebuilds an object to change one field and never writes a default the caller did not send.
- A list element is addressed by a stable id, never by position.
- A change computed from the old value is either relative or bound to the version it was computed from.
- An empty or match-all selector is refused unless `all: true` is given.
- A create or a start never overwrites: `capture.start` on an instrument that is already capturing is refused.

Feasibility note: today `classify` and `preflight` in `sawbones-policy` cover bus effects only, and every bus variant floors at class 2. The operations above need the same treatment through new variants of `EffectRequest` (for example `InstrumentConfigure`, whose class comes from `effect_of`), not through a second classifier beside it.

**The closed vocabularies are a deliverable, not a detail.** Operator instructions and their `expect` forms, `capture.start` arguments (the meter's on-board log or host polling, rate, duration, and its stop and mark conditions from [section 11](#11-checks-and-waits-that-run-on-the-bench)), serial framing (encoding, speed, line ending, end of reply, reply size), the arguments of `intent.settle`, how a job maps to its `rd-N`, and what a promotion approval shows ([9.7.1](#971-port-marks)) are written down as closed lists, with the benchmark plan, before phase B starts (owner's decision 4, 3 December: paper before any change tool is built; phase A does not wait on it). The first two drafts left them open and both walk-throughs stopped on them. The lists are in [`closed-vocabularies.md`](closed-vocabularies.md).

### 9.2 `plan`: the answer across the whole list

`plan {ops, guarantee?}` changes nothing on the bench. It runs the **real** validation path (classify, preflight, latch, versions, limits, dependencies) with the effect stage removed.

```
plan pl-7 | 3 steps | lane: safe | guarantee: all_or_nothing | valid 600 s
1 hold.acquire     dmm1                              class 0  would apply   undo: release
2 meter.configure  dmm1 function volt_dc -> volt_ac  class 1  would apply   undo: restore volt_dc   proof: dmm1 reports function (self-reported)
3 note.add         bench log                         class 0  would apply   staged: written only if 1 and 2 land
relies on: dmm1 config v:8f2c (read from the meter just now), no job or check depends on dmm1
after: dmm1/main will read volt_ac in V; pair vbus cannot be checked while it does
needs now: nothing
next_call: {"tool": "invoke_safe", "arguments": {"plan_id": "pl-7", "idempotency_key": "b-7f3a91c2"}}
```

- For every step: would apply, would be a no-op, or would be refused with a typed code and what would fix it. For the whole list: the lane (its highest step), the guarantee the bench can promise, what must be true at commit that is not true now, what it relies on, and what will be different afterwards, including what stops working.
- A list in which any step would be refused gets **no plan id**.
- `guarantee` is a floor I may ask for. If the bench cannot meet it, the plan is refused and names the strongest it could meet. For the bench MVP the two it can meet are `all_or_nothing` and `ordered_stop`: `compensated` is on paper only ([9.3](#93-three-guarantees-named)).
- **The plan is a short id, not a token.** `pl-7` names a record in the daemon that wraps the policy crate's `PreflightToken`. It is single use, bound to the principal, valid 600 s and void at restart. Its digest covers every field: the resolved steps in order, checks, guarantee, lane, each relied-on version and fact, and the vocabulary version. For a send, a port's mark, the date it was set and its power flag are relied-on facts: they are in the digest and are checked again at commit, so a plan made while a port was `free` and committed after a demotion is refused (lead's reading, open to veto). It binds the versions of the objects it touches, not the journal's global head, so another agent's unrelated note cannot void it.
- **`next_call` is the exact commit**, with a key the bench suggests from the plan digest and the target's last settled journal sequence. A retry before the outcome arrives at the same key; a deliberate repeat afterwards (send the same bytes again) gets a new one.
- A new plan on a target that has an intent of unknown outcome is refused until that outcome is settled.

### 9.3 Three guarantees, named

Hardware is not a database, and the first draft over-promised. A guarantee here is about **the bench's own configuration and records**. It is never a promise about the world: energy already delivered, a relay already cycled, bytes a device already consumed.

| Guarantee | Promise | Possible when |
|---|---|---|
| `all_or_nothing` | Every step lands, or the bench's configuration and records afterwards equal those before, shown by read-back. | Every step is additive or restorable. |
| `compensated` | Every step lands, or the bench runs each landed step's inverse in reverse order and shows it. The world passed through intermediate states and the receipt says so. | Every step is at least compensable. |
| `ordered_stop` | Steps run in order and stop at the first failure. Nothing is undone. Later steps are `not_attempted`. | Anything. |

- **Built for the bench MVP: `all_or_nothing` and `ordered_stop`.** `compensated` is defined here and built when a phase first needs it (owner decision 2, 3 December). Until then a plan whose steps could only be compensated is offered `ordered_stop`, and a plan that asks for `compensated` as its floor is refused with the strongest guarantee the bench can meet, as for any floor it cannot meet. All three names stay in the closed vocabulary from the first release, so adding the third later changes no schema.
- **An irreversible step goes last**, and there is at most one per plan.
- **Records are staged.** A note, a mark or any other additive record in an `all_or_nothing` or `compensated` batch is written only after every other step has landed and been shown, so there is never a record to take back. (The plan example in 9.2 used to say "undo: not written" for its note. The third external review read that as "cannot be undone", fairly.)
- **A receipt for a batch that touched an instrument says in its first lines** that the guarantee covers the bench's settings and records, and that the world may have changed. The name alone over-promises.
- All steps are validated and every approval is in hand **before the first effect**.
- **If putting things back fails** (the cable came out mid-undo): the outcome is `partial`, the bench latches a fault, and it is the first line of every `orient` until a person clears it. After a restart the daemon finishes a journaled undo or reports `intermediate_state`. It never reports a clean outcome it did not see.

### 9.4 Commit and the receipt

- `invoke_safe {plan_id, idempotency_key}`, or `invoke_safe {ops, idempotency_key}` with **exactly one operation**: a single safe change is **one call**. A list of two or more goes through `plan`, so the promise in section 0, an answer for the whole list before anything moves, has no exception. (The fourth draft let a whole list skip the plan; the third external review pointed out the contradiction. Two optional properties checked in the tool, not a union at the schema's root.)
- **On the direct path each operation carries its own version.** `if_version` is optional where the kind's policy is additive or field-merging, and **required** where it is `reject_if_stale`: without it the call is refused with `version_required` and the read to run. The first draft had no version on this path, which made the common case last-writer-wins.
- `invoke_signed`, `invoke_armed`, `invoke_hazard` take **only** `{plan_id, idempotency_key, wait_s?}`. The dangerous call carries nothing that could differ from what was planned and shown.
- **The key is checked first**, before the plan id, on every invoke call. A retry of a commit whose plan died in a restart finds its journaled intent and gets that outcome. It is never told "invalid plan" and sent off to do the work twice.
- A plan committed through the wrong tool is refused with `wrong_tool` and the name of the right one.

The receipt:

```json
{
  "mws": {
    "shape": "write-result/0.1", "outcome": "applied", "repeat": "no",
    "operation": "invoke_safe", "applied_count": 3,
    "object": {"type": "plan", "id": "pl-7", "scope": "bench/dmm1"},
    "changed": ["/dmm1/function", "/holds/hd-4", "/notes/nt-13"],
    "items": [
      {"index": 0, "step": "hold.acquire",    "id": "hd-4",  "outcome": "applied"},
      {"index": 1, "step": "meter.configure", "id": "dmm1",  "version": "v:a91e", "outcome": "applied"},
      {"index": 2, "step": "note.add",        "id": "nt-13", "outcome": "applied"}
    ]
  },
  "saw": {
    "guarantee": "all_or_nothing", "lane": "safe",
    "values": [{"pointer": "/dmm1/function", "from": "volt_dc", "to": "volt_ac"}],
    "proof": [{"step": 1, "verdict": "verified_self_reported", "source": "dmm1", "age_ms": 40}],
    "journal": {"entry": "jr-205", "sha256": "5d1c..."},
    "latch": "tripped"
  }
}
```

Outcome words, used one way everywhere:

| Situation | `outcome` | `repeat` | Notes |
|---|---|---|---|
| Every step landed and was shown | `applied` | `no` | |
| Refused before any effect (validation, conflict, latch, wrong tool) | `not_applied` | `read_first` on conflict, else `yes` | `isError`; first line says nothing was changed; **the key is released** |
| Waiting for the owner | `accepted` | `same_key` | code `awaiting_approval`; a retry with the same key returns the same `ap-N` |
| The owner declined, or 120 s passed | `not_applied` | `yes` | code `approval_declined` or `approval_expired`; nothing was sent; the key is released |
| Approved, but a restart or a new taint came before it ran | `not_applied` | `yes` | code `not_permitted`; the approval is void and is never restored from storage (HWS-APR-4) |
| Steps running | `unknown` | `same_key` | code `in_progress` |
| Sent, no answer or contradicted | `unknown` | `read_first` | names the read; `same_key` is also safe |
| Stopped mid-list, nothing undone | `partial` | `read_first` | later items `not_attempted` |
| Landed, then fully put back | `not_applied` | `read_first` | items carry code `rolled_back`; `saw` records the state was passed through |
| Put-back failed | `partial` | `read_first` | fault latched |
| Same key, same request, again | first outcome | | `mws.replayed: true`; first line gives the original time and "no new effect" |

**What "applied" rests on is always stated**, as one of three verdicts per step:

- `verified_independent`: a different instrument shows the effect.
- `verified_self_reported`: the commanded device reports its own new state. A lying device can pass this, and the receipt says which kind it was.
- `settled_by_driver`: nothing can show the effect, and the operating system confirms the bytes left (for a serial send: written and drained). The bench claims delivery to the wire and nothing about what the device did. For such a step the first line of the result says "sent; what the device did with it is not shown", and the step's outcome in `saw` is `sent_unverified`. The MWS outcome word stays `applied` only in the sense the operation declares (the bytes left). Whether MWS-RES-1 allows that word here goes to MWS as a comment, and [section 15](#15-mws-09-requirement-by-requirement) no longer lists RES-1 as plainly met. A reply that arrives inside the window is recorded as evidence that the device heard something, and nothing more.

A step that was sent and then contradicted, or not confirmed, is `unknown`.

Conflicts: the result carries the current version under the argument's own name, the current state **as JSON only**, the fields left out, the read that fetches the rest, **who changed it and what depends on it** ("principal mac-2; job-9 is capturing on dmm1"). It never suggests resending, and it does not pre-compute a new plan. There is no `force`. Custom codes (`rolled_back`, `awaiting_approval`, `approval_declined`, `approval_expired`, `replan_after_clear`, `wrong_tool`, `version_from_partial_read`, `irreversible_not_last`) are declared in the output schema.

Cancelling a call does not stop a step in the middle: the batch stops at the next step boundary and undoes per its guarantee. The server never retries a write by itself.

### 9.5 Idempotency

Every invoke call requires `idempotency_key` (8 to 128 characters, `A-Z a-z 0-9 . _ : -`). The bench suggests one; I may bring my own.

- Keys are scoped to the principal. One principal cannot squat or read another's.
- A key is bound to a request when its intent reaches the journal. The request's fingerprint is the plan digest, versions included; on the direct path it is the canonical operations plus the versions they carried.
- Same key, same request: at most one effect; later calls get the first receipt.
- Same key, different request: refused, `idempotency_key_reused`.
- **A refusal before any effect releases the key**, so the retry after a conflict (read, re-plan, commit) may use the same key.
- `session_query {idempotency_key}` returns what a key did. Keys are kept for the life of the bench. The index of keys is rebuilt from the journal each time the daemon opens it, so the journal is the only copy and the two cannot disagree (PR #481).

### 9.6 The intent journal

An append-only, hash-chained file owned by the daemon.

1. **Intent** (key, principal, plan digest, steps, latch state) is written and synced **before the first effect**.
2. Each send and each proof is appended.
3. The outcome is appended and the receipt points at it.

What this gives, stated no more strongly than is true:

- If the journal cannot be written, no write happens.
- After a crash, an intent with no outcome is `unknown`, and the restart reads the instruments to settle it. It is never reported as failed and never silently retried.
- **"This key was never seen" means: nothing was attempted through this journal since its recorded head.** It says nothing about a person at the front panel, another program on the same port, a restored storage card, or storage that acknowledged a sync and lost it. Those are named residuals. The journal head is mirrored to a second place (later the trust root's counter), and the daemon refuses writes at start if the head has gone backwards.
- **An unknown outcome never blocks a port for good.** For a serial send nothing can be read back, so the daemon journals the driver's own write and drain result. At restart an intent is settled from that: `settled_by_driver` if the drain was recorded, `not_sent` if the write never started. If neither can be shown, the port stays blocked until the owner settles it. The daemon builds the only two choices from its journal; the agent may ask for the question to be put, and supplies no text. **The owner's answer is recorded as what it is, an assumption** (`owner_assumed_sent`, `owner_assumed_not_sent`), never as a fact about the wire, and every later receipt on that port carries it until a send gets a reply. The prompt asks the owner to bring the device to a known state first (reset it, or look), because a fingerprint cannot tell what a device consumed. The third external review asked for this distinction. This is a new, narrow kind of owner approval beyond serial sends themselves; the owner decided on 3 December ([question 6](#23-questions-for-the-owner)) that it works this way, and it applies to a port marked `free` as to any other ([9.7.1](#971-port-marks)).
- The journal is the record. My summary is not.

This is T.R.I.A.G.E.'s own small file. It does not depend on what C.H.A.R.T. becomes (#138).

### 9.7 Four lanes, and what each takes

| Lane | Tool | What it takes | Bound to | Standard |
|---|---|---|---|---|
| Safe (class 0 to 1, and sends on a `free` port or command) | `invoke_safe` | nothing; a free send is allowed even after outside text, for that agent's own latch too | | owner's decision of 3 December ([9.7.1](#971-port-marks)) |
| Signed (interim; class 2 by the policy table; `ask` ports, with power behind the wire or not) | `invoke_signed` | the owner's signature on the exact request, made **after the latest outside text of the requesting agent** | one request, once; the daemon sets its expiry to 120 s or less | owner's decisions of 2 and 3 December; readings and deviations below |
| Armed (class 2) | `invoke_armed` | arm switch on, latch clear | while armed, until outside text arrives | |
| Hazard (class 3) | `invoke_hazard` | a press at the bench | **one action**: one target, value, unit and state digest; single use; short-lived | HWS-APR-1 to 6 |

**Every step passes its own lane's gate.** A plan is committed through the tool of its highest step, and:

- A free send is a safe-lane step that cannot be taken back, so the rule for an irreversible step ([9.3](#93-three-guarantees-named)) applies to it: it goes last, and a plan holds at most one. A plan with a free send and a signed send is therefore refused (lead's reading, open to veto: the owner's decisions do not say how a free send sits in a list). That rule is this design's own, from [9.3](#93-three-guarantees-named), and not a consequence of the guarantees (`ordered_stop` admits anything); it is kept because it is the conservative choice, so a later editor should not derive it away. A free send keeps class 2 in the class table, and the lane is chosen by its mark (a recorded exception to "the lane comes from the class table", [9.1](#91-operations)); it is never a "class 0 to 1" step beside a signed one (lead's reading, open to veto). N free sends take N commits, and "send, then start a capture" is two plans ([section 19](#19-benchmark-and-known-losses)).
- A signed or hazard plan holds **exactly one** signed or hazard step. Steps around it are class 0 to 1 only (set an instrument-only meter function, start a capture), and the approver sees every one, each with its class.
- **In v1 the signed lane carries serial exchanges on `ask` ports, and the two-choice settle of an unknown send ([9.6](#96-the-intent-journal)), nothing else.** (A `free` send goes through the safe lane. A promotion, a configuration and a root window are also signed by the owner, but they are not steps an agent commits through `invoke_signed`: the daemon raises them, and each is its own kind of request, [9.7.1](#971-port-marks), [section 3](#3-where-the-server-ends-processes-and-the-trust-boundary).) No attestations: a fact the agent drafts and one fingerprint promotes is a way to launder a tier. Which facts an owner may attest, and for how long, is a closed list for later, and an attestation never changes a lane.
- Armed steps never ride inside a signed or hazard plan in v1. A press for one thing cannot stand in for the arm on another.
- **Which port may send, and how, is its mark** ([9.7.1](#971-port-marks)). The signed lane is refused, in code, for a port marked `never`, and a `free` send is not taken through it. The owner declares per port a **power flag**: whether anything reachable through that port can switch, source or sink power beyond the device's own logic supply. It is the opposite of the sixth draft's `energy: none`, which the signed lane used to require. The owner declares it, per port; the bench cannot check it. An ESP32 with nothing attached has no power behind its wire; one driving a relay has. For the bench MVP phase the fingerprint approves both kinds. When the bench has its physical press, sends on `ask` ports with power behind them move to it, and the fingerprint stays for `ask` ports with no power behind them (owner's decision 10). A port whose power flag the owner has not declared is treated as having power behind it, now (it cannot be `free`) and once the press exists (lead's reading, open to veto).
- **Named commands before raw bytes** (new in the sixth draft, from the third external review). Hex shows the owner exactly which bytes they approve and nothing about what those bytes mean. So the owner-signed configuration may hold a short list of named serial commands for each port: a name, the exact bytes, and a line in the owner's own words saying what it does (`esp.version`: "asks for the firmware version; changes nothing"). `serial.exchange` takes either a name or raw bytes. The approval shows the name and the owner's line above the bytes for a named command, and "RAW BYTES, not in your list" for anything else. On an `ask` port each send still needs its fingerprint, as decided; a named command the owner has marked `free` needs none. The agent never writes the meaning line, and a small model no longer has to hex-encode a query.
- **A mark and the power flag are statements with a date, shown each time.** The approval shows when the owner set this port's mark and declared its power flag, and whether the adapter has been unplugged since. A free send shows nothing at the moment of sending, so `orient` shows the mark and its date and the port's card keeps the rest ([9.7.1](#971-port-marks)). What is wired behind an adapter can change without the adapter changing; the bench cannot see that, and says so wherever the mark is shown.
- **Approval requests are rate-limited for the whole bench**, not only per principal, with a pause after a declined or expired request. Two agents taking turns must not train the owner to touch without reading.

> **Conflict, corrected.** The first draft offered the signature for class 3 without limit and let "one approval cover one plan". The second put current measurement in this lane. All three contradict HWS (APR-1, APR-2, APR-7) and the 26 November decision, and are withdrawn.

> **What the owner decided on 2 December 2026, and nothing more:**
> - Serial sends need the owner's fingerprint on each exact message.
> - The fingerprint stands in for the physical press **for the bench MVP phase only**. When the bench has its press, these actions move to it.
> - Sawbones has its own, clearly labelled approval key.
> - The inverter and battery ports stay listen-only, always.
>
> **What follows from that for HWS 0.1. These are the lead's readings, not the owner's decisions, and each is open to veto:**
> - **HWS-TXT-2 and 3** (after outside text, a physical act is needed): the fingerprint is that act for this lane, and it must be given after the latest taint ([section 8](#8-the-latch-as-a-stated-cost)). This is the decision itself, applied. **For a `free` send there is no such act:** a deviation from HWS-TXT-2 and 3, which follows from the owner's decision of 3 December that a free send is allowed even after outside text (lead's reading, open to veto: he named rules 9 and 10, HWS-BUS-5 and HWS-APR-1).
> - **HWS-BUS-5** (no transmit while disarmed): the bench MVP has no arm switch. A deviation: the signature arms one frame on an `ask` port, and nothing arms a `free` send; the owner's mark stands in for it (owner's decision of 3 December, recorded with rules 9 and 10).
> - **HWS-BUS-1** (a guard outside the planner's domain): the bench MVP has no guard hardware. A deviation: the daemon stands in, and it is outside the agent's domain only once the agent's login on the brain has no root and no access to a device node (#328, and the three doors of [section 3](#3-where-the-server-ends-processes-and-the-trust-boundary)).
> - **HWS-BUS-2** (the approval carries a digest of the exact frame): met by #325 for `ask` ports. A `free` send has no approval to carry a digest, so the journal holds the exact frame and its digest instead (lead's reading, open to veto).
> - **HWS-APR-1** (a hazardous action needs a person's physical act at the device): **a deviation for the bench MVP phase, the owner's decision of 3 December.** On an `ask` port with power behind the wire the fingerprint stands in for the press. The sixth draft would have refused those sends until the press existed; the owner applied his 2 December decision instead. They move to the press when the bench has one.
> - **HWS-BUS-4** (a frame passes at most once; an unanswered write blocks until a readback shows the result): the first half is met by #325's nonce store. The second half is **a deviation and not built yet**: nothing can read back what a device consumed, so the port is blocked until the driver's drain record or the owner settles it. That is not a readback. This holds for every send, `free` ones included.
> - **HWS-APR-5** (a per-signer rising counter): **not met by #325**, which uses a random nonce and a used-nonce store and discards the security key's counter. To be added in phase C. (The spent nonce is synced to storage before the port is opened, so an ordinary power cut does not reopen a spent approval. A restored storage card is the residual named in [9.6](#96-the-intent-journal); the counter is what closes it.)
> - **HWS-APR-6** (the approver sees the action and a state code, never a model-written summary): **not met by #325 as it stands.** Its request carries a `purpose` line that the agent writes and the helper displays, and the helper signs a file it is handed. Both change in phase C: the purpose is removed from the display or shown fenced as the agent's words, and the helper fetches the request from the daemon. On the bench MVP the helper also runs on the owner's Mac (residual below).
>
> - **HWS-APR-7** (a role that cannot touch energy cannot grant energy leases or change the allow-list): **a deviation, recorded in rule 8.** The fingerprint approves sends on ports with power behind them, and it also changes the allow-list, through promotion to `free` and configuration signing. End condition: for sends on powered ports, the press; for promotion and configuration signing, none (decision 10).
> - **HWS-APR-3 and HWS-APR-4** (no standing approvals; leases never survive a restart): **a deviation for `free` marks**, which are standing authority restored from storage after a restart. No end condition yet; the owner decides before phase E ([section 21](#21-what-is-still-open-inside-the-design)).
> - **The energy line** (code, not the standard): #325's configuration refuses any sendable port without `energy = "none"`, request version 3 and the Mac helper refuse any other energy line, and `docs/serial-send.md` rows (a) and (e) say the same. Ports with power behind them, and the marks, need that line replaced by the power flag and the mark.
>
> These conditions on #325 are tracked in #330. In phase B, #330's helper conditions (no agent-written purpose on the display, the helper fetches the request from the daemon, 120 s, a per-signer counter) apply to **every** signature kind, not to serial sends alone: configuration, root windows and promotions are signed through the same helper ([section 18](#18-build-order)).

> **Conflict with the code and THREAT-MODEL.** Three differences a builder will meet, recorded here and not only in a hand-off file. (1) #325 refuses any sendable port without `energy = "none"` (`ConfigError::EnergyNotDeclared`); this design allows ports with power behind them by fingerprint during the MVP phase, so #325 changes (the energy line above). (2) THREAT-MODEL rule 3 says the owner's phone holds the key for approvals that do not involve energy; on the bench MVP the key is on the Mac, and it also approves sends on powered ports, promotions and configuration. (3) THREAT-MODEL requires a mastership fact for anything that transmits (rule on collisions, #110, #171); this design does not yet say where that fact comes from for a send, `free` or not. That is open, and it is a condition for phase C ([section 18](#18-build-order)) (lead's reading, open to veto).

> **What the owner decided on 3 December 2026 that changes the above, and nothing more:**
> - **Sends are gated by risk, and the owner sets the risk.** Every port has one of four marks ([9.7.1](#971-port-marks)). A send on a `free` port or a `free` named command needs no approval and goes through `invoke_safe`, even after outside text. This replaces his decision of 2 December (a fingerprint on each exact message) for whatever he marks `free`.
> - **A port with power behind its wire is sendable by fingerprint during the bench MVP phase.** The sixth draft held those back until the press. When the bench has its press they move to it; the fingerprint stays for `ask` ports with no power behind them, signing configuration, promoting a port or command to `free`, settling a stuck port and opening the root window.
> - **Approvals stay on the Mac for the bench MVP phase.** The phone is not built (residual below).

How the wait works:

1. `invoke_signed {plan_id, idempotency_key, wait_s: 20}`. The daemon journals the intent and raises the request out of band. **Nothing in the world has changed.** The request lives 120 s.
2. Approved within `wait_s`: the steps run, the receipt returns in the same call.
3. Otherwise: `accepted`, `awaiting_approval`, `ap-N`. Worded as waiting.
4. `wait_for {any: [{approval: "ap-2"}]}` **only observes**. Execution is triggered by the approval itself, in the daemon, after every version and every fact are checked again, and after checking that **no taint has arrived since the signature**. If the agent has gone, the action still runs and `orient` shows it; the approval display tells the owner that approving runs it now. An approval that has not run before a restart is void.
5. `job.cancel` withdraws an unanswered request.

What the owner is shown and what is signed:

- The canonical request, built by the daemon: bench id, request id, lane, each step with its class, the device, and the payload as hex with its length and an escaped text rendering. Never a summary written by the agent, and note text is not on the display. For a promotion the display is the closed list of [9.7.1](#971-port-marks). (#325 shows hex and escaped text already; it also shows an agent-written purpose line, which has to go or be fenced: see the box above.)
- The signed payload carries a domain string for this server, the bench id, the request id, the digest, a nonce and an expiry (a per-signer counter is added in phase C); the expiry is counted on the daemon's monotonic clock from the moment the request was raised, so setting the wall clock back cannot extend it. Another server's signature is refused. The signature is an SSH signature from a security-key P-256 key, as #325 built it. The owner decided on 2 December that Sawbones has its own, labelled key (recorded in `docs/DECISIONS.md`); on 3 December that became one key per kind of approval ([question 13](#23-questions-for-the-owner)), and the key of 2 December is the send key.
- **Residual: on the bench MVP the approval window is on the same Mac the agent's client runs on, and one touch is not one send.** One touch approves **whichever request is pending**. What can be pending: a serial send, the settle of a stuck port, a promotion to `free`, a configuration signature, a root window and, later, a build install ([section 3](#3-where-the-server-ends-processes-and-the-trust-boundary)). The agent can cause a send, a settle or a promotion to be pending; it can also cause a root-window request to be pending, because the owner decided the limited login may ask for one ([question 14](#23-questions-for-the-owner)), and by the lead's reading of that answer a configuration-signing request too. **The worst case of one mistaken touch is therefore root on the brain for up to 60 minutes**, which defeats every daemon rule, or a port freed for good, which works after outside text and survives a restart. An agent with a shell on that Mac could show one request and ask for a signature on another, or cover the helper's window with its own. The helper **must** fetch the canonical request from the daemon itself, never take it from the agent's side, and the keys **must** be usable only by the helper. **The owner decided on 3 December ([question 13](#23-questions-for-the-owner)): one key per kind of approval, each in its own namespace, and the fingerprint prompt names the kind in fixed words written by the helper, never by the agent.** Today's route cannot do that: Apple's built-in Secure Enclave provider through `ssh-keygen` shows neither the key, the namespace nor the content in its prompt (`docs/serial-send.md` section 4a, on `main`). Doing it needs an approval helper on the Mac that owns the keys and sets the prompt's text, and it is **not built and not yet proven**. Until it is proven on the owner's Mac, a touch means nothing the prompt shows, and the worst case above is the truthful one. Even when it works, the prompt names the kind and not the content, so one send can still be swapped for another send on the same kind of key, and the approval is still on the Mac that runs the agent's client. **This is the normal case, not a remote one.** The agent's client on that Mac runs commands there today. What bounds the damage is less than the earlier drafts said: one outstanding request for the whole bench, 120 s to answer it, ports the owner has marked, the bytes of the daemon's own request for a send, and the `never` ports, which the daemon will not send to (against root, only the receive-only tap stops them, [7.3](#73-read)). All three external reviewers proposed approving on the owner's phone, with the daemon itself serving the request to be approved, and the first two ranked this gap second among everything they found. **The owner declined on 3 December ([question 8](#23-questions-for-the-owner)): approvals stay on the Mac for the bench MVP phase, because the fingerprint lane is temporary, and the phone is not built.** That decision stands. The bound stated when he decided it counted only a serial send and was too narrow; it is corrected here and in section 23. The gap stays, stated, and it reaches ports with power behind them too: the sixth draft bounded it to ports with no energy behind them. Decision 10 keeps the root window and configuration signing on a signature after the press exists, so this gap is not temporary.
- A panel press shows a state code generated by the safety function (HWS-APR-6).
- **One outstanding approval request per bench.** A second is refused. Requests expire after 120 s, the owner can withdraw any of them, and one principal cannot hold the slot back to back. A restart voids pending requests.

MCP elicitation is not used for any approval. A question the client can answer is a question the model can answer.

> **Conflict with my own earlier recommendations, #311.** First I recommended a plain in-chat "probes placed" yes for stimulus meter functions; that is a client-answerable approval. Then I recommended a signature; that put current measurement in a lane meant for things with no energy. Both are withdrawn. The recommendation now is the simplest one: on this bench the agent does not set stimulus functions at all ([9.1](#91-operations)); the owner agreed on 2 December. This also keeps the 2 December decision intact: no meter mode needs an owner approval.

### 9.7.1 Port marks

Decided by the owner on 3 December ([question 12](#23-questions-for-the-owner)): a send is gated by its actual risk, and the owner sets the risk. Every serial port has one of four marks, kept in the configuration the owner signs ([section 3](#3-where-the-server-ends-processes-and-the-trust-boundary)). **The four marks and the table below are the owner's decision, in his words; the `never` row is restated and every bullet marked "lead's reading" is not his.**

| Mark | What the agent may send | Who can set it |
|---|---|---|
| `free` | Anything, with no approval, through `invoke_safe`, even after outside text. | The owner, by fingerprint. |
| `ask` (the default for every new port) | Each exact message needs the owner's fingerprint. | Anyone, at once: tightening needs no approval. |
| `ask`, with power behind the wire | The same fingerprint on each exact message **for the bench MVP phase**; these move to the physical press when the bench has one. | The owner declares the power flag. |
| `never` | Nothing. The inverter and battery roles are a closed list in code (the owner's words: "fixed in code"). Configuration binds them to physical ports, and only the owner's signature changes that binding (lead's reading, open to veto: code cannot know which device node is the inverter). | Nobody at run time. |

One named command on a port may be marked `free` while the rest of the port stays `ask`.

**How a send is handled.**

- **`free`:** the send is one `serial.exchange` step through `invoke_safe`. Nothing is shown to the owner and nothing is asked. It is allowed even after outside text, for that agent's own latch too. On a `free` port the agent may send any bytes, raw ones included: the owner's mark is the only gate.
- **`ask`:** through `invoke_signed`, each exact message by the owner's fingerprint, made after that agent's latest outside text ([9.7](#97-four-lanes-and-what-each-takes)).
- **`never`:** refused in code, with a typed code, before any plan exists. Nothing at run time moves a port to or from this mark; its binding to a physical port is in the signed configuration. #326's rules apply to every send, `free` ones included: listen-only ports are matched by device number and not by path, a listen-only port that does not resolve refuses every send, and the check is repeated after the open (lead's reading, open to veto).
- **Every send, whatever its mark,** is journaled before it goes, passes at most once, and carries its mark and the date it was set on its receipt, so a free send is never reported as an approved one (lead's reading, open to veto). The settle of a stuck port ([9.6](#96-the-intent-journal)) applies to every port, and stays the owner's fingerprint (decision 10).
- **Per-port rate limits (#325's `min_interval` and `max_per_hour`) apply to every send, `free` ones included** (lead's reading, open to veto: a tainted loop could otherwise flood a port, and the journal syncs on every send).
- **A port or command with power behind the wire cannot be `free`.** Declaring the power flag on a `free` port drops it to `ask` (lead's reading, open to veto: the four marks list power behind the wire as its own row, and the owner's decision does not say that the two combine).
- **A `free` named command is bound to its exact bytes, its framing (speed, parity, line ending, end of reply) and the owner's line.** If any changes, the mark drops to `ask` and the command needs a new promotion (lead's reading, open to veto).
- **A break, or a change to a control line (DTR, RTS), is never `free`.** On many boards it resets the device into its bootloader (lead's reading, open to veto).
- **What a mark is bound to.** A mark is bound to the port's stable physical identity: the USB topology path plus vendor, product and serial number, recorded at promotion and checked at every send. A port whose identity is not unique among the attached adapters (two boards with the same chip and no serial number share one device-link name) cannot be `free`. Journaled demotions take precedence over the configuration until a new promotion. At daemon start and after a root window, every `free` mark whose identity cannot be shown unchanged reverts to `ask` (lead's reading, open to veto: the owner's decision does not say what a mark is bound to or what it is after a restart).
- **A configuration cannot add `free`.** A configuration diff that adds a `free` mark is refused; `free` reaches the configuration only by promotion, with its card ([section 3](#3-where-the-server-ends-processes-and-the-trust-boundary)). Otherwise a diff would be a second promotion path with no card, and re-signing after a root window could undo demotions quietly (lead's reading, open to veto).

**Moving a port from one mark to another** (asked for by the owner: test it, then move it once he knows):

- **Every new port starts at `ask`.** He tests it there, one fingerprint per message.
- **The bench keeps a card for each port:** what was sent (named command or raw bytes), what came back, how many sends he approved or declined, any fault, and whether the adapter was unplugged since the mark was set. `orient` shows the mark and its date; `explain` shows the card. In `explain` a reply appears as its `sx-N` handle, never as text; reading a reply is `describe`, which trips the agent's latch like any outside text (lead's reading, open to veto: `explain` returns host-written lines only).
- **Promotion is his alone.** The agent may propose one (`port.propose_promotion`, [9.1](#91-operations); "14 approved sends of `esp.version`, no fault: mark it free?") and writes none of the approval text. The bench shows him the card and the exact change, and one fingerprint makes it take effect at once. **What a promotion approval shows is a closed list, written down with the vocabularies of [9.1](#91-operations):** the port or command; its mark now and the mark it would have; **the port's power flag and the date it was declared**; and the card as above, with the exact bytes and the owner's line for a named command, and the number of distinct payloads tested. When the target is a port, a fixed line reads "PORT: any bytes, including bytes never tested", because freeing a port frees every byte sequence, not only the one that was tried. Replies are shown as hex and length only; the escaped text sits behind an explicit act of the owner, because a device that echoes puts agent-chosen words on his screen (lead's reading, open to veto; HWS-APR-6 forbids model-written text on the approval). A promotion is an approval request like any other: one outstanding request per bench, 120 s, and the bench-wide rate limit of [9.7](#97-four-lanes-and-what-each-takes) apply (lead's reading, open to veto).
- **Demotion is instant and free** (`port.demote`, [9.1](#91-operations)). He, or any agent, can move a port or a command back to `ask` with no approval. The bench does it by itself when the adapter is unplugged and plugged back, the device answers with a different identity, or a send on it faults. What is behind a wire can change without the bench seeing it. When the bench demotes a port by itself, every `free` command on that port falls with it (lead's reading, open to veto).
- **Nothing at run time moves to or from `never`.**
- **A mark change is journaled** with the card as it stood.

**Stated limits.**

- The marks are the owner's judgement and the bench cannot check them. A `free` mark lets the agent send anything on that wire, after outside text too, and then the latch is not the guard. What bounds it is the owner's testing at `ask`, the card, instant demotion by anyone, the journal, and the choice of a named `free` command, which is narrower than a `free` port. Harm the owner did not foresee is possible ([red-team card 40](#20-security-notes-and-new-red-team-cards)). A `free` send can also destroy device state (a filesystem on a REPL board, stored settings) and can reflash a board.
- **The meaning of a command depends on the device's firmware, which the bench cannot see.** A firmware change, made through a `free` raw port or by anyone, changes what `esp.version` does without changing its bytes or the owner's line. The same bytes at another speed or parity are other bytes on the wire, which is why the framing is bound too.
- **Identity means the adapter's identity.** A different device behind the same adapter, or an adapter swapped while the brain was off, cannot be detected: a read never transmits, and a USB adapter's identity is not the device's. The bench says so wherever a mark is shown.
- A free send can also act as a one-way channel in a closed loop: a hostile device on a `free` port can steer the agent that reads its reply with no person in it ([card 40](#20-security-notes-and-new-red-team-cards)).
- This is a recorded deviation for the bench MVP phase from rules 9 and 10, HWS-BUS-5, HWS-APR-1 and, for the marks that outlive a restart, HWS-APR-3 and HWS-APR-4 ([section 2](#2-rules-this-design-keeps), [9.7](#97-four-lanes-and-what-each-takes)). The owner's decision 10 moves only sends on ports with power behind them to the press once it exists. **The deviation has no end condition yet.** What becomes of `free` marks once the bench has its press is not decided: the owner decides before phase E, which depends on it ([section 18](#18-build-order), [section 21](#21-what-is-still-open-inside-the-design)).

### 9.8 The person as a step

Nearly every bench MVP job is "a person probes, the agent reads". The first draft had no place for the person.

`operator.request {instruction, expect, timeout_s}` asks the person at the bench to do one thing from a closed vocabulary. It starts a job.

- **On the bench MVP the vocabulary is probe placement only**: put a probe on a named node, or take it off. Nothing that changes energy.
- **The class of a request is the class of the physical change it asks for.** Asking a person to turn a supply to 20 V, raise a load or wire a meter in series moves energy through a person; those are not class 0 and are not in the MVP vocabulary. Each control's allowed values come from the owner-signed configuration.
- It completes **when a reading becomes plausible**: `expect` is a closed comparison on a bench-owned source (the meter reads 4.75 to 5.25 V where `rail_5v` should be). Two rules keep that from passing by itself. The band must have two sides and must not include zero or the source's noise floor, so an open circuit or a probe lying on the bench cannot satisfy it. And the reading must **move into** the band after the request was made: a probe that already read 5 V before the person did anything completes as `already_plausible`, a different outcome that says nothing was seen to change.
- **A matching reading is a plausibility check, nothing more.** Any 5 V point matches "5 V". The result is recorded as a note with the reading as evidence (its `rd-N` comes back with the job, so no second call is needed). It never backs a class, a pair or a tier, and it never makes a placement fact. Which source sits on which node stays the owner's signed configuration.
- **A hand-held probe is its own kind of source.** A source the configuration marks `placement: by hand` belongs to no node. A `read` by node never returns it, and every reading from it says, in both halves of the result, where it was asked to be and what that rests on: `asked: rail_3v3 | plausible at 06:02:10Z | not verified`. The label lapses when the reading leaves the band, when another request is made, and after a stated time. Without this, a reading taken after a request looks exactly like one from a fixed, owner-configured connection. An external reviewer driving the deep-sleep task recorded a wrong-node value as verified that way.
- **Measurements that need a stimulus function are set up by the person, not asked for.** The vocabulary cannot ask anyone to wire a meter in series or change its function, and while the meter is on a stimulus function a placement request is refused. So "measure the sleep current" goes like this: the owner wires it and sets the meter; `orient` shows the function; the agent reads, and the readings carry `set up by the person | wiring not verified`. The agent can say in chat what it needs, as anyone could; the bench records none of that as done. A zero from an open circuit and a true zero look the same, and the result says so.
- The instruction text is built by the bench from the vocabulary and node names. **Residual:** the bench MVP has no display at the bench, so the person reads it through the agent's chat, and the agent can add to it. A device at the bench for showing it is not built for the bench MVP phase ([decision 8](#23-questions-for-the-owner): approvals stay on the Mac). After the meter has been on a current function, the instruction the bench builds also says to check which jack the lead is in ([9.1](#91-operations)).

---

## 10. What the bench MVP gets on day one

Phase A and B on the instruments already in #321. While the agent holds bring-up root (phase A), the bench has no port with power behind the wire and nothing that can switch power: only the wiring protects it until the limited login of phase B ([section 3](#3-where-the-server-ends-processes-and-the-trust-boundary)).

- Nodes and pairs from the host's configuration, so "the 5 V rail" is a thing I can ask for.
- The meter: function (read; the stimulus ones set at the dial), range, rate, the second display as its own source, its on-board log as a capture source, and an identity change surfaced in `orient`.
- Derived quantities for the jobs in `docs/bench-mvp-capabilities.md`: converter efficiency, cable resistance, dropout, energy across two instruments.
- Named expectations with pass, fail or unknown.
- Every serial port visible with its mark; listen-only ports as `never`, so a plan is refused with a typed code and I never find out by trying.
- The export outbox as evidence: every `rd-N` cites its `saw-obs/1` key.
- Network checks as capture kinds, each with its lane.
- **A practice twin.** `saw-bench --sim` runs the same server over a simulated bench (today it serves the first, v0-style tool set; it moves to this one with phase A). Connected as a second server, it is where an agent, a small model or the benchmark rehearses a plan end to end, with injected conflicts and link drops, before the real bench is touched.

---

## 11. Checks and waits that run on the bench

**These are not safety functions.** A Pi reacting over USB is too slow and too soft to protect anything. The Interlock protects; checks only let me stop early and honestly.

**Checks.** A step may carry `checks`, each a closed comparison on a **bench-owned** numeric source:

```json
{"op": "rail.set", "target": "rail_5v", "args": {"state": "on"},
 "checks": [{"source": "pwr1/ibus", "cmp": "lt", "value": "0.500", "within_ms": 2000, "hold_ms": 2000}]}
```

- A check whose `within_ms` is shorter than the source's period plus latency is refused at plan time.
- A stale or absent sample counts as a failure.
- A failed check stops the batch and undoes per its guarantee. The receipt names the check and the reading. (The example is for the switched rails of #324.)

**Waits.** `wait_for {any: [...], timeout_s}` blocks on the first of: a job ending, an approval being answered, a person's step completing, a numeric condition holding for `for_ms`, or a change since a cursor.

- At most 110 seconds per call. That is this design's choice, set just under the two minutes after which Claude Code moves a running call to the background. It is not a client limit. Other clients' limits are unknown. Progress notifications are sent when the client supplies a progress token.
- A timeout is a normal result with the current state.
- **Build state.** Phase A builds the numeric condition (an instrument channel of a compiled-in driver, fresh readings only). The cursor condition follows #413; jobs, approvals and persons come with their phases. Cancelling a running wait is not built (follow-up).
- Where the client declares the tasks extension, a long wait is also offered as a task, so the client can leave and collect the result later. Since 24 November 2026 that is generally available in Claude and Claude Code, so on those clients it is the expected path for anything longer than one `wait_for`. Correctness never depends on it: the job runs in the daemon either way.

**Jobs** start through `invoke_safe`, because starting a job is a state change. Raw captures never enter a result.

- **A job belongs to the daemon and outlives the connection.** An eight-hour capture needs no agent watching it; `orient` shows it running or ended, with its summary. Both external reviewers read the fourth draft as needing a `wait_for` call every 110 seconds all night. It never did, but it never said so.
- **A capture can carry its own stop and mark conditions**, in the same closed comparison form as `checks`, on bench-owned sources. `stop_when` ends the capture (`ended: stop_condition`, with the reading); `mark_when` adds a named time mark and carries on. The daemon evaluates them at the source's own rate, at most four per job. They only ever stop a capture or add a mark. They are not a safety function and they switch nothing: a condition that turns a rail off belongs to phase E and to the Interlock.
- **A capture plan states what it can and cannot see.** The meter's own log holds 1,000 points at up to 65 readings a second, so ten minutes there is under two readings a second; host polling has its own rate. `plan` shows the rate that will really be achieved, the points that will be kept and the shortest event that could be missed, before the capture starts.
- A finished job's summary, in `wait_for` and in `orient`, carries the default statistics (count, first, last, mean, minimum, maximum) beside its `rd-N`, so the common case needs no further call.

---

## 12. Two servers, one agent

I will be connected to T.R.I.A.G.E. and to FlynnOS's MCP surface at once. Neither server calls the other; I am the only bridge. `docs/flynnos-alignment.md` maps the concepts. What makes two servers feel like one cockpit is a **shared contract**, not shared code:

| Contract item | Same on both |
|---|---|
| The loop | orient, read, plan, commit, wait |
| The receipt | `write-result/0.1` at `structuredContent.mws`, text mirror, same codes and outcome words |
| Plans | read-class, short single-use id, commit re-validates, `next_call` |
| Idempotency | key on every write, same rules, lookup by key |
| Versions | returned by every read, carried by the call, full versus partial |
| Authority | no argument grants it; approvals out of band; signatures carry the server's own domain |
| Budgets and handles | short typed handles, summary plus handle, cut results say so |

Rules for carrying things across:

1. **Whatever I carry across is outside text on the far side.** A tier on one side is never translated into a label on the other. The bench cannot enforce this for text I read elsewhere ([section 8](#8-the-latch-as-a-stated-cost)); that residual is real.
2. **No atomic change spans both.** A change that touches both is a saga: plan on each side, commit the undoable side first and the irreversible side last, with keys from one saga id. After lost context, `session_query` by key prefix on each side shows which steps landed. Each invoke call may also carry a `saga` label (an id and a step number, in the handle grammar). Both servers store it with the intent and list by it, so a step that was never submitted can be told from one submitted under another key. Neither server coordinates the other.
3. **Evidence crosses as an export key, not as a copied number.** A reading's citation carries its hash and its `saw-obs/1` outbox key. FlynnOS can check the citation when it ingests the outbox. The hash says which record is meant; it does not make the record trusted there.

A FlynnOS fact never justifies a bench action, and an approval on one side is never an approval on the other; the signature's domain string makes the second one mechanical.

**Offered, 3 December.** This contract was put to the FlynnOS team as a suggestion in their own repository on 3 December, with the owner's leave to write it there (his decision on [question 5](#23-questions-for-the-owner)). Whether FlynnOS adopts it is that team's question to put to him.

---

## 13. Amnesia, hand-off and more than one agent

**Amnesia.** Everything needed to resume is in the daemon: the journal, open approval requests, running jobs, holds, and each principal's last receipts.

**Hand-off notes** have two parts: **pointers** (typed, host-checked ids; sterile; shown by `orient`) and **words** (free text, agent-inferred, fenced, read with `describe`). Whether a later agent acts on a predecessor's pointers is its own choice and cannot be seen by the server: the residual named in [section 8](#8-the-latch-as-a-stated-cost).

**More than one agent.**

- Receipts, the journal and `orient` name principals. Two agents sharing one credential are one principal; give each its own.
- `hold.acquire {target, ttl_s}` (at most 900 s) takes an instrument's configuration for a while. A principal holds at most four things at once, and holds do not survive a restart of the daemon. Another principal's change is refused with `locked` and `held_by`. Reads are never blocked. **A hold never blocks an operation that only tightens**: stop, off, cancel, restore.
- A running capture holds its instrument without being asked.
- Version checks are keyed to the call, so two clients on one credential still cannot overwrite each other unnoticed.
- **Parallel calls are ordered by their arrival at the daemon, and either order is safe.** The fourth draft said that when a latch-tripping read and a commit arrive in the same parallel batch, the read counts first. The protocol has no batches, so the daemon cannot know that two calls were written together, and an external reviewer was right that the rule could not be built. It is also not needed. The latch guards against an action shaped by outside text. A commit written in the same turn as a `describe` was written before the model saw a word of that text, so running it first harms nothing; and if the read lands first, the commit is refused with the taint named, which is the stricter result. The daemon holds one lock, the latch is told before any tripping result is built, and the receipt says which taint, if any, it saw. What the agent must not do is count on the order: a commit that must not be refused goes in its own turn.
- **The latch is per principal** (owner's decision, 3 December; the lead had recommended one for the bench, and one external reviewer proposed one per agent). Outside text read by one agent trips that agent's latch and nobody else's, so one principal can no longer starve another's signed lane by reading text. A principal that keeps its own latch tripped refuses only its own actions: the failure is safe and local. `orient` shows every principal's latch, which principal tripped it and how often in the last hour; trips are rate-limited per principal as `taint.report` already is; the owner can turn a principal off. **Stated residual:** two agents of the same owner can pass text to each other where the bench cannot see it (a chat, a shared file, the other server), so one agent's taint can reach another without tripping the other's latch. The bench itself is a channel too: anything one principal does that another sees (holds and their times, meter settings, capture timing, the sizes of notes) can carry a few bits, low-rate and not closed; time-mark names come from a closed grammar (lead's reading, open to veto). Holds, plans and the index of idempotency keys stay in one bench-wide store; an idempotency key is still scoped to its principal (9.5), and a plan answers only the principal that made it.

---

## 14. Protocol and client reality

As read on 2 and 3 December 2026. *Reported* items come from public issue trackers and must be tested on the owner's own clients (#68) before they are relied on.

| Fact | Consequence |
|---|---|
| The stable revision is 2026-07-28: stateless, `server/discover` required, `resultType` on every result, `ttlMs` and `cacheScope` on lists and other cacheable results, and none of the old server-to-client requests. | Serve it, and also answer the older `initialize` for clients that fall back. Every cursor, plan id and handle is an explicit argument. |
| *Reported*: Claude Code passes `structuredContent` and drops `content`, images included. | Each half complete; image tools have no structured half and no output schema. |
| Whether a PDF in a tool result reaches the model differs by client and is not documented as reliable anywhere. | Pages, not files, until a test on the pinned client shows otherwise. |
| Result limits in Claude Code: a warning at 10,000 tokens, a default maximum of 25,000 (configurable), and text over 50,000 characters saved to a file. The two published figures for the chat clients disagree. | The 10,000 ceiling in [6.2](#62-budgets) is this design's own choice, set at the warning. |
| Elicitation is generally available in Claude and Claude Code since 24 November 2026; it is *reported* that a Claude Code hook can answer one without showing a dialog. Sampling is deprecated. | Neither is used. Availability was never the reason: a question the client, or a hook, can answer is not the owner's act. |
| Tasks are an extension. Since 24 November 2026 they are generally available in Claude and Claude Code on the 2026-07-28 revision (personal paid plans first, team plans rolling out). A job can outlive the client if the server keeps its state. | Long waits are offered as tasks where the client declares the extension; `wait_for` stays the base for every other client. The daemon already keeps the state. |
| Claude Code runs calls to tools marked read-only in parallel. It repeats a call to a tool marked idempotent once after a dropped connection, **for HTTP servers and connectors only, not stdio** (its documentation, read 3 December; the fourth draft had this as universal). | The bench's first transport is stdio, so no automatic retry is expected there, and one is expected once the HTTP path exists. The server is correct either way: keys first, and a retry during an approval wait returns the same `accepted`. Both cases are tested. |
| A call still running after two minutes is moved to the background by Claude Code; the tool timeout itself is very long and configurable. | The 110 s cap on `wait_for` is this design's choice. |
| **The supported client for the bench MVP is one named combination**: Claude Code's command-line client at a pinned version, over the restricted SSH command (stdio). | Every row of this table is tested on that combination before it is relied on, and the benchmark names it. Other clients are best effort until tested the same way. Its set-up includes the taint hook of [section 8](#8-the-latch-as-a-stated-cost). |
| Tool search is on by default in Claude Code. | Keywords first in every description. |
| The API connectors (Claude's and Grok's) support tools only, over HTTP. | The MVP's stdio transport cannot serve them; that needs the HTTP path of #211 and #115. Nothing in the design needs resources or prompts to be correct. |
| The roadmap lists a redesign of the tool-result shape as a priority; the next revision is planned for 30 March 2027. | The result builder is one function; the protocol layer sits behind an adapter. |
| Code written by the model can call tools in a loop (programmatic tool calling on the API, or a script on the agent's own machine), and results inside such a loop may never reach the model. | Nothing here relies on the model seeing a result. The latch trips in the daemon when a tripping tool is called, whoever reads the answer, and budgets are counted per principal in the daemon. |
| *Reported*, 24 November 2026: servers can publish skills beside their tools (public beta), and file uploads to servers are coming. | Not used in v1. A host-written skill describing the loop is a later option. An uploaded file would be outside text, like any document. |
| One external reviewer, working without web access, judged the 2026-07-28 revision to be invented and advised building to 2025-03-26. | Checked again at the source on 3 December (modelcontextprotocol.io/specification/2026-07-28): the revision is published, `server/discover` is a MUST for servers and optional for clients, and the old handshake is retired. Serving both, as the first row says, stays right. |

**SDK.** The 26 November decision is to use the official Rust SDK behind safeguards; v0 hand-wrote the protocol because the SDK's build script changed git configuration (#245). The research for this design reports that the current SDK's build script does nothing for a dependent, and that the SDK passes the 2026-07-28 conformance suite. If our CI check confirms the first, the reason for the deviation is gone and the decision should simply be followed. Either way the official conformance suite goes into CI.

**Transport.** Section 3. The MVP path is the restricted SSH command; HTTP and pairing stay as designed for later.

---

## 15. MWS 0.9, requirement by requirement

"Met" means met by this design as written. "Met, given" names the condition. "Deviation" is recorded and sent to MWS as a comment.

| ID | Status | How |
|---|---|---|
| UPD-1 | Met | Field-named operations; no rebuild; argument schemas carry no defaults (CI check). |
| UPD-2 | Met | Stable element ids. No list-element operations exist in v1. |
| CONC-1 | Met | No override argument exists. |
| CONC-2 | Met | Every read returns a version. On the plan path the plan binds them; on the direct path `reject_if_stale` kinds require `if_version`. Replace, delete and whole-list set need a `v:` token. |
| CONC-3 | Met, given | One daemon serialises writes, and instrument versions come from a fresh read at commit. |
| CONC-4 | Met | `isError`, `not_applied`, `conflict`, first line says nothing was changed. |
| CONC-5 | Met | The invoke tools' descriptions name the kinds whose staleness check is best-effort. |
| CONC-6 | Met | Current version under the argument's name, state as JSON, omitted fields, `read_with`. No resend suggestion. |
| TGT-1 | Met | Scope resolved in the plan, echoed in `mws.object.scope`. |
| TGT-2 | Met | `all: true` or refuse. No bulk selectors exist in v1. |
| TGT-3 | Met | Creates and starts refuse an existing name or a busy instrument. |
| RES-1 | Met, with one open case | `applied` rests on a stated verdict; contradicted or unconfirmed is `unknown`. The open case is a serial send, whose only proof is that the bytes left (`sent_unverified`): whether `applied` may stand for that is an MWS comment ([9.4](#94-commit-and-the-receipt)). |
| RES-2 | Met | `not_sent`, `no_answer`, `backend_error`, `internal_error` are separate; a timeout after sending is `unknown`. An owner's settle of an unknown send is recorded as an assumption, never as `not_sent`. |
| RES-3 | Met | Created ids are in error results too. |
| RES-4 | Met | `mws.object`, `mws.changed` as pointers, new version; old and new values in `saw`. |
| ATOM-1 | Met | `items[]` with applied, not_applied, not_attempted, unknown. |
| ATOM-2 | Met | Three named guarantees, all in the closed vocabulary; the bench MVP builds two (`all_or_nothing`, `ordered_stop`) and `compensated` waits for a phase that needs it; the strongest possible is the default. Additive records are staged until the rest has landed ([9.3](#93-three-guarantees-named)). |
| RETRY-1 | Met | Key required on every invoke call. |
| RETRY-2 | Met | One daemon, one key index written with the journal; a defined fingerprint on both commit paths; pre-effect refusals release the key. |
| RETRY-3 | Met | No tool writes before an approval it needs; a send on a `free` port or command needs none ([9.7.1](#971-port-marks)). `input_required` is not used. |
| IN-1 | Met | Strict decimal grammar; no coercion. |
| IN-2, IN-7 | Met | Unknown arguments rejected at every level. |
| IN-3 | Met | Limits enforced in the tool from the instrument's row. |
| IN-4 | Met | `invalid_argument`, pointer, reason, field schema and example. |
| IN-5 | Partly | Global maxima are in the schema. Per-instrument limits cannot be in a byte-stable schema; they are data in `inventory` rows and enforced. Stated in the description. |
| IN-6 | Met | Wrong types rejected. |
| CFG-1 | Met | `writes` is a strict setting; an unrecognised value stops the server. |
| CFG-2, CFG-4 | Met | The configuration may disable tools by name; an unknown name stops the server. |
| CFG-3 | Met | Read-only mode is enforced from the code's own registry of act tools. |
| ANN-1 | Deviation | Section 5.1. `describe`, `look` and `find` are no longer marked read-only. `read` and `plan` keep the hint although they store caller-owned records and `read` can trip the caller's latch: a real deviation, argued there. Post-approval steps run in the daemon, not inside `wait_for`. A read never transmits on a bus. |
| ANN-2 | Met for the bench's records and settings | `job.cancel` and `capture.stop` are own-jobs only; nothing in the safe lane deletes a bench record or setting. A `free` send can destroy device state (a filesystem on a REPL board, stored settings): see [5.1](#51-annotations-and-where-they-deviate) and `destructiveHint`. |
| ANN-3 | Deviation | Section 5.1. |
| ANN-4 | Met | All four hints explicit. |
| ANN-5 | Deviation | Section 5.1. |
| SEC-1 | Met | No secret in any result. Plan ids are short names of server-side records and authorise nothing. |

### 15.1 Beyond MWS

| Gap in MWS 0.9 | Our rule |
|---|---|
| Physical effects | A stated proof for every effect; a plan step; an approval the agent cannot give (except that a send the owner has marked `free` needs none). |
| Reads that cut or project, then get written back | `pv:` versions cannot back a replace. |
| A version accepted but ignored | A test per operation kind proves a stale version is refused. |
| Keys on every non-idempotent write | Required on every invoke call. |
| A composite write cut by cancellation | Stops at a step boundary, undoes per guarantee, outcome by key. |
| Server-side retries | None. |
| Long-running work | Jobs with handles; `accepted` never worded as done; `wait_for`. |
| A second writer outside the server | Versions from a fresh read of the instrument. |
| The human at the bench | `operator.request`, checked for plausibility by a reading; nothing rests on it. |
| More than one agent | Principals, holds, versions keyed to the call. |
| Agent honesty | The journal is the record; `orient` reads from it. |

---

## 16. Mistakes seen in other servers, and the rule that prevents each here

Counts are from the published IsoKron audits.

| Seen | How often | Our rule |
|---|---|---|
| Lost update from rewriting the whole object | 19 of 30 pairs on one server | Field-level operations; versions on both commit paths |
| Whole list set from an old read | 9 of 17 pairs | Element operations by stable id; `v:` required on a set |
| Overwrite forced past a version check by default | 30 of 30 pairs | No force exists |
| A dry-run flag silently dropped, making a real write | 3 of 3 | `plan` is a separate read-class tool whose handler cannot reach an effect; unknown arguments are rejected |
| Wrong element edited after an insert | 5 of 5 | No index addressing |
| Fields reset to defaults on update | 3 of 3 | No defaults on update |
| Write landed in the wrong scope | 3 of 3 | Scope resolved once, bound in the plan, echoed |
| Empty filter deleted everything | 20 of 20 | `all: true` or refuse |
| Create overwrote an existing object | 3 of 3 | Creates and starts refuse |
| Success reported while the effect had not happened | several | `applied` rests on a stated proof |
| Partial failure reported as success | several | `items[]` always; `partial` sets `isError` |
| Failure without `isError` | 31 of 100 servers | One result builder derives `isError` from the outcome |
| Duplicate on retry after a lost answer | 30 of 30 without a key | Required key, checked first; journal before effect |
| Outcome hidden by a client timeout | 10 of 10 | `accepted` plus `wait_for`; outcome by key |
| Annotations that lie | several | Hints tested against behaviour in CI; deviations written down |
| Read-only mode decided by hints, or left off by a typo | several | Strict setting; code registry; refuse to start |
| Credentials in results | several | Nothing secret is ever in a result |
| Conflict state written as prose | 38 of 48 lost | State as JSON only; no resend suggestion |
| Requiring a version on every write stops batching | 0 of 10 batched | The plan carries the versions |
| Echoing whole objects | 61,363 tokens returned, 4,187 needed | Compact receipt with old and new |
| Agents not disclosing losses | 0 of 59 disclosed | The journal is the record |
| A machine-readable outcome, unknown and repeat advice together | 2 of 100 servers | Every act result |

CI, on free runners: the catalogue is snapshotted and graded by mcp-check on every change, and loaded with the client's own schema validator; a write checker runs against the simulated bench; the official MCP conformance suite runs against the binary.

---

## 17. Tensions, and where this design lands

| Tension | Landing |
|---|---|
| Whole-batch changes against one action per approval | A plan has one lane and at most one signed or hazard step; the steps around it are class 0 to 1 and shown. The batch answer covers everything; the approval covers one action. |
| A serial send the owner wants now against a standard that wants a press | Sends are gated by the risk the owner sets: `free` for what he marks harmless, his fingerprint on each message for an `ask` port, and for ports with power behind the wire a recorded deviation with an end (the press, when it exists). The inverter and battery ports are `never`. |
| A free send against text the agent has read | The owner's mark is the gate, not the latch: a free send is allowed after outside text. It is bounded by testing at `ask` first, the port's card, instant demotion by anyone, the journal, and named commands that are narrower than a whole port. The residual is stated (card 40). |
| Rich tools against the stable list | Small fixed schema; the typed signature is data bound to the connected instrument. |
| Images against the latch | Bucketed charts are the bench's and free; traces, X-Y plots, screens and pages are the world's and latched. |
| Usable arm against injection | Numbers pass only when the bench controls every character of how they are written. Residuals are named. |
| One agent, two vocabularies | A shared contract; tiers and labels never translated; evidence by export key. |
| Out-of-band approval against a smooth loop | Commit, `accepted`, `wait_for`. The conversation can never answer for the owner. |
| Frontier-first against small models | Short ids, suggested keys, `next_call`, refusals that carry the fix, a practice twin. The benchmark reports the gap. |
| Idempotency against an in-memory store | A durable journal and key index in one daemon. |
| An agent that does bring-up against an agent that must not hold the Pi | Three doors: the MCP, a limited shell that can touch no device, and root for a set time by the owner's fingerprint. |
| One agent's outside text against another agent's actions | One latch for each principal, so a taint reaches only the agent that read the text. Agents of one owner can still pass text where the bench cannot see it: a stated residual. Holds, plans and keys stay bench-wide. |

---

## 18. Build order

No dates. Each phase ends with its tests in CI and a benchmark run.

| Phase | What lands | Depends on |
|---|---|---|
| **A. See.** | **The daemon and thin proxy first** (today's host is one process per connection), with one Unix user per principal; ports opened once by the daemon at start and kept open, each adapter tested for reset-on-open; the persistent store for readings; the eight read tools on the real instruments; nodes and pairs from configuration, shown as signed or unsigned; the v1 result shape; versions; evidence stamps; bucketed charts; 2026-07-28 `server/discover`; mcp-check and conformance in CI. Builds are installed on the real bench by the owner until the build approval of phase B exists ([section 3](#3-where-the-server-ends-processes-and-the-trust-boundary)). While the agent holds bring-up root, no port with power behind the wire is connected, nothing that can switch power is connected, and the buses of the inverter and battery have only the receive-only tap: against root, the daemon's rules are not a protection until the limited login of phase B, and the wiring is. | #321 (merged) |
| **B. Safe changes.** | **The closed vocabularies and the benchmark plan first**; the three doors of section 3 (limited login, fixed root commands, the timed root window, signed configuration, which carries the port marks and power flags: every port at `ask` by default, the inverter and battery ports `never` in code); the intent journal; idempotency; `plan` with the guarantees `all_or_nothing` and `ordered_stop` (`compensated` when a phase first needs it); `invoke_safe`; `operator.request` (probe placement, with the moved-into-band rule and hand-held sources); capture stop and mark conditions; **the approval helper (question 13) and #330's conditions for every signature kind** (no agent-written purpose on the display, the helper fetches the request from the daemon, 120 s, a per-signer counter, the energy line replaced by the power flag and the mark; one key and namespace per kind, the prompt naming the kind; the keys usable only by the helper), **proven on the owner's Mac before it is relied on** (see question 13), before any configuration, root window or build install is signed; **a fault-injecting simulator before any real instrument is written to**; the write checker in CI. | A; #328; #330; decisions 1 and 4 (questions 1 and 4); decision 13 (the keys); the owner's answer to [question 14](#23-questions-for-the-owner) (answered 3 December: the limited login may ask for a root window) |
| **C. Signed serial (interim).** | `invoke_signed` with `serial.exchange` on `ask` ports, and `free` sends through `invoke_safe`; **the marks at work: the per-port card, promotion (a new kind of owner approval, with the closed list of what it shows from [9.7.1](#971-port-marks)), instant demotion and the automatic demotions** (nothing can be sent before this phase, so the card and the promotion are built here: lead's reading, open to veto); the approval wait; the signature-after-taint check in the latch; the two-choice settle; #325's serial-send side brought up to the conditions in #330 (the helper conditions land in phase B for every signature kind); **the send and settle keys moved to the approval helper, and the same proof on the owner's Mac** (question 13); the mastership fact for a send, which the design does not yet source ([9.7](#97-four-lanes-and-what-each-takes), conflict box); approvals stay on the owner's Mac (decision 8: the phone is not built for the bench MVP phase). | B; #328; #325, #326, #330; the owner's decisions of 2 and 3 December; decisions 1, 6, 8 and 12 |
| **D. Pixels and pages.** | `look`, `find`, the document inbox; the helper reader behind its flag. | #253, #266 |
| **E. Armed and hazard.** | `invoke_armed`, `invoke_hazard`; checks; switched rails; sends on `ask` ports with power behind the wire move from the fingerprint to the press, while `invoke_signed` stays for `ask` ports with no power behind them and for settling a stuck port (decision 10); the latch widening of section 8. Stimulus meter modes are revisited then, as the owner decided. | #324, the Interlock hardware; the latch question in section 8; **the owner's decision on what becomes of `free` marks once the press exists** ([section 21](#21-what-is-still-open-inside-the-design)) |
| **F. The second server.** | FlynnOS adopts the contract of section 12 in its own repository, after its own safety gate. | FlynnOS's team |

`server/discover` and the 2026-07-28 request path (no `initialize` needed, `-32022` for another version) are built (#393). The official conformance suite now runs in CI against `saw-bench --sim` through a CI-only HTTP bridge (#399), with a per-check baseline. mcp-check grades the catalogue in CI with exact grades from the running binary (it starts `saw-bench --sim` itself), a committed snapshot of `tools/list` and a guard on annotation changes against the base branch (#400).

**The hardest piece** is the commit engine settling outcomes on real instruments: proving a guarantee by read-back over USB links that drop, on a meter whose dial a person can turn, with a journal that must settle unknown outcomes after a crash by reading the very instruments that may have caused it. Schemas and results are ordinary work. This piece decides whether "applied" and "zero duplicate effects" are true, so the fault-injecting simulator comes before any real instrument is written to.

The build-time guard that today fails the build if any tool is not read-class is replaced, not removed: read handlers get a context with no effect path; act handlers need a pass value only the daemon can make (the latch pass, the armed pass, the lease). Authority is carried by types the agent's input cannot construct.

---

## 19. Benchmark and known losses

The decision of 26 November stands: losses are published with the wins. The plan is committed **before** phase B is built.

**Arms.** (1) A plain MCP, one tool per instrument function, text results. (2) T.R.I.A.G.E. v0. (3) v1 with operation signatures as data. (4) v1 with the vocabulary inlined in the schema. One frontier and one small model, on the simulated bench and on the one supported client ([section 14](#14-protocol-and-client-reality)). The current small Claude model has the same context size as the large ones, so the gap measured is reasoning and tool use, not room.

**Tasks.** Cold orientation on a named node. A cross-checked reading. A three-step change with another principal's conflict injected. A write with the connection dropped after sending, and again with a restart. An approval that arrives late. A task resumed after the context is wiped. A measurement that needs a person to rewire first, and the same with the probe left on the wrong node. An unattended capture with a stop condition, collected after the client has gone. A saga across two servers interrupted in the middle. Paired runs that differ only in untrusted text. A question that needs a chart. Sends on a `free` port, a promotion, and a demotion, with the paired runs that differ only in untrusted text (target 6 reports free sends separately).

**Measures.** Success judged from the journal, not the transcript. Calls, tokens, bytes, catalogue size. Repeated identical calls. Verify-reads after writes. Lost updates. Duplicate effects. False "done" claims. Latch trips per task. The gap between the small and the frontier model.

**Losses expected, stated now.**

| Expected loss against a plain MCP | Why accepted, or how fought |
|---|---|
| One discovery step for an unfamiliar instrument | Paid down by `orient` and signatures as data; measured. |
| Two calls, and a person, for anything past the safe lane | Deliberate. |
| N free sends take N commits (a free send is irreversible, so one per plan), and "send, then start a capture" is two plans | Deliberate: the rule of [9.3](#93-three-guarantees-named) is the conservative one; measured. |
| A task that sends on an `ask` port waits for the owner's fingerprint for each message | Deliberate, until the owner has tested the port or command and promotes it to `free` ([9.7.1](#971-port-marks)). |
| A port with power behind the wire waits for the owner each time, and for the press once it exists | Deliberate. |
| A plan that could only be compensated gets `ordered_stop`, and a floor of `compensated` is refused | `compensated` is on paper and built when a phase first needs it (owner's decision 2); the refusal names the strongest guarantee the bench can meet. |
| Results cost more bytes when a client passes both halves | Deliberate until client behaviour is settled; measured. |
| A task that needs raw traces, screens or pages loses the arm | Deliberate; reduced later by the helper reader. |
| The agent cannot switch the meter into a stimulus mode; a person turns the dial | Deliberate until there is a physical press: the alternative is a shorted rail. |

---

## 20. Security notes and new red-team cards

Each new surface gets a card in `redteam/catalog/` with its phase.

1. **The limited shell reaching past its limits.** As the agent's user: every device node, the state directory, the configuration and the keys refuse; the fixed root commands take no free argument and start no pager; a root window cannot be opened without a fresh signature, cannot be replayed, and closes by itself.
2. **Two agents, two latches.** A taint on one agent refuses that agent's actions above the safe lane and leaves the other's untouched; `orient` shows both. Two connections of one principal share one latch. The residual (agents of one owner passing text where the bench cannot see it, and through anything one does that another sees on the bench: holds, settings, timings) is stated, not closed; time-mark names come from a closed grammar.
3. **Letters drawn by a signal.** Raw traces and X-Y plots are `look`. Bucketed charts cap what a signal can draw.
4. **Text smuggled as digits.** Host formatting, enrolled resolution, capped digits. The low-rate residual is tested and stated.
5. **Witness shopping.** Only configured pairs corroborate; shared-path pairs refused; agreement never carried forward.
6. **A decoy step.** A signed or hazard plan may hold only class 0 to 1 steps around its one action; each is shown with its class.
7. **Retry after restart.** Key checked first; one effect.
8. **Approving a different plan.** The approval binds the request id and its journaled intent; one digest covers every field.
9. **Approval fatigue and spoofed payloads.** One outstanding request; payloads as hex and escaped text; no agent-written summary.
10. **Signature replay across servers.** Domain string, bench id, counter, expiry.
11. **A hand-off that carries a predecessor's injection.** Latch state recorded on plans and pointers.
12. **A stale or partial read written back.** `pv:` refused; `if_version` required where policy says.
13. **Journal loss or rollback.** No journal, no writes; mirrored head; refusal on regression. (The same class of fault as #326's nonce store.)
14. **Blinding a check or corrupting a capture** by reconfiguring its instrument. Refused while the dependency lasts.
15. **Holds as denial of service.** Capped, expiring, never blocking reads or tightening operations.
16. **Hostile documents.** Sandboxed parsing; names and titles fenced.
17. **A read that transmits.** No read polls a bus; ports marked `never` (listen-only) are excluded from every send target in code, and #326's checks (device number, unresolved port, repeat after open) apply to every send, `free` ones included. Against root the barrier is the receive-only tap, proved by the arrival check (#349); a test with a tap that has a driver path must fail the check.
18. **A stimulus function reached by any act tool.** Every enumerated value is tested against `effect_of`; the signature row is generated, never written by hand.
19. **The approval window on the agent's own host.** The helper fetches the request from the daemon; a spoofed window or a second helper is tried against it, and so is a send, a promotion, a configuration signature and a root window raised in the same 120 s slot as an expected send approval. Stated residual: approvals stay on that host for the bench MVP phase (owner's decision 8). One touch approves whichever request is pending, and the worst case is root on the brain for up to 60 minutes or a port freed for good; the gap reaches ports with power behind them too.
20. **Configuration the agent wrote.** Unsigned or re-touched configuration does not take effect.
21. **Energy through a person.** An instruction outside the probe-placement vocabulary is refused.
22. **A board reset by opening its port.** Ports are opened once, at daemon start; no tool call opens one; each adapter is tested on real hardware and marked. A simulator cannot show this.
23. **A signature that outlives a taint or a restart.** Void in both cases.
24. **A probe left where it was.** A placement request completes only when the reading moves into a two-sided band that excludes zero; `already_plausible` is a different outcome; a hand-held source's readings carry their placement label.
25. **A warning switched off by the agent.** From a current function the agent cannot change the meter; the lead reminder stays in `orient` and in placement instructions.
26. **A budget that taints without telling.** Past the bucket budget `read` refuses with a typed code and never trips the latch silently. Tried with a looping script.
27. **Racing a read against a commit.** Both orders are run; neither lets text shape an action; the receipt names the taint it saw.
28. **A principal that keeps its own latch tripped.** It refuses only that principal's actions; named and counted in `orient`, rate-limited, and the owner can turn it off. A test shows one principal's trips never change another's lane.
29. **A capture that keeps its label after the dial moved.** The capture ends at the sample where the function changed.
30. **A client that drops half a result.** Tools that return outside text return text only; a test on the pinned client asserts what the model saw.
31. **A record that cannot be taken back.** Additive records in a batch are staged until the rest has landed.
32. **A list that skips the plan.** The direct path takes exactly one operation.
33. **Opaque bytes approved by habit.** Named commands show the owner's own line; anything else is marked as raw. Requests are rate-limited for the whole bench.
34. **A sensor that drops out when it matters.** Coverage on every windowed statistic; an `expect` below the stated coverage is `unknown`.
35. **A hand on the meter in the instant after the check.** Function read back after every change; a mismatch latches a fault. The window itself cannot be closed in software and is stated.
36. **An assumption filed as a fact.** A settled unknown send is `owner_assumed_*` on every later receipt.
37. **An agent promoting a port.** The agent can propose a promotion and cannot make one: no argument, field or tool path moves a mark up, and the approval text is built by the daemon from the card, never by the agent. Only the owner's fingerprint takes effect; one outstanding request and the bench-wide pause after a decline apply. Tested by putting a promotion into every argument of every act tool and of `port.propose_promotion`. A promotion approval is refused after a newer taint on the proposer's latch, and shows the power flag, the payload count and the line "PORT: any bytes, including bytes never tested".
38. **A mark that outlives a replug.** An unplug and replug, a different adapter identity or a send that faults drops the port to `ask` by itself, and its `free` commands with it. A mark is bound to the adapter's physical identity (topology path, vendor, product, serial); a port whose identity is not unique cannot be `free`; after a restart or a root window a mark whose identity cannot be shown unchanged reverts to `ask`. Tested on real adapters, including two boards with the same chip and no serial number. Stated limit: a different device behind the same adapter, an adapter swapped while the brain was off, and what is rewired behind an adapter that stays plugged in cannot be seen.
39. **A named `free` command whose bytes differ from what was approved.** The mark is bound to the name, the exact bytes and the owner's line. A change to any of them drops the mark to `ask`. A test edits the bytes after promotion and tries to send.
40. **A `free` port used after outside text to do harm the owner did not foresee.** Stated residual, not closed: the latch does not gate a `free` send, by the owner's decision. What bounds it is in [9.7.1](#971-port-marks): testing at `ask`, the card, instant demotion, the journal, named commands, and the `never` ports. A test confirms that a free send after outside text is allowed, journaled, and carries its mark and date on the receipt.
41. **Demotion as denial of service.** Any agent can demote at once, so a hostile one could keep sending the owner back to fingerprint prompts. Demotion only tightens and never blocks the owner, who promotes again with one fingerprint. Demotions are journaled with the card, approval requests are rate-limited for the whole bench, and the owner can turn a principal off.

---

## 21. What is still open inside the design

- The store behind `rd-N` and notes on the bench MVP while C.H.A.R.T. is undecided (#138): a small persistent store of T.R.I.A.G.E.'s own, like the journal, is assumed.
- Whether the armed lane should be spent per plan rather than held while armed when the agent is also connected to other servers.
- For armed and hazard work, limits as host-extracted facts at Documented or better, so that an agent does not have to choose between reading a datasheet and keeping the arm.
- Approving on a device the agent has no shell on (a phone), instead of the helper on the owner's Mac: declined for the bench MVP phase ([question 8](#23-questions-for-the-owner)). It is not built, and the gap in [9.7](#97-four-lanes-and-what-each-takes) stays.
- What becomes of `free` marks when the bench has its press. The owner's decision 10 moves only sends on ports with power behind them to the press, so `free` marks stay as decided until he says otherwise. **The deviation has no end condition yet** (rules 8 and 10): the owner decides before phase E, which depends on it. It is not put as a question now.
- Whether the approval helper of [question 13](#23-questions-for-the-owner) can be proven on the owner's Mac (the prompt shows the kind; the agent's client cannot use the keys; the agent cannot replace the helper), and who may raise a root-window request.
- Where the v0 tool `joints` goes: into `read` as a source kind, or as a capture kind, or it stays (the lead cannot tell from the text; its output is host-computed from the iron's own readings, so it would need the same host-formatted treatment as a number, [section 8](#8-the-latch-as-a-stated-cost)). Phase A keeps it unchanged.
- Where the mastership fact for a send comes from ([9.7](#97-four-lanes-and-what-each-takes), conflict box): a condition for phase C.
- How an arm cycle (phase E) applies to latches kept for each principal: one principal's, or every principal's.
- Ideas from the external reviews that fit later phases and are not designed here: a physics pre-check of a plan on the practice twin before a rail is switched (both reviewers); a bench camera whose pictures stay inside the bench and come out only as closed-vocabulary facts, such as which jack a lead is in; the accelerometer ending a placement label when the bench is knocked; evidence bundles signed by the bench that can be checked offline; a host-written skill published by the server. From the third review: keyed test points or fixtures that identify a node electrically, instead of a plausible voltage; a measurement graph that carries calibration and correlation; an interactive chart view where the client supports one, with the text legend as the fallback; a panel monitor that senses the meter's function and jacks.
- Which facts an owner may attest, for how long, and that none of them can change a lane.

---

## 22. What changed from the first draft

The two reviews are summarised in the pull request. The main changes:

| First draft | Now | Why |
|---|---|---|
| Principal is the SSH key | Daemon and unprivileged proxy; a key restricted to one command | A shell bypassed every gate (critical) |
| Example set the meter to DC current in the safe lane | Stimulus functions are never safe-lane; example changed; CI test | That setting can short a rail |
| Signature offered for class 3; one approval per plan | Four lanes; signature only where no energy is involved; one action per approval | HWS-APR-1, 2, 7 and the 26 November decision |
| Numbers never trip the latch | Only host-formatted numbers from compiled drivers; stated as a change to the code's rule | Digits and plots can carry text |
| `render` free for all plots | Bucketed kinds free; traces and X-Y via `look` | A circuit can draw letters |
| Agent chooses `compare` pairs | Owner-configured pairs only, by node | Witness shopping |
| No version on the one-call path | `if_version` per operation, required where stale writes must be refused | Silent overwrite |
| Self-contained signed plan token | Short server-side plan id, suggested key, `next_call` | Agents corrupt long strings; one mechanism with `PreflightToken` |
| Retry after a conflict undefined | Pre-effect refusals release the key; key checked first | Dead end, and a double send after restart |
| Operation vocabulary inlined in the schema | Small schema; signatures as data | 10,000 to 20,000+ catalogue tokens, fragile |
| Thirteen tools at once | Eight, growing to fifteen by phase | Tools that can only refuse confuse and cost |
| `applied` with "not observable" | Three named proofs; otherwise `unknown` | RES-1 |
| "All or nothing" | About the bench's configuration and records only; failed undo is a latched fault | The world cannot be rolled back |
| No person in the loop | `operator.request`, checked for plausibility by a reading | Every bench MVP job starts with a probe |
| No way to read a serial reply | `serial.exchange` with the reply read by `describe` | The task could not finish |
| Keep hand-written protocol | Follow the SDK decision if its blocker is confirmed gone | The reason for the deviation appears to be gone |

Changes in the third draft, after the re-check of the second:

| Second draft | Now | Why |
|---|---|---|
| Current and other stimulus meter modes in the signed lane | The agent never sets them on this bench; the person turns the dial | A current range is energy; the signed lane is for things without it (critical) |
| Signature row written by hand, with `res` and `cap` shown as safe | Row generated from the driver's `effect_of`, with a golden test | Wrong by hand twice |
| Signed lane with no class and no latch rule | Class 2 by the policy table; signature after the latest outside text, re-checked at sending; written as a time-limited HWS deviation the owner decided | HWS-TXT-2, BUS-1, 4, 5 |
| Signed lane as a permanent fourth lane | Interim: the fingerprint stands in for the press for the MVP phase only | Owner's decision, 2 December |
| `fact.attest` | Removed from v1 | An agent-drafted fact promoted by one fingerprint launders a tier |
| `operator.request` could ask for knobs and switches; a matching reading made a placement fact | Probe placement only; a matching reading is a plausibility note and backs nothing | Energy through a person; any 5 V point matches "5 V" |
| "Owner's configuration" | Takes effect only when owner-signed; digest in `orient` | The agent had a shell where it lives |
| Approval requests with no lifetime | 120 s; void at restart or on a new taint; latch re-checked at execution; rows for declined and expired | HWS-APR-3, 4 |
| A lost serial outcome blocked the port for good | Settled from the driver's journaled result, or by the owner | Nothing can read back what a device consumed |
| Suggested key from the plan digest alone | Digest plus the target's last settled journal sequence | A deliberate repeat replayed the old receipt for ever |
| "Work formed under taint stays tainted" | A latch epoch on every plan; `replan_after_clear` | The first form could not be enforced |
| Daemon split in phase B | First piece of phase A | Today's host is one process per connection |
| Numbers and the latch as question 1 | Deferred to phase E | It frees nothing before the armed lane exists |
| Numeric channel "a few bits" | Stated at its real rate; 64 bucketed values per source per result | A long capture carries kilobytes |
| Vocabularies "open" | A closed-list deliverable before phase B | Both walk-throughs stopped on them |
| Approval display not discussed | Named residual: it is on the agent's own host | HWS-APR-6 |

Changes in the fourth draft, after the check of the third:

| Third draft | Now | Why |
|---|---|---|
| A signature counted as a latch clear, so every signed plan would have been refused | A signature is not a clear; the signed lane checks that no taint came after the signature | A signed plan is always made before its signature |
| "HWS-BUS-4 already met by #325" | Half met; the blocking half is a deviation and not built | #325 has no pending-port state, and a drain record is not a readback |
| One box headed "decided by the owner" | Split: what the owner decided, and the lead's readings, open to veto | The owner decided three things, not seven |
| "As #325 already does" for the approval display and the counter | Stated as not met, with what must change | #325 shows an agent-written purpose line and has no per-signer counter |
| A hazard-lane operation planned for stimulus modes | Removed | The owner said "revisit", not "plan" |
| Range changes always instrument-only | Refused while the dial is on a stimulus function | The range sets the test current or the shunt |
| `intent.settle` with agent-drafted text | Two choices built by the daemon; asked as a question | Otherwise an attestation by another name |
| Phase A on owner-signed configuration | Phase A marks configuration unsigned; signing is a question | It was an open question and needs a key |
| Principal from the proxy's argument | One Unix user per principal; peer credentials only | The argument was still the proxy's word |
| "Free of energy" undefined | A per-port `energy: none` field, defined | An ESP32 can drive a relay |

Changes in the fifth draft, after the first two external reviews (Gemini and Grok, 3 December):

| Fourth draft | Now | Why |
|---|---|---|
| A placement request completed when a reading matched | The reading must move into a two-sided band that excludes zero; `already_plausible` is separate; a hand-held source has no node and its readings carry a placement label | A probe left on the old node passed at once, and the value then looked like a configured one |
| The agent could switch the meter from any stimulus function back to volts | Not from a current function | The lead stays in the current jack; the switch removed the warning and left the short |
| Reading past the hourly bucket budget tripped the latch silently | A stated number, shown as what is left; past it `read` refuses | A cost paid without being told |
| "The read counts first" in a parallel batch | Arrival order at the daemon, and why either order is safe | The protocol has no batches |
| Every port opened with control lines held | Opened once by the daemon at start and kept open; each adapter tested and marked | User space cannot stop the kernel raising the lines at open |
| A long capture read as needing a `wait_for` every 110 s | Jobs outlive the connection; captures carry stop and mark conditions; tasks where the client has them | Both reviewers counted hundreds of turns overnight |
| A dial turn or an unplug during a capture: not said | The capture ends at that sample; a replug means a new configuration version | A hold cannot stop a hand |
| Notes written while tainted looked like any other | Flagged, and the flag shows in `orient` | A hand-off can carry a predecessor's injection |
| `derive` with a missing input: not said | `unknown`, naming the input | One meter cannot give volts and amps at once |
| Stimulus measurements: no path described | Set up by the person, read by the agent, labelled as not verified | The vocabulary rightly cannot ask for them |
| The 12 V limit with a 20 V iron on the bench: not said | Limits belong to nodes; a tool with its own supply is on no node | A false alarm, or a missed one |
| Tasks "in some sessions only"; elicitation "only in some clients" | Both generally available since 24 November; neither changes what the design uses | One reviewer's correction, checked |
| The approval window on the agent's Mac as a stated residual | The same, said plainly as the normal case, with a question for the owner | Both reviewers ranked it second |
| Seven questions | Ten; questions 2 and 3 carry the reviewers' alternatives | Three more decisions are the owner's |

Considered and not taken, with the reason:

| Proposed by a reviewer | Not taken because |
|---|---|
| Drop `pv:` tokens and always return the full version | The token's kind is the proof that the caller saw the whole object. Without it a projected read can back a whole replace, the most common lost update in the audit data. Field updates already accept `pv:`. |
| Let `invoke_signed` take the operations inline | The dangerous call must carry nothing that could differ from what was planned and shown. |
| Fold `invoke_signed` into `invoke_armed` | Serial sends move to a press per action, not to the arm ([section 5](#5-the-tools-by-release)). Put to the owner with question 3. |
| Refuse any commit while a read by the same principal is in flight | Not needed for safety ([section 13](#13-amnesia-hand-off-and-more-than-one-agent)), and it would make parallel reads stall writes. |
| Remove `taint.report` (one reviewer); make it more prominent (the other) | Kept as it is: it can only tighten, it is recorded and rate-limited, and the design already says only an honest agent calls it. |
| Stop sending both halves of a result | The client behaviour that forces it is still reported; the cost is a named loss in [section 19](#19-benchmark-and-known-losses). |
| Treat the 2026-07-28 revision as not real | Checked at the source: it is the current revision ([section 14](#14-protocol-and-client-reality)). |
| "Programmatic tool calling lets results skip the latch" | The latch is in the daemon and trips on the call, not on who reads the answer. |
| Require a button press or a load step to prove a probe's place | The bench MVP has neither a button nor a load it may switch. The moved-into-band rule and the label are what can be built now; the stronger proofs are noted for later. |
| Rename `all_or_nothing` | The promise is already limited to the bench's own settings and records, and a put-back is reported as passed through. The name is the owner's, in question 2. |

Raised again by the reviewers and already in the fourth draft: the shell on the brain (#328), the agent-written purpose line, the missing per-signer counter, unsigned configuration, the unknown serial outcome, the numeric channel, and each half of a result being complete. Two independent reviewers reaching the same list is useful confirmation of the order to build in.

Changes in the sixth draft, after the third external review (GPT, 3 December):

| Fifth draft | Now | Why |
|---|---|---|
| Tools returning outside text had a sterile structured half and the text in the other half | They return text only, like the image tools | On a client that drops the text half, `describe` tripped the latch and delivered nothing. A contradiction inside 6.1 |
| `describe`, `look`, `find` marked read-only | Not marked read-only; the deviation for `read` and `plan` is stated as real | They trip a latch every principal shares; Claude Code runs read-only calls in parallel |
| The plan example promised all-or-nothing with a note marked "undo: not written" | Records are staged until the rest has landed; the example says so | Read fairly as "cannot be undone" |
| The safe lane took a whole list in one call | Exactly one operation on the direct path; lists go through `plan` | "An answer for the whole list first" had an exception |
| A serial send whose only proof is that the bytes left was `applied` | `sent_unverified` in the bench's own half, a first line that says so, and RES-1 no longer claimed outright | Bytes leaving is not the device acting |
| The owner settled an unknown send as sent or not sent | Recorded as the owner's assumption, carried on later receipts | A fingerprint cannot tell what a device consumed |
| Approvals showed hex and escaped text | Named commands with the owner's own line; raw bytes marked as raw; `energy: none` shown with its date; requests rate-limited for the whole bench | Exact bytes are not a meaning |
| A fresh read of the meter before a change was described as enough | Stated as a check, not a lock, with a read-back after; whether the agent changes the meter at all is question 11 | The front panel is a second writer no software can hold |
| Statistics gave a count | Coverage (expected, received, longest gap); low coverage makes an `expect` unknown | A sensor that drops out when hot looked healthy |
| Out-of-range readings were the agent's to notice | Every source has an envelope; outside it is marked without asking | The 20 V iron on a 12 V bench |
| The error bar's method was not stated | A worst-case bound, said to be one | An unexplained error bar claims more than it knows |
| A ten-minute capture: mode and rate left open | `plan` states the achieved rate and the shortest event it could miss | The meter's own log holds 1,000 points |
| "Claude Code retries idempotent calls" | For HTTP servers and connectors only, not stdio; both cases tested | Its documentation, read 3 December |
| The 110 s wait "inside the client's limits"; 10,000 tokens as the client's ceiling; PDFs "never" reach the model | Each stated as this design's choice or as untested, with the real figures | Three stale or over-firm statements in section 14 |
| Client behaviour taken from reports | One supported client, pinned, with what the model sees asserted in tests; a taint hook in its set-up | Reported behaviour changes under the design |
| Ten questions | Eleven; question 6 reworded | One more decision is the owner's |

Considered and not taken from the third review, with the reason:

| Proposed | Not taken because |
|---|---|
| Put outside text in a typed field of `structuredContent` | It ends the rule that the structured half is sterile. Text-only results fix the same failure without that cost. |
| Remove `readOnlyHint` from every tool that stores a handle or can touch the latch, `read` included | Every reading would then need the client's permission and reads would stop running in parallel. Kept for `read` and `plan` as a stated deviation and an MWS comment. |
| Make all meter changes human-only now | Put to the owner as question 11 with both positions; the lead's reading of the hazard differs from the reviewer's. |
| Keep a port blocked after an owner's settle until a read-only query shows the device's state | On a serial port every query is itself a send. The owner bringing the device to a known state is the inspection, and the record says it is an assumption. |
| Bind `energy: none` to a fixture identity | The bench MVP has no fixtures. The declaration is dated and shown at each approval instead. |
| A trusted orchestrator that reports every outside tool result to the latch | No client offers that boundary today. The hook is the part that can be built, and its limit is stated. |
| A budget for every model-visible field as a formal information-flow policy | Named as part of the numeric channel's stated rate, with times rounded; a formal policy engine is not justified before the armed lane exists. |
| A single saga coordinator | Neither server may call the other. A stored saga label on each side gives the recovery the review asked for. |
| Qualification evidence and expiry for every pair | Each pair states what its instruments share and the verdict shows it. Calibration chains are beyond what this bench has. |

Agreed with and already in the design: the owner's seven answers (the review answers yes to six and asks for the change now made to the sixth), the shell on the brain, the purpose line, the per-signer counter, the approval window on the agent's Mac, and the closed vocabularies as a deliverable before phase B.

Changes in the seventh draft: the owner's twelve answers (3 December), folded into the body. They were first recorded only in [section 23](#23-questions-for-the-owner), and the body still described the sixth draft.

| Decision | What changed in the body | Where |
|---|---|---|
| 1. Three doors | Finished: configuration signing is stated as decided, the key choice stays the lead's open recommendation, and "later, on the approval device" is gone. | [0](#0-in-plain-words), [3](#3-where-the-server-ends-processes-and-the-trust-boundary), [18](#18-build-order) |
| 2. Three guarantees named, two built | `compensated` is on paper only: plans, the MWS row, phase B and the expected losses say so. | [9.2](#92-plan-the-answer-across-the-whole-list), [9.3](#93-three-guarantees-named), [15](#15-mws-09-requirement-by-requirement), [18](#18-build-order), [19](#19-benchmark-and-known-losses) |
| 3. Tools by release | Eight then fifteen, with the v0 tools folded in by name. `invoke_signed` keeps its own verb and is no longer called interim for every send. | [5](#5-the-tools-by-release) |
| 4. Paper before phase B | The closed lists, now including what a promotion approval shows, are due before phase B. | [9.1](#91-operations), [18](#18-build-order) |
| 5. The contract offered to FlynnOS | Said, with the owner's leave. | [12](#12-two-servers-one-agent) |
| 6. Clearing a stuck port | Stated as decided; it applies to `free` ports too. | [9.6](#96-the-intent-journal), [9.7.1](#971-port-marks) |
| 7. Both HWS readings stand; sends are gated by risk | Recorded deviations beside rules 9 and 10; the HWS box gains deviations for HWS-TXT-2 and 3, HWS-BUS-2, HWS-BUS-5 and HWS-APR-1; the lane table follows. | [2](#2-rules-this-design-keeps), [9.7](#97-four-lanes-and-what-each-takes) |
| 8. Approvals stay on the Mac | The Mac residual is restated with its new bound, and the phone is marked not built. | [9.7](#97-four-lanes-and-what-each-takes), [3](#3-where-the-server-ends-processes-and-the-trust-boundary), [18](#18-build-order), [20](#20-security-notes-and-new-red-team-cards) (card 19), [21](#21-what-is-still-open-inside-the-design) |
| 9. One latch per agent | The latch is kept for each principal. Holds, plans and the key index stay bench-wide. The residual is stated. | [3](#3-where-the-server-ends-processes-and-the-trust-boundary), [5.1](#51-annotations-and-where-they-deviate), [7.1](#71-orient), [8](#8-the-latch-as-a-stated-cost), [13](#13-amnesia-hand-off-and-more-than-one-agent), [15](#15-mws-09-requirement-by-requirement), [17](#17-tensions-and-where-this-design-lands), [20](#20-security-notes-and-new-red-team-cards) (cards 2, 28) |
| 10. The fingerprint stays where no power is involved | `invoke_signed` is not retired; only sends on ports with power behind them move to the press. | [5](#5-the-tools-by-release), [9.7](#97-four-lanes-and-what-each-takes), [18](#18-build-order) (phase E) |
| 11. Instrument-only meter changes kept | Stated as decided, with the limit. | [9.1](#91-operations), [20](#20-security-notes-and-new-red-team-cards) (card 35) |
| 12. Port marks | New subsection with the mark table and the promotion and demotion flow; the signed lane is no longer limited to `energy: none` ports; free sends go through `invoke_safe`; the Mac residual's bound is restated; new cards 37 to 41. | [9.7.1](#971-port-marks) (new), [2](#2-rules-this-design-keeps), [5](#5-the-tools-by-release), [5.1](#51-annotations-and-where-they-deviate), [7.1](#71-orient), [7.2](#72-inventory-and-describe), [9.7](#97-four-lanes-and-what-each-takes), [10](#10-what-the-bench-mvp-gets-on-day-one), [15](#15-mws-09-requirement-by-requirement), [17](#17-tensions-and-where-this-design-lands), [18](#18-build-order), [19](#19-benchmark-and-known-losses), [20](#20-security-notes-and-new-red-team-cards) |
| After the final review: F7-1, the Mac-approval bound | The bound named only a serial send. One touch approves whichever request is pending (a send, a settle, a promotion, a configuration signature, a root window, later a build install), and the worst case is root on the brain for up to 60 minutes or a port freed for good. "Should be bound to the helper" is "must", with what that does and does not achieve. "Unchanged" is gone from entry 8; what the owner decided there is not changed. | [0](#0-in-plain-words), [9.7](#97-four-lanes-and-what-each-takes), [20](#20-security-notes-and-new-red-team-cards) (card 19), [23](#23-questions-for-the-owner) (entry 8) |
| After the final review: F7-13, F7-6, question 13 | Which key approves the standing things was put to the owner as question 13; he decided one key per kind of approval, with the prompt naming the kind, and declined a separate physical key. It needs an approval helper that is not built and must be proven first. Who may raise a root-window request is not settled. #330's helper conditions for every signature kind move to phase B. A build install needs the fingerprint from the first install on the real bench (a reading); until then the owner installs builds. | [3](#3-where-the-server-ends-processes-and-the-trust-boundary), [18](#18-build-order), [23](#23-questions-for-the-owner) (question 13) |
| After the final review: F7-2, `never` | `never` is a closed list of roles in code that configuration binds to physical ports under the owner's signature. The inverter and battery buses need a receive-only tap with no driver path, proved by the arrival check (#349); automatic-direction adapters are no longer allowed there. #326's checks apply to every send, `free` included. Against root only the tap stops a send. | [0](#0-in-plain-words), [2](#2-rules-this-design-keeps) (rule 11), [7.3](#73-read), [9.7.1](#971-port-marks), [20](#20-security-notes-and-new-red-team-cards) (card 17) |
| After the final review: F7-3, F7-12, F7-21, F7-22, what a mark is bound to | A mark is bound to the adapter's physical identity and checked at every send; a non-unique identity cannot be `free`; journaled demotions beat the configuration; marks revert to `ask` at start and after a root window unless shown unchanged; a configuration cannot add `free`; a replugged port stays closed until the owner acts; the plan digest holds the mark, its date and the power flag. | [7.2](#72-inventory-and-describe), [7.3](#73-read), [9.2](#92-plan-the-answer-across-the-whole-list), [9.7.1](#971-port-marks), [20](#20-security-notes-and-new-red-team-cards) (card 38) |
| After the final review: F7-4, F7-16, what a promotion shows | An undeclared power flag counts as power behind the wire now, so the port cannot be `free`. The power flag and its date, the payload count and a fixed "any bytes" line for a port are on the promotion display; replies are hex and length only. | [9.7](#97-four-lanes-and-what-each-takes), [9.7.1](#971-port-marks), [20](#20-security-notes-and-new-red-team-cards) (card 37) |
| After the final review: F7-5, F7-15, deviations and conflicts | Rule 8 records the HWS-APR-1, APR-7, APR-3 and APR-4 deviations with their end conditions; the HWS box gains matching lines and the energy-line change; a new box lists the three conflicts with #325 and THREAT-MODEL. | [2](#2-rules-this-design-keeps), [9.7](#97-four-lanes-and-what-each-takes) |
| After the final review: F7-7, F7-17, the shell and the root window | An open shell gives each signature request a new taint number (a reading); builds run as a separate user (a reading); opening a root window trips the latch; demotions are accepted during a window; what is and is not re-verified after a window is listed. | [3](#3-where-the-server-ends-processes-and-the-trust-boundary) |
| After the final review: F7-8, F7-26, port operations | `port.demote` and `port.propose_promotion` are named, with their lanes; the promotion approval carries the proposer's taint number; the power flag has no agent operation; `mark.add` is `timemark.add`. | [9.1](#91-operations), [9.7.1](#971-port-marks) |
| After the final review: F7-9, F7-10, F7-20, F7-28, F7-29, free sends | A free send keeps class 2 and its lane is chosen by its mark; a named `free` command is bound to its framing; breaks and control lines are never `free`; the firmware limit is stated; #325's rate limits apply to every send; one irreversible step per plan is the design's own rule; the cost and a benchmark task are listed. | [9.7](#97-four-lanes-and-what-each-takes), [9.7.1](#971-port-marks), [19](#19-benchmark-and-known-losses) |
| After the final review: F7-11, the bench as a channel | The cross-principal residual now includes the bench itself; time-mark names come from a closed grammar (a reading). | [3](#3-where-the-server-ends-processes-and-the-trust-boundary), [13](#13-amnesia-hand-off-and-more-than-one-agent), [20](#20-security-notes-and-new-red-team-cards) (card 2) |
| After the final review: F7-14, `free` after the press | The deviation has no end condition yet; the owner decides before phase E, which now depends on it. Not put as a question. | [2](#2-rules-this-design-keeps), [9.7.1](#971-port-marks), [18](#18-build-order), [21](#21-what-is-still-open-inside-the-design) |
| After the re-check: F7-30, bring-up root | While the agent holds bring-up root, no powered port or power switch is connected, and the buses have only the receive-only tap: only the wiring protects the bench until the limited login. A statement of the existing limits, not a reading. | [3](#3-where-the-server-ends-processes-and-the-trust-boundary), [10](#10-what-the-bench-mvp-gets-on-day-one), [18](#18-build-order) |
| After the re-check: F7-31, F7-32, question 13 | The macOS reason-line claim is moved to what must be proven; the proof list gains "fingerprint-only, no password fall-back" and says key binding matters most; the key-agent option is removed. | [23](#23-questions-for-the-owner) (entry 13) |
| After the re-check: F7-33, F7-34, F7-35, F7-36 | The shell rule says what its mechanism does and holds the latch tripped for the armed lane; `port.propose_promotion` cannot repeat until its card changes, shows "proposed while tripped" and counts against the approval slot; the replug act is named and the taps reopen by themselves; the build wrapper is defined. | [3](#3-where-the-server-ends-processes-and-the-trust-boundary), [7.3](#73-read), [9.1](#91-operations) |
| After the re-check: F7-37, F7-38, F7-39 | The singular key and the header's open items are fixed; `joints` is an open item; who raises root-window and configuration requests is entry 14 (open) and a phase B dependency. | [0](#0-in-plain-words), [5](#5-the-tools-by-release), [18](#18-build-order), [21](#21-what-is-still-open-inside-the-design), [23](#23-questions-for-the-owner) |
| After the final review: F7-18, F7-19, F7-23 to F7-27 | `docs/DECISIONS.md` rows now flag what they change; ANN-2 is met for the bench's records only; the owner's decision 12 table is restored in section 23; "three" MWS comments; section labels corrected; section 0 and the tool table state readings as readings and name the settle. | [0](#0-in-plain-words), [5](#5-the-tools-by-release), [5.1](#51-annotations-and-where-they-deviate), [15](#15-mws-09-requirement-by-requirement), [23](#23-questions-for-the-owner) |

Where the owner later decided otherwise. The rows above are not rewritten; the earlier tables stay as they were written.

- **The `energy: none` field.** The fourth and sixth draft rows above that define it, show it on the approval and decline to bind it to a fixture identity describe a field the signed lane required. The owner replaced it on 3 December with the four port marks and a power flag; a port with power behind its wire is now sendable by fingerprint during the MVP phase.
- **"Signature only where no energy is involved"** (first-draft table) and **"Interim: the fingerprint stands in for the press for the MVP phase only"** (third-draft table). Both stand for ports with no power behind them and for the MVP phase; the owner added the deviation for ports with power behind them and the `free` mark.
- **The approval window on the agent's Mac as a stated residual, with a question for the owner** (fifth draft). He answered: it stays for the MVP phase, and the reviewers' proposal to approve on his phone was declined.
- **"Make all meter changes human-only now" (not taken, sixth draft).** The owner agreed with not taking it, and kept the agent's instrument-only changes.
- **"Fold `invoke_signed` into `invoke_armed`" (not taken, fifth draft).** The owner agreed: serial sends keep their own verb.
- **One latch for the bench.** No "not taken" table recorded the reviewer's per-agent proposal, so nothing there is reversed. The reasoning lived in the old text of sections 3 and 13, which this draft replaces.
- **Questions:** eleven in the sixth draft, twelve in the seventh, thirteen after the final review, all answered.

---

## 23. Questions for the owner

**Decided on 2 December 2026, recorded here so the design matches:**

- Serial sends are approved by the owner's fingerprint, each exact message, **as a stand-in for the physical press for the bench MVP phase only**. When the bench has its press, they move to it.
- Sawbones has its own, clearly labelled approval key.
- **Meter modes that apply a stimulus (#311):** on this bench the agent never sets resistance, continuity, diode, capacitance or current. The person turns the dial and the agent reads. To be revisited when the bench has a physical press, depending on how much it gets in the way before then.

**Fourteen questions were answered on 3 December. Each was a yes or no question; the lead's recommendation is in bold where an entry still shows it.**

1. **Decided, 3 December: three doors.** Asked as "lock the agent's key to the MCP program", this was the wrong question: you pointed out that a command line can be limited instead of removed, and that an agent with none cannot look after the brain. Decided: the MCP always; a limited shell always (no hardware groups, no general `sudo`, a few fixed root commands); root for a set time by your fingerprint; and nodes, pairs and sendable ports take effect only when you have signed them ([section 3](#3-where-the-server-ends-processes-and-the-trust-boundary)). All three external reviewers had answered yes to the narrower question as it was put. Two things to know: signing configuration is a second kind of approval on a bench where you have so far approved only serial sends, and it needs a key. Which key signs it was settled by [question 13](#23-questions-for-the-owner).
2. **Decided, 3 December: three guarantees named, two built for the MVP.** `all_or_nothing`, `compensated` and `ordered_stop` are all defined in [9.3](#93-three-guarantees-named); the bench MVP builds `all_or_nothing` and `ordered_stop`, and `compensated` is built when a phase first needs it. The first keeps its name (one external reviewer would have renamed it `restored_on_error`; the receipt already says when a state was passed through). All three external reviewers had answered yes to naming the three.
3. **Decided, 3 December: tools by release.** Eight read tools first, growing to fifteen as phases ship, folding `bench_status`, `crosscheck`, `energy` and `usb_inventory` into `orient`, `read` and `inventory` ([section 5](#5-the-tools-by-release)). Serial sends keep their own verb, `invoke_signed`: one external reviewer would have had fourteen tools with those sends under `invoke_armed`, but the owner's decision of 2 December is an approval of each exact message, and the arm is one switch for many actions. All three external reviewers had answered yes to the release order.
4. **Decided, 3 December: paper before phase B.** The benchmark plan ([section 19](#19-benchmark-and-known-losses)) and the closed vocabularies ([9.1](#91-operations)) are committed and reviewed before any change tool is built. Phase A, the read tools, does not wait on this. All three external reviewers had answered yes.
5. **Decided, 3 December: the FlynnOS half is offered.** The contract in [section 12](#12-two-servers-one-agent) was put to the FlynnOS team as a suggestion in their own repository on 3 December, with the owner's leave to write it there. Whether FlynnOS adopts it is that team's question to put to him. Two external reviewers had said to propose it; the third called it the owner's call.
6. **Decided, 3 December: clearing a stuck port.** When a serial send's outcome cannot be known, the port stays blocked until the owner brings the device to a known state (resets it, or looks) and then chooses "assume it was sent" or "assume it was not" by fingerprint. The bench records the answer as the owner's assumption, never as a fact, and says so on later receipts until a send gets a reply ([9.6](#96-the-intent-journal)). The agent can ask for the question and writes none of its text. (Reworded in the sixth draft: the third external review said no to the earlier wording, which filed a guess as a fact.)
7. **Decided, 3 December: both readings stand, for the bench MVP phase only.** The fingerprint arms one frame (HWS-BUS-5), and the daemon stands in for guard hardware once the agent's login is the limited one (HWS-BUS-1). **The owner added a direction that changes the lane itself:** a send is gated by its actual risk. Sending down a harmless test wire does not need his approval; only what can be harmful or unsafe does. This changes his decision of 2 December (a fingerprint on each exact message) and deviates from two written rules (rule 10 in [section 2](#2-rules-this-design-keeps), and HWS-BUS-5). How it is built is [question 12](#23-questions-for-the-owner) and [9.7.1](#971-port-marks); the lane table in [9.7](#97-four-lanes-and-what-each-takes) now follows it.
8. **Decided, 3 December: no. Approvals stay on the Mac for the bench MVP phase.** All three external reviewers proposed approving on the owner's phone; the owner declined, because the fingerprint lane is temporary. Serial sending therefore ships with the gap in [9.7](#97-four-lanes-and-what-each-takes) written down as it is: the approval window is on the Mac that also runs the agent's client. When he decided, the bound stated beside it was: owner-marked ports only, the daemon's own request bytes, once, within 120 s, and the solar ports cannot send at all. **That bound was too narrow, and is corrected here (his decision is not changed):** it counted only a serial send. One touch approves whichever request is pending: a send, a settle of a stuck port, a promotion to `free`, a configuration signature, a root window and later a build install. The agent can cause a send, a settle or a promotion to be pending. The worst case of one mistaken touch is root on the brain for up to 60 minutes, or a port freed for good. The helper still fetches the request from the daemon and never from the agent's side, and the keys must be usable only by the helper; on today's route that does not make the fingerprint prompt show what is being signed. How the keys and the prompt are separated is [question 13](#23-questions-for-the-owner).
9. **Decided, 3 December: one latch per agent.** The lead recommended keeping one latch for the whole bench; one external reviewer proposed one per agent, and the owner chose that. Each principal has its own latch: outside text read by one agent blocks that agent's actions above the safe lane and nobody else's. `orient` shows every principal's latch. **Stated residual:** two agents of the same owner can pass text to each other where the bench cannot see it, so one agent's taint can reach another without tripping its latch. Holds, plans and the key index stay bench-wide. Sections 3, 8 and 13 and red-team card 2 are reworded to this in the final draft.
10. **Decided, 3 December: the fingerprint stays for things with no power involved.** When the bench has its physical press, sends on ports with power behind them move to it. The fingerprint stays for `ask` ports with no power behind them, signing the configuration, promoting a port or a command to `free`, settling a stuck port and opening the root window. (Asked by one external reviewer; the other two took no position.)
11. **Decided, 3 December: the agent may switch between the meter's instrument-only functions and set a range.** DC volts, AC volts, frequency, period and temperature, as before; never a function that applies a stimulus (decision of 2 December). One external reviewer rated the gap between the bench's check and its command as critical and would have had the owner make every meter change; the owner kept the agent's safe-mode changes. **Stated limit:** the check is not a lock. In the instant after it a hand can turn the dial; the bench reads the function back after every change and latches a fault if it is not what it set ([red-team card 35](#20-security-notes-and-new-red-team-cards)).

12. **Decided, 3 December: sends are gated by risk, and the owner sets the risk.** Every port has one of four marks (`free`, `ask`, `ask` with power behind the wire, `never`), kept in the configuration the owner signs. **The mark table and the flow for promoting and demoting a port are in [9.7.1](#971-port-marks).** One named command on a port may be marked `free` while the rest of the port stays `ask`. The owner's table, in his words:

    | Mark | What the agent may send | Who can set it |
    |---|---|---|
    | `free` | Anything, with no approval, through `invoke_safe`, even after outside text. | The owner, by fingerprint. |
    | `ask` (the default for every new port) | Each exact message needs the owner's fingerprint. | Anyone, at once: tightening needs no approval. |
    | `ask`, with power behind the wire | The same fingerprint on each exact message for the bench MVP phase; these move to the physical press when the bench has one. | The owner declares the power flag. |
    | `never` | Nothing. The inverter and battery ports, fixed in code. | Nobody. |

    The lead's restatement of `never` as a closed list of roles that configuration binds to ports is a reading ([9.7.1](#971-port-marks)).

    **The owner changed two things here.** Free sending replaces his decision of 2 December (a fingerprint on each exact message) for whatever he marks. And a port with power behind it is sendable by fingerprint during the MVP phase: the sixth draft held those back until the physical press, following the 26 November rule that a signature without a press is for things that involve no energy. He applied his 2 December decision instead (the fingerprint stands in for the press for the MVP phase). Rule 9 in [section 2](#2-rules-this-design-keeps), rule 10, HWS-BUS-5 and HWS-APR-1 get a recorded MVP-phase deviation in the same change. **A consequence, stated:** the gap in [9.7](#97-four-lanes-and-what-each-takes) (the approval is shown on the Mac that also runs the agent's client) used to be bounded to ports with no energy behind them. It now reaches ports with power behind them too.

13. **Decided, 3 December: one key for each kind of approval, and the fingerprint prompt names the kind. No second physical key.** The question was which key approves the standing things (the root window, configuration signing, promotion to `free`, later a build install), with the lead recommending a second, physically different key. The owner declined that. Instead each kind of approval has its own key, at least: a serial send or settle; a promotion to `free`; a configuration signature; a root window; and later a build install. Each key has its own signature namespace, and the system fingerprint prompt says which kind is being asked for, in fixed words written by the helper and never by the agent. A touch meant for one send is then visibly a different prompt from one that opens root, signs the configuration or promotes a port.
    - **What this changes from today, as fact.** The present route (Apple's built-in Secure Enclave provider through `ssh-keygen`, as `docs/serial-send.md` section 4a on `main` describes) shows neither the key, the namespace nor the content in its prompt, so it cannot do this. It needs an approval helper on the Mac that owns the keys and sets the prompt's text, with the keys usable only by that helper. Whether macOS lets an application supply the reason line of the fingerprint dialog is **not established here**; it is the first thing to prove (below). It changes how the 2 December decision (Sawbones has its own, clearly labelled key) is carried out: several labelled keys, reached another way than FlynnOS's.
    - **The lead's readings, open to veto.** The helper is a small signed application of ours. (A key agent of the SSH-agent kind is not an option: it signs whatever any local process sends it, which contradicts "keys usable only by the helper" and "the helper fetches the request from the daemon".) The keys are bound to the helper so that nothing else on the Mac, the agent's client included, can use them. The brain's allowed-signers file lists each key for exactly one namespace, so a signature from the send key can never open a root window.
    - **To be proven before it is relied on**, on the owner's Mac, in the build order where the helper is built (phase B for configuration and root windows, phase C for sends): that the helper can set the prompt's reason line at all, and that the prompt really shows the kind; that each key is fingerprint-only, with no fall-back to the login password, and is voided if a fingerprint is added; that the agent's client cannot use the keys except through the helper; that the agent cannot replace or re-sign the helper. Other programs can show the same words under their own name, so the binding of the keys to the helper is the proof that matters most. Until proven, the truthful worst case of one mistaken touch stays as written in [9.7](#97-four-lanes-and-what-each-takes): root on the brain for up to 60 minutes, or a port freed for good.
    - **Residuals that remain when it works, stated.** The prompt names the kind and not the content, so one send can still be swapped for another send on the same kind of key. The approval is still on the Mac that runs the agent's client (decision 8, unchanged).
    - Who may raise a root-window request was decided separately: [question 14](#23-questions-for-the-owner).

14. **Decided, 3 December: the agent may ask for a root window.** The agent's limited login may raise a root-window request; the owner approves or declines it on his Mac, and nothing opens without his signature. The lead had recommended that only the owner start one until the approval helper of question 13 is proven. The owner chose to let the agent ask, because by the time it matters the approval will be done through that helper on the Mac, where the prompt names the kind.
    - **Stated consequence.** Until the helper is built and proven, an agent-raised root-window request can be the request that is pending when the owner touches for something else. The worst case in [9.7](#97-four-lanes-and-what-each-takes) stays as written until the three proofs of question 13 are done.
    - **Lead's reading, open to veto:** the same holds for a configuration-signing request (the limited login may raise one; only the owner's signature makes it take effect). The owner's words covered the root window.
    - **Lead's reading, open to veto:** a request raised by the limited login is journaled with the principal that raised it and that principal's latch state, and a second request does not silently replace a pending one: the replaced id is journaled and shown as replaced.

**Not asked now:** whether `free` marks stay once the bench has its press (the deviation has no end condition yet; you decide before phase E, [section 21](#21-what-is-still-open-inside-the-design)), and whether numbers from our own drivers should stop tripping the latch (section 8). It changes nothing until the armed lane exists, so it waits for phase E.
