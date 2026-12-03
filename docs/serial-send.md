# Approved serial sending (`sawbones-serial-send`)

Status: **PROVISIONAL**, bench MVP, wave 2. Not yet run against real hardware or a real Mac key.

## The owner's decisions of 2 December 2026

Serial ports are general-purpose, and the bench may send on one, under all of these
(`docs/DECISIONS.md`):

| | Decision | Where it is held |
| --- | --- | --- |
| a | Each serial send needs the owner's fingerprint on that exact message | The signed digest covers every field and the exact bytes; one nonce, one send (sections 1 and 3) |
| b | The fingerprint stands in for the physical press **for the bench MVP phase only**. These actions move to a physical press when the bench has one | Section 7 |
| c | Sawbones has its own, clearly labelled key, not FlynnOS's | Section 4a; bring-up |
| d | The inverter and battery ports are listen-only, always | The config refuses them as sendable; this crate never opens a listen-only port by name or path, with one race exception at the moment of the open (section 3, "How listen-only is made the default") |
| e | Only a port the owner has declared free of energy may be sendable: nothing reachable through it can switch, source or sink power beyond the device's own logic supply | A sendable port must say `energy = "none"` in the config (`ConfigError::EnergyNotDeclared` otherwise), and every request carries `energy=none`, which the Mac helper shows |

The declaration in (e) is the owner's word about the wiring; the code cannot check it.

