# Approved serial sending (`sawbones-serial-send`)

Status: **PROVISIONAL**, bench MVP, wave 2. Not yet run against real hardware or a real Mac key.
Owner decision of 2 December 2026: serial ports are general-purpose, and the bench may send on one,
but only with the owner's forced approval of each exact message. The inverter and battery ports stay
listen-only.

## In plain words

Think of a registered letter that needs your signature before the post office will send it.

1. The agent writes the letter: which port, the line settings, the exact bytes, why, and a deadline.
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
| port | A configured port **name** (`[A-Za-z0-9_./-]`, 1 to 64 bytes) | Never a path. The path comes from the bench's config |
| settings | Line settings, `115200-8N1` form (`sawbones_serial::SerialSettings`) | Must be listed for that port |
| expires | UTC nanoseconds | In the future, and at most the port's lifetime away (hard cap 15 minutes) |
| purpose | Why, for the owner to read | Printable ASCII only (0x20 to 0x7E), 1 to 200 bytes, no leading or trailing space |
| bytes | The exact bytes to send | 1 to 256 bytes (hard cap); the port's own cap may be lower |

### Canonical encoding

One encoding, plain text, so the Mac helper can check it with standard tools. Eight lines, each ended
by one line feed, in this order, nothing else:

```text
sawbones-serial-send/request/v1
node=<32 lower-case hex>
nonce=<64 lower-case hex>
port=<name>
settings=<baud>-8<N|E|O><1|2>
expires_at_unix_nanos=<decimal, no sign, no leading zero>
purpose=<printable ASCII>
bytes=<lower-case hex>
```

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
| Key | Secure Enclave P-256, `sk-ecdsa-sha2-nistp256@openssh.com` | Same key type required |
| Namespace | `grid-guard`, `grid-miracle` | `sawbones-serial-send` |
| Presence | UP flag required | UP flag required |
| Verifier | In-process parser (`crates/sshsig`) | `ssh-keygen -Y verify` on the bench, plus our own pre-checks |

The namespace is inside the signed data, so a FlynnOS approval can never be replayed as a Sawbones
one, nor the reverse. Our allowed-signers file must give the key exactly
`namespaces="sawbones-serial-send"`; the verifier refuses a file that does not.

Whether the owner uses **the same** Secure Enclave key for both or a second one is a **proposal**
question for him (section 9). The namespace keeps them apart either way.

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
| The allowed-signers file's integrity | Whoever can write it can add a key. The verifier refuses a file that is group- or world-writable, and every line must carry our namespace option |
| The Mac's key policy | That the key needs Touch ID for every signature is a property of how the key was made (`sc_auth create-ctk-identity ... -t bio` in FlynnOS's tooling). The UP flag says "a user was present"; it does **not** prove a fingerprint was read |
| The bench's clock | Expiry uses the injected clock. A clock set far back would let an expired approval look fresh; the nonce still stops a second use |

What it does **not** prove: that the owner understood the bytes; what the device will do with them;
that the key is in the Secure Enclave (Apple's provider has no attestation, `tools/flynn/README.md`);
or anything at all if the brain itself is compromised. A compromised brain can send whatever it likes
on a port it can open: this crate is a discipline for the agent, not a wall against root. The wall
against root for dangerous ports is physical: the solar taps have only RX and ground wired.

## 3. Checks before any byte leaves

All in `ApprovedSender::send`, in this order. The first failure refuses, writes an audit record and
returns a typed `Refusal`. No port is opened before check 15.

| # | Check | Refusal |
| --- | --- | --- |
| 1 | The port name is configured | `unknown_port` |
| 2 | The port is configured `send_with_approval` | `listen_only` |
| 3 | The settings are listed for the port | `settings_not_allowed` |
| 4 | The message is within the port's size cap | `too_large` |
| 5 | The node id is this bench's | `wrong_node` |
| 6 | The clock has not gone back since the last send (persisted) | `clock_went_backwards` |
| 7 | Not expired; not further away than the port's lifetime | `expired`, `expiry_too_far` |
| 8 | The approval names this request's digest | `digest_mismatch` |
| 9 | Signature pre-checks: parses, our namespace, P-256 security key, UP set | `malformed_signature`, `wrong_namespace`, `key_type_not_allowed`, `no_user_presence` |
| 10 | The verifier says yes over the statement for this digest, with the same fingerprint | `unknown_signer`, `not_verified`, `verifier_unavailable`, `fingerprint_mismatch` |
| 11 | The port's rate limit has room | `rate_limited` |
| 12 | The device path resolves, and not to the device of any listen-only port | `port_absent`, `listen_only` |
| 13 | The nonce is unused; it is then written as used and flushed to disk | `nonce_reused`, `nonce_store_failed` |
| 14 | The "sending" audit record is written and flushed | `audit_failed` |
| 15 | The port opens at the resolved path; the write takes the whole message | `open_failed`, `write_failed` |

A refusal at checks 1 to 12 spends nothing: the owner's approval stays usable until it expires. From
check 13 the approval is spent, whatever happens next (`Refusal::approval_spent`).

### How listen-only is made the default

- A port's `mode` is `listen_only` unless the config says `send_with_approval`. A missing `mode` is
  listen-only.
- A port whose `role` is `inverter` or `battery` cannot be `send_with_approval`: the config is refused
  at load.
- Two config entries may not share a path, and at send time the sendable port's path is resolved and
  compared with every listen-only port's resolved path, so a solar port cannot be reached under a
  second name or a link.
- This crate opens a listen-only port **never**, not even to read: the only open is in the send step,
  and the send step takes a value that only a `send_with_approval` port can produce.

### Byte-exact

Like the bus guard: the bytes that go out are the request's own bytes (the request is owned by the
send call and cannot change), and its digest is computed again from them just before the write. There
is no other write call in the crate.

