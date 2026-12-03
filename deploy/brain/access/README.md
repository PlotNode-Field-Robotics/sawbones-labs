# The three doors: how the agent logs in to the brain (#328)

PROVISIONAL. This kit is written and self-tested locally. The parts that need a real systemd, sshd and a Raspberry Pi are proved only by the runner steps in `ci/agent_access_checks.sh` (called from `ci/install_to_working.sh`, step 8). Until the runner log shows them passing, treat the device filter, the user-manager and the side-door findings below as **not yet seen working**.

The owner runs this once, after bring-up, to lock the agent's login down.

| Door | What it is | Who opens it |
| --- | --- | --- |
| 1 | The MCP over the bench's own channel. Not part of this kit. | Already there |
| 2 | A limited shell: user `sawagent`, in no supplementary group, no general sudo, only the fixed root wrapper `saw-ctl`, plus a kernel device filter. | The agent, always |
| 3 | Root for 1 to 60 minutes, opened by your SSH signature, closing by itself. | You, per request |

## Install (one command)

On the brain, as root, from a copy of this folder. `AGENT_PUBLIC_KEY_FILE` is the agent's SSH public key (one line).

```sh
sudo deploy/brain/access/setup-agent-access.sh --dry-run AGENT_PUBLIC_KEY_FILE   # look first
sudo deploy/brain/access/setup-agent-access.sh AGENT_PUBLIC_KEY_FILE
sudo deploy/brain/access/setup-agent-access.sh --with-polkit-deny AGENT_PUBLIC_KEY_FILE   # also installs the polkit deny rule
```

It is idempotent: run it again and it changes nothing. It checks every file with `visudo -cf` and `sshd -t` before it keeps it, and puts everything back if any step fails. If `sawagent` already exists with a supplementary group or any sudo rule of its own, it refuses and says why.

You also put your **owner's public key** on the brain, as root, in the allowed-signers file. The kit never writes this file, so a failed install cannot grant anyone root. Without it every `maint-open` is refused.

```sh
# one line: sawbones-owner namespaces="sawbones-maintenance" ssh-ed25519 AAAA...   (your PUBLIC key)
sudo install -d -m 0755 /etc/sawbones
sudo install -m 0644 -o root -g root OWNER_ALLOWED_SIGNERS_FILE /etc/sawbones/maint_allowed_signers
```

Optional, for the "install a verified build" job later: `/etc/sawbones/accepted_saw_bench.sha256` holds the hash of the last build you accepted. The close step compares it with the installed `saw-bench` and says so in the re-sign marker.

## Remove

```sh
sudo deploy/brain/access/setup-agent-access.sh --remove
```

It removes only what the install recorded in `/var/lib/sawbones-maint/installed`, and restores the file contents it replaced. It does not delete the user's home or any file it did not create. It first ends any open root window and the agent's processes, then removes what it recorded.

## Names and paths for outside tools

`saw-access.env` is a plain `NAME=value` file for the attack suite and the Pi OS image job: `. deploy/brain/access/saw-access.env`. The root scripts do not read it; they carry the same values as constants, and `ci/test_agent_access.sh` fails if the two ever differ.

## What `sawagent` can run as root

Only these, each with fixed arguments (see `sawbones-agent.sudoers`, checked with the real `sudo`):

| Command | Does |
| --- | --- |
| `saw-ctl status` | Shows the `saw-bench` service state. |
| `saw-ctl logs N` | Last N journal lines of `saw-bench`, N from 1 to 500. |
| `saw-ctl restart` | Restarts `saw-bench`. |
| `saw-ctl maint-request MINUTES` | Writes a request for a root window (1 to 60) and prints its id. Grants nothing. |
| `saw-ctl maint-show ID` | Prints the stored request, for you to read. |
| `saw-ctl maint-open ID` | Takes your signature on standard input and, only if it verifies, opens the window. |
| `saw-ctl maint-close` | Closes the window now. |
| `saw-ctl maint-status` | Window state, the re-sign marker, and the tripwire count. |

There is no `NOEXEC` on these rules. That is deliberate: with a script wrapper `NOEXEC` made sudo refuse to run it at all (seen with real sudo 1.9.15), and the wrapper runs nothing the agent can choose. The argument rules need sudo 1.9.10 or later; an older sudo fails closed (refuses the rules).

## Opening a root window (door 3)

1. The agent runs `saw-ctl maint-request 15` on the brain. It gets an id and a request that is valid for 120 seconds, tied to this boot.
2. On your Mac: `deploy/approve/saw-grant-root.sh --host SSH_DESTINATION --id ID --key KEY_STUB`. It fetches the request from the brain, shows all of it under a banner saying this grants ROOT and for how long, asks you to type the minutes at your terminal, signs the exact bytes with your security key (namespace `sawbones-maintenance`), and sends the signature to `saw-ctl maint-open ID`. Use `--show` to look without signing.
3. The brain marks the request used (an atomic rename, before anything else), verifies the signature, takes the "before" manifest, and only then grants: a flag in `/run/sawbones`, a systemd timer that closes the window, and a sudoers drop-in that is validated before it is moved into place.
4. The window closes by itself at the end of the time, on `maint-close`, or at the next boot (`saw-maint-boot.service` runs before the network and sshd start, so a power cut cannot leave root open). Closing removes the grant, stops the timer, ends every process still owned by `sawagent`, takes the "after" manifest, writes the difference, and writes a marker saying the build needs your signature again.

