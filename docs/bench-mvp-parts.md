# Bench MVP parts list

**Decided 2 December 2026** ([DECISIONS.md](DECISIONS.md)). This is a small, read-only bench to start prototyping with before the Interlock exists. It covers the brain at its minimum and one first tool: a low-voltage meter the agent can read, plus power for the board under test that the agent can watch. It is not a module, it does not follow the module standard, and it has no trust root, relays, armed rail or approvals. Nothing on this bench can be switched by the agent. A person places every probe and plugs in every board.

Scope: boards and circuits up to 12 V DC (ESP32 and other microcontroller boards, 3.3 V and 5 V logic, Raspberry Pi 5 V rails, small 12 V circuits). The meter can read much higher voltages, but this bench is for low voltage only. No battery bank, no mains and no PV strings.

Budget cap: $750. The estimate below is about **$690 before tax**, or about $745 with Arizona sales tax. Lines marked "skip if you have it" come to about $80.

## How it fits together

```mermaid
flowchart LR
  PP["PinePower Desktop V2<br/>(owned)"] -- "USB-C PD" --> KM["POWER-Z KM003C<br/>volts, amps, energy"]
  KM -- "USB-C, 5 V<br/>(or 12 V via trigger)" --> DUT["Board under test<br/>ESP32, breadboard"]
  KM -- "USB data<br/>(hwmon 'powerz')" --> PI["Raspberry Pi 5<br/>C.O.R.T.E.X. later"]
  DMM["OWON XDM1241<br/>battery bench meter"] -- "USB serial, SCPI<br/>through USB isolator" --> PI
  DMM -. "probes, placed by hand" .-> DUT
  PI -- "Wi-Fi / Ethernet" --> MAC["Mac: Claude"]
```

- **The meter, OWON XDM1241.** A 55,000-count bench meter with an internal lithium battery, charged over USB-C or a 5 V DC jack. It reads DC and AC volts, current to 10 A, resistance, continuity, diode, capacitance, frequency and temperature. The agent talks to it over a separate USB data port (a CH340 serial chip at 115200 baud) using SCPI text commands. It can ask the meter's model, serial and firmware (`*IDN?`), read the measurement, and **change the function and range itself**. The person still places the probes. The USB-C charging port carries no data, so power and data arrive on separate cables. That also makes it the version that can later run off the S.A.W. pack's 5 V. The mains-powered XDM1041 is the same meter for the fixed bench (T.A.B.L.E.) only.
- **The power meter, ChargerLAB POWER-Z KM003C.** A USB-C tester that sits in line between the supply and the board under test. Its third USB-C port is a data port. The Linux kernel driver `powerz` (hwmon) exposes VBUS, IBUS (signed, so it shows direction), the CC lines and the temperature, so the Pi reads the board's volts and amps with no code of ours. The device is rated to 50 V and 6 A.
- **The supply, PinePower Desktop V2 (already owned).** USB-C C3 gives 5 V, 9 V, 12 V, 15 V or 20 V by PD negotiation, up to 65 W. With a plain USB-C cable a board gets 5 V. With a PD trigger board set to 12 V the same port gives 12 V on screw terminals. The PinePower shows volts and amps on its own display but has no data link; the KM003C is the agent's view of that port.
- **Why not power the board from the Pi?** It works for one small board at a time when the Pi has a real 5 V 5 A supply (the Pi then allows 1.6 A across its USB ports). But a shorted board can drop the Pi's USB ports or reset the Pi, and the agent sees nothing about the current. Powering the board from the PinePower through the KM003C keeps the Pi out of the board's power path and gives the agent a current reading for free. The Pi's own USB is still the fallback for a quick test.
- **USB isolator on the meter's data line.** The KM003C's data port and the Pi share a ground with the board under test. The meter's data ground is not documented as isolated from its input terminals, so its data link goes through an ADuM3160 isolator. A probe placed somewhere unexpected then cannot make a ground path through the Pi. This is the same isolator the DC meter module (P2.2) uses, so it carries forward.

## Parts

**About the prices.** Amazon does not let automated tools read its listings, so no line below was read from a live Amazon page. Each price is labelled with where it came from. Before ordering, add every line to an Amazon list and read the live price there. The ASINs given were found in search results; check the seller before buying, because clones and resellers of the KM003C and the XDM1241 are common.

### The brain (minimum)

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| Raspberry Pi 5, 4 GB, board only | 1 | about $120 | Estimate. List price $110 since October 2026; Amazon sellers are usually above it | A kit with the official supply can be cheaper than the two separately. The 2 GB board ($77.50 list) would do for this bench and saves about $35. |
| Raspberry Pi 27 W USB-C power supply, official | 1 | about $14 | Estimate | ASIN `B0HJPK4Z77` (brand Raspberry Pi). Needed for 5 A, which lifts the Pi's USB current limit. |
| Raspberry Pi 5 Active Cooler, official | 1 | about $12 | Estimate | |
| Open case or base plate for Pi 5 that fits the Active Cooler | 1 | about $10 | Estimate | Any case that states Active Cooler fit. |
| SanDisk 64 GB microSD, A2 | 1 | about $12 | Estimate | Boot and recovery. The NVMe drive waits. Skip if you have one. |