### Nonce store (replay)

An append-only text file, one line per used nonce: `<64 hex nonce> <unix nanoseconds>` and a line feed,
mode 0600, held with an exclusive `flock` while the sender lives. A nonce is written and `fsync`ed
**before** the port is opened. So:

| Crash | Result |
| --- | --- |
| Before the line is flushed | Nothing was sent. The approval may be used once more, which is its first use |
| After the line is flushed | The approval is spent, whether or not the bytes went out |
| In the middle of the line | The file ends without a line feed ("torn"). The store **refuses to open** until a person looks at it. The fix is to delete the torn last line (the send it belonged to never happened) |

Any malformed line, a duplicate nonce, a file over 64 MiB, or a file that is group- or world-writable
also refuses to open. The latest time in the file is the clock's floor (check 6). Pruning old nonces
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
| `sending` | After check 13, before the open | time, port, settings, digest, fingerprint, principal, purpose, bytes as hex |
| `sent` | After the write and the reply window | time, digest, fingerprint, reply as hex, whether the reply was cut short |
| `send_failed` | Open or write failed after the nonce was spent | time, digest, fingerprint, error code |

The audit file holds the bytes sent and the reply, which may describe the owner's equipment. It stays
on the bench, like a raw capture; it never goes into the repository.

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
  the eight lines in order, more than 256 message bytes, an expired request or one more than
  15 minutes away.
- Computes the digest **itself** from the file, so what is shown is what is signed.
- Shows: port name, settings, the bytes as hex and as escaped text (`\n`, `\r`, `\t`, `\\`, `\xHH`),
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
- The owner already has a Touch ID key and a habit of signing with it for FlynnOS. A second key
  ceremony for the bench MVP would be friction with no safety gain.
- It is bounded by what the brain can do anyway: low-voltage, no rails, no Interlock.

How they could meet later (**proposal**): when the Interlock exists, a serial send that touches energy
goes through the bus guard and `sawbones-approvals`, not this crate. If the two key systems merge,
`docs/flynnos-alignment.md` 4g already says the direction: Sawbones adds P-256 verification, because
FlynnOS has settled on one key type. This crate already uses P-256, so it is the natural first step.
`sawbones-approvals` is not changed here.

## 8. What the host must do to expose this

No MCP wiring is in this crate. The host (`sawbones-mcp`, another agent's) must:

1. Load the config with `SendConfig::from_toml`, build one `SshKeygenVerifier` (absolute
   `/usr/bin/ssh-keygen`, the allowed-signers path, the principal, a private work directory) and one
   `ApprovedSender`, at start, owned by the main loop.
2. Offer a **propose** tool: takes port name, settings, bytes as hex, purpose and a lifetime; builds the
   `SendRequest` with a fresh `Nonce::random()`; writes the canonical file to an outbox for the Mac;
   returns the digest. Proposing sends nothing; it is hazard class 0.
3. Offer a **submit** tool: takes the request file and the approval file, parses both strictly and
   calls `ApprovedSender::send`. This is **hazard class 3**: the owner's yes each time, bound to the
   exact bytes. It must never be class 1 or 2, even for a port that "looks harmless".
4. Pass refusals to the agent as their stable codes. Pass the reply through the taint latch as outside
   content (it is device text), fenced as `WorldText`.
5. Never accept a path, a verifier choice or a policy change from the agent. The config is the
   operator's file.
6. Keep the nonce store, audit log and allowed-signers file on the bench, mode 0600, not in the
   repository.

## 9. Open questions (proposals)

| Question | Proposal |
| --- | --- |
| Same Touch ID key as FlynnOS, or a second one? | Same key, second allowed-signers line on the bench with only our namespace. Fewer keys to look after; the namespace keeps them apart |
| Lifetime cap | 15 minutes hard, 5 minutes default per port |
| Size cap | 256 bytes hard, 64 per port by default |
| Rate limit | 2 seconds apart, 30 an hour, in memory |
| Reply window | 500 ms, 1024 bytes |
| Prune the nonce store | Later: keep lines newer than the longest lifetime plus a margin, with the clock floor kept |
| Make the audit file `chattr +a` | Yes, at bring-up, as root (to verify on the brain's filesystem) |

## 10. To verify on arrival

- The owner's key on the Mac signs with flags that include UP (FlynnOS's tests say `0x21`).
- `ssh-keygen` on the brain's OS prints the `Good "..." signature for ...` line in exactly the form
  above (checked here against OpenSSH 9.6).
- Opening each sendable adapter raises DTR and RTS; whether that resets an ESP32.
- The reply window is long enough for each device that will be sent to.
