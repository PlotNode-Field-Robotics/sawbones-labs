# What the bench MVP can check and do

Written 2 December 2026, the day the [bench MVP](bench-mvp-parts.md) was ordered. It lists everything the agent and the owner can check or do with the parts ordered that day plus the hardware already on hand, as found in the inventory photos. It is a menu, not a plan: each line is a job the bench can take on once its parts are in.

**How to read it.** Every job says which parts it uses. "Agent reads" means the result arrives as data over a link the agent owns, so it can be logged, compared and recorded in C.H.A.R.T. as measured. "Person" means a human places a probe, turns a knob or plugs something in. Lines marked *to verify* rest on something not yet confirmed on the real part.

**What this bench never does.** Nothing on it switches power on command: no relays, no programmable supply, no armed rail. Low voltage only, up to 12 V DC on the bench itself; anything above that is a logged exception. No mains, no PV strings, and no 48 V bank work until the safety-rated meter and the Interlock exist.

**Changed 2 December 2026:** sending on a serial port is allowed with the owner's fingerprint approval for each exact message. The solar ports (inverter and battery) are excepted: they stay listen-only, always. Everything else in this paragraph stands.

## What is on the bench

**Ordered 2 December (arriving 8 to 12 December):** OWON XDM1241 meter; ChargerLAB POWER-Z KM003C; ADuM3160 USB isolator; Waveshare Mini Base Board (B) for the CM4; 4-port USB 2.0 hub; Waveshare isolated USB to RS232/RS485/TTL; DROK LD25 USB load; USB-C PD trigger board with display; twelve USB-C breakouts with 5.1 kΩ on CC; twenty barrel-to-screw-terminal plugs; two RJ45 breakouts; reference USB cables (240 W C-to-C, A-to-C, A-to-micro); 21-piece test lead kit; 1% resistor kit; jumpers; soldering tools and supplies; three practice kits; the prototype board and header kit.

**On hand:** the spare PiKVM CM4 (CM4102000, 2 GB, Wi-Fi and Bluetooth); a second spare PiKVM V4 Mini, kept whole; S2Pi CM4 heatsink with PWM fan; PinePower Desktop V2; Pinecil V2 with micro tips and its breakout board; five ESP32 boards (three USB-C, two micro-USB); sensors: SHT45 (several), DHT22 (three), DS18B20 waterproof probes, LD2410C mmWave radar (three), KXTJ3-1057 accelerometers (two); power stages: 12/24 V to 5 V 5 A converter, 12/24 V to USB-C converter, two IP6518 fast-charge boards; TRENDnet gigabit PoE splitter; HUAREW breadboard kit with HW-131 power module; ALFA AWUS036AC Wi-Fi adapter; solder, flux, 20 AWG wire.

**On site, reachable over the network:** the two EG4 3000EHV-48 inverters and the Eco-Worthy 48 V packs through Solar Assistant on the Pi 5; the spare Home Assistant Yellow (the FlynnOS brain, with its new NVMe drive).

## 1. Measuring anything up to 12 V (the meter)

The XDM1241 reaches the S.A.W. brain over USB through the isolator. The agent identifies it, reads it and sets its function and range itself; a person places the probes.

| Job | Parts | Who |
| --- | --- | --- |
| DC and AC voltage on any rail or pin | XDM1241, test leads | Person probes, agent reads |
| DC and AC current, from microamps to 10 A, in series | XDM1241, leads, barrel plugs or breakouts to break into the circuit | Person wires in, agent reads |
| Resistance, continuity, diode test | XDM1241, leads, hooks | Person probes, agent reads |
| Capacitance | XDM1241 | Person probes, agent reads |
| Frequency and period: PWM outputs, clock pins, a buzzer drive | XDM1241 | Person probes, agent reads |
| Temperature with the K-type thermocouple that comes with the meter | XDM1241 | Person places, agent reads |
| Two readings at once on the dual display (volts and frequency, say) | XDM1241 | Agent sets |
| Logging up to 1,000 points on the meter itself, at up to 65 readings a second | XDM1241 | Agent starts and collects |
| Instrument health: model, serial and firmware, read at every start, so a swapped or reflashed meter is noticed | XDM1241 `*IDN?` | Agent |

## 2. Watching power into a board (the power meter)

The KM003C sits between the PinePower and the board under test. The Linux driver gives the brain its readings with no code of ours.

