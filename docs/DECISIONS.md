# Decision log

Decisions made by the project owner, newest round last. The design document carries the reasoning; this file is the short record. Reversals are kept on purpose.

## 25 November 2026, first round

| Topic | Decision |
| --- | --- |
| Brain | Raspberry Pi 5 4 GB for the pack. The spare Home Assistant Yellow goes to the fixed bench and gets an NVMe drive. |
| Meters | Both in phase 1: a Bluetooth handheld and a built DC meter module. |
| Vehicle | Build our own K-line and CAN pod first, writing new firmware and protocol code as needed. |
| Mic array and radio | Build both, firmware in Rust wherever chip support is ready. One bought SDR stays as the reference. |
| Camera | An aimed camera first; hand-pointed is fine. A 360 camera waits. |
| Soldering | The agent coaches from iron telemetry and video, then proves joints electrically. |
| Knowledge store | A ground-up Rust rebuild on IsoKron's principles, designed for the agent first, with no duty to match kronicle-lite. Private and local. The EG4 inverter is the first device in it. |
| Solar read path | Solar Assistant's MQTT first. Native port drivers stay on the roadmap, and the EcoFlow Delta Pro gets a driver too. |
| Safety layer | Interlock is the physical-safety layer. It builds on existing open source if any fits, otherwise Rust from the ground up. |
| Module shape | A 42 mm grid and USB-C for now, open to change after more module research. |
| MWS Rust kit | Decide nearer 16 December 2026, when the MWS 0.9 comment window closes. |
| Standing rules | Every line gets a "build it cheaper and better" check. The build order is dogfooded: early tools build later tools. |

## 25 November 2026, second round

| Topic | Decision |
| --- | --- |
| Name | Sawbones is the working name. Still open to change. |
| LoRa pair | Moved from phase 1 to phase 2. Phase 1 stands at about $933 with the NVMe drive. |
| Security testing | Transmitting and active testing are allowed against owned gear on the owner's property. Jamming stays out. No exploit or malware code. |
| Rust rule | Rust where it makes sense. A tool that exists only in C or Python is used as it is. A port needs a reason and a test. |
| Approvals | Matched to danger in five hazard classes. Readings and touch-safe actions need no prompt. Hazardous or hard-to-undo actions need the owner's yes each time. |
| Trust rule | A hardware write rests only on facts that are measured or owner-attested. |
| 48 V bank | Touch-safe by voltage but not by energy. Anything that could short it is hazard class 3. |
| Repo | A public repo, `rafe-walker/sawbones-labs`, Apache-2.0. It can move to its own account later. |
| Roadmap | The phased build timeline is not laid out in the GitHub Project until three outside adversarial reviews have been worked through. (Done on the same day; P0 was then opened.) |

## 25 November 2026, after review round 1

| Topic | Decision |
| --- | --- |
| Review response | Four outside reviews worked through. Verdicts and changes are in [reviews/review-round-1-response.md](reviews/review-round-1-response.md). |
| P0 | A new first phase: all scaffolding, software and firmware that needs no hardware. |
| Hardware in software | P0 also designs, simulates and tests the hardware as files, on GitHub runners and on the Mac, and ends in a blueprint pack that can itself be re-checked and improved. |
| Bench Core | The first hardware is a much smaller Bench Core, dogfooded rung by rung, brain first. The seven-rung proposal awaits the owner's yes. |
| Custom code | Our own firmware and software wherever possible, in Rust where it makes sense. |
| IsoKron code-read note | Not published. What was needed from it is already in the design. |
| Parked idea | An overhead-aircraft module (ADS-B). |

## 26 November 2026

| Topic | Decision |
| --- | --- |
| P1 | Rungs 1 to 7 of the Bench Core are phase 1. (Superseded the same day by the roadmap re-cut below: P1 is the bench proof of the Interlock.) |
| Buying | Amazon, from any seller. Watch the delivery estimate; nothing a month out. This replaces the US-stock question for the bench. |
| Merging | Claude merges and deploys once it has reviewed the change and all checks pass. |
| Reference meter | No meter bought for P1. The voltage reference module and the meter on hand cover the low-voltage Bench Core. A safety-rated meter waits for bank or mains work. |
| Cooling | Designed, simulated and tested in P0: aluminium as a heat spreader, and a fan switched by a temperature sensor. |
| Peak-heat charging | Not a design driver. The bench is rarely at peak ambient for long, and the pack can cool down and charge indoors. The thermal work targets running electronics, not charging at 45 C. |
| Before ordering | Every part is cross-checked against the parts it connects to and the build as a whole. The table is `docs/bench-core-cross-reference.md`; the checks behind it are in `research/round-5-parts-cross-check/`. |
| Work size | Agent work outside the cross-check is cut into small pieces, one crate or one check each, pushed early, so work can stop at any point without loss. |
| Solar Assistant run | The first run of the ingest on the real unit moves to 27 November. |
| Roadmap | P0 and P1 are cut into numbered stages, P0.1 to P0.8 and P1.1 to P1.7. Each stage is a milestone and ends in a check-in item: what the owner sees working and what he decides. No dates; order comes from what each stage needs first. See `docs/ROADMAP.md`. |

