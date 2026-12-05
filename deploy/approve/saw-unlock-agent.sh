#!/bin/bash
# saw-unlock-agent.sh: unlock the agent's login on the Sawbones brain after a root window that
# did not end cleanly, on the owner's Mac, with the owner's security key. PROVISIONAL. A second
# KIND of approval, built like saw-grant-root.sh but with its own everything (one key per kind):
# its own signature namespace ("sawbones-agent-unlock"), its own request text, its own key line
# in the brain's /etc/sawbones/unlock_allowed_signers. A signature made for a root window cannot
# unlock, and one made here cannot open a window.
#
#   saw-unlock-agent.sh --host SSH_DESTINATION --raise
#   saw-unlock-agent.sh --host SSH_DESTINATION --id REQUEST_ID --show
#   saw-unlock-agent.sh --host SSH_DESTINATION --id REQUEST_ID --node NODE_ID --key KEY_STUB
#
# SSH_DESTINATION is YOUR OWN login on the brain (an account that may run sudo): while the agent
# is held, its own login is shut. The brain's commands are fixed text plus the validated id.
# Read /var/lib/sawbones-maint/cleanup on the brain first: it lists what the window left.
#
#   --raise  asks the brain for a request (saw-ctl unlock-request) and prints its id;
#   then the script:
#   1. fetches the canonical request FROM THE BRAIN (saw-ctl unlock-show ID), never from a file;
#   2. refuses anything it cannot show in full, and shows all of it under a banner that says
#      "unlock the agent after the window";
#   3. asks you to type the word "unlock" at your terminal (never from standard input);
#   4. signs the exact request bytes under the namespace "sawbones-agent-unlock";
#   5. sends the signature to `saw-ctl unlock-open ID`. The request names this brain's node and the
#      hold it clears, is valid for 120 seconds and works once.
#
# STATED RESIDUAL: the same as saw-grant-root.sh. What you SEE is only as trustworthy as this Mac;
# the brain verifies your signature over the exact bytes it stored.
#
# Bash 3.2 (macOS's /bin/bash). No key material, no hostnames in this file.
set -euo pipefail
export LC_ALL=C

readonly NAMESPACE="sawbones-agent-unlock"
readonly REQUEST_TAG="sawbones-agent-unlock/request/v1"
readonly KEYGEN=/usr/bin/ssh-keygen
readonly SSH=/usr/bin/ssh
readonly PROVIDER=/usr/lib/ssh-keychain.dylib
readonly TTY=/dev/tty
readonly REMOTE_CTL=/usr/local/sbin/saw-ctl
readonly REMOTE_SUDO=/usr/bin/sudo
readonly MAX_BYTES=1024
readonly VALID_SECONDS=120

die() {
  printf 'saw-unlock-agent: %s\n' "$*" >&2
  exit 1
}
usage() {
  die "usage: saw-unlock-agent.sh --host SSH_DESTINATION (--raise | --id REQUEST_ID --show | --id REQUEST_ID --node NODE_ID --key KEY_STUB)"
}

HOST=""
ID=""
KEY=""
PIN=""
SHOW_ONLY=0
RAISE=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --host) [ "$#" -ge 2 ] || usage; HOST=$2; shift ;;
    --id) [ "$#" -ge 2 ] || usage; ID=$2; shift ;;
    --key) [ "$#" -ge 2 ] || usage; KEY=$2; shift ;;
    --node) [ "$#" -ge 2 ] || usage; PIN=$2; shift ;;
    --show) SHOW_ONLY=1 ;;
    --raise) RAISE=1 ;;
    *) usage ;;
  esac
  shift
done
[ -n "$HOST" ] || usage
re_host='^[A-Za-z0-9_.@:-]{1,128}$'
[[ $HOST =~ $re_host ]] || die "the ssh destination has characters this script will not pass on"
case "$HOST" in -*) die "the ssh destination must not start with a dash" ;; esac

if [ "$RAISE" -eq 1 ]; then
  if [ -n "$ID" ] || [ -n "$KEY" ] || [ -n "$PIN" ] || [ "$SHOW_ONLY" -ne 0 ]; then usage; fi
  raised=$("$SSH" -o BatchMode=yes -o ClearAllForwardings=yes -- "$HOST" "$REMOTE_SUDO -n $REMOTE_CTL unlock-request" </dev/null) ||
    die "the brain refused to raise a request (nothing is held, or no connection)"
  re_raised='^[0-9a-f]{64}$'
  [[ $raised =~ $re_raised ]] || die "the brain returned something that is not a request id"
  printf '%s\n' "$raised"
  exit 0
fi

[ -n "$ID" ] || usage
if [ "$SHOW_ONLY" -eq 1 ]; then
  [ -z "$KEY" ] || usage
else
  [ -n "$KEY" ] || usage
  [ -n "$PIN" ] || die "signing needs --node NODE_ID (the bench node this brain shows in a request, learnt from a channel you trust)"
fi
if [ -n "$PIN" ]; then
  re_pin='^[0-9a-f]{32}$'
  [[ $PIN =~ $re_pin ]] || die "--node must be 32 lower-case hex digits"
fi
re_id='^[0-9a-f]{64}$'
[[ $ID =~ $re_id ]] || die "the request id must be 64 lower-case hex digits"

content=$("$SSH" -o BatchMode=yes -o ClearAllForwardings=yes -- "$HOST" "$REMOTE_SUDO -n $REMOTE_CTL unlock-show $ID" </dev/null && printf x) ||
  die "could not fetch the request from the brain (refused, expired, used, or no connection)"
