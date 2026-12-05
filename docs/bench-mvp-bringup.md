# Bench MVP bring-up runbook

Written 2 December 2026 for the parts arriving 8 to 12 December. It takes the [bench MVP](bench-mvp-parts.md) from boxes on the table to first jobs from the [capabilities menu](bench-mvp-capabilities.md). The owner does the hands-on steps; the lead agent sits beside him, reads the instruments and records every result.

**How to read it.** Each step has the same five parts: what you need on the table, what to do, what you should see, what the agent checks and records, and when to STOP. STOP means: hands off, unplug power if it is safe to, and tell the agent. Nothing on this bench is worth a damaged part or a burnt finger.

"To verify" means nobody has confirmed it on our real parts yet. Those lines are arrival checks, collected in the [tick-list](#arrival-checks-tick-list) at the end.

The files the steps use are in [`deploy/brain/`](../deploy/brain/README.md).

## Safety rules (read these first)

| Rule | Why |
| --- | --- |
| **12 V DC is the bench limit.** Nothing above 12 V on the bench. PoE pairs (44 to 57 V) are a logged exception: measure after the PoE splitter instead. No mains, no PV strings, no 48 V battery work. | The meter is rated CAT I 1000 V / CAT II 600 V for bench work only, and there is no Interlock yet. |
| **The agent switches nothing on the thing under test.** You set the PD trigger's DIP switches and the LD25's knob by hand. The agent only reads. The one exception is sending on a serial port, which needs your fingerprint approval for each exact message (see [Sending on a serial port](#sending-on-a-serial-port)). | There is no Interlock and no relay on this bench. The only other thing the agent sends is the meter's fixed command set, and its mode changes are classed by effect (decision open in #311). |
| **Connect the fan BEFORE you power the carrier.** The carrier's fan header is **5 V only**: a 12 V fan will not work on it. | Waveshare: "Please connect the fan before turning on the power of the base board", and "This model only supports a 5V fan" ([wiki](https://www.waveshare.com/wiki/CM4-IO-BASE-B)). |
| **Never plug or unplug anything on the carrier while it is powered.** That includes the fan, the CM4 and USB devices plugged straight into the carrier. (The hub and devices on it are hot-pluggable as normal USB.) | Waveshare: "Do not plug or unplug any devices while powered on" ([wiki](https://www.waveshare.com/wiki/CM4-IO-BASE-B)). |
| **The carrier's 5 V input has no protection.** Use only the PiKVM's own 5.1 V 3 A supply. Never feed it from the bench supply or a PD trigger. Do not short it. | Waveshare: "The module doesn't have any protection circuit"; the CM4 needs 5 V 2 A or it can shut down or slow down ([wiki](https://www.waveshare.com/wiki/CM4-IO-BASE-B)). |
| **Static.** Touch a grounded metal object (or wear a wrist strap if you have one) before handling the CM4. Hold it by the edges. Do not touch the two board-to-board connectors on its underside or the gold contacts. Keep it on the silicone mat or in an anti-static bag, never on carpet. | The CM4 and its two 100-pin connectors are the most fragile parts on the bench. |
| **The CM4's two connectors go straight down, never at an angle.** Line both up, then press evenly over each connector until it clicks. To remove, lift evenly from both ends, a little at a time. | Rocking it bends the connector contacts. |
| **Solar comms are receive only, and last.** Measure the port pins before anything connects. Do the ground check first. Never plug Ethernet or PoE gear into the inverter's RS232 jack. Leave the inverter's pin 4 (about +12 V) unconnected. Never use the battery's RJ11 RS232 (not isolated) without the isolated adapter. | Port facts are from sibling models and are to verify on our units ([capabilities, section 7](bench-mvp-capabilities.md)). |
| **Leaded solder (Sn60/Pb40).** Good ventilation; a fan blowing the fumes away from your face. No food or drink at the bench. Wash your hands with soap after soldering and before eating. Put the iron in its stand every time you let go of it. Wear glasses when cutting leads: they fly. | Lead and flux fumes. |
| **KM003C limits.** Under 50 V and 6 A, and it has no reverse voltage protection. On this bench it never sees more than 12 V. | ChargerLAB manual ([manual](https://manuals.plus/m/1bf47b09e519855ee177f4ed9169fd5ef6ce8c37fd4277e45968e428f176eefe)). |
| **Meter leads.** Black in COM. Red in V/Ω for volts and ohms. Move the red lead to a current jack only for a current reading, and move it back straight after. Never measure volts with the red lead in a current jack. | A lead left in a current jack shorts whatever it touches. |

## Before the parts arrive

Do this as soon as possible. It needs only the Mac and the PiKVM's microSD card. Taking the card out of the PiKVM needs the PiKVM opened, so this can also wait for step 1.

1. Back up the PiKVM's card if you want that PiKVM to go back to how it was. Otherwise it can be reflashed with the PiKVM OS later.
2. Flash **Raspberry Pi OS Lite (64-bit)**, a release from **24 November 2025 or later**, with Raspberry Pi Imager. Those releases set up the first user with cloud-init ([Raspberry Pi news, 27 Nov 2025](https://www.raspberrypi.com/news/cloud-init-on-raspberry-pi-os/)). Skip Imager's own customisation; the script does it.
3. With the card still in the Mac, from the repo:
   ```sh
   ./deploy/brain/prepare-sd.sh --dry-run /Volumes/bootfs saw-brain ~/.ssh/id_ed25519.pub
   ./deploy/brain/prepare-sd.sh /Volumes/bootfs saw-brain ~/.ssh/id_ed25519.pub
   ```
   The last argument is your **public** key (`.pub`). The script refuses a private key.
4. Eject the card.

| What you should see | Agent records | STOP if |
| --- | --- | --- |
| `wrote user-data`, `wrote network-config`, `wrote config.txt`, then "Done". | The Raspberry Pi OS release date and image name. | The script says the card has no cloud-init `meta-data`: the image is too old. Reflash with a current one. |

First boot is over **wired Ethernet**. Wi-Fi is set up later, on the brain itself, so no Wi-Fi password is ever written to the card or the repo.

## Bring-up order

| Step | What | Unlocks |
| --- | --- | --- |
| 1 | Pull the CM4 from the chosen spare PiKVM | The brain |
| 2 | Heatsink and fan on the CM4 | Safe running |
| 3 | Mount on the carrier with standoffs | A brain to boot |
| 4 | First boot | Everything after |
| 5 | Network and SSH, then the arrival checks | The agent on the brain |
| 6 | Hub, isolator and meter | Section 1 of the menu |
| 7 | KM003C in the PinePower chain, cross-checked against the meter | Section 2 |
| 8 | PD trigger at 9 V to barrel to the breadboard module | Section 3 |
| 9 | First jobs | Sections 4 to 6 and 10 |
| 10 | Solar ports, LAST | Section 7 |

### Step 1. Pull the CM4 from the spare PiKVM

| | |
| --- | --- |
| **On the table** | The spare PiKVM V4 Mini chosen for the brain (the other spare stays whole), a small screwdriver set, the silicone mat, an anti-static bag. |
| **Do** | Unplug every cable from the PiKVM. Touch grounded metal. Open the case. How the V4 Mini's case opens is **to verify**: look first, take a photo before you undo anything, and keep its screws in a labelled bag. Lift the CM4 off evenly from both ends (see the safety rules). Set it on the mat, connectors up. Take out the microSD card if you have not already. |
| **You should see** | A CM4 with no damage. Its label should read CM4102000 (2 GB RAM, wireless, no eMMC). |
| **Agent records** | A photo of the CM4 label (keep any serial number out of the repo). Which PiKVM it came from. |
| **STOP if** | The case needs force to open, a connector looks bent, or the label is not a CM4102000 (a CM4 with eMMC does not boot from microSD the same way). |

### Step 2. Heatsink and fan

| | |
| --- | --- |
| **On the table** | The CM4, the S2Pi CM4 heatsink with PWM fan, its thermal pads and screws, the carrier board (not powered). |
| **Do** | First, check the fan against the carrier: look at the fan's plug and its label for the voltage, and compare with the carrier's fan header. The header is 5 V only. Then peel the film off the thermal pads, line the heatsink up with the CM4's chips, and fix it as the S2Pi instructions show. Check the heatsink and its screws do not touch the board-to-board connectors on the underside. |
| **You should see** | A fan rated 5 V with a plug that fits the carrier's fan header. Whether the S2Pi fan is 5 V and whether its plug fits are **to verify**. |
| **Agent records** | Fan voltage from its label, plug type and pin count, a photo of the header and the plug side by side. |
| **STOP if** | The fan says 12 V, the plug does not fit, or the plug would have to be forced or rewired. Do not power anything; the agent works out an adapter first. |

### Step 3. Mount on the carrier

| | |
| --- | --- |
| **On the table** | The CM4 with heatsink, the Waveshare CM4-IO-BASE-B, the M2.5 nylon standoffs. |
| **Do** | Fit standoffs under the carrier's mounting holes so it sits flat on the mat. Line the CM4 up over both connectors and press it straight down until both click. Plug the fan into the fan header **now**. Put the microSD card into the carrier's card slot. Plug in the Ethernet cable. Do **not** plug in power yet. |
| **You should see** | The CM4 flat, both connectors fully seated, the fan cable clear of the fan blades. |
| **Agent records** | A photo of the assembled brain. Silkscreen check: CM4-IO-BASE-B Rev4. |
| **STOP if** | The CM4 sits higher at one end, or the fan cable rubs on the blades. |

### Step 4. First boot

| | |
| --- | --- |
| **On the table** | The assembled brain, the PiKVM's 5.1 V 3 A USB-C supply, Ethernet to your router or switch. |
| **Do** | Fan connected? Card in? Then plug the supply into the carrier's USB-C power port. Wait about five minutes: the first boot resizes the card and runs cloud-init. |
| **You should see** | The carrier's power light on, the fan spinning (it may only spin up once the CPU warms; the fan control starts to speed it at 45 °C and runs it flat out from 65 °C, per the fragment), the Ethernet lights blinking. |
| **Agent records** | Time of power-on. |
| **STOP if** | Smoke, a hot smell, a part too hot to touch, or nothing lights at all. Unplug the supply at the wall. |

### Step 5. Network, SSH and the arrival checks

| | |
| --- | --- |
| **On the table** | The brain running, the Mac on the same network. |
| **Do** | From the Mac: `ssh saw@saw-brain.local`. Then copy the `deploy/brain/` folder over (the agent does this). On the brain, as in the [kit README](../deploy/brain/README.md): create the `sawbones` and `sawbones-mcp` groups, install the udev rules, and run `./arrival-checks.sh`. Once the `saw-bench` binary and its configuration exist, install the bench host service with step 6 of the [kit README](../deploy/brain/README.md) (user, `bluez` if the group is missing, binary, `/etc/sawbones/saw-bench.toml` with a `[[principal]]` for the agent's login, unit, enable, and the login added to `sawbones-mcp`). The service is the **daemon** (`saw-bench daemon`): it alone opens the instruments, and the agent's MCP client runs `ssh brain saw-bench front`, so the login needs **no instrument group** (`sawbones`, `dialout`, `plugdev`, `bluetooth`); its only extra group, `sawbones-mcp`, reaches the daemon's socket and nothing else. Then set up Wi-Fi on the brain itself if you want it (`sudo nmtui`); the password stays on the brain. |
| **You should see** | A login with no password asked (the key does it). A table from `arrival-checks.sh`, one row per key, with the clock, fan controller, fan RPM and config lines passing. |
| **Agent records** | The full table, matched by KEY against the [tick-list](#arrival-checks-tick-list). `uname -r`, the OS release, CPU temperature. Sets the clock into the RTC once the time is right (`sudo hwclock -w`, from the [Waveshare wiki](https://www.waveshare.com/wiki/CM4-IO-BASE-B)). |
| **STOP if** | No SSH after ten minutes (the agent helps: check the router's list of devices, or plug in a screen and keyboard). Fan RPM 0 while the CPU is above 50 °C: power off at once and check the fan plug. |

**Lock down the agent's login (after bring-up, when you are ready).** The agent's shell is limited to one fixed wrapper, and root is opened only by your signature for 1 to 60 minutes. On the brain, as root: `sudo deploy/brain/access/setup-agent-access.sh --dry-run AGENT_PUBLIC_KEY_FILE`, then again without `--dry-run`. Put your own public key in `/etc/sawbones/maint_allowed_signers` (the kit never writes that file, so without it no root window can open). The steps, the side doors checked and what is not yet proved are in the [access kit README](../deploy/brain/access/README.md). The installer refuses unless sshd's global settings say `StrictModes yes`, `PermitUserEnvironment no` and `UsePAM yes` and `pam_systemd` is in the SSH session stack (it never edits your sshd config). Opening a window from the Mac needs `--node NODE_ID`, the bench node you learnt from a trusted channel. Undo with `--remove`.

**USB Plan B.** Raspberry Pi OS turns on USB host on the CM4 by default (`otg_mode=1`, [Raspberry Pi docs](https://www.raspberrypi.com/documentation/computers/config_txt.html)). Waveshare's wiki instead says to add `dtoverlay=dwc2,dr_mode=host`. Which works on this carrier is **to verify**. If the `USB_HOST` check (USB devices) fails with the hub plugged in: shut down (`sudo poweroff`), unplug power, put the card in the Mac, run `prepare-sd.sh --usb-dwc2` with the same arguments, and boot again. Running it later without `--usb-dwc2` undoes this.

**ALFA Wi-Fi adapter.** Its chip (RTL8812AU) has an in-kernel driver from Linux 6.13. Raspberry Pi's 6.12 kernel source does not include that driver; their 6.15 and 6.18 branches build it ([rtw88 Kconfig, rpi-6.18.y](https://github.com/raspberrypi/linux/blob/rpi-6.18.y/drivers/net/wireless/realtek/rtw88/Kconfig)). Which kernel the current image ships is **to verify** with `uname -r` (`KERNEL`). On an older kernel it needs the DKMS driver; that is not a step-5 job.

### Step 6. Hub, isolator and meter

| | |
| --- | --- |
| **On the table** | The SABRENT hub, the ADuM3160 isolator (DSD TECH SH-G01A), the OWON XDM1241 with its USB-A to USB-B data cable, the meter's leads, a few resistors from the kit. |
| **Do** | (a) Charge the meter first (the manual says 0.5 to 1 hour before first use, [manual](https://www.manualslib.com/manual/2783530/Owon-Xdm1241.html)). (b) **Ground check, meter on battery, nothing on its USB:** with the meter off and its leads out, check whether the USB-B socket's metal shell connects to the COM jack. The meter cannot test itself, so use a second meter if one turns up, or a simple tester: the 9 V clip, a 1 kΩ resistor and an LED in series (the LED lights if they are joined). How best to do this check is to verify; if it cannot be done, record "not done" and keep the isolator in place. (c) Set the isolator to full speed. (d) Plug in: brain USB-A port → hub → isolator → meter data cable → meter's USB-B port. (e) The agent finds the CH340 port and sends `*IDN?` at 115200 baud. (f) Put a 1 kΩ and a 10 kΩ resistor from the kit across the leads; the agent switches to ohms and reads them. |
| **You should see** | A new `ttyUSB` port from the CH340. The meter answers with maker, model, serial and firmware. Resistor readings within 1 % of the value. |
| **Agent records** | The `*IDN?` answer (model and firmware in the log; the serial stays out of the repo). Which hub port the meter is on, and its `ID_PATH`, filled into the udev rules (steps are in the rules file). Whether function changes answer `OK` or `nOK`. The resistor readings. |
| **STOP if** | Nothing answers after the agent tries the documented flat commands (`*IDN?`, `MEAS1?`, `FUNC?`). Any lead in a current jack while measuring ohms. |

The meter's USB-C port is for charging only and carries no data. Whether it can stay plugged in while measuring without adding noise is **to verify**: the agent compares readings with and without it.

### Step 7. KM003C in the PinePower chain, cross-checked against the meter

| | |
| --- | --- |
| **On the table** | PinePower Desktop V2, both Silkland 240 W USB-C cables, the KM003C, a SUNGUY USB-A to C cable, a USB-C breakout (5.1 kΩ on CC), the meter. |
| **Do** | (a) KM003C data port → SUNGUY cable → hub. (b) PinePower port C3 → Silkland cable → KM003C input. (c) KM003C output → Silkland cable → USB-C breakout on the mat. (d) Meter on DC volts, probes on the breakout's VBUS and GND. |
| **You should see** | The KM003C's screen on, about 5 V. A `powerz` entry under `/sys/class/hwmon` (`KM003C` in the tick-list). The meter showing about 5 V. |
| **Agent records** | VBUS from `in0_input` (millivolts) and IBUS from `curr1_input` (milliamps, signed) next to the meter's reading, ten pairs over a minute. The difference. A provisional pass mark is "within 1 %" until both instruments' accuracy specs are checked (**to verify**). Whether PD and e-marker data are reachable over the data port (**to verify**; the kernel driver does not expose them, [powerz.c](https://github.com/raspberrypi/linux/blob/rpi-6.12.y/drivers/hwmon/powerz.c)). |
| **STOP if** | The KM003C gets hot, the voltage is not near 5 V with nothing but the breakout attached, or `powerz` does not appear (the agent checks the module is loaded; Raspberry Pi's kernel builds it as a module). |

Kernel facts used here: the `powerz` driver names its channels VBUS, VCC1, VCC2, VDP, VDM, VDD, IBUS and TEMP, and the sign of IBUS shows direction ([powerz.c](https://github.com/raspberrypi/linux/blob/rpi-6.12.y/drivers/hwmon/powerz.c), [kernel docs](https://docs.kernel.org/hwmon/powerz.html)).

### Step 8. PD trigger at 9 V to barrel to the breadboard module

| | |
| --- | --- |
| **On the table** | The PD trigger board, an ANLINK barrel-to-screw-terminal plug, two short lengths of 20 AWG wire (red and black), the HW-131 breadboard module on the 830-point breadboard, the meter. |
| **Do** | (a) Look at the PD trigger's output: screw terminals or solder pads (**to verify**). If pads, solder the two wires on: that is your first real soldering job, after the practice in [the soldering order](#soldering-practice-order). (b) Set the DIP switches to **9 V** (from the board's own table) with nothing connected. (c) KM003C output → PD trigger. (d) Meter on the trigger's output: check about 9 V and which side is positive. (e) Unplug the trigger. Wire positive to the barrel plug's + terminal, negative to −. Meter on continuity: barrel centre pin to the red wire. (f) HW-131 jumpers to 3.3 V or 5 V as you want them. Plug the barrel in, then plug the trigger back in. (g) Meter on each rail. |
| **You should see** | 9 V on the trigger's display and on the meter. Each breadboard rail at 3.3 V or 5 V as jumpered. The KM003C showing a small current (the module with no load). |
| **Agent records** | Trigger output voltage (KM003C and meter), rail voltages, no-load input current. |
| **STOP if** | The trigger shows more than 12 V. The polarity is reversed (centre pin must be positive). The HW-131's regulator gets too hot to touch. Any rail above 5.5 V. |

The HW-131 takes 6.5 to 12 V, centre positive, under 700 mA in all; it is a linear regulator, so 7 to 9 V runs coolest. Do not rely on its USB socket ([parts list](bench-mvp-parts.md)).

### Step 9. First jobs

In this order, from the [capabilities menu](bench-mvp-capabilities.md). Each one is its own session; the agent writes down the result as measured data.

| Order | Job | Uses |
| --- | --- | --- |
| 1 | Sort the cable pile against the reference cables: data or power only, label each D or P | ESP32, brain, KM003C, the new cables |
| 2 | Load-test and efficiency-test the converters on hand with the LD25 | LD25, KM003C, meter |
| 3 | ESP32 power profile and deep-sleep current | KM003C, meter in series |
| 4 | Sensor cross-check: SHT45, DHT22, DS18B20 and the meter's thermocouple | Sensors, ESP32 or the brain's header |
| 5 | Pinecil Bluetooth telemetry while practising soldering, and a meter check of every joint | Pinecil (IronOS 2.21 or later, **to verify**), meter |

Plug ESP32 boards straight into the carrier's USB ports, not the bus-powered hub: Wi-Fi bursts draw more current than the hub may give.

**Pinecil Bluetooth needs the iron known to BlueZ first.** The reader does not scan or pair; it reads an iron that BlueZ already lists, through `busctl` (the owner's choice). So before job 5: (1) check `PINECIL_IRONOS` and that Bluetooth is on in the iron's menu; (2) on the brain, `bluetoothctl power on`, then scan by hand (`bluetoothctl scan on`, then `scan off`) so the iron appears in BlueZ's device list; (3) if a read is refused, pair it by hand (`bluetoothctl pair`, owner at the brain; IronOS documents no pairing for reads, so this is **to verify**); (4) the agent reads one telemetry value through `busctl` and records `PINECIL_KNOWN`. The iron's Bluetooth address stays in the brain's own configuration, never in the repo. The service user also needs permission to call `org.bluez` on the system bus (`BUS_GROUP`, **to verify**; the `saw-bench.service` template adds the `bluetooth` group).

### Step 10. Solar ports, LAST

Only after steps 1 to 9 are done and the isolated Waveshare adapter has been seen working on the bench. The agent sends nothing to the inverter or the battery, now or later: those two ports are listen-only, always (owner, 2 December, confirmed again). The udev rules give the adapter read-only file permissions, which stop ordinary writes; the wiring (receive and ground only, through the isolated adapter) is the real guard.

| | |
| --- | --- |
| **On the table** | Two RJ45 screw-terminal breakouts, a short patch cable, the meter, the Waveshare isolated USB to RS232/RS485/TTL adapter. |
| **Do** | (a) **Pin ID, no data link:** with the RJ45 breakout on the EG4's RS232 jack, the meter on DC volts, measure each pin to the presumed ground pin. RS232 idles a few volts negative; a power pin (pin 4 at about 12 V) shows itself. (b) **Ground check, everything off:** with the inverter and battery system powered off, measure the resistance from the EG4's RS232 GND to battery negative. (c) Only then, receive only: two breakouts back to back as a pass-through, so Solar Assistant keeps working, and the adapter's RX and GND on the tap. Leave pin 4 unconnected. Same for the Eco-Worthy pack's isolated RS485 (A, B, GND). |
| **You should see** | Pin voltages that match the sibling-model notes (EG4 RS232: probably pin 1 TX, 2 RX, 4 about +12 V, 8 GND; JBD RS485: 1/8 B, 2/7 A, 3/6 GND). All of this is **to verify**. |
| **How the capture is made (#337)** | In `saw-bench`'s file, one `serial_tap` entry per port (see `crates/sawbones-mvp-host/README.md`), started with `--state-dir`. The tap opens the adapter receive only and writes `<state-dir>/captures/<id>-<n>.jsonl` (mode 0600). The agent's tools show only numbers about it: bytes, frames with a good checksum, stretches that matched no good frame, file size, time of the last byte. **The bytes themselves never come through the tools**: baud rate and framing are worked out from the file by `sawbones-serial-tap`'s offline tools, and the file never goes into the repository. The Solar Assistant MQTT reader is not part of the host. |
| **Control lines on the tap port (#337)** | Opening a serial port makes the kernel raise DTR and RTS before any code of ours runs; no byte is sent and `saw-bench` changes no modem line afterwards. Harmless on RS232 with only RX and ground wired. **On the Eco-Worthy pack's two-wire RS485 (A/B are both the receive and the transmit pair), an adapter whose driver-enable follows RTS turns its driver on when RTS rises and drives the bus.** The host does not solve this (it is the serial crate's, tracked separately). Do not tap that pair until you know the adapter's transmit enable does not follow RTS (a receive-only transceiver, or measure A/B with the meter while the port opens). **To verify.** |
| **Tap states and refusals (#337)** | `inventory` says per tap: capturing, nothing heard yet, STOPPED (byte, time or read cap, or a fault) or REFUSED. A tap stopped at a cap stays stopped until `saw-bench` restarts. A refused tap (state directory inside a git work tree, a `captures/` that is a symlink, loose or not yours, too many files) never opens its port and is not retried until restart. One port is one instrument: a file that names the same device twice is refused at start. |
| **Agent records** | Every pin voltage, the ground resistance, then raw captures with baud rate and framing worked out from the data. Captures become decoder test fixtures with anything site-specific removed. |
| **STOP if** | Any pin reads above 15 V. The ground check shows the two grounds joined and you were about to connect something not isolated. The adapter's TX line would have to be wired. Anything about the 48 V bank comes up: that waits for a safety-rated meter and the Interlock. |

### Signing the configuration (when the file is final)

Do this on the Mac, after step 9 and before anything relies on `orient` saying `signed`. Nothing in the bench MVP sends on a serial port, so an unsigned configuration does not stop any work; it only means every pair and tolerance is still your unsigned word (design section 3).

1. Make a key **for this one purpose**: `ssh-keygen -t ed25519 -f ~/.ssh/sawbones-config -C sawbones-config`. One key per kind of approval (decision 13): do not reuse the key you use for sending, for a root window or for anything else.
2. On the brain, as root, put one line in `/etc/sawbones/config_allowed_signers`: `owner namespaces="sawbones-config" ssh-ed25519 AAAA...` (the public key). The line must name `owner` and exactly the one namespace; the daemon refuses the whole file otherwise. The file and every directory above it must be owned by root (or the daemon's user) and not writable by group or others, or the daemon says `unsigned (allowed_signers_not_owner_only)`. The file is named by the daemon's start arguments (`--config-allowed-signers`, default `/etc/sawbones/config_allowed_signers`, already in `deploy/brain/saw-bench.service`), never by the configuration it vouches for: a `config_allowed_signers` key in the file is refused.
   Give the bench a name and a serial in the file's top lines, `bench_id = "bench-1"` and `config_serial = 1`, and make the service's `--bench-id` the same. Raise `config_serial` every time you sign a changed file: the daemon refuses a signature whose serial is lower than the highest it accepted (it keeps that in `config.serial` in the state directory), and one signed for another `bench_id`. Two texts signed at the same serial are not both accepted: once one has been accepted, the same serial over a different text is refused (`serial_text_changed`), so raise the serial for every change. The serial floor lives only in the state directory: wiping or reinstalling `/var/lib/sawbones` resets it, and an older signed file at a lower serial would then be accepted again. Keep the floor (or note the highest serial you signed) across a reinstall. A signature file that is a link is refused (`signature_unreadable`). A mark date up to one day after the brain's UTC date is accepted, for an owner east of UTC; the unit waits for `time-sync.target` so a Pi booting with a wrong clock does not restart in a loop. Every serial port also needs `mark_set = "YYYY-MM-DD"` (a date not later than the brain's clock), and `power` is `"undeclared"` (the default, treated as powered), `"none"` or `"behind"` with a `power_declared` date.
3. Print the canonical text and read the difference: `saw-bench config canonical /etc/sawbones/saw-bench.toml > saw-bench.toml.canonical`, and `saw-bench config diff /etc/sawbones/saw-bench.toml --state-dir /var/lib/sawbones`. Read what changed; this is what you are signing.
4. Sign it: `ssh-keygen -Y sign -n sawbones-config -f ~/.ssh/sawbones-config saw-bench.toml.canonical`, then move the `.sig` to `/etc/sawbones/saw-bench.toml.sig` (next to the file).
5. Restart the daemon and ask for `orient`: `config: digest ..., signed (key SHA256:...)`. If it says `unsigned (<reason>)`, the reason word says which piece is wrong (see the README's configuration section).

**The Mac approval helper is not built yet.** Today `ssh-keygen` shows its own prompt, which does not name the kind of approval, so a touch approves whatever it was asked to sign. Check the file name and the `config diff` output yourself before you sign. When the helper exists the prompt will name the kind in fixed words and the agent's client will not be able to use the key except through it (decision 13); until it is proven this step stays manual, and any change to the file needs a new signature.

## Arrival checks tick-list

Every row has a stable KEY. `arrival-checks.sh` prints the same keys, so a result is matched by key and the table never goes out of step. "Script" rows are filled by the script (some then need a person to look); the others are done by a person or the agent. The last column says where the item comes from: a reader's "to verify" list (conventions rule 10), a runbook step or a part's own notes. Copy the result column as you go.

| Key | Check | How | Comes from | Result |
| --- | --- | --- | --- | --- |
| `KERNEL` | Kernel release against 6.13 (ALFA driver) | script | Step 5 |  |
| `CONFIG_LINES` | `config.txt` lines present (I2C, RTC, fan, USB host) | script | Step 5 |  |
| `USB_HOST` | USB host works: the hub and devices enumerate (if not, USB Plan B) | script | Step 5 |  |
| `RTC` | RTC PCF85063A present as `rtc0` | script | `sawbones-brain`: exact RTC name text |  |
| `I2C_FAN` | Fan controller EMC2301 on i2c-10 at 0x2f (read probe only) | script | Waveshare wiki |  |
| `I2C_RTC` | RTC on i2c-10 at 0x51 (i2c-10 is the bus number Waveshare gives: to verify) | script | Waveshare wiki |  |
| `FAN_RPM` | Fan RPM above zero; the hwmon name is one of `emc2305`, `emc2301`, `emc2302`, `emc2303` | script | `sawbones-brain`: name may differ in the Raspberry Pi tree |  |
| `CPU_TEMP` | CPU temperature under 70 °C (and that `thermal_zone0` is the SoC) | script | `sawbones-brain` |  |
| `RPI_VOLT` | Under-voltage flag readable at hwmon `rpi_volt` (on the shipped kernel this is the only power flag expected) | script | `sawbones-brain`: sticky-bit timing also to verify |  |
| `THROTTLE_FILE` | Whether the old `get_throttled` file exists on this kernel | script | `sawbones-brain` (unverified on 6.12) |  |
| `KM003C` | KM003C under `/sys/class/hwmon` as `powerz` | script | Step 7 |  |
| `CH340_TTY` | A CH340 serial port (the meter) | script | Step 6 |  |
| `SOLAR_ADAPTER` | The Waveshare adapter's port (FT232RL, or CH343G on some versions: to verify) | script | udev rules |  |
| `UDEV_NAMES` | Names under `/dev/sawbones/` | script | udev rules |  |
| `CABLE_TEST` | `ethtool --cable-test eth0`: supported or not (run over Wi-Fi or a local console: it drops the link) | person | `sawbones-netcheck` |  |
| `ALFA_MONITOR` | ALFA lists monitor mode in `iw phy` | script | Step 5 |  |
| `SHT4X` | SHT45 shows as hwmon `sht4x` (overlay line `dtoverlay=i2c-sensor,sht4x`, address 0x44) | script | `sawbones-sysfs-sensors` |  |
| `W1_PROBES` | DS18B20 probes appear under `bus/w1/devices` (overlay on, 4.7 kΩ pull-up) | script | `sawbones-sysfs-sensors` |  |
| `DHT22` | DHT22 shows as an IIO device named `dht11*`, with the expected attribute names | script | `sawbones-sysfs-sensors` |  |
| `KXTJ3_BOUND` | KXTJ3 accelerometer binds under the stock driver at all. Its identity register (0x35) does not match what the driver expects, so it may not work; if it binds, one axis must read about 9.8 m/s² flat | script + person | `sawbones-sysfs-sensors` |  |
| `BT_ADAPTER` | Bluetooth adapter `hci0` present | script | `sawbones-pinecil` |  |
| `TOOL_ETHTOOL` | `/usr/sbin/ethtool` exists at that path | script | `sawbones-netcheck` |  |
| `TOOL_IPERF3` | `/usr/bin/iperf3` exists at that path | script | `sawbones-netcheck` |  |
| `TOOL_IW` | `/usr/sbin/iw` exists at that path | script | `sawbones-netcheck` |  |
| `TOOL_BUSCTL` | `/usr/bin/busctl` exists at that path | script | `sawbones-pinecil` |  |
| `METER_IDN` | Meter answers `*IDN?` through the isolator | person + agent | Step 6 |  |
| `METER_GROUND` | Meter data ground against its COM terminal | person | Step 6 |  |
| `S2PI_FAN_FIT` | S2Pi fan plug and voltage against the 5 V header (before power) | person | Step 2 |  |
| `PD_TRIGGER_OUT` | PD trigger output: screw terminals or solder pads | person | Step 8 |  |
| `PINECIL_IRONOS` | Pinecil IronOS version (2.21 or later for Bluetooth) | person | `sawbones-pinecil` |  |
| `RESISTOR_5K1` | Resistor kit has 5.1 kΩ | person | Parts list |  |
| `REF_CABLES` | Every new reference cable carries data | person + agent | Parts list |  |
| `CR1220` | CR1220 fitted, and the clock kept over a power-off | person | Step 5 |  |
| `CABLE_TEST_PI5` | `ethtool --cable-test` on the Pi 5 | person | `sawbones-netcheck` |  |
| `METER_MODE_CHANGE` | Meter changes function on command and answers `OK` or `nOK`; the reader notices a change mid-poll. This is the least certain part of the meter protocol | person + agent | `sawbones-xdm1241` |  |
| `METER_CHARGE_NOISE` | Meter charging port connected while measuring: any extra noise | person + agent | Step 6 |  |
| `KM003C_VS_METER` | KM003C VBUS agrees with the meter (provisional mark: within 1 %) | person + agent | `sawbones-powerz`, Step 7 |  |
| `KM003C_PD_DATA` | KM003C PD and e-marker data reachable over its data port (the kernel driver does not expose them) | agent | `sawbones-powerz` |  |
| `PINECIL_KNOWN` | Pinecil known to BlueZ (manual scan, pairing by the owner if needed), then one telemetry read through `busctl` | person + agent | `sawbones-pinecil` |  |
| `PINECIL_LONG_READ` | One `ReadValue` returns all 56 bytes with no offset option | agent | `sawbones-pinecil` |  |
| `BUS_GROUP` | Which group lets the service user call `org.bluez` on the system bus (Debian: `bluetooth`) | agent | `sawbones-pinecil`, `saw-bench.service` |  |
| `ESP32_RESET` | Opening an ESP32's port (DTR and RTS rise) resets the board or not. Test each adapter: open its port with the device attached and watch whether it resets, then write `open_resets_device = "no"` or `"yes"` on that instrument in the host's file (default `untested`; `inventory` shows it and `bench_status` counts the untested ports). A port still `untested` is not sendable. | person + agent | `sawbones-serial` |  |
| `SERIAL_8N1` | Each serial adapter accepts 8N1 at the rates used, and reports back within 2 % of 256000 | agent | `sawbones-serial` |  |
| `SERIAL_HANGUP` | Unplugging an adapter mid-read gives a hang-up error, not a stream of timeouts | person + agent | `sawbones-serial` |  |
| `ESP32_CHIPS` | Which USB chip each ESP32 board uses (`lsusb`) | agent | udev rules |  |
| `LD2410_LINE` | LD2410C line settings (256000 baud 8N1, 3.3 V), frame rate, frame length | agent | `sawbones-ld2410` |  |
| `SENSOR_WIRING` | Header pins, pull-ups and breakout address straps (SHT45 0x44, KXTJ3 0x0E or 0x0F) | person | `sawbones-sysfs-sensors` |  |
| `SOLAR_PORTS` | Solar port pins, ground check, receive only; baud and framing from captures (inverter and battery ports stay listen-only) | person + agent | Step 10, `sawbones-serial-tap` |  |

## Sending on a serial port

Serial ports are general-purpose, so the bench must be able to send on one when a job needs it. Two rules, from the owner (2 December):

- **Sending needs your fingerprint approval for each exact message.** It reuses the approach FlynnOS uses for its Touch ID approvals ([flynnos-alignment.md](flynnos-alignment.md)). The approval names the port and the exact bytes; a different message needs a new approval. Nothing is approved in advance or by default. This replaces the first brief's line that this bench has no approvals at all, for serial sending only.
- **The inverter and battery ports are listen-only, always.** They are opened through the receive-only type, which has no write path, and they are wired receive and ground only. Nothing can approve sending on them.

The approval path is a host job and is not built yet. Until it is, the agent sends on no serial port except the meter's fixed commands, which are classed by effect (conventions rule 8). The agent never sets a meter function that applies a stimulus (resistance, continuity, diode, capacitance, current): you turn the dial, the agent reads (decided 2 December, #311; to be revisited when the bench has a physical press).

### Before serial sending is ever enabled

**Serial sending is not wired into the bench host yet.** The `sawbones-serial-send` crate exists, but nothing on the bench calls it. These steps are for the day it is wired, and none of them is done before then. Details are in [serial-send.md](serial-send.md).

1. **Make the key.** On the Mac, make a new Touch ID key only for Sawbones serial sends, with a clearly labelled stub (for example `sawbones-serial-send` in its comment and file name). Not the FlynnOS key.
2. **Run the bench as its own non-root user, with no capabilities.** The sender refuses to set up if any of the process's user ids (real, effective, saved, filesystem) is 0, or if it holds any capability (inheritable, permitted, effective or ambient); so no `setuid`-to-root wrapper, no `AmbientCapabilities=` and no file capabilities on the bench binary.
3. **List the key in the allowed signers, root-owned.** On the brain, as root, add the key's public line with exactly `namespaces="sawbones-serial-send"` to an allowed-signers file that is owned by root, mode 0644, in a directory owned by root that no other user can write (every directory up to `/` too). The sender refuses a file the bench user owns or can write, or that sits under a directory it can write. No access-control list on the file or on any directory above it (`getfacl` shows none): the sender refuses one, because an ACL can let the bench write a directory whose mode bits say it cannot (it could then rename the file away, which stops sending, though it cannot plant a root-owned key). Never in the repository.
4. **Init the nonce store and the audit log.** Run `NonceStore::init` and `AuditLog::init` once each. The bench never makes either file itself.
5. **Set append-only on both.** As root: `chattr +a` on the nonce store and on the audit log. Check with `lsattr`. The code does not check the attribute; this step is what keeps the bench user from truncating or rewriting either file.
6. **Declare each sendable port free of energy.** In the send config, every `send_with_approval` port says `energy = "none"`: the owner's word that nothing reachable through it can switch, source or sink power beyond the device's own logic supply. The config refuses a sendable port without it.

## Soldering practice order

Iron: the Pinecil V2 at **320 to 350 °C** for the Sn60/Pb40 0.8 mm solder. Plenty of flux from the pens. Wipe the tip on the brass cleaner, keep it tinned, and put the iron in its stand every time.

| Order | Kit | What it teaches |
| --- | --- | --- |
| 1 | Gikfun LED Chaser (EK1974) | Lots of the same through-hole joint; it lights up when the joints are good |
| 2 | Header rows on the Smraza perfboard | The joint the real builds use most |
| 3 | Wire links and tinning 20 AWG wire, heat shrink | Joining wires |
| 4 | EGSCST NE555/CD4017 wheel (two boards, so a second try) | IC legs close together |
| 5 | ISolderStore SMD kit | Surface-mount, last |

After each kit the meter checks every joint: continuity to where it should go, no short to its neighbour. The PD trigger's pads (step 8), if it has pads, come after kit 3.

## What to buy still

| Item | Why | Note |
| --- | --- | --- |
| CR1220 coin cell, 3 V | Keeps the carrier's clock running with the power off. Not ordered. | Waveshare: "Can be connected to CR1220 button battery" ([wiki](https://www.waveshare.com/wiki/CM4-IO-BASE-B)). Fit it with the brain powered off. |

## Sources

| Fact | Source |
| --- | --- |
| Carrier: USB off by default and the DWC2 line; fan 5 V only, connect before power, EMC2301 at 0x2f on i2c-10, kernel 6.1.31 or later, fan overlay line; RTC PCF85063A at 0x51 on i2c-10, its config lines, CR1220, no DSI/CSI with the RTC; 5 V 2 A, no protection; no hot-plugging; `hwclock` | [Waveshare CM4-IO-BASE-B wiki](https://www.waveshare.com/wiki/CM4-IO-BASE-B) |
| `otg_mode=1` set by default on CM4 by Raspberry Pi OS | [Raspberry Pi config.txt docs](https://www.raspberrypi.com/documentation/computers/config_txt.html) |
| cloud-init `user-data`, `network-config`, `meta-data`, `enable_ssh`, release of 24 November 2025 | [Raspberry Pi news, 27 Nov 2025](https://www.raspberrypi.com/news/cloud-init-on-raspberry-pi-os/) |
| Older images: `ssh` file and `userconf.txt` | [Raspberry Pi getting started](https://www.raspberrypi.com/documentation/computers/getting-started.html) |
| Overlays `i2c-rtc` (pcf85063a), `i2c-fan` (emc2301), `w1-gpio`, `dht11`, `dwc2`; `i2c_vc` | [Kernel overlay README, rpi-6.12.y](https://github.com/raspberrypi/linux/blob/rpi-6.12.y/arch/arm/boot/dts/overlays/README) |
| `powerz` driver channels and USB ID 5fc9:0063; `emc2305` driver covers EMC2301 | [powerz.c](https://github.com/raspberrypi/linux/blob/rpi-6.12.y/drivers/hwmon/powerz.c), [emc2305.c](https://github.com/raspberrypi/linux/blob/rpi-6.12.y/drivers/hwmon/emc2305.c) |
| Raspberry Pi kernel builds `powerz`, `emc2305`, `pcf85063`, `w1-gpio`, `dht11` as modules | [bcm2711_defconfig, rpi-6.12.y](https://github.com/raspberrypi/linux/blob/rpi-6.12.y/arch/arm64/configs/bcm2711_defconfig) |
| KM003C 0 to 50 V, 0 to 6 A, no reverse voltage protection | [ChargerLAB KM003C/KM002C manual](https://manuals.plus/m/1bf47b09e519855ee177f4ed9169fd5ef6ce8c37fd4277e45968e428f176eefe) |
| XDM1241 115200 baud default, USB-C power, pre-charge | [OWON XDM1241 manual](https://www.manualslib.com/manual/2783530/Owon-Xdm1241.html) |
| Ordered parts, power path, solar port notes, rules | The owner's project brief (2 December 2026), [bench-mvp-parts.md](bench-mvp-parts.md), [bench-mvp-capabilities.md](bench-mvp-capabilities.md) |
