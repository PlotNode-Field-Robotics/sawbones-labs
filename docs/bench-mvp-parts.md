# Bench MVP parts list

**Decided and ordered 2 December 2026** ([DECISIONS.md](DECISIONS.md)); arriving 8 to 12 December. This is a small, read-only bench to start prototyping with before the Interlock exists. It covers the brain at its minimum (a spare CM4 on a small carrier board) and one first tool: a low-voltage meter the agent can read, plus power for the board under test that the agent can watch. It is not a module, it does not follow the module standard, and it has no trust root, relays, armed rail or approvals. Nothing on this bench can be switched by the agent. A person places every probe and plugs in every board.

Scope: boards and circuits up to 12 V DC (ESP32 and other microcontroller boards, 3.3 V and 5 V logic, Raspberry Pi 5 V rails, small 12 V circuits). The meter can read much higher voltages, but this bench is for low voltage only. No battery bank, no mains and no PV strings.

Budget cap: $750. After the first inventory pass the estimate is about **$567 before tax** for the core list, about $640 with the optional lines, or about $694 with Arizona sales tax on everything.

**Inventory first.** Much of the bench-basics and cable list is probably already on hand. Nothing is ordered until the owner's parts are indexed and checked against this list; every line found on the shelf is struck from the order.

## Order placed, 2 December 2026

**Status: ordered.** Everything below was ordered on Amazon on 2 December 2026, arriving 8 to 11 December (the carrier board 9 to 12 December). Prices are the cart prices, before tax. The planning tables further down keep the reasoning for each line; where they differ, this table is what was bought.

| Item | Qty | Price | For |
| --- | --- | --- | --- |
| Waveshare Mini Base Board (B) for CM4, sold by waveshare | 1 | $38.99 | S.A.W. brain carrier |
| SABRENT 4-port USB 2.0 hub (HB-MCRM) | 1 | $6.99 | More USB ports on the brain |
| OWON XDM1241 bench multimeter | 1 | $169.99 | The meter |
| ChargerLAB POWER-Z KM003C | 1 | $109.99 | The power meter |
| DSD TECH SH-G01A USB isolator (ADuM3160) | 1 | $16.99 | Meter data line |
| Silkland 240 W USB-C to USB-C, 0.5 ft, 2-pack | 1 | $8.99 | Power chain, reference cables |
| SUNGUY USB-A to USB-C, 1 ft, 3-pack | 1 | $7.49 | Data, reference cables |
| SUNGUY USB-A to micro-USB, 1 ft, 3-pack | 1 | $7.49 | Data, reference cables |
| USB-C PD trigger board, 5 to 20 V, DIP switch and display | 1 | $9.49 | 9 V and 12 V from the PinePower |
| USB-C breakout boards with 5.1 kΩ on CC1/CC2, 12-pack | 1 | $12.99 | 5 V to the breadboard, cable checks |
| ANLINK male 5.5 × 2.1 mm barrel to screw terminal, 20 pieces | 1 | $6.99 | Barrel leads |
| Goupchn test lead kit, 21 pieces | 1 | $19.99 | Probing |
| Poyiccot RJ45 screw-terminal breakouts, 2-pack | 1 | $13.29 | Network cable and port checks |
| ALLECIN 1% metal film resistor kit, 50 values | 1 | $8.99 | Known values |
| ELEGOO Dupont jumpers, 120 (M-F, M-M, F-F) | 1 | $6.98 | Wiring |
| TOWOT desoldering wick, 10 ft | 1 | $5.99 | Soldering |
| Brass tip cleaner with base | 1 | $8.99 | Soldering |
| Kaisi S-130 silicone soldering mat | 1 | $7.99 | Soldering |
| KAIWEETS flush cutters with stripping | 1 | $8.49 | Tools |
| DOWELL wire strippers, 10–22 and 22–30 AWG, 2-pack | 1 | $9.99 | Tools |
| Ginsco heat shrink, 580 pieces | 1 | $7.99 | Wiring |
| Aienxn M2.5 nylon standoff kit, 410 pieces | 1 | $9.99 | Mounting |
| Gikfun LED Chaser practice kit (EK1974) | 1 | $12.98 | Soldering practice |
| EGSCST NE555/CD4017 LED wheel practice kit, 2-pack | 1 | $8.99 | Soldering practice |
| ISolderStore SMD practice kit, 4 boards | 1 | $18.97 | Soldering practice |
| Smraza 104-piece prototype board and header kit | 1 | $13.99 | Practice, then real builds |
| DROK LD25 USB load tester, 25 W, 0.25–4 A | 1 | $16.99 | Known loads |
| Waveshare isolated USB to RS232 / RS485 / TTL (FT232RL) | 1 | $33.99 | Listening to the inverter and battery ports |
| **Bench total, 28 lines** | | **$610.98** | before tax; about $662 with Arizona sales tax |
| Silicon Power 128 GB NVMe, M.2 2280 (SP128GBP34A60M28) | 1 | not recorded | **Not a bench part.** The FlynnOS brain: the spare Home Assistant Yellow's M.2 slot. |