**A condition on any host that wires this crate in later** (tracked in #330): the fingerprint must be
given after the latest outside text the agent has read, and is checked again at the moment of sending.
This crate checks the signature at the moment of sending, but it does not know about the taint latch
and does not enforce the ordering against outside text: the host must.

## In plain words

Think of a registered letter that needs your signature before the post office will send it.

1. The agent writes the letter: which port (by name and by the exact device path the bench's config
   gives it), the line settings, the exact bytes, why, and a deadline.
2. The bench seals it in an envelope with a fingerprint of its own (the **digest**), a never-reused
   ticket number (the **nonce**) and the bench's own name.
3. You read the letter on your Mac, in plain words, and press your finger on Touch ID. That signs
   the digest, not a summary.
4. The bench checks the signature, the deadline, that the ticket was never used, and that the letter
   is word for word the one you signed. Only then does it post it, once, and write it in a logbook
   that only grows.
5. Any doubt at any step: the letter is not sent, and the refusal goes in the logbook too.

The inverter's and the battery's ports are like a letterbox with no slot for outgoing mail: this code
cannot post through them at all.

This is the first thing on the bench MVP that can act on something outside the bench. Everything
below is default-deny.

## 1. The request

The agent proposes; the host builds a `SendRequest`.

| Field | What | Rule |
| --- | --- | --- |
| node | The bench's node id, 16 random bytes made on first start (`docs/flynnos-alignment.md` 4h) | Must equal this bench's id |
| nonce | 32 bytes from the operating system's random source | Never used before on this bench |
| port | A configured port **name** (`[A-Za-z0-9_./-]`, 1 to 64 bytes) | The agent gives a name, never a path |
| device | The port's configured path, copied from the bench's config by the host | Must equal the configured path at send time. For a sendable port it is a `/dev/serial/by-id/` name (the config refuses anything else) |
| energy | Always `none` | A sendable port is one the owner declared free of energy (decision e); the line puts that in front of him in what he signs |
| settings | Line settings, `115200-8N1` form (`sawbones_serial::SerialSettings`) | Must be listed for that port |
| expires | UTC nanoseconds | In the future, and at most the port's lifetime away (hard cap 15 minutes) |
| purpose | Why, for the owner to read | Printable ASCII only (0x20 to 0x7E), 1 to 200 bytes, no leading or trailing space |
| bytes | The exact bytes to send | 1 to 256 bytes (hard cap); the port's own cap may be lower |

### Canonical encoding

One encoding, plain text, so the Mac helper can check it with standard tools. Ten lines, each ended
by one line feed, in this order, nothing else:

```text
sawbones-serial-send/request/v3
node=<32 lower-case hex>
nonce=<64 lower-case hex>
port=<name>
device=<absolute path: [A-Za-z0-9_.:+@=#,/-], at most 255 bytes, no empty, . or .. part>
energy=none
settings=<baud>-8<N|E|O><1|2>
expires_at_unix_nanos=<decimal, no sign, no leading zero>
purpose=<printable ASCII>
bytes=<lower-case hex>
```

Version 2 added the `device=` line, version 3 the `energy=none` line (#326). Version 1 and 2 requests
are refused, by the bench and by the Mac helper, so an approval made before the device or the energy
declaration was bound can never be used.

The **digest** is SHA-256 of exactly these bytes. The first line is the tag, so the digest of a
request can never be the digest of anything else this project hashes. A parser accepts only this exact
form (`SendRequest::from_canonical`), so `encode(parse(x)) == x` for every accepted `x`.

### What the owner signs

The approval statement, one line:

```text
sawbones-serial-send/approve/v1 sha256=<64 lower-case hex digest>
```

followed by a line feed, signed as an OpenSSH signature in the namespace `sawbones-serial-send`.

## 2. The approval

### How FlynnOS does it (public code)

From the public `PlotNode-Field-Robotics/software` repository at commit `68fa22f`:

| Fact | Where |
| --- | --- |
| Signing runs Apple's `/usr/bin/ssh-keygen -w /usr/lib/ssh-keychain.dylib -Y sign -n <namespace> -f <key stub> -`, the exact bytes on standard input, which prompts Touch ID | `crates/flynn/src/sign.rs` |
| The key is a Secure Enclave P-256 key surfaced as `sk-ecdsa-sha2-nistp256@openssh.com` | `tools/flynn/README.md`, `crates/flynn/src/miracle.rs` |
| An allowed-signers file lists the key with a required `namespaces="..."` option naming only FlynnOS's namespaces (`grid-guard`, `grid-miracle`) | `crates/flynn/src/signers.rs` |
| Verification requires the user-presence flag (UP) and not user verification (UV): Apple's provider signs with flags `0x21` | `crates/flynn/src/signers.rs` |
| The confirmation is typed at the terminal (`/dev/tty`), never read from standard input, so an agent cannot pipe a yes | `crates/flynn/src/approve.rs` |

### What Sawbones does

The same primitive with a different namespace:

| | FlynnOS | Sawbones serial send |
| --- | --- | --- |
| Signature | OpenSSH `SSHSIG` | Same |
| Key | Secure Enclave P-256, `sk-ecdsa-sha2-nistp256@openssh.com` | Same security-key format required. The format is checked; where the private key lives is not |
| Namespace | `grid-guard`, `grid-miracle` | `sawbones-serial-send` |
| Presence | UP flag required | UP flag required |
| Verifier | In-process parser (`crates/sshsig`) | `ssh-keygen -Y verify` on the bench, plus our own pre-checks |

The namespace is inside the signed data, so a FlynnOS approval can never be replayed as a Sawbones
one, nor the reverse. Our allowed-signers file must give the key exactly
`namespaces="sawbones-serial-send"`; the verifier refuses a file that does not.

Which key: the owner decided on 2 December 2026 that Sawbones gets its own, clearly labelled key, not
FlynnOS's (sections 4a and 9). The namespace keeps signatures apart either way.

### How the bench verifies

No new crate. Two layers:

1. **Our own pre-checks**, in Rust, on the armoured signature: a strict parse of the `SSHSIG` blob
   (at most 4 KiB), namespace `sawbones-serial-send`, key type `sk-ecdsa-sha2-nistp256@openssh.com`,
   UP flag set. `ssh-keygen -Y verify` does not check the UP flag for a plain key in an allowed-signers
   file (OpenSSH `ssh-keygen.c`, `sig_verify`; only a certificate's `verify-required` is enforced, in
   `sshsig.c`, <https://github.com/openssh/openssh-portable>), so we must. We also compute the key
   fingerprint (`SHA256:` and unpadded base64 of SHA-256 of the key blob).
2. **The cryptography**, by `ssh-keygen -Y verify -f <allowed_signers> -I <principal> -n
   sawbones-serial-send -s <signature file>`, the statement on standard input. It runs through a tiny
   fixed-argument runner: absolute program path, no shell, empty environment, working directory `/`,
   output capped at 4 KiB per stream, a deadline (default 5 seconds) after which it is killed. Success
   is exit status 0 **and** standard output exactly
   `Good "sawbones-serial-send" signature for <principal> with ECDSA-SK key <fingerprint>` plus a line
   feed, with the fingerprint equal to the one we computed. Anything else is a refusal.

The verifier sits behind a sealed `Verifier` trait. Only `SshKeygenVerifier` and the crate's own
test double implement it, so host code cannot plug in a verifier that always says yes.

### What this trusts, and what it does not prove

| Trusted | Why it matters |
| --- | --- |
| The `ssh-keygen` binary on the brain | It does the signature check. A replaced binary could say yes to anything. Root on the brain can replace it |
| The allowed-signers file's integrity | Whoever can write it can add a key, and a software key in the security-key format then passes every check (next row). So `SshKeygenVerifier::new` refuses the file unless the bench process cannot change it: no user id of the process (real, effective, saved or filesystem, from `/proc/self/status`) is 0, since a process with any of them at 0 can become root again; the process holds no capability at all (its inheritable, permitted, effective and ambient sets are all empty: `CAP_DAC_OVERRIDE` or `CAP_FOWNER` alone defeat mode bits, and refusing any is simplest and safe); a status that cannot be read or parsed refuses; the file is a regular file and not a link; neither it nor any directory from it up to `/` carries a POSIX access ACL (`system.posix_acl_access`, which can grant write the mode bits do not show); and none of them is owned by any of the process's user ids or writable by any group it is in (real, effective, saved and filesystem gids and the supplementary groups) or by everyone (a world-writable directory is refused even with the sticky bit). Bring-up makes it root-owned, mode 0644, in a root-owned directory, and the bench runs as its own non-root user. Every line must carry our namespace option. Root on the brain can still change it |
| Where the key was made | The bench checks the security-key **format** (`sk-ecdsa-sha2-nistp256@openssh.com`) and the presence flag. It cannot tell a Secure Enclave key from a program holding a P-256 key: the flag is a byte the signer writes, and a software signer can set it (`regression_326_software_sk_key_passes_every_check` does exactly that). Hardware backing is a property of how the key was created, and is not checked. Only keys the owner made on his Mac belong in the allowed-signers file |
| The Mac's key policy | That the key needs Touch ID for every signature is a property of how the key was made (`sc_auth create-ctk-identity ... -t bio` in FlynnOS's tooling). The UP flag says "a user was present"; it does **not** prove a fingerprint was read |
| The bench's clock | Expiry uses the injected clock. A clock set far back would let an expired approval look fresh; the nonce still stops a second use |

What it does **not** prove: that the owner understood the bytes; what the device will do with them;
that the key is in the Secure Enclave (Apple's provider has no attestation, `tools/flynn/README.md`);
or anything at all if the brain itself is compromised. A compromised brain can send whatever it likes
on a port it can open: this crate is a discipline for the agent, not a wall against root. The wall
against root for dangerous ports is physical: the solar taps have only RX and ground wired.

## 3. Checks before any byte leaves

All in `ApprovedSender::send`, in this order. The first failure refuses, writes an audit record and
returns a typed `Refusal`. No port is opened before check 17.

| # | Check | Refusal |
| --- | --- | --- |
| 1 | The port name is configured | `unknown_port` |
| 2 | The port is configured `send_with_approval`, is not a solar port, and declares `energy = "none"` | `listen_only` |
| 3 | The request's device path is the port's configured path, byte for byte | `device_mismatch` |
| 4 | The settings are listed for the port | `settings_not_allowed` |
| 5 | The message is within the port's size cap | `too_large` |
| 6 | The node id is this bench's | `wrong_node` |
| 7 | The clock is not before the last send (persisted) or before 1 January 2026 (`CLOCK_FLOOR_UNIX_NANOS`) | `clock_went_backwards` |
| 8 | Not expired; not further away than the port's lifetime (checked subtraction: a difference that does not fit refuses) | `expired`, `expiry_too_far` |
| 9 | The approval names this request's digest | `digest_mismatch` |
| 10 | Signature pre-checks: parses, our namespace, P-256 security-key format, UP set | `malformed_signature`, `wrong_namespace`, `key_type_not_allowed`, `no_user_presence` |
| 11 | The verifier says yes over the statement for this digest, with the same fingerprint | `unknown_signer`, `not_verified`, `verifier_unavailable`, `fingerprint_mismatch` |
| 12 | The nonce is not already in the store | `nonce_reused` |
| 13 | The port's rate limit has room | `rate_limited` |
| 14 | Every listen-only port's path resolves to a character device right now (missing, a dangling link, a regular file or a directory all count as unresolved) | `listen_only_unresolved` |
| 15 | The device path resolves to a character device whose device number (`st_rdev`) is not any listen-only port's, and which is not the same file as one | `port_absent`, `listen_only` |
| 16 | The `sending` audit intent is written and flushed; then the nonce is written as used and flushed | `audit_failed`; `nonce_reused`, `nonce_store_failed` |
| 17 | The port opens at the resolved path. Then, before any byte: the opened node has the device number checked at 15; no listen-only port now resolves to that device (and each still resolves to a character device); the by-id path still resolves to the same device. Then the write takes the whole message | `open_failed`, `write_failed` |

A refusal at checks 1 to 15, and `audit_failed` at 16, spends nothing: the owner's approval stays
usable until it expires. From the nonce write on, the approval is spent, whatever happens next
(`Refusal::approval_spent`).

### Why the audit intent comes before the nonce

The `sending` record is written and flushed before the nonce is spent, so no nonce is ever spent, and no
port ever opened, without a record of why. The other order could leave a spent nonce with no record at
all after a crash. With this order a crash between the two leaves a `sending` record with nothing after
it, no nonce line, and nothing sent. The next start is then refused (`BehindAuditLog`, below) until a
person runs `NonceStore::adopt_audit_log`, which marks that approval spent: the owner approves the
message again if it is still wanted. A replay is refused at check 12, before any intent is written, so a replayed approval leaves only a
`refused` record. The nonce store is still part of the audit trail: it is the only durable record of
which approvals are spent, and it is never created on the send path (below).

### How listen-only is made the default

- A port's `mode` is `listen_only` unless the config says `send_with_approval`. A missing `mode` is
  listen-only.
- A port whose `role` is `inverter` or `battery` cannot be `send_with_approval`: the config is refused
  at load.
- A `send_with_approval` port must also say `energy = "none"`, the owner's declaration that nothing
  reachable through it can switch, source or sink power beyond the device's own logic supply
  (`ConfigError::EnergyNotDeclared` otherwise). No other value is accepted.
- A sendable port's path must be one name in `/dev/serial/by-id/` (`ConfigError::NotById`). udev
  builds those names from the adapter's USB strings, so the path follows the adapter, not the socket
  or the order the kernel found things in. The strings include a serial number only if the adapter has
  one: two adapters of the same model with no serial get the same name, and the link points at
  whichever enumerated last. Use adapters with unique serials for sendable ports. A by-id name that
  does carry a serial number goes into the request the owner signs and the bench's own files, never
  to the agent and never into the repository; `Debug` output of the config, a port's policy and the
  sender leaves paths out.
- Two config entries may not share a path, and the sendable port's device is compared with every
  listen-only port's device by device number (`st_rdev`), not by path: at check 15, and again after
  the port is opened (check 17). So, while every listen-only path resolves to its own device, a solar
  port cannot be reached under a second name, a link or a second device node at either moment.
- If any listen-only port's path does not resolve to a character device (unplugged, a by-id link udev
  has not made yet, or a placeholder that is not a device), every send is refused
  (`listen_only_unresolved`): an unresolved solar port cannot be shown to be a different device.
- This crate never opens a listen-only port by name or path, not even to read: the only open is in the
  send step, and the send step takes a value that only a `send_with_approval` port can produce. One
  exception remains, in a race: if, between the checks and the open, the approved adapter drops off and
  another device (the inverter's adapter, say) enumerates onto the same device node, the open itself
  reaches that device. The re-checks of check 17 come **after** the open and its side effects: opening
  sets the line settings, flushes input and can raise DTR and RTS, which can reset a board. No byte is
  written, but those side effects have already happened. This crate does not hold the control lines
  or re-check before the open: that is condition 3 of #330, for whoever wires this in. In practice the
  serial tap holding the inverter's port exclusively (`TIOCEXCL`) makes a non-root open of it fail.

### Byte-exact

Like the bus guard: the bytes that go out are the request's own bytes. The request is owned by the
send call and cannot change after its digest was checked against the approval (check 9), so the digest
is not computed a second time. There is no other write call in the crate.

### Nonce store (replay)

An append-only text file, one line per used nonce: `<64 hex nonce> <unix nanoseconds>` and a line feed,
mode 0600, held with an exclusive `flock` while the sender lives, opened with `O_NOFOLLOW`. A nonce is
written and `fsync`ed **before** the port is opened. The lock is released explicitly when the store is
dropped (`LOCK_UN`), because an `flock` belongs to the open file description and a copy of the descriptor in
a just-forked child (for example another thread of the process spawning a program before its exec) would
otherwise keep it past its holder (#342). It is never waited for or retried:
while a holder lives, another open is refused `Busy`.

The store is never created by accident (#326). `NonceStore::open` refuses a missing file; only
`NonceStore::init`, a separate bring-up step a person runs once, makes a new empty one, and it refuses
if anything (a link included) is already at the path.

While the bench runs, before every spend:

- it `fstat`s the file it holds and requires at least one link, and that the path still names the same
  device and inode. So deleting, renaming or replacing the store stops sending; it does not hand the
  bench a fresh, empty store that has forgotten every spent approval;
- it requires the file to be exactly the bytes this process last read or wrote: the same length, and
  the same SHA-256 (read back from the held file). A truncation in place, a rewrite or a line from
  another writer stops sending (`NonceStoreError::Rewritten`, refused as `nonce_store_failed`).

At every start, `ApprovedSender::new` compares the store with the audit log. Every `sending`, `sent`
and `send_failed` record names the request's **nonce**, and the `sending` record is flushed before the
nonce is spent. If the log names a nonce the store does not list, among the records no more than the
longest approval lifetime (15 minutes, `MAX_APPROVAL_LIFETIME`) older than the log's latest such
record, the sender refuses to start (`NonceStoreError::BehindAuditLog`, with the count). That catches a
store truncated, emptied, deleted and made again, or copied back from an older version while the bench
was stopped. The clock's floor is the later of the store's latest time and that latest audit record's
time. Records dated beyond the clock's now plus 15 minutes must still be in the store, but they set
neither the window nor the floor (below).

Why the nonce, and why that window, is enough: the store refuses a request by its nonce, and a
request's digest covers its nonce, so every approval the log records maps to exactly one nonce. An
approval used at time `t` expired by `t` plus at most 15 minutes. A record older than 15 minutes
before the log's latest one therefore expired before the floor, and check 8 refuses it whatever the
store says.

After a refusal to start, a person looks at why, then runs `NonceStore::adopt_audit_log` with the
current time: it appends every nonce the log names that the store lacks, at the log's time, so each of
those approvals is spent. Like `init`, it is a person's step, never on the send path. Lines are only
added, so the clock's floor (the latest time in the store) never goes down.

If the log holds a missing record dated beyond the current time plus 15 minutes, `adopt_audit_log`
writes nothing and refuses (`NonceStoreError::AuditAheadOfClock`). Either the clock is behind, and
the person fixes it and adopts again (adopting with a clock that is behind, after a store reset, would
leave a floor that is behind, and approvals that expired long ago could pass the expiry check), or the
record is forged, and the person runs `adopt_audit_log_clamping_future`, which puts those nonces in at
the current time and reports them (`Adopted::clamped`). That step trusts the clock.

The audit log is never created on the send path either: `AuditLog::open` refuses a missing file
(`AuditError::Missing`), and only `AuditLog::init`, a bring-up step, makes an empty one. Otherwise a
missing log would be an empty history, and the start-up check would pass whatever the store says.

**Who can append to the log can stop sending.** A forged spent-class record names a nonce the store
lacks, so the next start is refused until the owner adopts it; a torn last line (`AuditError::Torn`)
refuses every start until root repairs the file, since it is append-only. This is accepted: it fails
closed, and it needs write access as the bench user. A forged record cannot stop sending for good:
a record dated beyond the clock's now plus 15 minutes moves neither the window nor the clock's floor,
and `adopt_audit_log_clamping_future` puts its nonce in the store at the current time, not the forged
one. A forged record dated just under 15 minutes ahead is not clamped: once adopted, it holds the
floor ahead and delays sending (`clock_went_backwards`) by up to 15 minutes.

What remains: someone who can rewrite **both** the store and the audit log can still replay an
approval. Bring-up sets the append-only attribute (`chattr +a`, as root) on both files, so the bench
user can add lines but not truncate, rewrite or delete either. The code does not check that the
attribute is set (to verify on the brain's filesystem). Root on the brain is outside what this crate
can stop (section 2).

Crashes:

| Crash | Result |
| --- | --- |
| Before the line is flushed | Nothing was sent. The `sending` record names a nonce the store lacks, so the next start is refused until a person runs `adopt_audit_log`, which spends the approval |
| After the line is flushed | The approval is spent, whether or not the bytes went out |
| In the middle of the line | The file ends without a line feed ("torn"). The store **refuses to open** until a person looks at it. The fix is to delete the torn last line (the send it belonged to never happened) |

Any malformed line, a duplicate nonce, a file over 64 MiB, or a file that is group- or world-writable
also refuses to open. The latest time in the file, or the audit log's latest spent-class record if later,
is the clock's floor (check 7). Pruning old nonces
is a **proposal** for later; one line per owner approval grows slowly.

### Rate limit

Per port, from the injected clock: at least `min_interval_ms` between sends (default 2000) and at
most `max_per_hour` (default 30). Kept in memory: a restart resets it. That is acceptable because
every send still needs a fresh owner approval; a persisted limit is a **proposal**.

## 4. Sending and the reply

- Through `sawbones_serial::Port` only, opened with the request's settings at the configured path, with
  the port's write timeout.
- Opening a real serial port can raise DTR and RTS before any byte is written (see the
  `sawbones-serial` crate docs). On an ESP32 with an auto-reset circuit that may reset the board:
  **to verify**.
- The reply is read for the port's `reply_window_ms` (default 500) or until `reply_max_bytes`
  (default 1024), whichever comes first, as chunks stamped by the injected clock, like the serial tap's
  `Chunk`. It is returned as raw chunks plus `WorldText`: outside text, never interpreted, never put in
  an error message.
- Audit, append-only JSON Lines, one record per event, `fsync`ed:

| Event | When | Holds |
| --- | --- | --- |
| `refused` | Any refusal | time, port, digest, refusal code, fingerprint if known |
| `sending` | At check 16: the intent, before the nonce is spent and before the open | time, port, settings, digest, nonce, fingerprint, principal, purpose, bytes as hex, the device number (`st_rdev`) the approved path resolved to |
| `sent` | After the write and the reply window | time, digest, nonce, fingerprint, reply as hex, whether the reply was cut short |
| `send_failed` | Open or write failed after the nonce was spent | time, digest, nonce, fingerprint, error code |

The audit file is opened with `O_NOFOLLOW`, so a symbolic link at its path is refused, and only ever
written by appending. It is read back once when it is opened, for the start-up check against the nonce
store: a torn last line, a line this crate would not write, or a spent-class record without a valid
nonce refuses to open (`AuditError::Torn`, `AuditError::Corrupt`). **Bring-up must set the append-only
attribute on it** (`chattr +a`, as root), so not even its owner can rewrite what is there (to verify on
the brain's filesystem).

The audit file holds the bytes sent and the reply, which may describe the owner's equipment. It stays
on the bench, like a raw capture; it never goes into the repository.

## 4a. What an approval binds, and what it does not

| Bound by the signature | Not bound |
| --- | --- |
| This bench (node id) | Which physical device is on the end of the by-id name: the name comes from the adapter's own USB strings, which a different adapter could copy |
| One use (nonce), until the expiry | What the device does with the bytes |
| The port name and its configured device path | The adapter's USB socket or the order devices were found in (the by-id name does not depend on them) |
| The line settings | Where the key lives: the security-key format and presence flag are checked, hardware backing is not |
| The exact bytes, and the purpose text | That the owner read or understood what the helper showed |
| The namespace (`sawbones-serial-send`), so a FlynnOS or git signature cannot stand in | Anything at all on a brain where someone has root |

**The Touch ID prompt shows neither the namespace nor the content.** macOS asks for a fingerprint to
use the key; it does not say what is being signed or for which purpose. A Touch ID press for a
FlynnOS approval and one for a Sawbones serial send look the same. The only place the owner sees what
he approves is the helper's screen, and the namespace keeps a signature made for one from being used
for the other. **Decided (owner, 2 December 2026):** Sawbones uses a separate key, made only for this, with a
clearly labelled stub (for example `sawbones-serial-send` in its comment and file name), listed in the
bench's allowed-signers file and nowhere else. Then a prompt that appears while no Sawbones approval
is under way is a sign that something else is asking.

## 5. No standing approvals

This version: **one approval, one message**. Later proposals, each with its risk:

| Proposal | What | Risk |
| --- | --- | --- |
| Approve a short script | One signature over an ordered list of up to N messages with the waits between them | A wrong step in the middle still runs; the owner must read every step. Needs a stop condition and an abort on an unexpected reply |
| Approve a class of messages | One signature over a pattern (for example "read register X on unit Y, any time this hour") | The pattern is the danger: a loose one is a standing permission. Needs the policy engine's write-map facts and hazard classes, like the bus guard's rules. Only for messages proven read-only |

## 6. The Mac helper

`deploy/approve/saw-approve.sh <request file> --key <key stub>`:

- Bash 3.2, `set -euo pipefail`, shellcheck-clean, macOS built-ins only (`/usr/bin/ssh-keygen`,
  `/usr/bin/shasum`, `/bin/date`). `--show` prints the request and its digest and signs nothing; a
  crate test runs it and checks its digest equals the crate's.
- Refuses any file it cannot show in full: anything but printable ASCII and line feeds, not exactly
  the ten lines in order (version 1 and 2 requests are refused), an energy line other than
  `energy=none`, a device path with an empty, `.` or `..`
  part, more than 256 message bytes, an expired request or one more than
  15 minutes away.
- Computes the digest **itself** from the file, so what is shown is what is signed.
- Shows: port name, the device path the approval binds, the energy declaration ("none: the owner
  declared this port free of energy"), settings, the bytes as hex and as escaped text (`\n`, `\r`, `\t`, `\\`, `\xHH`),
  purpose, expiry in UTC and minutes left, node id, digest.
- Asks for the port name to be typed at the terminal (`/dev/tty`), never on standard input, like
  FlynnOS's approve step.
- Signs with `ssh-keygen -w /usr/lib/ssh-keychain.dylib -Y sign -n sawbones-serial-send`, which
  prompts Touch ID; checks the result with `ssh-keygen -Y check-novalidate`; and writes
  `<request file>.approval` fresh (never over an existing file).
- Holds no key material, no hostnames, and does not copy anything anywhere: moving the request and the
  approval between the bench and the Mac is the host's job.

The approval file:

```text
sawbones-serial-send/approval/v1
digest=<64 lower-case hex>
-----BEGIN SSH SIGNATURE-----
...
-----END SSH SIGNATURE-----
```

## 7. Relationship to `sawbones-approvals`

`sawbones-approvals` is the Interlock path: Ed25519, a fixed 91-byte message, signed by the trust
root's panel press or the owner's phone, checked on a microcontroller with no operating system. It
exists for energy: rails, leases, the bus guard.

This path is different on purpose:

- It runs on the brain, which has an operating system and OpenSSH, and has no trust root yet.
- It uses Sawbones's own, clearly labelled Touch ID key, not FlynnOS's key (owner's decision, 2
  December 2026; section 4a).
- The fingerprint stands in for the physical press **for the bench MVP phase only** (owner's
  decision, 2 December 2026, in `docs/DECISIONS.md`). Once the bench has its physical press, serial
  sends move to it.
- Only ports the owner declared free of energy can be sendable (`energy = "none"`), so this path
  never carries an action on energy. The other decisions of that day are listed at the top of this
  page.
- It is bounded by what the brain can do anyway: low-voltage, no rails, no Interlock.

How they could meet later (**proposal**): when the Interlock exists, a serial send that touches energy
goes through the bus guard and `sawbones-approvals`, not this crate. If the two key systems merge,
`docs/flynnos-alignment.md` 4g already says the direction: Sawbones adds P-256 verification, because
FlynnOS has settled on one key type. This crate already uses P-256, so it is the natural first step.
`sawbones-approvals` is not changed here.

## 8. What the host must do to expose this

No MCP wiring is in this crate. The host (`sawbones-mcp`, another agent's) must:

1. Run as the bench's own non-root user, with no user id at 0 and no capabilities (section 2). At bring-up only, once: `NonceStore::init` and
   `AuditLog::init`, then `chattr +a` on both; the allowed-signers file root-owned, mode 0644, in a
   root-owned directory. At every start: load the config with `SendConfig::from_toml`, open the store
   with `NonceStore::open` and the log with `AuditLog::open` (neither ever creates its file), build one
   `SshKeygenVerifier` (absolute `/usr/bin/ssh-keygen`, the allowed-signers path, the principal, a
   private work directory) and one `ApprovedSender`, owned by the main loop. If
   `ApprovedSender::new` refuses (`BehindAuditLog`), stop and tell the owner; never call
   `adopt_audit_log` on its own.
2. Offer a **propose** tool: takes port name, settings, bytes as hex, purpose and a lifetime; builds the
   `SendRequest` with a fresh `Nonce::random()` and the port's configured path as its device (from the
   config, never from the agent); writes the canonical file to an outbox for the Mac; returns the
   digest. The request file holds the by-id path, so it goes to the owner, not back to the agent.
   Proposing sends nothing; it is hazard class 0.
3. Offer a **submit** tool: takes the request file and the approval file, parses both strictly and
   calls `ApprovedSender::send`. This is **hazard class 3**: the owner's yes each time, bound to the
   exact bytes. It must never be class 1 or 2, even for a port that "looks harmless". The owner's
   fingerprint must come after the latest outside text the agent has read, and is checked again at
   the moment of sending (#330); this crate cannot see the taint latch, so the host enforces the
   ordering.
4. Pass refusals to the agent as their stable codes. Pass the reply through the taint latch as outside
   content (it is device text), fenced as `WorldText`.
5. Never accept a path, a verifier choice or a policy change from the agent. The config is the
   operator's file.
6. Keep the nonce store and audit log on the bench, mode 0600, and the allowed-signers file
   root-owned, mode 0644; none of them in the repository.

## 9. Open questions (proposals)

| Question | Proposal |
| --- | --- |
| Same Touch ID key as FlynnOS, or a second one? | **Decided, 2 December 2026: a second key**, made only for Sawbones and clearly labelled (section 4a): the Touch ID prompt cannot say which one is asking. The namespace keeps signatures apart either way |
| Lifetime cap | 15 minutes hard, 5 minutes default per port |
| Size cap | 256 bytes hard, 64 per port by default |
| Rate limit | 2 seconds apart, 30 an hour, in memory |
| Reply window | 500 ms, 1024 bytes |
| Prune the nonce store | Later: keep lines newer than the longest lifetime plus a margin, with the clock floor kept |
| Make the audit file and the nonce store `chattr +a` | Required at bring-up, as root (sections 3 and 4; to verify on the brain's filesystem). Not checked by the code |

## 9a. Known limits

Five clean-room reviews ended with these, judged acceptable while this library is not wired into any host (#325). Each is something the code does not do, stated so nobody assumes it does.

1. **Root on the brain can replace anything**: `ssh-keygen`, the allowed-signers file, the nonce store, the audit log. The physical receive-only wiring of the solar taps is the wall, not this code.
2. **The approval proves the security-key format and the presence flag, not hardware backing.** A software key in that format passes every check here. The allowed-signers file is the trust anchor.
3. **Someone who can rewrite both the nonce store and the audit log can replay an approval** within its lifetime (15 minutes or less). Bring-up sets both files append-only; the code does not check that they are.
4. **Someone who can append to the audit log can stop sending** until the owner adopts the log, or delay it by up to 15 minutes with a record dated just inside that window. It fails closed.
5. **The explicit clamping adopt step trusts the clock.** Run with a clock that is behind, after a store reset, it lowers the clock floor. It is the owner's step and is never reached from sending.
6. **Opening a port has side effects before the re-check.** A device that takes over the approved node between the check and the open gets the port's settings, a flush and the control lines before the re-check refuses. No byte is written. Holding control lines on open is #330, condition 3.
7. **A by-id name binds only the adapter's USB strings.** Adapters of one model without a serial number share a name.
8. **Only POSIX access-control lists are detected** on the allowed-signers path. Other kinds (NFSv4, CIFS) are not. A default ACL on a directory is not refused, though any file it later produces is.
9. **The bench user becoming root by other means** (sudo rules, setuid helpers) is outside the process check.
10. **"Fingerprint after the latest outside text" is the host's duty** (#330). This library knows nothing about the latch.
11. **Rate limits live in memory**, and the nonce store is re-hashed in full on every spend until pruning exists.
12. **The nonce store must be on a local file system.** On NFS or CIFS `flock` is per process, so a second open in the same process is not refused.
13. **A host that forks without exec while holding the store breaks the release.** The child would hold a store whose lock the parent's drop releases (`LOCK_UN` acts on the shared description), so nothing in this code base may do that. Nothing does today.
14. **Nothing here has run on real hardware**, with a real Mac key, or on the brain's filesystem: see the next section.

## 10. To verify on arrival

- The owner's key on the Mac signs with flags that include UP (FlynnOS's tests say `0x21`).
- `ssh-keygen` on the brain's OS prints the `Good "..." signature for ...` line in exactly the form
  above (checked here against OpenSSH 9.6).
- Opening each sendable adapter raises DTR and RTS; whether that resets an ESP32.
- The reply window is long enough for each device that will be sent to.
- Each sendable adapter has a stable `/dev/serial/by-id/` name, and the solar adapters' by-id names
  resolve at boot (until they do, `listen_only_unresolved` stops every send).
- Each sendable adapter's `/dev/serial/by-id/` name is unique on the bench (an adapter with no serial
  number shares its name with every other of its model).
- `chattr +a` works on the filesystem that holds the audit file and the nonce store.
- Bring-up runs `NonceStore::init` and `AuditLog::init` once, and sets `chattr +a` on both files.
- The bench runs as its own non-root user with no capabilities, and `SshKeygenVerifier::new` accepts the root-owned
  allowed-signers file on the brain's real filesystem.
