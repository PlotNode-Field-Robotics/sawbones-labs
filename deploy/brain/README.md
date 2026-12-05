# Bench brain kit

Files for setting up the S.A.W. bench brain: a CM4 (taken from a spare PiKVM V4 Mini) on a Waveshare CM4-IO-BASE-B carrier. The step-by-step runbook is [docs/bench-mvp-bringup.md](../../docs/bench-mvp-bringup.md). Follow that; this page only says what each file is.

| File | What it is | Where it runs |
| --- | --- | --- |
| `config.txt.fragment` | The lines added to `config.txt`: I2C, the carrier's clock (RTC) and fan controller, audio off, and the USB Plan B line. 1-Wire, DHT22 and SHT45 lines are there but left off. Every line names its source. | Copied onto the microSD card by `prepare-sd.sh` |
| `prepare-sd.sh` | Sets up a freshly flashed card: hostname, one user who logs in with an SSH key only, SSH on, wired Ethernet with DHCP, and the fragment above. Changes nothing outside the card's boot partition. Takes no Wi-Fi password. | The Mac (or any Linux box), with the card mounted |
| `99-sawbones-bench.rules` | udev rules: stable names under `/dev/sawbones/` for the meter, the solar tap and ESP32 boards, and file modes that stop ordinary writes to the solar tap (the wiring rule, receive and ground only, is the real guard). | The brain, `/etc/udev/rules.d/` |
| `arrival-checks.sh` | Prints the arrival checks as a markdown table with one stable KEY per row (pass, fail, not present, needs a human). The runbook tick-list uses the same keys. Read only, no root, sends nothing to any instrument (its I2C probe is a read probe). | The brain |
| `saw-driver-spawn.service` | A hardened root unit for the driver spawner (`saw-driver-spawn`, `crates/sawbones-driver-host`, #534). The daemon cannot switch users (it runs with `NoNewPrivileges`), so this service starts each instrument driver as the fixed user `saw-driver` for it, from a sealed executable the daemon hashed, in its own cgroup, and hands back the pipes. Only the daemon's user can connect. Needed before the first real driver (the OWON meter). | The brain |
| `saw-bench.service` | A hardened systemd unit for the bench host daemon (`saw-bench daemon`, `crates/sawbones-mvp-host`): it alone opens the serial devices and the state directory, polls, writes the export outbox and serves MCP on a Unix socket; `busctl` on the system bus for the Pinecil, no `CAP_NET_ADMIN` (cable test and active scan run as a separate, explicitly started step), no IP traffic. A client does not run it: it runs `saw-bench front`, a relay to the socket. | The brain |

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
   sudo groupadd --system sawbones-mcp
   sudo install -m 0644 99-sawbones-bench.rules /etc/udev/rules.d/
   sudo udevadm control --reload && sudo udevadm trigger --subsystem-match=tty
   ./arrival-checks.sh
   ```
5. Fill in the meter's port in the rules file (the steps are in the file), reload, and run `arrival-checks.sh` again.
6. Install the bench host service, once the `saw-bench` binary and your `saw-bench.toml` (format: [the host crate's README](../../crates/sawbones-mvp-host/README.md)) are in this folder. Build the binary on the brain with `cargo build --release --locked -p sawbones-mvp-host --bin saw-bench` (a debug build accepts the development-only `--allow-own-uid` switch and must not be installed), or take the aarch64 build from CI. `bluez` is only needed if `getent group bluetooth` prints nothing: the unit adds that group and refuses to start without it. Your `saw-bench.toml` needs a `[[principal]]` for each login that will connect, with that login's user id (`id -u LOGIN`), and the `[daemon]` section naming the socket's group (`socket_group = "sawbones-mcp"`): the daemon decides who is asking from that user id and nothing else, and refuses to start with no principal.
   ```sh
   sudo useradd --system --no-create-home --shell /usr/sbin/nologin --gid sawbones sawbones
   sudo apt-get install -y bluez   # only if the bluetooth group is missing
   sudo install -m 0755 saw-bench /usr/local/bin/saw-bench
   sudo install -d -m 0755 /etc/sawbones
   sudo install -m 0644 saw-bench.toml /etc/sawbones/saw-bench.toml
   sudo install -m 0644 saw-bench.service /etc/systemd/system/
   sudo usermod -aG sawbones-mcp "$USER"   # the login that runs the MCP front end; log in again for it to count
   sudo systemctl daemon-reload && sudo systemctl enable --now saw-bench
   journalctl -u saw-bench
   ```
   Until the binary exists, `ConditionPathExists` makes systemd skip the unit quietly. `ci/install_to_working.sh` runs the `sudo` commands of steps 4 and 6 of this page word for word on a GitHub-hosted runner (#336). It does not run `./arrival-checks.sh`, and it reads the journal with its own helper instead of `journalctl`.

## Driver spawner and the saw-driver user (#534, step 2a)

Instrument drivers are separate programs that `saw-bench` does not trust (`docs/driver-contract.md`). They run as their own user, `saw-driver`, in no group, with no access to devices, the state directory, the store, the journal or any key. Because the daemon cannot switch users, a small root service starts them. **This must be installed before the first real driver (the OWON meter) is configured**; until then no driver entry works and the daemon reports the meter as withheld.

```text
sudo useradd --system --no-create-home --shell /usr/sbin/nologin --user-group saw-driver
sudo install -m 0755 saw-driver-spawn saw-driver-launch /usr/local/bin/
sudo install -m 0644 saw-driver-spawn.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now saw-driver-spawn
journalctl -u saw-driver-spawn
```

Build both binaries with `cargo build --release --locked -p sawbones-driver-host --no-default-features --bin saw-driver-spawn --bin saw-driver-launch`. `saw-driver` must have its own private group only (that is what `--user-group` makes) and must not be a member of any other group; the spawner drops every supplementary group when it starts the driver and checks the result. Do not add it to `sawbones`, `dialout`, `plugdev` or `bluetooth`.

| Path | Kind | Owner | Mode |
| --- | --- | --- | --- |
| `/run/saw-driver-spawn` | directory | `root` | `0711` |
| `/run/saw-driver-spawn/spawn.sock` | socket | `sawbones` (the daemon's user) | `0600` |

The spawner also checks each caller's user id, accepts only a sealed memory file as the executable, and refuses to start if the driver user is root or the daemon's user. These lines are not part of "Order of use" above, so `ci/install_to_working.sh` does not run them. **Not yet proved on the real Pi:** the cgroup delegation (`Delegate=`, `DelegateSubgroup=`), the user switch and the capability list; the unit's own header says what CI does and does not prove.

## How an MCP client reaches the bench

The daemon is the only process that opens an instrument or the state directory. The agent's client never runs it. It runs the front end, once per connection, as the login:

```sh
claude mcp add --transport stdio saw-bench -- ssh brain saw-bench front
```

`saw-bench front` connects to the daemon's socket and relays bytes; it opens no device and no state file and is trusted for nothing. The daemon takes the caller from the socket's peer user id (`SO_PEERCRED`) and looks it up in the `[[principal]]` entries of `/etc/sawbones/saw-bench.toml`; a user id that is not there is refused with one fixed line before any tool runs. There is one taint latch per principal, kept in the daemon, shared by all that principal's connections. **The login is in no instrument group** (no `sawbones`, `dialout`, `plugdev`, `bluetooth`): its only group beyond its own is `sawbones-mcp`, which reaches the socket and nothing else. Run `saw-bench --help` for the single-process development mode (`--sim`, `--config` on stdio), which runs everything as whoever starts it and is not for the brain.

What the installed files are, as the daemon checks them at start and the install job (`ci/install_to_working.sh`) checks after it:

| Path | Kind | Owner | Group | Mode |
| --- | --- | --- | --- | --- |
| `/run/sawbones` | directory | `sawbones` | `sawbones-mcp` | `0711` |
| `/run/sawbones/saw-bench.sock` | socket | `sawbones` | `sawbones-mcp` | `0660` |
| `/var/lib/sawbones` | directory | `sawbones` | `sawbones-mcp` | `0700` |

The unit runs the daemon with `Group=sawbones-mcp` (and `sawbones` as a supplementary group for the device nodes), so the socket is made in its group with no `chown`, which the unit's system-call filter refuses. The daemon's error says whether it is missing from the socket's group or the system refused the hand-over.

The daemon refuses to start if the socket's directory, the state directory or any directory above them is a link, is owned by anyone but root or `sawbones`, or is writable by group or others. It will not replace a socket that is not its own, or that another daemon is listening on.

## Locking down the agent's login (once, after bring-up)

`access/` holds the "three doors" kit (#328): a limited `sawagent` shell with one root wrapper, `saw-ctl`, and a root window you open with your SSH signature. Install with `sudo access/setup-agent-access.sh [--dry-run] AGENT_PUBLIC_KEY_FILE`, put your public key in `/etc/sawbones/maint_allowed_signers`, and remove with `--remove`. Read [access/README.md](access/README.md) first: it says what has and has not been proved.

## Notes

- If the hub and other USB devices do not appear after first boot, use USB Plan B: put the card back in the Mac and run `prepare-sd.sh --usb-dwc2 ...` (see the runbook). Running it later without `--usb-dwc2` undoes Plan B.
- If `/etc/sawbones/saw-bench.toml` is missing, unreadable or invalid (a missing `[[principal]]` included), `saw-bench daemon` exits with status 1 and prints `saw-bench: cannot read the configuration file: ...` (or the validation message) on stderr; the unit has `Restart=on-failure` and `RestartSec=5s`, so systemd retries every five seconds until the file is fixed. Read the reason with `journalctl -u saw-bench`.
- Nothing in this folder holds a key, a password, a Wi-Fi name or an address. Keep it that way.
- `prepare-sd.sh` keeps the first original of each file it changes as `<name>.sawbones-orig` on the card. It copies through a temporary file and refuses to run if a backup name is a symbolic link or not a plain file.

## Self-test notes for `prepare-sd.sh`

Run these against a scratch directory made to look like a boot partition (the script's checks need `config.txt`, `cmdline.txt`, `start4.elf`, `bcm2711-rpi-cm4.dtb`, `meta-data`, and `overlays/` with `i2c-rtc.dtbo`, `i2c-fan.dtbo`, `dwc2.dtbo`), never a real card.

| Case | Expected |
| --- | --- |
| First run | `wrote user-data`, `wrote network-config`, `wrote config.txt`; `user-data.sawbones-orig` and `config.txt.sawbones-orig` hold the originals |
| Second run, same arguments | `unchanged` for all three; the backups are untouched |
| `config.txt.sawbones-orig` is a symbolic link (also a dangling one) | Refuses with "is a symbolic link" before writing anything; nothing is created at the link's target (#323) |
| A backup name is a directory | Refuses with "is not a plain file" |
| `config.txt` is a symbolic link | Refuses |
| `--dry-run` | Prints what it would write; changes nothing |