What all of this can check and do is in [bench-mvp-capabilities.md](bench-mvp-capabilities.md).

Not bought: the Pi Zero 2 W and the rest of the Solar Assistant move (sold out), the 24-pin USB-C breakouts (round 2).

## How it fits together

```mermaid
flowchart LR
  PP["PinePower Desktop V2<br/>(owned)"] -- "USB-C PD" --> KM["POWER-Z KM003C<br/>volts, amps, energy"]
  KM -- "USB-C, 5 V<br/>(or 12 V via trigger)" --> DUT["Board under test<br/>ESP32, breadboard"]
  KM -- "USB data<br/>(hwmon 'powerz')" --> PI["CM4 on carrier board<br/>C.O.R.T.E.X. later"]
  DMM["OWON XDM1241<br/>battery bench meter"] -- "USB serial, SCPI<br/>through USB isolator" --> PI
  DMM -. "probes, placed by hand" .-> DUT
  PI -- "Wi-Fi / Ethernet" --> MAC["Mac: Claude"]
```

- **The meter, OWON XDM1241.** A 55,000-count bench meter with an internal lithium battery, charged over USB-C or a 5 V DC jack. It reads DC and AC volts, current to 10 A, resistance, continuity, diode, capacitance, frequency and temperature. The agent talks to it over a separate USB data port (a CH340 serial chip at 115200 baud) using SCPI text commands. It can ask the meter's model, serial and firmware (`*IDN?`), read the measurement, and **change the function and range itself**. The person still places the probes. The USB-C charging port carries no data, so power and data arrive on separate cables. That also makes it the version that can later run off the S.A.W. pack's 5 V. The mains-powered XDM1041 is the same meter for the fixed bench (T.A.B.L.E.) only.
- **The power meter, ChargerLAB POWER-Z KM003C.** A USB-C tester that sits in line between the supply and the board under test. Its third USB-C port is a data port. The Linux kernel driver `powerz` (hwmon) exposes VBUS, IBUS (signed, so it shows direction), the CC lines and the temperature, so the Pi reads the board's volts and amps with no code of ours. The device is rated to 50 V and 6 A.
- **The supply, PinePower Desktop V2 (already owned).** USB-C C3 gives 5 V, 9 V, 12 V, 15 V or 20 V by PD negotiation, up to 65 W. With a plain USB-C cable a board gets 5 V. With a PD trigger board set to 12 V the same port gives 12 V on screw terminals. The PinePower shows volts and amps on its own display but has no data link; the KM003C is the agent's view of that port.
- **The brain, a spare CM4 from a PiKVM V4 Mini.** Every PiKVM V4 carries a CM4102000: 2 GB RAM, Wi-Fi and Bluetooth, no eMMC, so it boots from microSD on any carrier. It goes on a Waveshare Mini Base Board (B): 40-pin GPIO header, Gigabit Ethernet, an M.2 slot for a 2230 or 2242 NVMe drive, a real-time clock, and two USB 2.0 ports (a small hub adds more), on 5 V. The PiKVM's own 5.1 V 3 A supply and microSD card come with it. Compared with a Pi 5 it is about half the speed and USB 2.0 only, which this bench does not need. The B carrier's clock keeps timestamps right before the network is up. Taking the module out disables that PiKVM until it goes back. A CM5 fits the same carriers later. The trust-root GPIO work in P1 was planned on a Pi 5 and must be re-checked if P1 stays on a CM4.
- **The breadboard power module (HW-131 / MB102 type, on hand).** It takes 6.5 to 12 V on its 5.5 × 2.1 mm barrel jack, centre positive, and gives 3.3 V or 5 V on each rail by jumper, under 700 mA in all. It is a linear regulator, so 7 to 9 V in runs it coolest. The 9 V battery clip that came with it is optional. Feed it from the PD trigger set to 9 V through a barrel adapter, so the KM003C still measures it, or from any barrel supply on hand in that range. Its USB socket is described as an input by some sellers and an output by others, so it is not relied on.
- **Why not power the board from the brain?** It works for one small board at a time with a good 5 V supply. But a shorted board can drop the brain's USB ports or reset it, and the agent sees nothing about the current. Powering the board from the PinePower through the KM003C keeps the brain out of the board's power path and gives the agent a current reading for free. The brain's own USB is still the fallback for a quick test.
- **USB isolator on the meter's data line.** The KM003C's data port and the Pi share a ground with the board under test. The meter's data ground is not documented as isolated from its input terminals, so its data link goes through an ADuM3160 isolator. A probe placed somewhere unexpected then cannot make a ground path through the Pi. This is the same isolator the DC meter module (P2.2) uses, so it carries forward.

