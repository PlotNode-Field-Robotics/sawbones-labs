# The three doors: how the agent logs in to the brain (#328)

PROVISIONAL. This kit is written and self-tested locally against fakes (`ci/test_agent_access.sh`). The parts that need a real systemd, sshd and a Raspberry Pi are proved only by the runner steps in `ci/agent_access_checks.sh` (called from `ci/install_to_working.sh`, step 8). Until the runner log shows them passing, treat the device filter, the user manager, the side-door findings and the reboot behaviour below as **not yet seen working**. Each claim says which kind of evidence stands behind it.

The owner runs this once, after bring-up, to lock the agent's login down.

| Door | What it is | Who opens it |
| --- | --- | --- |
| 1 | The MCP over the bench's own channel. Not part of this kit. | Already there |
| 2 | A limited shell: user `sawagent`, in no supplementary group, no general sudo, only the fixed root wrapper `saw-ctl`, plus a kernel device filter. | The agent, always |
| 3 | Root for 1 to 60 minutes, opened by your SSH signature, closing by itself. | You, per request |

## Install (one command)

On the brain, as root, from a copy of this folder that only root can write to. `AGENT_PUBLIC_KEY_FILE` is the agent's SSH public key (one line).

```sh
sudo deploy/brain/access/setup-agent-access.sh --dry-run AGENT_PUBLIC_KEY_FILE   # look first
sudo deploy/brain/access/setup-agent-access.sh AGENT_PUBLIC_KEY_FILE
sudo deploy/brain/access/setup-agent-access.sh --with-polkit-deny AGENT_PUBLIC_KEY_FILE   # also installs the polkit deny rule
```

It refuses to install, and changes nothing, unless all of these hold. It checks them; it never edits your own sshd or PAM configuration.