| Job | Parts | Who |
| --- | --- | --- |
| Live volts, amps and watts into a USB-C board | KM003C, reference C-to-C cables | Agent reads |
| Energy and charge used over a session (watt-hours, amp-hours) | KM003C | Agent reads |
| D+ and D− voltages: whether a device is asking for fast charging, and how | KM003C | Agent reads |
| CC line voltages: what the supply offers and what the device draws | KM003C | Agent reads |
| Which voltages and currents a charger offers over USB PD | KM003C screen; over its data port *to verify* | Person reads screen, or agent |
| Which fast-charge protocols a charger supports | KM003C | Person reads screen; agent *to verify* |
| Current direction: whether power is flowing backwards (a powered device feeding the supply) | KM003C, signed current | Agent reads |
| Cross-check of the KM003C's voltage against the meter's, so each instrument checks the other | KM003C, XDM1241 | Agent |

## 3. Power experiments (supplies, converters, loads)

| Job | Parts | Who |
| --- | --- | --- |
| 5 V, 9 V, 12 V, 15 V or 20 V on screw terminals from the PinePower, measured on the way | PinePower, KM003C, PD trigger | Person sets the DIP switch, agent reads |
| 3.3 V and 5 V breadboard rails from the HW-131, its input measured | PD trigger at 9 V, barrel plug, HW-131, KM003C | Agent reads |
| Load test any USB supply: step the current from 0.25 A to 4 A and log where the voltage sags or the supply cuts out | DROK LD25, KM003C | Person turns the knob, agent reads |
| Converter efficiency: power in on one instrument, power out on the other. Targets on hand: the 5 V 5 A converter, the USB-C converter, the two IP6518 boards, the PoE splitter | XDM1241, KM003C, LD25, barrel plugs | Person wires, agent computes |
| Load regulation: output voltage at no load, half load and full load | LD25, KM003C or XDM1241 | Agent |
| No-load current: what a converter wastes doing nothing | XDM1241 in series | Agent |
| Rough ripple: the meter's AC volts on a DC rail gives the size of the ripple, not its shape | XDM1241 | Agent |
| Heat under load: thermocouple on a regulator, converter or the LD25 itself | XDM1241 thermocouple, DS18B20, SHT45 | Agent |
| USB port limits: how much the brain's ports, the hub and the Pi 5's ports deliver before the voltage drops | LD25, KM003C | Agent |
| Real capacity of a power bank: energy delivered to a steady load until it stops | LD25, KM003C | Agent |
| PoE delivered power: the splitter set to 5 to 12 V into a known load | TRENDnet splitter, barrel plug, LD25 or resistor, XDM1241 | Agent |
| Barrel supply survey: label each wall adapter in the pile with its real voltage, polarity and voltage under load | XDM1241, barrel plugs, LD25 via breakout | Person plugs, agent records |

## 4. Cable checks

| Job | Parts | Who |
| --- | --- | --- |
| USB cable: data or power only. A board enumerates through it or it does not | ESP32, brain, KM003C | Agent |
| USB cable: USB 3 lines present (a USB 3 device connects at 5000M) | brain or Pi 5, a USB 3 device such as the ALFA | Agent |
| USB-C cable: e-marker rating (current, speed, maximum voltage) | KM003C screen; over data *to verify* | Person or agent |
| USB cable resistance: voltage at the near end (KM003C) minus voltage at the far end (meter on a breakout), divided by the current (LD25) | KM003C, breakout, XDM1241, LD25 | Agent computes |
| USB cable wiremap: continuity of VBUS, GND, D+, D− and CC through a breakout | breakouts, XDM1241 | Person probes, agent reads |
| Grading the owner's cable pile against the new reference cables, and labelling each D or P | all of the above | Person plugs, agent records |
| Network cable: pair faults and distance with the network chip's cable test (`ethtool --cable-test`) | CM4 or Pi 5 Ethernet *to verify* | Agent |
| Network cable: negotiated speed (a cable that drops from gigabit to 100 Mb has a bad pair), error counters, throughput and loss with `iperf3` | brain, Pi 5 or PiKVM at the far end | Agent |
| Network cable: wiremap and resistance per conductor (bad crimps, copper-clad aluminium) | two RJ45 breakouts, XDM1241 | Person probes, agent reads |
| PoE: voltage on the pairs at a breakout (44 to 57 V, a logged exception) or delivered power after the splitter (within scope) | RJ45 breakout or splitter, XDM1241 | Person, agent |
| DC barrel leads: polarity, continuity, voltage drop | barrel plugs, XDM1241 | Person, agent |

## 5. Components and solder joints

