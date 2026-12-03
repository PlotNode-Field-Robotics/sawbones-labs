# Bench brain kit

Files for setting up the S.A.W. bench brain: a CM4 (taken from a spare PiKVM V4 Mini) on a Waveshare CM4-IO-BASE-B carrier. The step-by-step runbook is [docs/bench-mvp-bringup.md](../../docs/bench-mvp-bringup.md). Follow that; this page only says what each file is.

| File | What it is | Where it runs |
| --- | --- | --- |
| `config.txt.fragment` | The lines added to `config.txt`: I2C, the carrier's clock (RTC) and fan controller, audio off, and the USB Plan B line. 1-Wire and DHT22 lines are there but left off. Every line names its source. | Copied onto the microSD card by `prepare-sd.sh` |
| `prepare-sd.sh` | Sets up a freshly flashed card: hostname, one user who logs in with an SSH key only, SSH on, wired Ethernet with DHCP, and the fragment above. Changes nothing outside the card's boot partition. Takes no Wi-Fi password. | The Mac (or any Linux box), with the card mounted |
| `99-sawbones-bench.rules` | udev rules: stable names under `/dev/sawbones/` for the meter, the solar tap and ESP32 boards, and the file modes that keep the solar tap receive only. | The brain, `/etc/udev/rules.d/` |
| `arrival-checks.sh` | Prints the arrival checks as a markdown table (pass, fail, not present, needs a human). Read only, no root, sends nothing to any instrument. | The brain |
| `saw-bench.service` | A hardened systemd unit for the bench host (`crates/sawbones-mvp-host`), run `--headless`. Leave it disabled until the export outbox exists: headless, it keeps nothing yet. | The brain, later |

## Order of use

1. Flash Raspberry Pi OS Lite (64-bit), a release from 24 November 2025 or later (it must have cloud-init), onto the PiKVM's microSD card with Raspberry Pi Imager. Skip Imager's customisation.
2. With the card still in the Mac:
   ```sh
   ./prepare-sd.sh /Volumes/bootfs saw-brain ~/.ssh/id_ed25519.pub
   ```
   Add `--dry-run` first to see what it will write. Run it again any time: it replaces its own block, never doubles it.
3. Boot the brain on wired Ethernet (fan plugged in first), then `ssh saw@saw-brain.local`.
4. On the brain: copy this folder over, then
   ```sh
   sudo groupadd --system sawbones
   sudo install -m 0644 99-sawbones-bench.rules /etc/udev/rules.d/
   sudo udevadm control --reload && sudo udevadm trigger --subsystem-match=tty
   ./arrival-checks.sh
   ```
5. Fill in the meter's port in the rules file (the steps are in the file), reload, and run `arrival-checks.sh` again.
6. `saw-bench.service` waits until the bench host binary exists.

## Notes

- If the hub and other USB devices do not appear after first boot, use USB Plan B: put the card back in the Mac and run `prepare-sd.sh --usb-dwc2 ...` (see the runbook). Running it later without `--usb-dwc2` undoes Plan B.
- Nothing in this folder holds a key, a password, a Wi-Fi name or an address. Keep it that way.
- `prepare-sd.sh` keeps the first original of each file it changes as `<name>.sawbones-orig` on the card.