## Parts

**About the prices.** Amazon does not let automated tools read its listings, so no line below was read from a live Amazon page. Each price is labelled with where it came from. Before ordering, add every line to an Amazon list and read the live price there. The ASINs given were found in search results; check the seller before buying, because clones and resellers of the KM003C and the XDM1241 are common.

### The brain (minimum)

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| CM4 from a spare PiKVM V4 Mini (CM4102000), with its 5.1 V 3 A supply and microSD card | 1 | $0 | On hand | Reflash the card with Raspberry Pi OS Lite. |
| Waveshare Mini Base Board (B) for CM4 (CM4-IO-BASE-B), full version | 1 | $38.99 | Amazon, 2 Dec 2026, sold by waveshare, ships from Amazon | Chosen 2 December. Bought from the waveshare store listing (board silkscreen reads CM4-IO-BASE-B Rev4), not the third-party offer on ASIN `B099J7W21L`, which shipped three weeks out. Adds a real-time clock with battery holder and fan control over the A version. Two USB-A ports on board; two more need Waveshare's FFC adapter, which is not included, so a hub is listed below. USB on CM4 carriers usually needs one line in `config.txt`. |
| USB 2.0 hub, 4-port, small | 1 | about $10 | Estimate | The carrier has two USB-A ports. The meter isolator, the KM003C data port, a board being flashed and later the RS232/RS485 adapter need more. |

If a Pi 5 is preferred instead: board about $120, official 27 W supply about $14, Active Cooler about $12, case about $10, about $156 in all.

