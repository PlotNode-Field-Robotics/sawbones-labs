# Sawbones

An open-source, agent-first Maker's bench, and a portable test bench that docks into it.

Sawbones is Old West slang for a field surgeon. This is one for machines: a carry-case of instruments that an AI agent operates over MCP, so it can observe, measure and, behind a safety layer, act on the thing under test. Inverters, battery packs, older vehicles, radios, appliances, a breadboard on the bench.

**Status: P0.** The software is built and tested in simulation; nothing has run on real hardware yet. The design has been through a first round of outside review. P0 is under way: the software, the firmware and the hardware blueprints, all built and tested without hardware. The first build after that is P1: the Interlock proved on a bench, before anything is built for the field.

## What is in here

| Path | What it is |
| --- | --- |
| [`docs/project-document.md`](docs/project-document.md) | The design document: concept, architecture, module standard, knowledge store, safety layer, hardware, budget, risks. |
| [`docs/ROADMAP.md`](docs/ROADMAP.md) | The numbered stages (P0, P1 bench proof, funding and credits, P2 mobile), what each needs first, and the check-in that closes it. |
| [`docs/bench-core-parts.md`](docs/bench-core-parts.md) | The priced parts list for the first hardware (the Bench Core ladder). Rungs 1 to 4 and the bus-guard loopback are P1; the rest is P2. |
| [`docs/bench-mvp-parts.md`](docs/bench-mvp-parts.md) | The bench MVP: a read-only, low-voltage bench bought ahead of P1. A spare CM4 as the brain, an agent-readable meter, and a power meter for the board under test. |
| [`docs/bench-mvp-capabilities.md`](docs/bench-mvp-capabilities.md) | Everything the bench MVP can check and do with the parts ordered on 2 December 2026 and the hardware on hand, and what it cannot do yet. |
| [`docs/bench-core-cross-reference.md`](docs/bench-core-cross-reference.md) | Every part on that list: why it is needed, what it belongs to, how it works in the system, and what must be checked before ordering. |
| [`docs/DECISIONS.md`](docs/DECISIONS.md) | The decision log, including the calls that were reversed and why. |
| [`docs/reviews/`](docs/reviews/review-round-1-response.md) | The response to the first round of outside reviews: every point accepted, changed or disputed, and the phases that came out of it. |
| [`research/`](research/README.md) | The raw research notes behind the document, with confidence and known gaps for each lane, plus the checks run against the reviews. |

Work is tracked in the [GitHub Project](https://github.com/users/rafe-walker/projects/2) for this repo.

## The idea in five lines

1. **Agent-first.** Anything a person could read off a screen or a knob, the agent reads as data, along with the health of the instrument producing it.
2. **One supervisor.** A Raspberry Pi 5 runs one Rust supervisor that powers, identifies, reads and reflashes every instrument, and exposes them through one MCP server.
3. **A module standard.** Instruments are plug-in modules on a 42 mm grid with USB-C, a shared firmware core and a machine-readable manifest, so others can build modules.
4. **Evidence over assertion.** An equipment knowledge store keeps every fact on a hash chain with a trust tier. Only measured or owner-attested facts can justify a write to hardware.
5. **Safety matched to danger.** A physical-safety layer, working name Interlock, sorts every action into a hazard class. Readings need no approval. Hazardous or hard-to-undo actions need the owner's yes each time.

## Scope and limits

- Security testing is in scope only against equipment and networks the owner owns, on the owner's property.
- Jamming and deliberate disruption of radio are out of scope, always.
- The project does not ship exploit or malware code. It wraps established assessment tools.
- Mains and PV string switching are never done by the agent.
- Nothing in this repo is electrical, automotive or legal advice. The PV procedure in particular has not been reviewed by a qualified solar electrician.

## How this was written

The document is a working design conversation between the project owner and Claude, the AI agent the bench is designed for. "You" in the document is the owner and "I" is Claude. The research was run by Claude research agents on 25 November 2026. Every lane's confidence and main gap is listed in [`research/README.md`](research/README.md). Treat prices marked estimate or unverified as unchecked.

## Licence

Apache-2.0. See [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