## 26 November 2026, roadmap re-cut

| Topic | Decision |
| --- | --- |
| P1 narrowed to bench proof of the Interlock; P2 = make it mobile; funding stage after P1 | P1 is now "Prove the Interlock on the bench": the Pi 5 running C.O.R.T.E.X., RP2350 trust root, the independent watchdog cut (#144), the operator panel, rail A/B switches into a lamp or resistor load, a bench supply, an RS485 loopback for the bus guard, a voltage reference and the cheap handheld meter, and a logic analyzer. Six exit tests each produce recorded evidence for the HWS 0.1 rows and the technical report. A new stage, "Funding and credits", sits between P1 and P2 and does not start before P1 exits. P2 is "Make it mobile": the S.A.W. pack, the hub, the modules, field use, LoRa and the T.A.B.L.E. camera. Reasoning: hardware data, and so the research paper, arrives sooner, and less money is at risk before the safety design is proved. The site technical report is published now; the arXiv or formal submission waits for P1 hardware data. The old Bench Core rungs 5 to 7 (DC meter, comms pod, investigation) move to P2.2 to P2.4. |

## 26 November 2026, design review round 2 (two of three reviews in)

Tracked in #166. The plugin and store index design itself is written up after the third review.

| Topic | Decision |
| --- | --- |
| Plugin reviews | Every agent-written plugin change gets a second, clean-room review before merge: a separate model that sees the diff, the spec and the test results, never the data that triggered the change. The owner's yes is needed only when a change touches permissions or hazard classes. This narrows the earlier merge rule for plugin changes. |
| Field fixtures | A recording captured in the field can only test that a decoder rejects bad input cleanly. What a frame means comes only from a second instrument or from the owner. |
| Split-key changes | One pull request may change a decoder or its safety tests, never both. CI enforces it. Changing the safety tests needs the owner's yes. |
| Device-reported tier | A new trust tier between measured and documented. Numbers a device reports about itself are evidence about itself; they can back a class 2 action only when one of the bench's own instruments agrees. |
| Too clean to be true | Each module manifest states its sensor's noise floor. A stream quieter than physics allows is flagged as stuck. |
| Panel shows what it approves | The trusted display shows the action and a short code for the state it was checked against. Any change voids the approval. |
| Index headline metric | How close a small model gets to a large one using the index. |
| Plugin logs and reports | Plugins emit structured logs and health counters the agent can read. The agent can spot problems in a plugin and file a report, so plugins and the product improve. See #166 for the shape. |

## 26 November 2026, review round 2, approvals and battery limits

| Topic | Decision |
| --- | --- |
| Approval scale | Approvals scale with risk. Repo work (code, docs, tests, simulation, CI, merges) needs no panel or phone approval; agent-written plugin changes still get the clean-room reviewer. Signed approvals (panel press, or a phone passkey for anything not involving energy) start when testing on the real Pi starts, and cover what runs on the device: installing core releases, plugin permission growth, native installs, and operator attestations. Nothing here may slow early development. |
| Battery protection limits | Class 3, not class 4: the agent may propose a change, and it happens only after the owner confirms it with a physical panel press for that one action. Charge voltages are also class 3. The review document said class 4; the repo's design document (class 3) was right. Class 4 stays: mains work and string switching. |
| Round 2 capture | No separate response document. Review round 2 changes are work items #167 to #180 in their roadmap stages, plus comments on the affected items; summary in #166. |

## 26 November 2026, the trust-root chip

| Topic | Decision |
| --- | --- |
| Trust-root microcontroller | Keep the RP2350. It costs about a dollar, the firmware already builds for it in CI with Rust, it has signed boot, OTP, TrustZone and glitch detectors, and it shares a toolchain with the RP2040 pods. The published breaks ([THREAT-MODEL.md](THREAT-MODEL.md) section 4a) all needed the board on the attacker's bench. A different general-purpose part (STM32, NXP LPC55, Nordic nRF) has the same class of published glitch attacks; a lockstep safety part (TI Hercules, Infineon AURIX) costs several times more and has weak Rust support. Neither is worth it now. |
| The external cut | Required before any real power switching. A separate watchdog part, about a dollar, with its own supply monitor, asks the RP2350 questions; the relay stays on only while the answers come back right and on time. A frozen, glitched or misbehaving RP2350 drops the rail by itself. It must work with any controller chosen later. Tracked in [#144](https://github.com/rafe-walker/sawbones-labs/issues/144). |
| Later add-ons | Not now. A secure element for module keys, if key secrecy is ever needed. A second controller from a different maker that must agree before an output turns on, decided in P1. |

## 26 November 2026, names, T.R.I.A.G.E. and the field toolkit

| Topic | Decision |
| --- | --- |
| Names | Pack S.A.W. (Sensory Agent Workstation); bench T.A.B.L.E. (Test, Assembly, Build & Lab Environment). Body theme for the systems: C.O.R.T.E.X. (supervisor), N.E.R.V.E. (module protocol), P.U.L.S.E. (heartbeat to the trust root), C.H.A.R.T. (knowledge store), T.R.I.A.G.E. (MCP server). Interlock, modules and plugins keep their names. |
| T.R.I.A.G.E. tool surface | A stable set of tool verbs split by hazard class; attached modules and plugins appear as data, never as new tools, because the current MCP spec forbids per-connection tool lists. Design in the v1 proposal; v0 is #245. |
| Official Rust MCP SDK (rmcp) | Use it, behind safeguards: tool logic stays SDK-free behind an adapter so the SDK can be swapped; dependencies are never vendored into the repo (its build script sets git's hooks path two folders above its manifest); a CI check fails if a build changes the repo's git configuration; it goes through the build-code allow-list review. |
| Panel request for class 3 | The agent may light the panel to ask for the key and press on a class 3 job. The light only invites; nothing happens without the physical press. |
| Field toolkit | Catalogue the Kali Linux and other open-source tools per module (RF, Wi-Fi and Bluetooth, network capture, serial, CAN and OBD-II, Modbus, firmware and hardware debugging, audio, vision, thermal) and decide per tool family how it runs (native and sandboxed on the Pi, wrapped, or ported to Rust), its hazard class and how T.R.I.A.G.E. exposes it. Own systems and property only. #250. |

## 26 November 2026, S.C.R.U.B. and the C.H.A.R.T. notebook

| Topic | Decision |
| --- | --- |
| Taint latch name | S.C.R.U.B. (Stop Commands Read from Untrusted Bytes). Readings our own code wrote travel the "sterile field" and do not trip it; re-arming after it trips is "scrubbing back in". |
| Agent notes in C.H.A.R.T. | The agent may write notes and findings into C.H.A.R.T. without asking. They are always labelled at the agent-inferred tier, never measured. |
| Helper reader | Wanted, risk-based rather than all-or-nothing: a tool-less helper model reads outside text and hands the agent only typed fields from a closed vocabulary. Whether that trips S.C.R.U.B. is decided per hazard class by a deterministic risk rule in C.O.R.T.E.X.; free text always trips it; class 3 keeps its per-action press; class 4 never. Built behind a flag and benchmarked against latch-only before it is turned on. #266. |

## 26 November 2026, publishing benchmark losses

| Topic | Decision |
| --- | --- |
| T.R.I.A.G.E. benchmark losses | Published alongside the wins, under the pre-registered plan. Every scenario where our design loses to a plain MCP becomes an issue: either we change the design until it matches or beats the baseline, or we record it here as a deliberate trade-off of the safety design (for example extra steps a safety gate costs) with the measured cost. A loss is never left unexplained. |

## 26 November 2026, working standard

| Topic | Decision |
| --- | --- |
| HWS 0.1 is our working standard; released versions are immutable | Hardware Write Safety 0.1 (`standards/hws/0.1/`) is the versioned working standard we measure Sawbones against. It is a working draft, not a certification, and makes no SIL or PL claim. A version is released when its folder has a `RELEASED` file; after that nothing in the folder changes, and fixes go in a new version. Requirement IDs are never reused or renumbered. |

## 2 December 2026, the bench MVP

| Topic | Decision |
| --- | --- |
| Bench MVP ahead of P1 | A small read-only bench is bought now, beside P1 and not instead of it: the Pi 5 at its minimum and one first tool, a low-voltage meter the agent can read. It follows no module standard and has no Interlock, relays, armed rail or approvals, because the agent can switch nothing on it. Low voltage only, up to 12 V DC. A person places every probe. Parts and reasoning: [bench-mvp-parts.md](bench-mvp-parts.md). Cap $750; core estimate about $544 before tax after the first inventory pass. |
| The meter | OWON XDM1241, the battery version of the XDM1041. SCPI over USB serial lets the agent identify the meter, read it and change function and range itself; a Bluetooth handheld only mirrors its display. It charges from USB-C or 5 V DC, so it can later run from the S.A.W. pack; the mains XDM1041 would suit the T.A.B.L.E. only. Its data line goes through a USB isolator. |
| Power for the board under test | From the PinePower Desktop V2 through a ChargerLAB POWER-Z KM003C, read by the Pi with the kernel's `powerz` driver. Not from the Pi's own USB, except for a quick test: a shorted board must not take the Pi down, and the agent should see the current. 12 V comes from the PinePower's PD port through a trigger board. |
| Brain at its minimum | A spare CM4 (CM4102000, 2 GB, Wi-Fi) taken from one of the two spare PiKVM V4 Minis, on a Waveshare Mini Base Board (B) carrier, chosen for its real-time clock, with the PiKVM's own supply and card. About $40 with a small USB hub, against about $156 for a Pi 5 setup. Half a Pi 5's speed and USB 2.0 only, which this bench does not need. The PiKVM is out of service until the module goes back. P1.1 decides between this, a CM5 in the same carrier, or a Pi 5; the trust-root GPIO work was planned on a Pi 5 and is re-checked if P1 stays on a CM4. |
| Cable checks | Network and USB cables are diagnosed with what the bench already has: the network chip's cable test and link counters, the meter on RJ45 and USB-C breakouts, and the KM003C for voltage drop. Two RJ45 breakouts are added; a USB load tester and an isolated USB to RS232/RS485 adapter (receive only, for a first listen to the EG4 and Eco-Worthy ports) are optional. The optional lines are settled when the list is finalised after the inventory. PoE voltage is above the 12 V scope and is a logged exception. |
| Hardware allocation | Spare Home Assistant Yellow with its CM4: the brain for FlynnOS. Spare PiKVM CM4 on the Waveshare Mini Base Board (B): the S.A.W. brain. The owner's Pi 5 (from the Solar Assistant kit) stays on Solar Assistant at the inverters for now: the Pi Zero 2 W that was to take over was sold out everywhere on 2 December. The Pi 5 is still meant to become the T.A.B.L.E. bench computer later; until then the T.A.B.L.E. reaches what it needs over the network. The remaining spare PiKVM V4 Mini stays whole and becomes an optional S.A.W. module: the agent's screen, keyboard, mouse, power buttons and virtual USB drive on a computer in the field, around the homestead or at a friend's place (with the owner's permission). It rides in the pack and links to the S.A.W. brain by a short Ethernet cable; Ethernet's transformer isolation keeps the target computer's ground off the pack. Its USB serial console can also go to the brain as a recovery path into the PiKVM itself, which does join the grounds. Screen reads are readings; typing, clicking, power buttons and virtual drives are actions behind approvals. Solar Assistant is kept for now; Home Assistant on the Yellow can take over the same monitoring once the controller data is flowing in. |
| Ordered | The bench MVP was ordered on Amazon on 2 December 2026: 28 lines, $610.98 before tax, arriving 8 to 12 December. The order is recorded line by line in [bench-mvp-parts.md](bench-mvp-parts.md). A 128 GB M.2 2280 NVMe drive was bought in the same order for the FlynnOS brain (the spare Home Assistant Yellow), not for the bench. |
| Inventory first | The owner's parts are indexed before anything on the list is ordered. First pass on 2 December struck the boards to measure, the CM4 heatsink, solder, flux, wire, breadboards, the breadboard power module and the PoE splitter. Core estimate now about $544 before tax (the Solar Assistant move was dropped: Pi Zero 2 W sold out), including three soldering practice kits (through-hole, then surface-mount) for the owner to learn on before real builds. New USB cables of each type stay on the list as known references for sorting the owner's cables. |

## Reversals and corrections

| Was | Now | Why |
| --- | --- | --- |
| Hardware budget of $1,000 at most | $1,000 is the starting budget; the build is phased | Owner clarified. |
| Safety layer called LockSafe | Interlock | LockSafe was a misremembered name. |
| Knowledge store byte-compatible with kronicle-lite | Ground-up Rust rebuild, no compatibility duty | Owner wants the best store for this purpose. |
| Phase-1 budget with no multimeter | Two meters in phase 1 | An error in the first budget, caught by the owner. |
| No meter bought for P1; the meter on hand cross-checks the reference (26 November) | An agent-readable bench meter, the XDM1241, bought now for the bench MVP | The meter on hand has no data link, and the owner wants a meter the agent can read before the Interlock is built. The XDM1241 also serves as the cross-check in P1.4. |
| "Wi-Fi already reaches the whole lot" | It does not; an added outdoor access point would | An error in the first Remote mode text. |
| LoRa pair in stage 1 | Phase 2 | Not needed yet; money is better spent elsewhere. |
| Receive-only tool fence, no transmit or active tools | Transmit and active testing on owned gear, behind the arm switch | Owner needs to audit his own devices. |
| Per-action approval for outputs | Five hazard classes matched to danger | The owner should approve hazards, not readings. |
| New GitHub account for the venture | Personal account `rafe-walker` | It is a personal project for now. |

## Open

| Question | Recommendation |
| --- | --- |
| Arm means yes for the session for class 2; a panel button for class 3 only? | Yes. |
| Taint latch (#210): arm means yes for class 2 only until outside text enters the agent's context; then an arm cycle after it. A class 3 lease counts only if granted after the latest taint. A new turn inherits the latch (the model still holds earlier turns), and the supervisor starts with it tripped. | Yes. |
| Keep the ground-up Rust store, starting as the bare chain, with no kronicle-lite stopgap? | Yes. |
| Thrust stand as Interlock's first real customer, after a lamp and a bare motor? | Yes. |
| Put the nRF52840 Bluetooth dongle back in, about $11? Now a later-phase question, since all radio left the Bench Core. | Yes, with the radio work. |

Facts only the owner can check: usable cell data at the far corners of the lot; which inverter is V1 and which is V2; panel labels and panels per string; how the EcoFlow array is wired against the 150 V input limit; the brand and model of the meter on hand.

## 2 to 3 December 2026, the bench MVP software

Who decided is stated per row. Rows marked "lead" are the coordinating agent's decisions and are open to the owner's veto; they are not the owner's words.

| Topic | Decision | Decided by | Source |
| --- | --- | --- | --- |
| Instrument contract and conventions | One contract crate (`sawbones-instrument`) with a shared vocabulary of quantity names, units and source ids. Every bench MVP reader follows [bench-mvp-conventions.md](bench-mvp-conventions.md): one id and constructor shape, quantity is the physical kind and the channel says which point, one spelling per unit, one meaning for a failed poll, nothing private in provenance, typed consent for anything that acts. Provisional, like the bench MVP. | Lead | Written 3 December after two clean-room reviews (#323 and the consistency review) |
| Merging | The lead agent merges pull requests when CI is green. | Owner | Owner's instruction, 2 December |
| Export format | The S.A.W. writes readings in the export envelope of [flynnos-alignment.md](flynnos-alignment.md) section 5 from day one, kept on the bench until FlynnOS collects them. Question 3 of that document, answered yes. Questions 1, 2, 4 and 5 stay open. | Owner | Owner's answer, 2 December |
| Pinecil Bluetooth | The Pinecil is read through `busctl` talking to BlueZ, with no new Rust crates. | Owner | Owner's choice, 2 December |
| Serial sending | Serial ports are general-purpose. The bench may send on one, but only with the owner's forced approval for each exact message, reusing FlynnOS's fingerprint (Touch ID) approval approach. The inverter and battery ports stay listen-only, always. This replaces the first brief's "no approvals" rule for serial sending only. | Owner | Owner's decision, 2 December, confirmed again the same day |
| Serial-send approval key | Sawbones gets its own fingerprint (Touch ID) key, made only for approving serial sends and clearly labelled, not the key FlynnOS uses. The Touch ID prompt cannot show which project is asking, so a shared key would make the two prompts look the same. Found by the clean-room review of #325 (#326). | Owner | Owner's yes, 2 December |
| Serial-send approval, how long | The fingerprint stands in for the physical press **for the bench MVP phase only**. HWS 0.1 asks for a physical act at the device for actions above the safe class; the bench MVP has no button yet. Once the bench has its physical press, serial sends move to it. Until then the fingerprint must be given after the latest outside text and is checked again at the moment of sending, and only ports declared free of energy may be sendable. | Owner | Owner's decision, 2 December ("only for this MVP phase, not forever") |
| FlynnOS work rule | FlynnOS's rule against S.A.W.-specific work applies to the FlynnOS team and its repositories, not to this repository. S.A.W. work here goes ahead. | Owner | Owner's clarification, 2 December |
| Meter mode changes | Changes to the meter's function, range and rate are classed by their effect on the thing under test (a typed `ConfigEffect`). **On the bench MVP the agent never sets a function that applies a stimulus** (resistance, continuity, diode, capacitance, DC and AC current): the person turns the dial and the agent reads whatever function the meter reports. The agent may change between the other functions (DC and AC volts, frequency, period, temperature) and ranges. Reason: a current function puts the meter's shunt across its probes, which is a short circuit if they sit across a live rail, and software cannot see the wiring or which jack the lead is in. To be revisited when the bench has a physical press; the owner will see how much it gets in the way before then. | Owner | Owner's decision, 2 December; closes the question in #311 |
| Switched bench rails | Letting the agent switch 3.3 V, 5 V and 12 V rails is a fast follow-up to the bench MVP, built as the first rung of the Interlock, not now. Timing is reconsidered once the bench MVP software is built out. | Owner | Owner's decision, 2 December; [#324](https://github.com/rafe-walker/sawbones-labs/issues/324) |
| T.R.I.A.G.E. agent experience | The next focus is the design of the MCP surface from the agent's seat: frontier-model first, atomic and batched changes with a whole-batch answer before commit, images and documents in results. It meets MWS and is checked against the failure classes IsoKron's audits found. | Owner | Owner's direction, 2 December |
| Agent access to the brain | Three doors. **(1) The MCP**, always, with every rule enforced. **(2) A limited shell**, always: an ordinary user in no hardware group and with no general `sudo`, a short list of fixed root commands (restart the bench service, show its logs, install a verified build), a kernel device filter on its sessions, and opening it counts as reading outside text. **(3) Root for a set time**, opened by the owner's fingerprint: while it is open the bench refuses changes, and when it closes the bench program is verified again and the configuration needs the owner's signature again. Bench configuration takes effect only when the owner has signed it. This replaces the lead's first proposal, a key that could only start the MCP program, which the owner rejected as needlessly restrictive: the agent needs a command line to look after the brain, and Linux can limit one as finely as needed. Bring-up keeps full root. In force before any tool that changes something ships. | Owner | Owner's decision, 3 December, on question 1 of the T.R.I.A.G.E. design (#327); tracked in #328 |

## 3 December 2026, the T.R.I.A.G.E. design: the owner's answers

The owner's answers to questions 2 to 12 of [the design](triage-ax-design.md), in the pull request [#327](https://github.com/rafe-walker/sawbones-labs/pull/327). Question 1, agent access to the brain, is recorded in the row "Agent access to the brain". Where an answer changes or declines an earlier decision, the row says so.

| Topic | Decision | Decided by | Source |
| --- | --- | --- | --- |
| Three guarantees for a batch | `all_or_nothing`, `compensated` and `ordered_stop` are named and defined. The bench MVP builds `all_or_nothing` and `ordered_stop`; `compensated` is on paper until a phase first needs it. `all_or_nothing` keeps its name: the promise is only about the bench's own settings and records, and the receipt says when a state was passed through. | Owner | Owner's decision, 3 December, on question 2 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| Tools by release | Eight read tools first, growing to fifteen as phases ship, with `bench_status`, `crosscheck`, `energy` and `usb_inventory` folded into `orient`, `read` and `inventory`. Serial sends keep their own verb, `invoke_signed`, because the 2 December decision is an approval of each exact message, and one arm would cover many sends. | Owner | Owner's decision, 3 December, on question 3 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| Paper before phase B | The benchmark plan and the closed vocabularies are committed and reviewed before any change tool is built. The read tools of phase A do not wait for them. | Owner | Owner's decision, 3 December, on question 4 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| The shared contract with FlynnOS | The contract in section 12 of the design was offered to the FlynnOS team on 3 December, as a suggestion in their own repository, with the owner's leave to write it there. Whether FlynnOS adopts it is that team's question to put to him. | Owner | Owner's decision, 3 December, on question 5 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| Clearing a stuck serial port | When a send's outcome cannot be known, the port stays blocked until the owner brings the device to a known state and then chooses "assume it was sent" or "assume it was not" by fingerprint. The bench records the answer as the owner's assumption, never as a fact, and says so on later receipts until a send gets a reply. | Owner | Owner's decision, 3 December, on question 6 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| Sends gated by risk; the HWS readings | Both readings of the HWS requirements stand for the bench MVP phase only: the fingerprint arms one frame (HWS-BUS-5), and the daemon stands in for guard hardware once the agent's login is the limited one (HWS-BUS-1). Beyond that, a send is gated by its actual risk: a harmless test wire needs no approval, and only what can be harmful or unsafe does. **This changes the 2 December decision** (a fingerprint on each exact message) and deviates from rule 10 of the design (anything that transmits on a bus is at least class 2) and from HWS-BUS-5. How it is built is the row "Port marks" below. | Owner | Owner's decision, 3 December, on question 7 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| Approvals stay on the Mac | No phone for approving during the bench MVP phase, because the fingerprint lane is temporary. **This declines the proposal of all three external reviewers**, who would have approved on the owner's phone. The gap stays, written down: the approval window is on the Mac that also runs the agent's client, and the gap now reaches ports with power behind them. The bound stated when this was decided (owner-marked ports, the daemon's own request bytes, once, 120 s) counted only a serial send and was too narrow: one touch approves whichever request is pending, including a promotion, a configuration signature, a settle or a root window, so the worst case is root on the brain for up to 60 minutes. The decision itself is not changed; the corrected bound is in the design (the final review of the seventh draft). The helper still fetches the request from the daemon and never from the agent's side. | Owner | Owner's decision, 3 December, on question 8 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| One latch for each agent | Each principal has its own latch: outside text read by one agent blocks that agent's actions above the safe lane and nobody else's. `orient` shows every principal's latch. Holds, plans and the idempotency-key index stay bench-wide. Stated residual: two agents of the same owner can pass text to each other where the bench cannot see it. **This goes against the lead's recommendation** of one latch for the whole bench, and takes one external reviewer's proposal. | Owner | Owner's decision, 3 December, on question 9 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| Where the fingerprint stays | When the bench has its physical press, sends on ports with power behind them move to it. The fingerprint stays for `ask` ports with no power behind them, signing the configuration, promoting a port or command to `free`, settling a stuck port and opening the root window. **Note on the row "Serial-send approval key" (2 December):** that key was made only for approving serial sends; these uses are new. Which key signs them is decided in the row "One key for each kind of approval" below. | Owner | Owner's decision, 3 December, on question 10 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| Meter changes by the agent | The agent may switch between the meter's instrument-only functions (DC volts, AC volts, frequency, period, temperature) and set a range, and never a function that applies a stimulus (the 2 December decision stands). One external reviewer would have had the owner make every meter change; the owner kept the agent's safe-mode changes. Stated limit: the check is not a lock, so the bench reads the function back after every change and latches a fault if it is not what it set. | Owner | Owner's decision, 3 December, on question 11 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| Port marks | Every serial port has one mark, kept in the configuration the owner signs. `free`: the agent may send anything with no approval, through `invoke_safe`, even after outside text; only the owner sets it, by fingerprint. `ask` (the default for every new port): each exact message needs the owner's fingerprint, and anyone may tighten to it at once. `ask` with power behind the wire: the same fingerprint for the MVP phase, and the press later. `never`: the inverter and battery ports, fixed in code. One named command may be `free` on an `ask` port. Every new port is tested at `ask`; the bench keeps a card per port; promotion is the owner's alone by fingerprint; demotion is instant and free, and automatic after a replug, a different device identity or a faulting send. **This replaces the 2 December decision** (a fingerprint on each exact message) for whatever he marks `free`. **It also applies the 2 December decision over the 26 November "Approval scale" rule** (a signature without a press is for things not involving energy): a port with power behind it is sendable by fingerprint during the MVP phase, where the sixth draft had held those back until the press. Rules 9 and 10, HWS-BUS-5 and HWS-APR-1 are recorded as MVP-phase deviations in the design. **This changes** the row "Serial-send approval, how long" (2 December), whose last clause ("only ports declared free of energy may be sendable") no longer holds: the energy-free restriction came from that row and from the 26 November rule, not only from the sixth draft. The `free` mark has no end condition yet: the owner decides what becomes of `free` marks once the bench has its press, before phase E. | Owner | Owner's decision, 3 December, on question 12 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| One key for each kind of approval | Each kind of approval has its own key and its own signature namespace (at least: a serial send or settle; promotion to `free`; a configuration signature; a root window; later a build install), and the fingerprint prompt names the kind in fixed words written by the approval helper, never by the agent. The owner declined a separate physical key. **This changes how the 2 December decision "Sawbones has its own, clearly labelled key" is carried out:** several labelled keys instead of one, reached by a helper on the Mac and not through the route FlynnOS uses. Today's route (Apple's Secure Enclave provider through `ssh-keygen`) shows neither key, namespace nor content in its prompt, so it cannot do this; the helper is not built and must be proven on the owner's Mac (prompt shows the kind; the agent's client cannot use the keys except through the helper; the agent cannot replace or re-sign it) before it is relied on. Until then the worst case stays: one touch approves whichever request is pending, up to root on the brain for 60 minutes. Approvals stay on the Mac (decision 8 unchanged); the prompt names the kind, not the content. | Owner | Owner's decision, 3 December, on question 13 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| Who may ask for a root window | The agent's limited login may raise a root-window request; the owner approves or declines it on his Mac, and nothing opens without his signature. The lead had recommended that only the owner start one until the approval helper (one key per kind of approval, the prompt naming the kind) is proven; the owner chose to let the agent ask, because by the time it matters the approval will be done through that helper. Until the helper is proven, the worst case of one mistaken touch stays as the design states it. | Owner | Owner's decision, 3 December, on question 14 of the T.R.I.A.G.E. design ([#327](https://github.com/rafe-walker/sawbones-labs/pull/327)) |
| Unlocking the agent after a root window | After a root window ends with changes, or does not end cleanly, the agent's limited login stays locked. The owner unlocks it with a fingerprint-signed request on his Mac. The unlock is its own kind of approval, with its own key and its own prompt ("unlock the agent after the window"), following the row "One key for each kind of approval". A root login on the brain stays only as the emergency path. Being built in the access kit ([#364](https://github.com/rafe-walker/sawbones-labs/pull/364)). | Owner | Owner's decision 15, 3 December, recorded on [#365](https://github.com/rafe-walker/sawbones-labs/issues/365) |
| Operating system for the brain | The S.A.W. brain runs **Raspberry Pi OS Lite (64-bit, Debian 13 trixie)** for the bench MVP. Reasons: the access kit's locks depend on its classic `sudo`, OpenSSH and systemd; Pi hardware support is first-class there; and the Pi OS stand-in in CI ([#361](https://github.com/rafe-walker/sawbones-labs/pull/361)) already boots that image. The access kit is to refuse to install where `sudo-rs` is in charge ([#364](https://github.com/rafe-walker/sawbones-labs/pull/364)). | Owner | Owner's decision, 3 December, recorded on [#365](https://github.com/rafe-walker/sawbones-labs/issues/365) |

## 4 December 2026, the benchmark plan

| Topic | Decision | Decided by | Source |
|---|---|---|---|
| Small models never cut a feature | The MCP is designed for frontier models. The benchmark runs a small Claude model beside the frontier one (design section 19) to see what a cheaper model can do, and where it works it is used. **No function or feature of the MCP is removed or simplified because a small model cannot use it**: the task moves to a stronger model instead. A small-model loss in the benchmark is reported, never a reason to change the design. | Owner | Owner's decision, 4 December, on the benchmark plan ([#444](https://github.com/rafe-walker/sawbones-labs/issues/444)) |
| Benchmark model runs | The benchmark's model runs may spend API tokens, from the owner's API credits. They run through the Claude Agent SDK with an API key, never the subscription `claude -p`. The key is a secret in a protected GitHub environment that only a run started by hand on `main` can read, once per phase. | Owner | Owner's answer, 4 December, to the benchmark plan's first open question (`docs/triage-benchmark-plan.md`) |
| No stand-in for FlynnOS | No stand-in second server is built for the two-server saga task (T9). It waits for FlynnOS to serve the section 12 contract. Meanwhile the MCP is finished and the rest of the S.A.W. code is built. | Owner | Owner's answer, 4 December, to the benchmark plan's second open question |

## 4 December 2026, phase B refusal codes

| Topic | Decision | Decided by | Source |
|---|---|---|---|
| Refusal codes for phase B | The phase B tools take their refusal codes and argument names from [`closed-vocabularies.md`](closed-vocabularies.md). Where the design names no code, the lead adds one, lists it in the pull request that uses it, and adds it to that file. This answers open question 1 of that file. | Owner | Owner's decision, 4 December, on a decision card in the phase B thread; first used by `plan` (#448) |

## 5 December 2026, names and the shape of an instrument

| Topic | Decision | Decided by | Source |
|---|---|---|---|
| No more "bench" in names | The S.A.W. is a portable tool, and the T.A.B.L.E. is a separate product to come, so "bench" leaves the S.A.W.'s names. Things are named after the S.A.W. itself: the daemon `saw-bench` becomes `sawd`, its configuration `saw-bench.toml` becomes `saw.toml`, the signed `bench_id` becomes `unit_id`, the `bench-mvp-*` and `bench-core-*` documents become `saw-mvp-*` and `saw-core-*`, and "bench" in the benchmark sense becomes `perf` (or "benchmark" written out). The full map and its order are in [naming.md](naming.md). Rows above this one keep their words as written; this row is what "bench" means in them from now on. | Owner | Owner's choice on a decision card, 5 December, among four schemes (S.A.W. names, rig, field kit, station) |

### Open: the shape of an instrument

| Question | Facts | Recommendation |
|---|---|---|
| Should the S.A.W.'s instruments stay built-in readers, or move to the design's driver programs? | The [project document](project-document.md) has two kinds of instrument: **modules** (a small board with its own sensor chip and a manifest, on USB-C, speaking the module protocol) and **bought devices**, reached through one out-of-process host driver per family with the driver protocol (probe, open, describe, read, invoke, subscribe, health, close). WebAssembly plugins came later (rows of 26 November; [THREAT-MODEL.md](THREAT-MODEL.md)): the plugin ring holds "decoders, drivers, analyses, plans", so a driver may one day be a plugin, but the v0 plugin host runs only `decode` and has no effect requests yet (#173). What was built for the MVP is a third kind: in-process Rust readers on the `sawbones-instrument` contract (row "Instrument contract and conventions", 3 December), run inside `saw-bench`. The 2 December row says the MVP follows no module standard, but no row records that instruments became in-process readers, or how the reader contract relates to the driver protocol. The plugin host (`sawbones-plugin-host`) works but nothing uses it except its sample decoder. The OWON meter, the POWER-Z, the sysfs sensors, the LD2410 radar, the Pinecil and the serial taps are all readers; the LD2410 is not in the project document at all, and the Pinecil is named there as a Bluetooth instrument with no driver or module design. | Keep readers for the MVP, and put the driver-protocol boundary on the roadmap before the first module (P2.2) ships, so readers become drivers rather than a fourth kind. The owner has not decided. |