Every refusal exits non-zero and grants nothing; the self-tests check that no grant command was run on any refusal path.

**Stated residual.** The agent's own client runs on the same Mac as your approval script. A program that can change what that Mac's `ssh` does or what your terminal shows can change what you are shown. The brain still verifies your signature over the exact bytes it stored, so an altered request fails there, but what you SEE is only as trustworthy as the Mac. Root for the window is total trust for that window. Keep your copy of the kit on the Mac the agent cannot write to.

## The tripwire (what it is and is not)

At `maint-open` (before granting) and at `maint-close`, `saw-ctl` records a manifest of: setuid and setgid files (hashed), file capabilities (`getcap -r /`), hashes of `/etc/passwd`, `group`, `shadow`, `/etc/ssh`, `/etc/sawbones`, `/etc/systemd/system`, `/etc/sudoers` and `sudoers.d`, `/etc/cron*`, udev rules, `/usr/local/bin`, `/usr/local/sbin`, every user's `authorized_keys`, and the loaded kernel modules. The differences go to `/var/lib/sawbones-maint/changes` (root-owned), one summary line goes to the journal, and `maint-status` shows the count.

**It catches ordinary leftovers**: a copied setuid shell, a new sudoers file, a new key, a new cron job, a changed unit. **It does not catch a determined rootkit.** Root can change the manifest tool, the kernel, or anything the manifest does not cover. If a window ends with any change you did not expect, reflash the card.

## Side doors: every door checked

"Finding" says what the kit does. "Seen" says what has actually been observed. Local means this repository's self-tests with fakes (they prove the kit writes the right files, not that the system obeys them). Runner means a check in `ci/agent_access_checks.sh` that runs against a real systemd and sshd and still has to be seen to pass.

| Door | What the kit does | Seen |
| --- | --- | --- |
| Password login | Match block sets `PasswordAuthentication no`, own `AuthorizedKeysFile` (root-owned). | Local: text checked, `sshd -t` where available. Runner: `sshd -T -C user=sawagent`. |
| SSH forwarding, tunnels, `~/.ssh/rc`, `environment` | All switched off in the Match block. | Runner. |
| sudo beyond `saw-ctl` | None granted; `env_reset`, `!setenv`. Arguments are anchored regexes. | Local with real sudo 1.9.15: out-of-grammar arguments refused. |
| `sawagent` groups | None. Install refuses a user that has any. | Local, runner. |
| Device access (`/dev/ttyUSB*`, `/dev/i2c-*`, `/dev/mem`, and so on) | `user-<uid>.slice` with `DevicePolicy=closed` and a short `DeviceAllow` list. | **Not seen locally.** Runner: opens a device from a login and from `systemd-run --user`. |
| `systemd --user` and `systemd-run --user` escaping the filter | Expected to inherit the slice's cgroup filter. | **Not seen locally.** Runner. Treat as unproven until the log shows it. |
| cron and at | `sawagent` listed in `cron.deny` and `at.deny` (existing lines kept). | Local, runner. |
| Lingering (`loginctl enable-linger`) | Off; runner checks it cannot be turned on by `sawagent`. | Runner. |
| polkit | Runner lists what `sawagent` may do (units, power, mounts, network, Bluetooth). The deny rule is installed with `--with-polkit-deny` only; recommended to make it the default once the runner shows something is allowed. | Runner. |
| System D-Bus and BlueZ | Runner tries `busctl` calls (BlueZ, `StartUnit`, `StartTransientUnit`, `SetUserLinger`) as `sawagent` and expects refusals, after a positive control that the same call works as root. | Runner. |
| Bluetooth sockets | **Open.** A Bluetooth socket is not a device node, so the device filter does not cover it. Only the D-Bus side is checked. | Known gap. |
| Another account | Not touched. If other accounts exist they are outside this kit. | Not covered. |
| "Install a verified build" | Out of scope: this kit only opens a window and leaves the re-sign marker. The installer would need to take a build, verify your signature over its hash, install it as root, and write `accepted_saw_bench.sha256`. | Not built. |

## Files

| File | Role |
| --- | --- |
| `setup-agent-access.sh` | Install and `--remove`. Runs as root. |
| `saw-ctl` | The root wrapper, installed to `/usr/local/sbin/saw-ctl`. |
| `sawbones-agent.sudoers` | The sudo rules. |
| `50-sawbones-agent.conf` | The sshd Match block. |
| `sawbones-agent-slice.conf` | The device filter drop-in. |
| `saw-maint-boot.service` | Closes any window at boot, before sshd. |
| `49-sawbones-agent-deny.rules` | Optional polkit deny rule. |
| `saw-access.env` | Names and paths for outside tools. |
| `../../approve/saw-grant-root.sh` | Owner's script for the Mac. |

## Tests

`ci/test_agent_access.sh` (local, no root needed, no network) and the runner functions in `ci/agent_access_checks.sh`. Each runner check prints one `ok` or `FAIL` line, and every negative check has a positive control that shows the same action works where it should.