- sshd's **global** settings say `strictmodes yes`, `permituserenvironment no` and `usepam yes` (`sshd -T`). OpenSSH allows these only outside a `Match` block, so the kit's `Match User sawagent` block cannot hold them (sshd refused a block that did, seen on a hosted runner in #364). The Debian and Ubuntu defaults already say this.
- **No sshd `Match` block that could apply to the agent comes before this kit's block and sets anything the kit relies on.** The kit reads `sshd_config` and every file it includes, in order. A `Match` block counts if its `User` and `Group` criteria could match `sawagent` (a client address, host, local address or local port is taken as possibly matching: it cannot be known in advance) and it sets a relied-on keyword (forwarding, authentication, key files, CAs, `ForceCommand`, `ChrootDirectory` and so on). It then refuses and names the block; it never guesses. Blocks after the kit's block cannot override it (the first value of a keyword wins) and are not examined. An `Include` inside such a block cannot be analysed and is refused.
- `pam_systemd` is in the SSH session stack (`/etc/pam.d/sshd` or `common-session`). Without it SSH sessions do not enter the user's slice and the device filter would not apply to them.
- `sawagent` does not exist, or exists in no other group and with no sudo rule of its own.

The installer does **not** check the sudo version. The argument patterns need sudo 1.9.10 or later and the window rule's `NOTAFTER` needs 1.9.4 or later; an older sudo refuses a rule it cannot parse, which fails closed (no commands for the agent), but nothing here tells you so before you try `sudo -l -U sawagent`.

After installing the files it runs `sshd -t` (and prints sshd's own message if it refuses), then `sshd -T` for `sawagent` from three sample client addresses (a second line of defence; the Match-block reader above does not depend on any address). The block also sets `TrustedUserCAKeys none` and `AuthorizedPrincipalsFile none`, so a certificate cannot log in as the agent.

It is idempotent: run it again and it changes nothing, and a re-run does not log the agent out unless the device filter changed. If a step fails it restores what that run changed (files with their original content and mode, the lines it added to `cron.deny` and `at.deny`, the user only if that run created it), and a boot unit that was already enabled before the run stays enabled, so a failed re-run does not leave less protection than it started with. This is a best-effort restore of one run, not a transaction.

You also put your **owner's public key** on the brain, as root, in the allowed-signers file. The kit never writes this file, so a failed install cannot grant anyone root. Without it every `maint-open` is refused.

```sh
# one line: sawbones-owner namespaces="sawbones-maintenance" ssh-ed25519 AAAA...   (your PUBLIC key; no cert-authority line)
sudo install -d -m 0755 /etc/sawbones
sudo install -m 0644 -o root -g root OWNER_ALLOWED_SIGNERS_FILE /etc/sawbones/maint_allowed_signers
```

Optional, for the "install a verified build" job later: `/etc/sawbones/accepted_saw_bench.sha256` holds the hash of the last build you accepted. The close step compares it with the installed `saw-bench` and says so in the re-sign marker.

## Remove

```sh
sudo deploy/brain/access/setup-agent-access.sh --remove
```

It first ends any open root window and the agent's processes, then undoes **only what the install recorded** in `/var/lib/sawbones-maint/installed`. It **deletes** each recorded file (it does not put back an earlier version of a file the install replaced), removes the lines it added to `cron.deny` and `at.deny`, and, if the kit created the user, deletes that user **including its home directory** (`userdel -r`). A user that already existed is left in place. It does not remove your allowed-signers file or anything it did not create.

## Names and paths for outside tools

`saw-access.env` is a plain `NAME=value` file for the attack suite and the Pi OS image job: `. deploy/brain/access/saw-access.env`. The root scripts do not read it; they carry the same values as constants, and `ci/test_agent_access.sh` fails if the two ever differ.

## What `sawagent` can run as root

Only these, each with fixed arguments (see `sawbones-agent.sudoers`, checked with the real `sudo`; `saw-ctl` checks the same grammar again):

| Command | Does |
| --- | --- |
| `saw-ctl status` | Shows the `saw-bench` service state. |
| `saw-ctl logs [N]` | Last N journal lines of `saw-bench`; N is 1 to 500 with no leading zero (default 100). The sudoers pattern and the wrapper accept the same N. |
| `saw-ctl restart` | Restarts `saw-bench`. |
| `saw-ctl maint-request MINUTES` | Writes a request for a root window (1 to 60) and prints its id. Grants nothing. |
| `saw-ctl maint-show ID` | Prints the stored request, for you to read. |
| `saw-ctl maint-open ID` | Takes your signature on standard input and, only if it verifies, opens the window. |
| `saw-ctl maint-close` | Closes the window now. |
| `saw-ctl maint-status` | Window state, the re-sign marker, and the tripwire counts. |

There is no `NOEXEC` on these rules. That is deliberate: with a script wrapper `NOEXEC` made sudo refuse to run it at all (seen with real sudo 1.9.15), and the wrapper runs nothing the agent can choose.

**Who may ask for a window.** Today the agent can run `maint-request`. Whether that should stay so is the owner's decision. Restricting it is a one-line sudoers change: `maint-request` has its own line in `sawbones-agent.sudoers`; remove it. `saw-ctl` itself checks no caller name, so nothing else changes.

**A second request is visible.** A new `maint-request` replaces a pending one, but the old id is journaled as `REPLACED by <new id>`, and `maint-show` or `maint-open` on the old id says it was replaced. A replaced request cannot be opened.

## Opening a root window (door 3)

1. The agent runs `saw-ctl maint-request 15` on the brain. It gets an id and a request that is valid for 120 seconds, tied to this boot.
2. On your Mac: `deploy/approve/saw-grant-root.sh --host SSH_DESTINATION --id ID --node NODE_ID --key KEY_STUB`. `NODE_ID` is the 32-hex "Bench node" the brain shows in a request: learn it once from a channel you trust (the brain's console) and keep passing it, so a request relayed from another brain is refused. The script fetches the request, shows all of it under a banner saying this grants ROOT and for how long, asks you to type the minutes at your terminal, signs the exact bytes with your security key (namespace `sawbones-maintenance`), and sends the signature to `saw-ctl maint-open ID`. Use `--show` to look without signing.
3. The brain reads the signature (with a time limit) **before** it takes its lock, checks the request, marks it used (an atomic rename, before anything else), verifies the signature, takes the "before" manifest, and only then grants: a flag in `/run/sawbones`, a systemd timer that closes the window, and a sudoers rule validated with `visudo -cf` before it is moved into place.
4. The sudoers rule lives in `/run/saw-grant/` (a tmpfs; a directory of its own, `root:root` mode 0700, holding nothing else, and never under `/run/sawbones`, so that no service's `RuntimeDirectory=` can ever own its parent: sudo checks the included directory and its files but not their parents; so a reboot clears it; `sawbones-agent.sudoers` pulls the directory in with `@includedir`) and carries `NOTAFTER=<closing time, UTC>`, so sudo stops honouring it at that time even if every close step fails.
5. The window closes at the end of the time, on `maint-close`, or at the next boot (`saw-maint-boot.service` removes the rule before sshd starts; see "What blocks SSH at boot"). A close **removes the grant first, before it takes any lock**, so nothing the limited user can hold (a command blocked on a full pipe, a stopped client, a signature that never arrives) can keep it in place. Nothing is written to the caller while the lock is held, and `SIGTSTP` cannot stop `saw-ctl`. A forced close (timer, boot) also ends the agent's processes before waiting for the lock. It then ends every process of `sawagent`, takes the "after" manifest, writes the difference, takes back what it can (next section), and writes the re-sign marker.

Every refusal exits non-zero and grants nothing; the self-tests check that no grant command was run on any refusal path.

**Stated residuals.**

- The agent's own client runs on the same Mac as your approval script. A program that can change what that Mac's `ssh` does or what your terminal shows can change what you are shown. The brain still verifies your signature over the exact bytes it stored, so an altered request fails there.
- The remote commands run through `sawagent`'s login shell, which reads files that user can write (`~/.bashrc`). That user therefore controls what the Mac script sees and is told: it can capture the signature (useful only for that one single-use request, which expires in 120 seconds) and make the script report success or failure wrongly. It cannot make the brain accept a request you did not sign, or make you sign for another brain (`--node`). Confirm with `saw-ctl maint-status` in a session you trust. A root-owned home for the agent is not done.
- Root for the window is total trust for that window.

## What a close takes back, and what it cannot

A close compares the manifest taken before the grant with the one taken after, and then:

- **Stops and removes** units and timers started in the window (new files in `/run/systemd/transient`; the kit's own close timer is excluded). logind's own units (`session-*.scope`, `user-*.slice`, `user@*.service`: the owner's SSH session, for example) are never stopped; the clean-up line says they were left alone. A file with a space or other unusual character in its name under a cleaned directory is moved too (to `unusual-<n>` in the quarantine) and is named in the clean-up line.
- **Moves to `/var/lib/sawbones-maint/quarantine/<close time>/<original path>`** (root-only, set-id bits removed) every **new** set-id file, every new file under `/etc/sudoers.d`, `/etc/cron.d`, `/var/spool/cron` and `/etc/polkit-1`, and every new `authorized_keys*` file. "New" means absent from the opening manifest. A package installed in the window that adds such a file would be moved too; move it back by hand (the path is kept).
- **Only reports** everything else, in `/var/lib/sawbones-maint/cleanup` (one line each, `undone:` or `not undone:`) and as counts in the marker and `maint-status`: files that existed before and changed (nothing is kept to restore them from), loaded kernel modules, file capabilities, new files elsewhere (including `/usr/local/bin` and `/usr/local/sbin`, on purpose: installing a build there is what a window is for), and names with unusual characters (never touched).
- **Does not** undo anything it cannot list: a root process that left the agent's cgroup and is not a unit, changes in places the manifest does not cover, anything done to the kernel or firmware. **Anything else needs a fresh image.**

The full list of differences stays in `/var/lib/sawbones-maint/changes` whatever the clean-up did.

## The tripwire (what it is and is not)

At `maint-open` (before granting) and at `maint-close`, `saw-ctl` records a manifest of:

- set-id files on local file systems (hashed), and file capabilities (`getcap -r` on `/usr /bin /sbin /opt /etc /home /root` only, not `/`: that crosses `/proc` and `/sys`). How long this takes on a Pi has **not been measured**;
- every program `saw-ctl` runs as root, hashed;
- hashes of whole trees and files that the login and the next window trust, or that are usual footholds (the exact lists are the `HASH_PATHS` constants in `saw-ctl`): account files, `/etc/ssh`, `/etc/sawbones`, `/etc/systemd`, sudoers and `sudo.conf`, PAM, cron, udev, `ld.so.preload`, shell start-up files, modprobe and modules-load, polkit, `/usr/local/bin` and `sbin`, system unit directories, sudo's plugin directories, `/var/spool/cron` and `at`, `/run/systemd/transient`, and every user's `authorized_keys`;
- size, time, mode and owner (not content) of everything in `/usr/bin`, `/usr/sbin`, `/bin`, `/sbin` and the PAM module directories (the `META_PATHS` constant);
- the loaded kernel modules.

The differences go to `/var/lib/sawbones-maint/changes` (root-owned), one summary line goes to the journal, and `maint-status` shows the counts. **A count of 0 means nothing changed in the places listed above.** It is a detector of careless or automated change: a copied set-id shell, a new sudoers file, a new key, a new cron job, a replaced `ssh-keygen`, a changed unit. It is **not** a guarantee and does not catch a determined rootkit: root can change the manifest tool, the kernel, or anything the manifest does not cover, and can forge what is recorded by size and time only. If a window ends with a change you did not expect, reflash the card.

## Evidence: what has been seen and what has not

"Local" means this repository's self-tests with fakes: they show the kit writes the right files and takes the right steps, not that the system obeys them. "Real tool" means a real binary was run here. "Runner" means a check in `ci/agent_access_checks.sh` that runs against a real systemd and sshd and still has to be seen to pass.

| Claim | Evidence |
| --- | --- |
| `NOTAFTER=<UTC>` in a sudoers rule makes sudo refuse it after that time; a rule in a directory pulled in with `@includedir /run/...` works; a missing include directory is ignored | Real tool: sudo 1.9.15p5 (rule in the future honoured, rule in the past refused). Other versions not run. |
| The `logs` pattern accepts exactly 1 to 500 | Real tool: sudo 1.9.15p5 (`sudo -l -U`); local: wrapper and pattern checked on the same values. |
| The sshd block contains only keywords OpenSSH allows after `Match` | Documentation (sshd_config(5)), a local static check against a list of those keywords, and a real `sshd -t` wherever `sshd` exists (the runner install does). |
| A close removes the grant while a limited-user command is stuck on a full pipe, while a signature never arrives, while the lock is held, and when the maintenance directory is untrusted | Local, each with a mutation that reintroduces the old order and fails the test. Runner: the same with real sudo. |
| The device filter denies the agent's SSH session, `systemd-run --user` and `systemd --user` units | **Not seen locally.** Runner only. |
| A reboot clears the window; sshd waits for the boot unit | The `/run` placement is by construction. The `RequiredBy` ordering against the real unit names (`systemctl show -p Id`) is **checked on the runner**, not seen locally. A failure of the boot unit keeps sshd down, so a console is then needed (see below). |

## Side doors: every door checked

"What the kit does" is the design. "Seen" is what has been observed.

| Door | What the kit does | Seen |
| --- | --- | --- |
| Password login | Match block sets `PasswordAuthentication no`, own `AuthorizedKeysFile` (root-owned), no user CA, no principals file. | Local: text and a fake sshd. Runner: `sshd -T -C user=sawagent`. |
| SSH forwarding, tunnels, `~/.ssh/rc`, `environment` | Forwarding and rc off in the Match block; `PermitUserEnvironment no` and `StrictModes yes` checked globally, install refuses otherwise. | Runner. |
| sudo beyond `saw-ctl` | None granted; `env_reset`, `!setenv`. Arguments are anchored regexes. | Real tool: out-of-grammar arguments refused (sudo 1.9.15). |
| `sawagent` groups | None. Install refuses a user that has any. | Local, runner. |
| Device access (`/dev/ttyUSB*`, `/dev/i2c-*`, `/dev/mem`, and so on) | `user-<uid>.slice` with `DevicePolicy=closed` and a short `DeviceAllow` list; install refuses without `pam_systemd`. | **Not seen locally.** Runner, with a control that the same user outside the slice can open the node. |
| `systemd --user` and `systemd-run --user` escaping the filter | Expected to inherit the slice's cgroup filter. | **Not seen locally.** Unproven until the runner log shows it. |
| cron and at | `sawagent` listed in `cron.deny` and `at.deny` (existing lines kept). | Local, runner. |
| Lingering | Off; runner checks `sawagent` cannot turn it on. | Runner. |
| polkit | Runner lists what `sawagent` may do. The deny rule is installed only with `--with-polkit-deny`. | Runner. |
| System D-Bus and BlueZ | Runner tries `busctl` calls (BlueZ, `StartUnit`, `StartTransientUnit`, `SetUserLinger`) as `sawagent` and expects refusals, after a positive control. | Runner. |
| Bluetooth sockets | **Open.** A Bluetooth socket is not a device node, so the device filter does not cover it. Only the D-Bus side is checked. | Known gap. |
| Another account | Not touched; outside this kit. | Not covered. |
| "Install a verified build" | Not built. This kit only opens a window and leaves the re-sign marker. | Not built. |

Not built either: nothing reads the flag `/run/sawbones/maintenance` or the re-sign marker yet. Today a window does not make the bench refuse anything and does not require a new signature; those are for the bench daemon.

## Files

| File | Role |
| --- | --- |
| `setup-agent-access.sh` | Install and `--remove`. Runs as root. |
| `saw-ctl` | The root wrapper, installed to `/usr/local/sbin/saw-ctl`. |
| `sawbones-agent.sudoers` | The sudo rules and the `@includedir` for the window rule. |
| `50-sawbones-agent.conf` | The sshd Match block (only keywords allowed after `Match`). |
| `sawbones-agent-slice.conf` | The device filter drop-in. |
| `saw-maint-boot.service` | Removes any stale root rule at boot; the only unit sshd waits for. |
| `saw-maint-sweep.service` | Finishes the close of a window a power cut interrupted; sshd does not wait for it. |
| `49-sawbones-agent-deny.rules` | Optional polkit deny rule. |
| `saw-access.env` | Names and paths for outside tools. |
| `../../approve/saw-grant-root.sh` | Owner's script for the Mac. |

## Tests

`ci/test_agent_access.sh` (local, no network; failing checks are listed in full at the end) and the runner functions in `ci/agent_access_checks.sh`. Each runner check prints one `ok` or `FAIL` line, and every negative check has a positive control. Tests for review findings carry the finding id (`R364-n`, `AB-n`) in their names.


## What blocks SSH at boot, and why it cannot lock the owner out in practice

Exactly one thing: `saw-maint-boot.service`, which sshd (and `ssh.socket`, where it exists) require. Its only command is `rm -rf` of four fixed paths (the grant directory `/run/saw-grant`, the older `/run/sawbones/sudoers.d`, the flag `/run/sawbones/maintenance`, and the first version's `/etc/sudoers.d/zz-sawbones-maint-window`). It takes no lock, checks no signature, hashes nothing, starts no other program and needs no network. `rm -f` and `rm -rf` exit 0 when a path is absent, so on a normal boot it cannot fail, and `/run` is empty after every reboot anyway.

It can fail only if a file that is really there cannot be deleted: a read-only `/etc`, or an immutable attribute set on the old rule file. That is the one case where SSH is meant to stay down, because the root rule would still be in force. A disk that is full does not stop a delete. The limited login cannot cause any of this: it cannot write to `/etc` or `/run/saw-grant`. If it ever happened, you would need the console, the serial port, the PiKVM or the SD card in another machine to remove the file.

The slow work (hashing, quarantine, the re-sign marker) is in `saw-maint-sweep.service`. It runs only if a window left its opening manifest behind, after the boot unit, and nothing waits for it: a slow or failed sweep leaves SSH up. The installer finds the real unit names with `systemctl show -p Id` (`sshd.service` is an alias of `ssh.service` on Debian and Ubuntu) and writes the `RequiredBy=` line of the installed copy for those names, then enables the units. The runner checks `systemctl show` for the result.