content=${content%x}
[ "${#content}" -le "$MAX_BYTES" ] || die "the request is too large to be an unlock request"
[ "${#content}" -gt 0 ] || die "the brain returned nothing"

others=$(printf '%s' "$content" | tr -d '\n -~' | wc -c | tr -d ' ')
[ "$others" -eq 0 ] || die "the request holds bytes other than printable ASCII and line feeds"
[ "${content: -1}" = $'\n' ] || die "the request does not end with a line feed"
lines=$(printf '%s' "$content" | tr -cd '\n' | wc -c | tr -d ' ')
[ "$lines" -eq 8 ] || die "the request is not exactly eight lines"
{
  IFS= read -r l_tag
  IFS= read -r l_node
  IFS= read -r l_id
  IFS= read -r l_hold
  IFS= read -r l_created
  IFS= read -r l_boot
  IFS= read -r l_valid
  IFS= read -r l_grant
} <<<"${content%$'\n'}"
re_node='^node=[0-9a-f]{32}$'
re_lid='^id=[0-9a-f]{64}$'
re_hold='^hold=[0-9a-f]{64}$'
re_created='^created_unix=[1-9][0-9]{8,11}$'
re_boot='^boot=[0-9a-f]{32}$'
[ "$l_tag" = "$REQUEST_TAG" ] || die "line 1 is not the unlock request tag"
[[ $l_node =~ $re_node ]] || die "line 2 (node) is malformed"
[[ $l_id =~ $re_lid ]] || die "line 3 (id) is malformed"
[ "$l_id" = "id=$ID" ] || die "the request the brain returned is not the one you asked for"
[[ $l_hold =~ $re_hold ]] || die "line 4 (hold) is malformed"
[[ $l_created =~ $re_created ]] || die "line 5 (creation time) is malformed"
[[ $l_boot =~ $re_boot ]] || die "line 6 (boot) is malformed"
[ "$l_valid" = "valid_seconds=$VALID_SECONDS" ] || die "line 7 (validity) is not $VALID_SECONDS seconds"
[ "$l_grant" = "approving=Approving this request unlocks the agent after the window: its login comes back on this brain." ] ||
  die "line 8 does not say what approving does"
node=${l_node#node=}
hold=${l_hold#hold=}
if [ -n "$PIN" ] && [ "$node" != "$PIN" ] && [ "$SHOW_ONLY" -eq 0 ]; then
  die "the request names bench node $node, not the node you pinned ($PIN): nothing signed"
fi
created=${l_created#created_unix=}
now=$(date +%s)
left=$((created + VALID_SECONDS - now))
[ "$left" -gt 0 ] || die "the request has expired; nothing signed"
[ "$created" -le $((now + 60)) ] || die "the request is dated in the future; check this Mac's clock"
when=$(date -u -r "$created" '+%Y-%m-%d %H:%M:%S UTC' 2>/dev/null || date -u -d "@$created" '+%Y-%m-%d %H:%M:%S UTC')

cat <<SHOW

  ################################################################
  #  UNLOCK THE AGENT AFTER THE WINDOW ON THE SAWBONES BRAIN
  #  The agent's login comes back. This does NOT grant root.
  ################################################################

  Bench node    $node$([ -n "$PIN" ] && [ "$node" = "$PIN" ] && printf ' (matches the node you pinned)' || printf ' (NOT PINNED: compare it with the node you know)')
  Hold          $hold
  Requested     $when (this request is valid for $left more seconds)
  Request id    $ID
  Namespace     $NAMESPACE

  The window that ended did not close cleanly, or left changes. Read the clean-up
  record on the brain (/var/lib/sawbones-maint/cleanup) before you sign. Signing
  clears only the hold named above.

SHOW

if [ "$SHOW_ONLY" -eq 1 ]; then
  exit 0
fi

[ -x "$KEYGEN" ] || die "$KEYGEN is missing"
[ -e "$PROVIDER" ] || die "$PROVIDER is missing (needs the macOS Secure Enclave provider)"
[ -f "$KEY" ] || die "the key stub is not a file"

exec 3<"$TTY" || die "approving needs your terminal ($TTY)"
exec 4>>"$TTY" || die "approving needs your terminal ($TTY)"
printf 'Type the word unlock to unlock the agent after the window and sign with your key, anything else cancels: ' >&4
answer=""
IFS= read -r answer <&3 || true
exec 3<&- 4>&-
[ "$answer" = "unlock" ] || die "cancelled; nothing signed"

sig=$(printf '%s' "$content" |
  SSH_SK_PROVIDER="$PROVIDER" "$KEYGEN" -w "$PROVIDER" -Y sign -n "$NAMESPACE" -f "$KEY" -) ||
  die "signing failed; nothing sent"
case "$sig" in
  "-----BEGIN SSH SIGNATURE-----"*"-----END SSH SIGNATURE-----") ;;
  *) die "the signing tool returned something that is not a signature; nothing sent" ;;
esac

if printf '%s\n' "$sig" | "$SSH" -o BatchMode=yes -o ClearAllForwardings=yes -- "$HOST" "$REMOTE_SUDO -n $REMOTE_CTL unlock-open $ID"; then
  printf 'The brain said the agent'"'"'s login is open again. Confirm with saw-ctl maint-status in a session you trust.\n'
else
  die "the brain refused the signature or the request (see its message above)"
fi
