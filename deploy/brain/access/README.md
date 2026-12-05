# The three doors: how the agent logs in to the brain (#328)

PROVISIONAL. This kit is written and self-tested locally against fakes (`ci/test_agent_access.sh`). The parts that need a real systemd, sshd and a Raspberry Pi are proved only by the runner steps in `ci/agent_access_checks.sh` (called from `ci/install_to_working.sh`, step 8). Until the runner log shows them passing, treat the device filter, the user manager, the side-door findings and the reboot behaviour below as **not yet seen working**. Each claim says which kind of evidence stands behind it.

The owner runs this once, after bring-up, to lock the agent's login down.

| Door | What it is | Who opens it |
| --- | --- | --- |
| 1 | The MCP over the bench's own channel. Not part of this kit. | Already there |
| 2 | A limited shell: user `sawagent`, in no supplementary group, no general sudo, only the fixed root wrapper `saw-ctl`, plus a kernel device filter. | The agent, always |
| 3 | Root for 1 to 60 minutes, opened by your SSH signature, closing by itself. | You, per request |

## What a root window can and cannot promise

Plainly:

- **Root for a window is total trust.** For those minutes the agent can do anything on the brain.
- **A window that knows this kit can hide things from checks that run on the same machine.** The tripwire, the quarantine, the lock and the sweep are programs and files on the brain. Root can edit what they read, replace what they run, or delete their records.
- **The after-window checks catch mistakes and ordinary changes, not a determined root.** They are a detector for careless or automated leftovers (a planted sudoers file, a new key, a copied set-id shell, a changed unit, a leftover lock file), not a proof that nothing else changed.
- **If in doubt, reflash the SD card.**

What the kit does add, so that a mistake or an ordinary change does not quietly leave the agent in: the agent's SSH key is not kept where sshd reads it (next section), a window leaves a marker that only a clean close removes, and a close whose lock did not take is never called clean. None of that stops a root that deliberately plans around it. Not built: a read-only root with an overlay (every change lost at reboot); that is an owner decision for later.

**Limits, stated** (found in review; not fixed):

- A login session that root creates during a window with logind itself (`machinectl shell root@.host`, or `systemd-run -p PAMName=login --uid=0`) is a real `session-N.scope` for uid 0. The close leaves logind's own sessions of other users alone, so such a root process survives the close until reboot.
- Only `/usr/bin/sudo` and `/usr/sbin/visudo` are checked for classic sudo. On a machine with two sudo implementations installed, the one that is not selected may still be set-uid and read the same `/etc/sudoers`; it is not capability-checked.
- Program directories (`/usr/bin`, `/usr/sbin`) are tracked by size, time and mode only, which root can preserve.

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

- **`sudo` and `visudo` are classic (C) sudo 1.9.10 or newer, both the same.** The check is of the *capability*, not of a name: `sudo -V` and `visudo -V` must both report classic sudo, the same version, at least 1.9.10 (the argument regular expressions need 1.9.10; `NOTAFTER` and `@includedir` come with it). sudo-rs (`sudo-rs 0.2.x`, the default on Ubuntu 25.10 and later, and on the `ubuntu-latest` runner image) is refused with a message that quotes what `sudo -V` said and how to select a classic sudo for both commands (`update-alternatives`). `saw-ctl` checks the same thing again before it writes any grant, and refuses to open a window if it fails, because the alternatives can be switched after the install. Every other combination of a rejected rule already fails closed; this check exists so that the refusal is clear and so that no `visudo` that accepts `NOTAFTER` can be paired with a `sudo` that ignores it.