### The meter and the power meter

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| OWON XDM1241 bench multimeter, battery powered | 1 | about $149 | SpecPicks, from Amazon, May 2026 ($149.39) | Prefer the Lilliput store listing (OWON's US distributor), ASIN `B0B5KLHL2L`. Comes with test leads, alligator clips, a USB data cable and a USB-to-DC power cord. Make sure the listing is the XDM1241 (battery), not the XDM1041 (mains). |
| ChargerLAB POWER-Z KM003C | 1 | about $110 to $160 | Best Buy $109.99 on sale (list $159.99); Amazon not read | Buy from ChargerLAB's own listing, ASIN `B0BJ24PVNJ`. ChargerLAB says it is the only authorised seller. |
| USB isolator, ADuM3160 (DSD TECH SH-G01A) | 1 | $16.99 | Amazon, 26 Nov 2026, from [bench-core-parts.md](bench-core-parts.md) | Between the Pi and the meter's data port. Set to full speed. |

### Power for the board under test

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| USB-C to USB-C cables, 240 W / 5 A with e-marker chip, short (about 0.3 m), 2-pack | 1 | about $15 | Estimate | PinePower to KM003C, and KM003C to a USB-C board. The e-marker lets the KM003C confirm the rating. Also the known-good reference for checking the owner's other cables. |
| USB-A to USB-C data cables, short, 3-pack | 1 | about $10 | Estimate | KM003C data and the meter isolator to the brain, and a spare. Bought new so they are known data cables; the owner's own cables are then sorted against them. |
| USB-A to micro-USB data cables, 3-pack | 1 | about $9 | Estimate | For the two micro-USB ESP32 boards and Picos. Bought new as known data cables. |
| USB-C PD trigger boards, selectable 5 to 20 V, screw terminals, multi-pack | 1 | about $10 | Estimate | Set one to 12 V for 12 V tests. Fed from the KM003C's output so the 12 V current is still measured. |
| USB-C female breakout boards with 5.1 kΩ on CC1 and CC2, 0.1 inch pins, 12-pack | 1 | $12.99 | Amazon listing found by the owner's shopping agent, 2 Dec 2026 | ASIN `B0HGR95F2P`. Breaks out VBUS, GND, D+, D−, CC1, CC2. The 5.1 kΩ resistors are what make a USB-C supply (the PinePower, through the KM003C) turn its 5 V on; a breakout without them gets 0 V. Plugs straight into the breadboard. For cable tests, CC reads about 5.1 kΩ to ground instead of open; end-to-end continuity on each wire still checks normally. |
| DC barrel plug (5.5 × 2.1 mm male) to screw-terminal adapters, multi-pack | 1 | about $7 | Estimate | Feeds the breadboard power module from the PD trigger set to 9 V, so its input current is still measured by the KM003C. Any 6.5 to 12 V centre-positive barrel supply on hand also works. |

### Probing

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| Test lead kit: 4 mm banana leads, alligator clips, IC test hooks, fine probe tips | 1 | about $20 | Estimate | The meter's own leads are a start; hooks and clips let a person place a probe and step away while the agent reads. |
| RJ45 screw-terminal breakouts, 2-pack | 1 | $12.34 | Amazon, 26 Nov 2026, from [bench-core-parts.md](bench-core-parts.md) | One at each end of a network cable for wiremap, per-conductor resistance and PoE voltage. Also the tap for the inverter and battery ports later. |
| Metal film resistor assortment, 1% | 1 | about $10 | Estimate | Known values for checking the ohms ranges. 0.1% parts come from an electronics distributor, not Amazon. |

### Bench basics

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| Desoldering wick | 1 | about $6 | Estimate | |
| Brass tip cleaner | 1 | about $8 | Estimate | Skip if you have one. |
| Silicone soldering mat | 1 | about $15 | Estimate | |
| Flush cutters and wire stripper | 1 | about $15 | Estimate | Skip if you have them. |
| Heat shrink tubing assortment | 1 | about $8 | Estimate | |
| M2.5 nylon standoff kit | 1 | $9.99 | Amazon, 26 Nov 2026, from [bench-core-parts.md](bench-core-parts.md) | Mounting the Pi and boards. |

### Soldering practice

For learning to solder before touching real builds. Through-hole first, then surface-mount. Every practice joint is also a test case for the agent later: the Pinecil's temperature log, a photo, then continuity and resistance on the meter.

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| Gikfun LED Chaser soldering practice kit, 81 LEDs (EK1974) | 1 | about $10 | Estimate | Through-hole. Lots of repeated joints, and it lights up when the joints are good. |
| EGSCST soldering practice kit, CD4017 and NE555 LED wheel, 2-pack | 1 | $8.99 | Amazon cart, 2 Dec 2026 | Through-hole, with IC legs to solder. Two boards, so a second try. Replaces the large-parts kit, which was sold out. |
| Smraza double-sided prototype board kit, 104 pieces: perfboards in five sizes, 30 header strips (male and female), screw terminal blocks, jumper caps | 1 | $13.99 | Amazon, 2 Dec 2026 (sold by SmrazaDirect, ships from Amazon) | Practice for the two joints the real builds use most: rows of header pins, and hand-wiring on perfboard, where the repo says every built board starts. The same boards and headers then carry the real builds. Same kit as the Bench Core list. |
| ISolderStore SMD soldering practice kit, 4 boards | 1 | about $18 | Amazon search result, $18.03 with coupon | Surface-mount, after the through-hole kits. Steps down through part sizes. Buy a version without an iron; the Pinecil is on hand. |

### Optional

| Item | Qty | Price | Source of price | Note |
| --- | --- | --- | --- | --- |
| USB load tester, adjustable constant current | 1 | about $12 | Estimate | A known load for the USB cable resistance check below. |
| Waveshare isolated USB to RS232, RS485 and TTL adapter | 1 | $33.99 | Amazon, 26 Nov 2026, from [bench-core-parts.md](bench-core-parts.md) | First listen to the EG4 inverter and Eco-Worthy battery traffic, through the RJ45 breakouts. Receive lines only: nothing is sent to the inverter or battery from this bench. The bought reference for the P2.3 comms pod, so it carries forward. Never on the battery's non-isolated RS232 jack without this adapter's isolation in place. |
| Dupont jumper wires, male-female and female-female | 1 | about $7 | Estimate | The breadboard kit on hand covers male-male (65). These are for wiring sensor modules straight to ESP32 header pins off the breadboard. |
| USB-C 24-pin full breakout, screw terminals (no CC resistors) | 2 | about $10 each | Amazon listing found by the owner's shopping agent, $9.99 | ASIN `B09Y9C54P7`. One at each end of a USB-C to USB-C cable gives a full wiremap including the USB 3 pairs and SBU. To use one as a power sink, add 5.1 kΩ from CC1 to GND and from CC2 to GND. |

### Totals

| Group | Estimate |
| --- | --- |
| The brain | about $49 |
| The meter, power meter and isolator | about $296 (KM003C at $130) |
| Power for the board under test | about $64 |
| Probing | about $42 |
| Bench basics | about $62 |
| Soldering practice | about $54 |
| **Core total before tax** | **about $567** |
| Optional lines | about $73 |

If the KM003C is $160 on the day, the core total is about $597. Lines not yet found in the inventory (tip cleaner, cutters) come to about $23 and drop out if they turn up. The USB cables stay on the list on purpose: new cables of known type are the reference for sorting the owner's cables, using the checks below.

## Already on hand (inventory, 2 December 2026)

Found on the first pass and struck from the order.

| On hand | Covers |
| --- | --- |
| CM4 from a spare PiKVM V4 Mini, with its supply and microSD | The brain |
| S2Pi CM4 heatsink with PWM fan | CM4 cooling. Check the fan plug against the carrier's 4-pin fan header. |
| PinePower Desktop V2, Pine64 USB-C to USB-C 1.5 m cable, USB-A to USB-C cable, 5.5 mm DC lead | Supply and some cables. The KM003C chain still needs a second USB-C to USB-C cable. |
| Pinecil (BB2) with micro tips (TIPU5 set) and the Pinecil breakout board | Soldering. The Pinecil V2 also reports tip temperature and power over Bluetooth. |
| Solder, Sn60/Pb40, 0.8 mm, 2.2% flux | Solder |
| YosKer no-clean flux pens, set of 3 | Flux |
| Fermerry 20 AWG wire, six colours | Hook-up wire. For breadboard work, jumpers are better than stranded wire. |
| HUAREW breadboard kit: 830 and 400 point boards, 3.3 V / 5 V power module, 65 jumpers | Breadboards and the breadboard power module |
| ELEGOO ESP32 boards, USB-C, 3-pack, and two ESP32-WROOM-32 boards with micro-USB | Boards to measure |
| TRENDnet gigabit PoE splitter | The PoE line. Its output is a DC barrel at a selectable 5 to 12 V, not USB-C, so the meter measures it (volts across, amps in series) rather than the KM003C. |
| 12/24 V to 5 V 5 A DC-DC converter; 12/24 V to USB-C 5 V converter (YIPIN HEXHA); two IP6518 fast-charge buck boards | Spare power stages. Good first targets for the meter and the KM003C (efficiency, ripple, no-load current). |
| Sensors: SHT45 (several), DHT22 (three), DS18B20 waterproof probes with resistors, LD2410C mmWave presence (three), KXTJ3-1057 accelerometers (two) | Not on the list. First things for the agent to read on the bench, and candidates for the T.A.B.L.E. senses. |
| Second spare PiKVM V4 Mini, kept whole | Not on the list. An optional S.A.W. module: carried in the pack, HDMI and OTG USB-C to a computer in the field, linked to the S.A.W. brain by a short Ethernet cable. The agent sees the screen and, with approval, types, clicks, presses power and mounts virtual drives. Runs on 5.1 V 3 A, up to about 12 W. |
| ALFA AWUS036AC USB Wi-Fi adapter | Not on the list. A second Wi-Fi radio for the later radio work. Its RTL8812AU chip has an in-kernel driver (rtw88) from Linux 6.13; on an older kernel the same driver installs as a DKMS package. Check `uname -r` first. |

## Not on this list

- Anything that switches power: relays, MOSFET switches, the armed rail, the trust root. P1 still builds those.
- An NVMe drive (the carrier has the slot), the clock battery and the switched USB hub. Rung 1 of the [Bench Core](bench-core-parts.md) adds them.
- A CAT III or IV meter for the battery bank or mains. The XDM1241 is rated CAT I 1000 V and CAT II 600 V and stays on low-voltage work.
- The INA228 DC meter module (P2.2). It adds continuous, timestamped volts and amps on any rail, but no ohms, so it does not replace the bought meter.

## What carries forward

| Part | Later use |
| --- | --- |
| CM4 and carrier | The brain for this bench. P1.1 decides between it, a CM5 in the same carrier, or a Pi 5. |
| OWON XDM1241 | The handheld-class reference meter that P1.4 (ground truth) cross-checks the voltage reference against. Battery and USB-C power make it a candidate for the S.A.W. pack. |
| ChargerLAB KM003C | A USB power instrument for the T.A.B.L.E. and the pack. |
| ADuM3160 isolator | Module 1 (P2.2) needs one. |
| Bench basics | Every later build. |

## Cable checks the bench can do

All of these give the agent data, not a light to look at. Nothing here needs a new instrument.

**Network cables.**

- *Cable test in the network chip.* Many Ethernet chips can send a pulse down each pair and time the echo (time-domain reflectometry). Linux exposes it as `ethtool --cable-test eth0`: per pair, OK, open or short, and roughly how far along the fault is. Whether the CM4's Broadcom chip is enabled for this in the Linux driver is not confirmed. Try it first; it either reports or says "not supported".
- *Live link test.* A Linux box at each end (the bench brain and a PiKVM, say). The negotiated speed shows a bad pair, because gigabit needs all four and a cable that drops to 100 Mb has lost one. `ethtool -S` gives CRC and frame errors. `iperf3` gives throughput and loss over a few minutes.
- *DC checks with the meter.* An RJ45 breakout at each end. Continuity gives the wiremap. With the far end shorted pair by pair, resistance per conductor catches a bad crimp or copper-clad aluminium cable, which reads well above a known-good copper cable of the same length. The agent switches the meter to ohms and logs each reading; a person moves the probes.
- *PoE.* PoE is about 44 to 57 V DC on the pairs. The meter reads it at a breakout, but that is above this bench's 12 V scope, so it is a logged exception. The TRENDnet PoE splitter on hand brings it down to 5 to 12 V on a barrel plug, where the meter measures delivered voltage and current.
- *Not covered:* crosstalk, return loss and certified bandwidth. That is a certification tester's job.

**USB cables.**

- *Data or power only.* Plug a known board (the ESP32-S3) into the brain through the cable under test. If it enumerates (`lsusb`, the kernel log), the data lines work. If the KM003C shows the board drawing current but nothing enumerates, the cable is power-only. A USB 3 device shows whether the SuperSpeed pairs are there (`lsusb -t` reports 5000M).
- *Capability of a USB-C to USB-C cable.* Cables rated for 5 A or USB 3 and above carry an e-marker chip. The KM003C reads it on its own screen (current rating, speed, maximum voltage). Whether that reading is reachable over its USB data port from Linux is not yet checked.
- *Resistance and voltage drop.* PinePower to KM003C to the cable under test to a USB-C breakout and a load. The KM003C gives volts and amps at the near end; the meter gives volts at the far end. Resistance is the drop divided by the current. A thin or damaged cable shows up at once. The optional USB load tester makes the current known and steady.
- *Wiremap.* A USB-C breakout at each end and the meter on continuity: VBUS, GND, D+, D−, CC.

## The PiKVM field module (optional, for the S.A.W. pack)

"On the network" only works at the T.A.B.L.E. For a computer out on the homestead or at a friend's house, the second spare PiKVM V4 Mini travels in the pack, kept whole.

- **To the target computer:** HDMI and the OTG USB-C cable, plugged in wherever the computer is. The agent sees the screen and, through the PiKVM's API, types, moves the mouse, presses power and reset, and mounts virtual USB drives, including in the BIOS and before any operating system is installed.
- **To the S.A.W. brain:** a short Ethernet cable. Ethernet ports are transformer-isolated, so the target computer's ground, whatever it is at a friend's house or out in a shed, is not pulled into the pack through this link.
- **Recovery path:** the PiKVM's USB serial console can also plug into the brain, so the agent can still reach the PiKVM itself if the network link misbehaves. Unlike Ethernet, that cable ties the two grounds together, so it is a backup and not the normal link.
- **Power:** 5.1 V at 3 A, up to about 12 W, from the pack's 5 V supply. This goes into the pack's power budget when P2 designs it.
- **Limits of the V4 Mini:** one computer at a time (no USB host port, so no multiport switch), no keyboard passthrough, and the target needs a real HDMI output.
- **Approvals:** watching the screen is a reading. Typing, clicking, power buttons and virtual drives are actions on a real machine and need the owner's approval. A friend's computer is used only with the owner's and the friend's permission, since the repo's scope is the owner's own equipment.

## Checks on arrival

- The meter answers `*IDN?` at 115200 baud through the isolator, and the agent can change function (volts, ohms, continuity) and read back the result.
- Whether the meter's data ground is tied to its COM terminal. Measure with the isolator out of circuit and the meter on battery, before relying on it.
- The KM003C appears under `/sys/class/hwmon` with name `powerz` on Raspberry Pi OS, and `in0_input` (VBUS) and `curr1_input` (IBUS) read sensibly against the meter.
- Whether the meter's battery charging port can stay connected while it measures, without adding noise to readings.
- Every USB cable carries data.