| Job | Parts | Who |
| --- | --- | --- |
| Resistor value and tolerance, against the 1% kit as reference | XDM1241, resistor kit | Agent |
| Capacitor value; spotting a dead electrolytic | XDM1241 | Agent |
| Diode and LED forward voltage and polarity | XDM1241 diode mode | Agent |
| Every solder joint: continuity to where it should go, and no short to its neighbour (bridge check between adjacent header pins) | XDM1241, hooks | Person probes, agent logs |
| Switch, button and fuse checks | XDM1241 | Person, agent |
| Practice kits as test pieces: a dead LED on the chaser shows as a dip in its current pattern as the lights step round | KM003C, Gikfun and EGSCST kits | Agent |
| Soldering coaching: the Pinecil reports tip temperature, setpoint and power over Bluetooth while each joint is made; the meter then proves the joint. A camera is added later with the T.A.B.L.E. | Pinecil (IronOS 2.21 or later *to verify*), ESP32 or brain Bluetooth, XDM1241 | Person solders, agent watches and checks |

## 6. Microcontrollers and sensors

| Job | Parts | Who |
| --- | --- | --- |
| Flash, run and read the serial console of every ESP32 from the brain | brain, hub, reference cables | Agent |
| Power profile of an ESP32: boot, Wi-Fi connect, transmit, idle | KM003C | Agent |
| Deep-sleep current in microamps, for battery-powered designs | XDM1241 in series on a breakout or barrel lead | Agent |
| Brown-out behaviour: the board at 5 V against the board at the HW-131's 3.3 V rail, and under the hub's limits | HW-131, KM003C, hub | Agent |
| ESP32 ADC calibration against the meter | ESP32, XDM1241 | Agent |
| Temperature and humidity, cross-checked: SHT45 against DHT22 against DS18B20 against the meter's thermocouple. Disagreement tells the agent which sensor drifts, and only an agreeing pair earns the measured tier | sensors, ESP32 or brain I2C and 1-Wire | Agent |
| Presence and distance with the LD2410C radar: knowing when a person is at the bench, which later feeds approvals and safety | LD2410C, ESP32 or the RS232/RS485/TTL adapter's TTL side | Agent |
| Vibration and tilt with the KXTJ3 accelerometers: fans, pumps, a motor on the bench, a board being knocked | KXTJ3, ESP32 or brain I2C | Agent |
| Sensors straight on the brain's 40-pin header (I2C, 1-Wire, UART) without an ESP32 | brain carrier GPIO | Agent |
| Bench climate: ambient and enclosure temperature, which matters for the Arizona heat | SHT45, DS18B20 | Agent |
| Brain's own health: CM4 temperature, fan speed through the carrier's fan controller, clock kept by the carrier's real-time clock | carrier (B), S2Pi fan | Agent |

## 7. Serial ports and the solar system