After installing the files it runs `sshd -t` (and prints sshd's own message if it refuses), then `sshd -T` for `sawagent` from three sample client addresses (a second line of defence; the Match-block reader above does not depend on any address). The block also sets `TrustedUserCAKeys none` and `AuthorizedPrincipalsFile none`, so a certificate cannot log in as the agent.

It is idempotent: run it again and it changes nothing, and a re-run does not log the agent out unless the device filter changed. If a step fails it restores what that run changed (files with their original content and mode, the lines it added to `cron.deny` and `at.deny`, the user only if that run created it), and a boot unit that was already enabled before the run stays enabled, so a failed re-run does not leave less protection than it started with. This is a best-effort restore of one run, not a transaction.

You also put your **owner's public key** on the brain, as root, in the allowed-signers file. The kit never writes this file, so a failed install cannot grant anyone root. Without it every `maint-open` is refused.

```sh
# one line: sawbones-owner namespaces="sawbones-maintenance" ssh-ed25519 AAAA...   (your PUBLIC key; no cert-authority line)
sudo install -d -m 0755 /etc/sawbones
sudo install -m 0644 -o root -g root OWNER_ALLOWED_SIGNERS_FILE /etc/sawbones/maint_allowed_signers
```

For the signed unlock (below) put a **second, different** key in its own file, the same way: `sawbones-owner-unlock namespaces="sawbones-agent-unlock" ssh-ed25519 AAAA...` in `/etc/sawbones/unlock_allowed_signers`. Without it the signed unlock is refused (`saw-ctl agent-unlock` as root still works).

Optional, for the "install a verified build" job later: `/etc/sawbones/accepted_saw_bench.sha256` holds the hash of the last build you accepted. The close step compares it with the installed `saw-bench` and says so in the re-sign marker.

## Remove

```sh
sudo deploy/brain/access/setup-agent-access.sh --remove
```

It first ends any open root window and the agent's processes, then undoes **only what the install recorded** in `/var/lib/sawbones-maint/installed`. It **deletes** each recorded file (it does not put back an earlier version of a file the install replaced), removes the lines it added to `cron.deny` and `at.deny`, and, if the kit created the user, deletes that user **including its home directory** (`userdel -r`). A user that already existed is left in place. It does not remove your allowed-signers file or anything it did not create.

**`--remove` over a hold (R364-33).** `--remove` deletes the maintenance directory (the manifest, the hold, the clean-up record) and the window marker, and a reinstall afterwards ends with a sweep that finds nothing and opens the agent, with no signed unlock. So it **refuses** while the agent is on hold, a window marker exists or an interrupted window's opening manifest exists, and says how to clear it (the signed unlock, or as root `saw-ctl agent-unlock`). `--remove --force` goes ahead and says plainly what it discards: the record that the agent's login was shut is gone for good, and a reinstall will open the agent as on a fresh machine. After a forced removal, reflash instead of reinstalling if you do not trust what the last window did. A reinstall over a hold that was **not** removed never unlocks it (the final sweep is unclean).

**The boot unit runs once per start, and stays active.** `ssh.service` and `ssh.socket` `Require` it, so a start of ssh would start a unit that had not yet run in this boot and lock the agent after the installer's sweep had opened it (seen on a real runner). The unit is `RemainAfterExit=yes`: once it has run it stays active, and a later start of ssh, or a plain `systemctl start` of the unit, does nothing. The installer starts it once itself, before its final sweep. There is no marker file: `systemctl soft-reboot` keeps `/run` and starts every unit again, and a marker in `/run` would have made the unit skip after a soft reboot while the agent's published key and the grant were still there (R364-35). A reboot or a soft reboot runs the unit and locks the agent again; an explicit `systemctl restart` of the unit does too.

**Soft reboot is masked, and it is still a way out for root (R364-41).** `setup-agent-access.sh` masks `systemd-soft-reboot.service` and `soft-reboot.target` (systemd 254 and later: `systemctl soft-reboot` queues the target, which runs the service), records the masks, and `--remove` unmasks them. `saw-ctl maint-open` refuses unless both are masked, and `maint-status` says `soft reboot: masked` or `NOT MASKED`. Reason: a soft reboot keeps `/run`, so root in a window could leave a drop-in under `/run/systemd/system` or `/run/systemd/system.control` that stops the boot unit, then soft-reboot with the agent's published key still in place. The tripwire now hashes `/run/systemd/system`, `/run/systemd/system.control` and the `/run/systemd/generator*` directories as well (the units under `/etc/systemd` were already hashed), so a clean close reports such a drop-in. Limit, the same as R364-30 in "What a root window can and cannot promise": root in a window can unmask the units (`/etc/systemd` is hashed, so the close reports it) and then soft-reboot; the mask raises the bar, it does not remove it. Not shown on the CI runner: what a real soft reboot does (it would end the job); that belongs to the Raspberry Pi OS VM job.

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
| `saw-ctl maint-status` | Window state, the agent's login (locked or open, and why), whether its key is published, an interrupted window, the sweep unit, the re-sign marker, and the tripwire counts. |
| `saw-ctl unlock-request` / `unlock-show ID` | Raise, and show, a request to unlock the agent after an unclean window. Grant nothing; the owner's signature completes it (see "The owner's signed unlock"). |

There is no `NOEXEC` on these rules. That is deliberate: with a script wrapper `NOEXEC` made sudo refuse to run it at all (seen with real sudo 1.9.15), and the wrapper runs nothing the agent can choose.

**Who may ask for a window.** Today the agent can run `maint-request`. Whether that should stay so is the owner's decision. Restricting it is a one-line sudoers change: `maint-request` has its own line in `sawbones-agent.sudoers`; remove it. `saw-ctl` itself checks no caller name, so nothing else changes.

**A second request is visible.** A new `maint-request` replaces a pending one, but the old id is journaled as `REPLACED by <new id>`, and `maint-show` or `maint-open` on the old id says it was replaced. A replaced request cannot be opened.

**The same binary by another spelling is the same command.** sudo matches the program by file (device and inode), not by how its path is written. So `sudo -n /usr/local/sbin/../sbin/saw-ctl status` runs the allowed `saw-ctl status`, exactly as `sudo -n /usr/local/sbin/saw-ctl status` does; the arguments are still matched, so the same spelling with an argument that is not allowed (`maint-request 61`, `restart now`) is refused. The kit treats this as allowed, not as a way round the rules: it grants nothing the listed commands do not. A copy of the program in another place, or a relative path from another directory, is a different file or no rule at all and is refused (the runner checks both).

**The programs must be out of the agent's reach (round 9).** The agent may run `saw-ctl restart`, and `saw-ctl`, `saw-bench` and the tools `saw-ctl` calls by absolute path run as root or as the service user. If the agent could write the directory that holds one of them (for example `/usr/local/bin`, where `saw-bench` lives) it could replace the program and have its own code run. So the installer **refuses** unless every directory on the path of each such program (the `P_` tools in `saw-ctl`, `saw-bench`, `saw-ctl` itself, and `/bin/bash`), and each program file, is root-owned and not writable by group or others, checking the path as written and the resolved path, and the message names the path with its owner and mode. `saw-ctl` checks the same at **every close, every sweep and in `maint-status`**: a change after the install makes the close unclean (the hold stays, the key stays withdrawn, `maint-status` says `agent lock: NOT EFFECTIVE`, and `agent-unlock` and the signed unlock refuse until it is fixed). Not covered: files a program loads after it starts (libraries, configuration it reads), which the tripwire hashes only where listed.

## Opening a root window (door 3)

1. The agent runs `saw-ctl maint-request 15` on the brain. It gets an id and a request that is valid for 120 seconds, tied to this boot.
2. On your Mac: `deploy/approve/saw-grant-root.sh --host SSH_DESTINATION --id ID --node NODE_ID --key KEY_STUB`. `NODE_ID` is the 32-hex "Bench node" the brain shows in a request: learn it once from a channel you trust (the brain's console) and keep passing it, so a request relayed from another brain is refused. The script fetches the request, shows all of it under a banner saying this grants ROOT and for how long, asks you to type the minutes at your terminal, signs the exact bytes with your security key (namespace `sawbones-maintenance`), and sends the signature to `saw-ctl maint-open ID`. Use `--show` to look without signing.
3. The brain reads the signature (with a time limit) **before** it takes its lock, checks the request, marks it used (an atomic rename, before anything else), verifies the signature, takes the "before" manifest, and only then grants: a flag in `/run/sawbones`, a systemd timer that closes the window, and a sudoers rule validated with `visudo -cf` before it is moved into place.
4. The sudoers rule lives in `/run/saw-grant/` (a tmpfs; a directory of its own, `root:root` mode 0700, holding nothing else, and never under `/run/sawbones`, so that no service's `RuntimeDirectory=` can ever own its parent: sudo checks the included directory and its files but not their parents; so a reboot clears it; `sawbones-agent.sudoers` pulls the directory in with `@includedir`) and carries `NOTAFTER=<closing time, UTC>`, so sudo stops honouring it at that time even if every close step fails.
5. The window closes at the end of the time, on `maint-close`, or at the next boot (`saw-maint-boot.service` removes the rule before sshd starts; see "What blocks SSH at boot"). A close **removes the grant first, before it takes any lock**, so nothing the limited user can hold (a command blocked on a full pipe, a stopped client, a signature that never arrives) can keep it in place. It then **locks the agent's account** (account expiry; see "The agent's login") before anything slow, so the agent cannot reconnect while the manifest is being hashed. Nothing is written to the caller while the lock is held, and `SIGTSTP` cannot stop `saw-ctl`. A forced close (timer, boot) also ends the agent's processes before waiting for the lock. It then ends every process of `sawagent`, takes the "after" manifest, writes the difference, takes back what it can (next section), writes the re-sign marker, and gives the agent's login back only if the result is clean.
6. `maint-open` refuses while the agent is **on hold** (R364-32: an unclean close or an unlock that did not complete; the owner clears it with the signed unlock or, as root, `saw-ctl agent-unlock`, so a clean close of a later window can never clear a hold without that approval), while an interrupted window's opening manifest (`manifest-before`) or its window marker is still on disk, or while the agent's account is locked: the sweep must finish that window first, or its leftovers would never be looked for. The request is not burned by that refusal.

Every refusal exits non-zero and grants nothing; the self-tests check that no grant command was run on any refusal path.

**Stated residuals.**

- The agent's own client runs on the same Mac as your approval script. A program that can change what that Mac's `ssh` does or what your terminal shows can change what you are shown. The brain still verifies your signature over the exact bytes it stored, so an altered request fails there.
- The remote commands run through `sawagent`'s login shell, which reads files that user can write (`~/.bashrc`). That user therefore controls what the Mac script sees and is told: it can capture the signature (useful only for that one single-use request, which expires in 120 seconds) and make the script report success or failure wrongly. It cannot make the brain accept a request you did not sign, or make you sign for another brain (`--node`). Confirm with `saw-ctl maint-status` in a session you trust. A root-owned home for the agent is not done.
- Root for the window is total trust for that window.

## The agent's key lives under /run (R364-25, R364-27)

In the installed state, sshd does not read the agent's key from a file the agent can write or that stays in place between windows. The sshd block says `AuthorizedKeysFile /run/saw-agent-keys/%u` (a keyword OpenSSH allows after `Match`), for the agent only. The owner's own logins and keys are not touched.

- The real key is `/etc/sawbones/agent.pub` (root-only, mode 0600; the installer writes it, and `/etc/sawbones` is hashed by the tripwire).
- **Published** into `/run/saw-agent-keys/sawagent` (root's, 0644, in a 0755 directory) only by a **clean close**, a **clean sweep** or the owner's unlock (`saw-ctl agent-unlock`, or the signed unlock below). All three go through one function, which also clears the expiry and removes the hold and the window marker. The stored key must be exactly one line of the shape the installer writes (the four restrictions, one key) or nothing is published.
- **Removed** at the very start of every close and sweep (before the grant is removed, before anything slow), and at every boot by `saw-maint-boot.service` (a plain `rm -rf` of the fixed path, which cannot fail).
- `/run` is a tmpfs: after a reboot the agent cannot log in until a sweep has passed, **whatever root did to `usermod`, PAM or the account lock files**. The account expiry stays as a second layer.
- **What sshd itself will accept is read, not assumed (R364-31).** At every close, every sweep and in `maint-status`, `saw-ctl` runs `sshd -T -C user=sawagent,...` (from three sample addresses, as the installer does) and requires the installed settings exactly: `authorizedkeysfile /run/saw-agent-keys/%u` (and nothing else on that line), `authorizedkeyscommand none`, `trustedusercakeys none`, `authorizedprincipalsfile none`, `authenticationmethods publickey`, and the forwarding, password and `strictmodes`/`usepam` lines the installer checked. Any other `AuthorizedKeysFile`, any `AuthorizedKeysCommand`, any missing or changed line, or an `sshd -T` that fails, makes the close **unclean**: the hold stays, the key stays withdrawn (`unlock_agent`, which a clean close, a clean sweep, `agent-unlock` and the signed unlock all use, refuses), and `maint-status` says `agent lock: NOT EFFECTIVE` and what sshd said.
- **The whole `/etc/ssh` config is also compared with a hash recorded at install (R364-36).** The three sample addresses cannot see a `Match Address` for another address, so `setup-agent-access.sh` runs `saw-ctl sshd-record` (root only, not in sudoers), which re-checks with `sshd -T` and then stores the sha256 of `sshd_config*` and every `sshd_config.d` file under `/etc/ssh` in `/etc/sawbones/sshd-config.sha256`. Close, sweep, status and unlock require that hash to match, and fail closed when there is no record. The owner who changes sshd on purpose runs `saw-ctl sshd-record` afterwards. Limit: an `Include` of a file outside `/etc/ssh` is covered only by `sshd -T`.
- **Includes and links in the sshd configuration (R364-42).** The installer refuses an `Include` of any file outside `/etc/ssh/sshd_config*` and `/etc/ssh/sshd_config.d/` (and any `..`), because the recorded hash covers only those, and refuses a symbolic link among those files (the hash would record the link text, not its target). So the hash plus `sshd -T` cover the whole configuration that the installer accepted, and a later link or outside `Include` shows up as a changed hash. The older note about an `Include` outside `/etc/ssh` no longer applies to an install that passed.
- **Content hashes, not only size and time (R364-31).** The manifest and the tripwire hash (sha256) `sshd` (a program `saw-ctl` records), everything under `/usr/lib/openssh`, `/usr/lib/ssh` and `/usr/libexec/openssh` (where `sshd-session` and `sshd-auth` live, where present), the sshd config tree `/etc/ssh`, the PAM config trees `/etc/pam.d` and `/etc/security`, `/etc/nsswitch.conf`, and every file in each PAM modules directory (`/usr/lib/security`, `/usr/lib/*/security`). A same-size, same-time swap of any of them is reported, and an unclean close keeps the hold.
- **Libraries, loader cache, systemd and the boot partition (R364-39, R364-40).** The manifest also hashes `/etc/ld.so.cache`, `/usr/local/lib`, `/usr/lib/systemd` (systemd's own binaries), the Pi boot partition (`/boot/firmware` and `/boot`: kernel, initramfs, `cmdline.txt`, `config.txt`) and the main libraries every root program loads (libc, the loader, PAM, libcrypto, libsystemd, libaudit, the NSS libraries, and the targets of their links). The installer and every close, sweep and status also require `/usr/local/lib`, `/usr/lib`, `/lib` and every directory named in `ld.so.conf(.d)` to be root-only and not writable by group or others. Limits: the boot partition is FAT on a Pi, so it has no owner or mode to check (it is hashed, not owner-checked); not every library on the system is hashed, only the ones named here; `/lib/modules` is not hashed (loaded modules are reported); on the CI runner there is no Pi boot partition, so those hashes are tested only with fakes.
- **Stated limits.** The check reads the configuration sshd would load now. A drop-in that root adds and the next reload is what makes sshd read it, so a window that plants one is reported by the hash of `/etc/ssh` as well as by `sshd -T`; but a window that replaces the `sshd` or `sshd-session` binary or a PAM module with a program that lies to `sshd -T`, or that edits the kit's own scripts and then removes its traces, is detected only by the hashes above, and a root that also controls the tripwire's own tools (`sha256sum`, `find`, `comm`; the kit hashes them as programs, but root can replace them before the first manifest of the next window) is outside what this detects. Libraries the dynamic loader gives `sshd` (for example `libc`, `libcrypt`) are not hashed. After the owner has decided to trust a window's result, the way to be certain is to reflash.
- The installer ends by running the sweep, so a **fresh install** ends in the state of a clean sweep (key published, no expiry, no hold) and the first login works. An install over a kit that has a hold or an interrupted window does **not** unlock: its sweep is unclean, it says the key is not published, and it exits 0.
- A **lock that fails** (a `usermod` error, or reading `/etc/shadow` back shows the account still not expired, or the published key could not be removed) makes the close or sweep **unclean**: the hold stays, the key stays withdrawn, `maint-status` says `agent lock: DID NOT TAKE`, and the output never says the login is open again. `maint-open` also refuses when `usermod` does not work (it runs it once before the opening manifest), because a close could not lock the account.
- The tripwire now also covers `/etc/passwd.lock`, `shadow.lock`, `group.lock`, `gshadow.lock`, `/etc/.pwd.lock` and the backups `/etc/passwd-`, `shadow-`, `group-`, `gshadow-`. (`/etc/shadow-` is hashed too, but `usermod`'s own lock rewrites it, so a change to it alone cannot show.)
- **The window marker.** `maint-open` writes `/var/lib/sawbones-window/open` (a root-only directory of its own, 0700) before it takes the opening manifest. Only a clean close, or `agent-unlock`, removes it. A sweep that finds the marker **without** its `manifest-before` (someone deleted it) is unclean: the hold is kept and the key stays withdrawn. The marker directory is in the tripwire, so deleting only the marker is reported too. Root can delete both records in one window; see "What a root window can and cannot promise".

## The owner's signed unlock

After a window that ended unclean or with changes, the owner can give the agent's login back with a fingerprint-signed request from the Mac instead of a root login. It is a second **kind** of approval, built like the root window with its own everything (one key per kind):

- its own signature namespace, `sawbones-agent-unlock`, its own request text (tag `sawbones-agent-unlock/request/v1`) and its own allowed-signers file, `/etc/sawbones/unlock_allowed_signers`, with its own key line: `sawbones-owner-unlock namespaces="sawbones-agent-unlock" ssh-ed25519 AAAA...`. The kit never writes that file. A root-window signature (other namespace, other key) cannot unlock, and an unlock signature cannot open a window.
- the request names this brain's node and the **hold** it is for (the hash of the hold record, which has a random id of its own), is valid for 120 seconds and works once (a replay is refused and journaled). It clears only the hold it names; if a newer unclean close made another hold, the request is refused.
- `saw-ctl unlock-request` (raise a request) and `saw-ctl unlock-show ID` are in the limited login's sudoers file: they grant nothing. `saw-ctl unlock-open ID` (signature on standard input) is not: the owner runs it as root through his own login, because while the agent is held its own login is shut. Completing it runs the same function as a clean sweep (clear the expiry, publish the key).
- On the Mac: `deploy/approve/saw-unlock-agent.sh --host YOUR_LOGIN --raise` prints an id, then `--id ID --node NODE_ID --key KEY_STUB` shows the request under a banner "UNLOCK THE AGENT AFTER THE WINDOW" (it grants no root), asks you to type `unlock`, signs, and sends. Read `/var/lib/sawbones-maint/cleanup` first.
- `saw-ctl agent-unlock` as root stays as the emergency path.

## The agent's login (R364-20, R364-22)

One mechanism, two holes. The agent's account is **locked** (account expiry, `usermod --expiredate 1 sawagent`; sshd and PAM both refuse an expired account) at two moments:

- **At boot**, by `saw-maint-boot.service`, until `saw-maint-sweep.service` has looked.
- **At the very start of every close**, before the slow manifest work and before the quarantine. A reconnect during the close is refused, so a sudoers file planted in the window cannot be used while the close hashes the system, and the agent cannot kill or starve the close.

The lock touches only the user `sawagent`. The owner's own SSH login is a different account and is never blocked by it. A hold record (`/var/lib/sawbones-maint/agent-hold`) is written first and survives a reboot.

It is **unlocked only after a clean result**: the second manifest was taken, nothing of the agent's is still running, every difference was taken back (moved to the quarantine) and none is unexplained. "Unexplained" is strict: a file that changed, a file that only disappeared, a kernel module, a file capability, or a new file outside the cleaned places (including a build installed in `/usr/local/bin`) keeps the account locked. After such a window the owner reads `/var/lib/sawbones-maint/cleanup` and then runs, as root, `saw-ctl agent-unlock`. That is not in sudoers: the agent cannot call it.

- A reboot in the middle of a window: the boot unit removes the rule and locks the account; the sweep finishes the close (second manifest, quarantine, marker) and unlocks only if clean. If the sweep is **masked, failed or slow, the account stays locked** (fail closed). `saw-ctl maint-status` (as root) says `agent login: LOCKED`, `interrupted window: yes`, `agent hold: yes` and `sweep unit: MASKED` or `last run FAILED`.
- The sweep runs at every boot. When nothing was interrupted it lifts the boot-time lock at once. It has `Restart=on-failure` (60 seconds apart, five tries an hour); after that systemd stops and the account stays locked for the owner to look at.
- `saw-ctl maint-sweep` is what the sweep unit runs; the owner can run it by hand as root.

**What if the lock itself is impossible** (`usermod` missing, a locked `/etc/shadow`, a read-only `/etc`)? The boot unit never blocks SSH for that: its `usermod` line starts with `-`, so systemd records the failure in the journal and goes on. The account then stays as it was, but **the agent still cannot log in: its key is not under `/run` after a reboot, and only a clean sweep publishes it** (previous section). If the key layer were also defeated, what protects the bench is only the rest of the design: the root rule is gone (removed by the boot unit and by the tmpfs, and `NOTAFTER` ended it anyway), the close and the sweep quarantine new files under `/etc/sudoers.d`, `/etc/cron.d`, `/var/spool/cron` and `/etc/polkit-1` and new `authorized_keys*` files, and the tripwire reports the rest. Until the sweep has finished, a rule planted in the window and not yet quarantined could be used by a login in that gap. A close or sweep where the lock failed is reported as not clean (hold kept); a boot-time failure is in the journal of `saw-maint-boot.service`.

## What a close takes back, and what it cannot

A close compares the manifest taken before the grant with the one taken after, and then:

- **Stops and removes** units and timers started in the window (new files in `/run/systemd/transient`; the kit's own close timer is excluded). logind's own units (`session-*.scope`, `user-*.slice`, `user@*.service`: the owner's SSH session, for example) are never stopped **when logind itself knows them** (`loginctl show-session N -p Scope` equals the unit and its `User` is not the agent; `loginctl show-user N` for slices and managers); the clean-up line says they were left alone. A transient unit that only has such a name is stopped and removed like any other. A file with a space or other unusual character in its name under a cleaned directory is moved too (to `unusual-<n>` in the quarantine) and is named in the clean-up line.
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
| Password login | Match block sets `PasswordAuthentication no`, `AuthorizedKeysFile /run/saw-agent-keys/%u` (published only after a clean result), no user CA, no principals file. | Local: text and a fake sshd. Runner: `sshd -T -C user=sawagent`. |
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
| `saw-maint-boot.service` | Locks the agent's account and removes any stale root rule at boot; the only unit sshd waits for. |
| `saw-maint-sweep.service` | Runs at every boot: finishes the close of a window a power cut interrupted, then gives the agent's login back after a clean result; sshd does not wait for it. |
| `49-sawbones-agent-deny.rules` | Optional polkit deny rule. |
| `saw-access.env` | Names and paths for outside tools. |
| `../../approve/saw-grant-root.sh` | Owner's script for the Mac. |
| `../../approve/saw-unlock-agent.sh` | Owner's script for the Mac: the signed unlock after an unclean window. |

## A dropped client, and the one scan exclusion (R364-44)

- `maint-open` (and `maint-close`, `maint-sweep`, `agent-unlock`, `sshd-record`, `unlock-open`, the request commands) ignore `SIGHUP` and `SIGPIPE` from the start. A client that goes away (its ssh killed or timed out) no longer stops the command half-way, which would leave a used request, a window marker or a manifest without a window. Nothing is written to the caller until the end, and a failed write at the end changes nothing.
- The opening manifest's slow steps are timed in the journal (`saw-ctl` lines: the set-id scan, the capability scan, the whole manifest).
- **Scan exclusion.** The set-id and capability scans cover every local file system, which on a hosted CI image includes tens of GB of tool caches under `/opt`. If the root-only file `/etc/sawbones/scan-exclude` exists and holds exactly the one line `/opt`, those two scans skip `/opt`. **Nothing else is accepted** (another line, or a file that is not root's, makes the manifest fail and so refuses the window). **The installer never writes this file and the brain never has it**; only the CI preparation step of `ci/agent_access_checks.sh` creates it, with a logged line. Every manifest records `scan-exclude`, `saw-ctl` logs `EXCLUDED` at each manifest, and `maint-status` prints `scan exclusion: /opt is NOT scanned ...` (or `INVALID`). The file sits in `/etc/sawbones`, which is hashed, so adding or removing it in a window is reported. What stays unscanned on the runner: set-id files and capabilities under `/opt`; the hashed trees are not under `/opt`.

### What the first real runs found (round 11)

- **`/run/sawbones` is the bench's directory, not root's.** `saw-bench.service` makes it with `RuntimeDirectory=sawbones` (owner `sawbones`, mode 0711). The kit's strict directory check refused it ("a directory this command relies on is not trusted"), so on a real brain `maint-open` could never finish: it stopped after writing the window marker and the opening manifest. The fakes never saw it because the scratch tree was root's. `maint-open` now accepts the flag directory when it is a plain directory below a trusted parent, owned by root **or by the bench user** (`sawbones`), and not writable by group or others. Nothing security-relevant is in it: the root rule is in the root-only `/run/saw-grant`. The flag is written by root and is for the bench to read; the bench user could delete or add the flag file. A window does not depend on it (the rule and the marker are the window's state). Every other refusal of this kind now names the directory, its owner and its mode (in the message and the journal).
- **A maint-open that stops half-way leaves nothing.** From the window marker on, an exit trap removes the marker, the opening manifest, the scan scratch files and any grant, for a refusal, a failed step or `SIGTERM`/`SIGINT`. `SIGKILL` cannot run it; the next sweep then finds the marker and manifest and finishes the close (a hold, fail closed).
- **Every slow step has its own limit and a named refusal.** The signature check (30 s), `usermod` (30 s), `sync` (60 s), the closing timer (60 s), `visudo` (30 s) and each of the two tripwire scans (set-id, per file system, and file capabilities; `SCAN_STEP_SECONDS`, 240 s each) run under `timeout`. A step that hits its limit refuses the window naming itself ("the file-capability scan did not finish in 240 s and was stopped") and the journal says the same. The hashing of the listed trees is timed in the journal but has no limit of its own. (On the aarch64 runner `maint-open` ran past 300 s holding the lock; the likely cause is the scans walking the runner image's tool caches under `/opt`; this is not proven. The next runner log names the step.)
- **The CI driver** prints what was running when a `maint-open` was stopped and the newest journal lines, and ends with `--remove --force` (after logging what it discards) when an earlier failure left a hold; the earlier failure still fails the job.

## Tests

`ci/test_agent_access.sh` (local, no network; failing checks are listed in full at the end) and the runner functions in `ci/agent_access_checks.sh`. Each runner check prints one `ok` or `FAIL` line, and every negative check has a positive control. Tests for review findings carry the finding id (`R364-n`, `AB-n`) in their names.


## What blocks SSH at boot, and why it cannot lock the owner out in practice

Exactly one thing: `saw-maint-boot.service`, which sshd (and `ssh.socket`, where it exists) require. It runs two commands. The first locks the agent's account (`-/usr/sbin/usermod --expiredate 1 sawagent`; the leading `-` means a failure is only logged, so it cannot block SSH). The second is `rm -rf` of five fixed paths (the agent's published key directory `/run/saw-agent-keys`, the grant directory `/run/saw-grant`, the older `/run/sawbones/sudoers.d`, the flag `/run/sawbones/maintenance`, and the first version's `/etc/sudoers.d/zz-sawbones-maint-window`). It takes no lock, checks no signature, hashes nothing, starts no other program and needs no network. `rm -f` and `rm -rf` exit 0 when a path is absent, so on a normal boot it cannot fail, and `/run` is empty after every reboot anyway.

It can fail only if a file that is really there cannot be deleted: a read-only `/etc`, or an immutable attribute set on the old rule file. That is the one case where SSH is meant to stay down, because the root rule would still be in force. A disk that is full does not stop a delete. The limited login cannot cause any of this: it cannot write to `/etc` or `/run/saw-grant`. If it ever happened, you would need the console, the serial port, the PiKVM or the SD card in another machine to remove the file.

The slow work (hashing, quarantine, the re-sign marker) is in `saw-maint-sweep.service`. It runs at every boot, after the boot unit, and nothing waits for it: a slow or failed sweep leaves the owner's SSH up and the agent's account locked. The installer finds the real unit names with `systemctl show -p Id` (`sshd.service` is an alias of `ssh.service` on Debian and Ubuntu) and writes the `RequiredBy=` line of the installed copy for those names, then enables the units. The runner checks `systemctl show` for the result.