### The meter and the power meter

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| OWON XDM1241 bench multimeter, battery powered | 1 | about $149 | SpecPicks, from Amazon, May 2026 ($149.39) | Prefer the Lilliput store listing (OWON's US distributor), ASIN `B0B5KLHL2L`. Comes with test leads, alligator clips, a USB data cable and a USB-to-DC power cord. Make sure the listing is the XDM1241 (battery), not the XDM1041 (mains). |
| ChargerLAB POWER-Z KM003C | 1 | about $110 to $160 | Best Buy $109.99 on sale (list $159.99); Amazon not read | Buy from ChargerLAB's own listing, ASIN `B0BJ24PVNJ`. ChargerLAB says it is the only authorised seller. |
| USB isolator, ADuM3160 (DSD TECH SH-G01A) | 1 | $16.99 | Amazon, 26 Nov 2026, from [bench-core-parts.md](bench-core-parts.md) | Between the Pi and the meter's data port. Set to full speed. |

### Power for the board under test

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| USB-C to USB-C cables, 240 W / 5 A rated, short, 2-pack | 1 | about $13 | Estimate | PinePower to KM003C, and KM003C to a USB-C board. |
| USB-C to USB-A data cables, short, 3-pack | 1 | about $10 | Estimate | KM003C data to the Pi, meter isolator, spare. Test each for data on arrival. |
| USB-A to micro-USB data cables, 3-pack | 1 | about $9 | Estimate | For older ESP32 and Pico boards. Skip if you have them. |
| USB-C PD trigger boards, selectable 5 to 20 V, screw terminals, multi-pack | 1 | about $10 | Estimate | Set one to 12 V for 12 V tests. Fed from the KM003C's output so the 12 V current is still measured. |
| USB-C female breakout boards with screw terminals or pins, multi-pack | 1 | about $8 | Estimate | Plain 5 V from the KM003C onto a breadboard. |
| Breadboard power modules (MB102 type, 3.3 V and 5 V), multi-pack | 1 | about $9 | Estimate | Bare 3.3 V rail for boards without their own regulator. Fed from 5 V USB or the 12 V trigger. |

### Probing

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| Test lead kit: 4 mm banana leads, alligator clips, IC test hooks, fine probe tips | 1 | about $20 | Estimate | The meter's own leads are a start; hooks and clips let a person place a probe and step away while the agent reads. |
| Metal film resistor assortment, 1% | 1 | about $10 | Estimate | Known values for checking the ohms ranges. 0.1% parts come from an electronics distributor, not Amazon. |

### Bench basics

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| 830-point breadboards, 3-pack | 1 | about $12 | Estimate | Skip if you have them. |
| Dupont jumper wires, 120 pieces (M-M, M-F, F-F) | 1 | about $7 | Estimate | Skip if you have them. |
| 22 AWG solid hook-up wire, assorted colours | 1 | about $15 | Estimate | Skip if you have it. |
| Solder, 63/37 rosin core, 0.8 mm | 1 | about $10 | Estimate | The Pinecil is on hand. |
| Flux pen or no-clean flux paste | 1 | about $8 | Estimate | |
| Desoldering wick | 1 | about $6 | Estimate | |
| Brass tip cleaner | 1 | about $8 | Estimate | Skip if you have one. |
| Silicone soldering mat | 1 | about $15 | Estimate | |
| Flush cutters and wire stripper | 1 | about $15 | Estimate | Skip if you have them. |
| Heat shrink tubing assortment | 1 | about $8 | Estimate | |
| M2.5 nylon standoff kit | 1 | $9.99 | Amazon, 26 Nov 2026, from [bench-core-parts.md](bench-core-parts.md) | Mounting the Pi and boards. |

### Something to measure

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| ESP32-S3 development boards, USB-C, 2-pack | 1 | about $20 | Estimate | Known targets for the first sessions: idle and Wi-Fi current, rail voltages, a resistor divider on a GPIO. |

### Totals

| Group | Estimate |
| --- | --- |
| The brain | about $168 |
| The meter, power meter and isolator | about $296 (KM003C at $130) |
| Power for the board under test | about $59 |
| Probing | about $30 |
| Bench basics | about $114 |
| Something to measure | about $20 |
| **Total before tax** | **about $690** |

If the KM003C is $160 on the day, the total is about $720 before tax. The skip-if-you-have-it lines are the first place to cut.

## Not on this list

- Anything that switches power: relays, MOSFET switches, the armed rail, the trust root. P1 still builds those.
- The NVMe drive and board, the clock battery and the switched USB hub. Rung 1 of the [Bench Core](bench-core-parts.md) adds them.
- A CAT III or IV meter for the battery bank or mains. The XDM1241 is rated CAT I 1000 V and CAT II 600 V and stays on low-voltage work.
- The INA228 DC meter module (P2.2). It adds continuous, timestamped volts and amps on any rail, but no ohms, so it does not replace the bought meter.

## What carries forward

| Part | Later use |
| --- | --- |
| Raspberry Pi 5, supply, cooler | The brain in P1.1, unchanged. |
| OWON XDM1241 | The handheld-class reference meter that P1.4 (ground truth) cross-checks the voltage reference against. Battery and USB-C power make it a candidate for the S.A.W. pack. |
| ChargerLAB KM003C | A USB power instrument for the T.A.B.L.E. and the pack. |
| ADuM3160 isolator | Module 1 (P2.2) needs one. |
| Bench basics | Every later build. |

## Checks on arrival

- The meter answers `*IDN?` at 115200 baud through the isolator, and the agent can change function (volts, ohms, continuity) and read back the result.
- Whether the meter's data ground is tied to its COM terminal. Measure with the isolator out of circuit and the meter on battery, before relying on it.
- The KM003C appears under `/sys/class/hwmon` with name `powerz` on Raspberry Pi OS, and `in0_input` (VBUS) and `curr1_input` (IBUS) read sensibly against the meter.
- Whether the meter's battery charging port can stay connected while it measures, without adding noise to readings.
- Every USB cable carries data.