**What the host serves today (#337).** `saw-bench` serves a listen-only serial tap (`serial_tap` in its file): it records the line to a file in the state directory and tells the agent only numbers about it (bytes, frames with a good checksum, stretches that matched no good frame, file size, time of the last byte). **What a tap hears never reaches the agent**, in any reply, log line or export. Reading the capture, finding the baud rate and framing from it, and turning it into fixtures is done from the file, by the person or an agent working on the file, not through the bench's tools. The Solar Assistant MQTT reader is a library only and is not wired into the host: it connects to another computer with credentials and brings that computer's text.

| Job | Parts | Who |
| --- | --- | --- |
| Identify an unknown port without connecting anything that talks: idle voltage on each pin to ground. RS232 idles a few volts negative; RS485 sits near zero between A and B; a power pin (the EG4's pin 4 at about 12 V) shows itself | RJ45 breakout, XDM1241 | Person probes, agent reads |
| Ground check before any data link: with everything powered off, resistance from the EG4 RS232 ground to battery negative | XDM1241 | Person probes, agent reads |
| Listen to EG4 inverter traffic on RS232, receive only, alongside Solar Assistant through a pass-through tap | isolated RS232/RS485 adapter, two RJ45 breakouts | Agent |
| Listen to Eco-Worthy battery RS485 traffic (the JBD BMS's isolated port), receive only | isolated adapter, RJ45 breakout | Agent |
| Baud rate and framing found from the capture, not assumed | adapter | Agent |
| Recorded captures become test fixtures for the decoders in the repo | adapter, repo | Agent |
| Solar Assistant's MQTT feed: inverter and battery data over the network today, with the repo's existing reader | Pi 5 (Solar Assistant), brain | Agent |
| TTL serial to any device's debug port at 3.3 V or 5 V (routers, other boards) | adapter's TTL side, hooks | Person connects, agent reads |
| Bluetooth census: every Bluetooth device in range by name and signal, including battery packs that have Bluetooth, the Pinecil and other power gear | ESP32 or the CM4's own Bluetooth | Agent |

## 8. Networks and radio

**What the host serves today (#337).** `saw-bench` serves the passive network checks only: link state (speed, carrier) and the driver's `ethtool -S` counters, through a `netcheck` entry. The cable test, `iperf3` and Wi-Fi scans are libraries, need typed consent and cannot be reached from the host's file, so the rows below that need them are not yet available through the bench's tools.

| Job | Parts | Who |
| --- | --- | --- |
| Wi-Fi survey on 2.4 and 5 GHz: networks, channels, signal strength around the homestead | ALFA AWUS036AC on the brain or Pi 5 | Agent |
| Monitor-mode capture of the owner's own Wi-Fi | ALFA (driver support for monitor mode *to verify*) | Agent |
| Throughput and latency between any two nodes on the network (`iperf3`) | brain, Pi 5, PiKVM, Yellow | Agent |
| Second Wi-Fi radio for the pack to join a site network while its own radio does something else | ALFA | Agent |
| Zigbee and Thread listening on the Yellow's radio | Home Assistant Yellow | Agent, through Home Assistant |

## 9. Hands on another computer (the PiKVM)

With the second spare PiKVM V4 Mini, at the T.A.B.L.E. or in the pack.

| Job | Parts | Who |
| --- | --- | --- |
| See the screen of any computer with HDMI, including BIOS and boot screens | PiKVM, HDMI | Agent |
| Read text on that screen (built-in OCR on snapshots) | PiKVM | Agent |
| Type and move the mouse as a USB keyboard and mouse | PiKVM OTG | Agent, with approval |
| Mount a virtual USB drive or CD, to boot or reinstall an operating system | PiKVM | Agent, with approval |
| Press power and reset through the ATX port; read the power LED | PiKVM ATX board | Agent, with approval |
| Recovery console into the PiKVM itself | PiKVM USB serial port, brain | Agent |

## 10. Learning and building

| Job | Parts | Who |
| --- | --- | --- |
| Through-hole practice: rows of joints, then IC legs | Gikfun, EGSCST, Pinecil | Person |
| Header rows and hand-wiring on perfboard, the two joints the real builds use most | Smraza kit | Person |
| Tinning and joining wire, heat shrink | 20 AWG wire, heat shrink, strippers | Person |
| Surface-mount practice, last | ISolderStore kit | Person |
| First real builds on perfboard: a sensor board for an ESP32, a USB-C power breakout with screw terminals, a known-value resistor fixture for meter checks | Smraza kit, breakouts, resistors | Person builds, agent checks |
| Mounting the brain, carrier and boards on standoffs to a plate | standoff kit | Person |

## What it cannot do yet

| Gap | Why it matters | Fix |
| --- | --- | --- |
| No oscilloscope or logic analyzer | Waveforms, ripple shape, serial and I2C timing cannot be seen, only averages | The HiLetgo 8-channel logic analyzer ($12.69) from the Bench Core list |
| No precision voltage reference | Nothing on the bench is known to better than the meter itself; instruments only cross-check each other | The AD584 reference module ($15.49) from the Bench Core list (P1.4) |
| No programmable supply or load | Voltage and current sweeps are by hand, step by step | Deliberate: anything the agent can set is an output, and outputs wait for the Interlock |
| No switching of anything | The agent cannot power-cycle a board | Deliberate; the switched hub and the trust root come in P1 and P2 |
| RS485 loopback for the bus guard (P1.5) | One adapter cannot talk to itself on RS485 | A second RS485 transceiver later |
| No CAN | The EG4 parallel port and battery CAN cannot be heard | A receive-only CAN transceiver later |
| Full USB-C wiremap including the USB 3 pairs | The breakouts on hand bring out USB 2 lines and CC only | Two 24-pin breakouts (round 2) |
| Anything above 12 V on the bench, the 48 V bank, mains | Not safe with this meter and no Interlock | A safety-rated meter and P1 first |

## Checks on arrival that unlock lines above

- XDM1241 answers `*IDN?` through the isolator, and changes function on command.
- KM003C shows up as `powerz` under `/sys/class/hwmon`, and whether its PD and e-marker data are reachable over its data port.
- `ethtool --cable-test` on the CM4 and the Pi 5: supported or not.
- The ALFA's driver on the brain's kernel, and whether it does monitor mode.
- The PD trigger board's output connection (screw terminals or solder pads).
- The Pinecil's IronOS version (2.21 or later for Bluetooth).
- The S2Pi fan's plug and voltage against the carrier's 5 V fan header (connect the fan before powering on).
- USB enabled on the carrier with `dtoverlay=dwc2,dr_mode=host` in `config.txt`.
