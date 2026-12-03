#!/bin/bash
# saw-grant-root.sh: open a root window on the Sawbones brain, on the owner's
# Mac, with the owner's security key. PROVISIONAL. See
# deploy/brain/access/README.md. Modelled on saw-approve.sh (docs/serial-send.md).
#
#   saw-grant-root.sh --host SSH_DESTINATION --id REQUEST_ID --node NODE_ID --key KEY_STUB
#   saw-grant-root.sh --host SSH_DESTINATION --id REQUEST_ID --show
#
# NODE_ID is the 32-hex "Bench node" this brain shows in a request. Learn it
# once, from a channel you trust (the brain's own console, or `--show` the first
# time you set the brain up), and pass it every time: signing is refused if the
# request names another node.
#
# The agent asks for a window by running `saw-ctl maint-request MINUTES` on the
# brain, which prints REQUEST_ID. This script then:
#   1. fetches the canonical request FROM THE BRAIN (saw-ctl maint-show ID, over
#      the agent's own limited login). It never takes the request text from a
#      file or an argument;
#   2. refuses anything it cannot show in full, and shows all of it under a
#      banner that says this grants ROOT and for how long;
#   3. asks you to type the number of minutes shown, at your terminal (never
#      from standard input, so a program cannot pipe a yes);
#   4. signs the exact request bytes with your security key under the namespace
#      "sawbones-maintenance" (it prompts for your touch);
#   5. sends the signature to `saw-ctl maint-open ID` on the brain. The
#      signature is never printed and never written to a file.
#
# STATED RESIDUAL 2: the remote commands run through the limited user's login
# shell, which reads files that user can write (~/.bashrc). That user therefore
# controls what THIS script sees and what it is told. What it cannot do: make
# the brain accept a request you did not sign (the brain checks your signature
# over the exact bytes it stored), or make you sign for another brain (--node).
# What it can: capture the signature (useful only for that one request, which
# is single-use and expires in 120 seconds), and make this script report
# success or failure wrongly. Not done: a root-owned home for that user.
#
# STATED RESIDUAL (the same as for serial-send approvals): the agent's own
# client runs on this same Mac. A program that can change what this Mac's ssh
# does, or what this terminal shows, can tamper with what you are shown. The
# defence is that the brain verifies your signature over the exact bytes it
# stored, so an altered request fails there, but what you SEE is only as
# trustworthy as this Mac. Root for the window is total trust for that window.
#
# Bash 3.2 (macOS's /bin/bash). No key material, no hostnames in this file.
set -euo pipefail
export LC_ALL=C

readonly NAMESPACE="sawbones-maintenance"
readonly REQUEST_TAG="sawbones-maintenance/request/v1"
readonly KEYGEN=/usr/bin/ssh-keygen
readonly SSH=/usr/bin/ssh
readonly PROVIDER=/usr/lib/ssh-keychain.dylib
readonly TTY=/dev/tty
readonly REMOTE_CTL=/usr/local/sbin/saw-ctl
readonly REMOTE_SUDO=/usr/bin/sudo
readonly MAX_BYTES=1024
readonly VALID_SECONDS=120

die() {
  printf 'saw-grant-root: %s\n' "$*" >&2
  exit 1
}
usage() {
  die "usage: saw-grant-root.sh --host SSH_DESTINATION --id REQUEST_ID (--node NODE_ID --key KEY_STUB | --show)"
}

HOST=""
ID=""
KEY=""
PIN=""
SHOW_ONLY=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --host) [ "$#" -ge 2 ] || usage; HOST=$2; shift ;;
    --id) [ "$#" -ge 2 ] || usage; ID=$2; shift ;;
    --key) [ "$#" -ge 2 ] || usage; KEY=$2; shift ;;
    --node) [ "$#" -ge 2 ] || usage; PIN=$2; shift ;;
    --show) SHOW_ONLY=1 ;;
    *) usage ;;
  esac
  shift
done
if [ -z "$HOST" ] || [ -z "$ID" ]; then usage; fi
if [ "$SHOW_ONLY" -eq 1 ]; then
  [ -z "$KEY" ] || usage
else
  [ -n "$KEY" ] || usage
  [ -n "$PIN" ] || die "signing needs --node NODE_ID (the bench node this brain shows in a request, learnt from a channel you trust): without it a request relayed from another brain could not be told apart"
fi
if [ -n "$PIN" ]; then
  re_pin='^[0-9a-f]{32}$'
  [[ $PIN =~ $re_pin ]] || die "--node must be 32 lower-case hex digits"
fi
re_id='^[0-9a-f]{64}$'
[[ $ID =~ $re_id ]] || die "the request id must be 64 lower-case hex digits"
re_host='^[A-Za-z0-9_.@:-]{1,128}$'
[[ $HOST =~ $re_host ]] || die "the ssh destination has characters this script will not pass on"
case "$HOST" in -*) die "the ssh destination must not start with a dash" ;; esac

# 1. fetch the canonical request from the brain. ClearAllForwardings and
# BatchMode: no prompts, no forwarding; the remote command is fixed text plus
# the validated id.
content=$("$SSH" -o BatchMode=yes -o ClearAllForwardings=yes -- "$HOST" "$REMOTE_SUDO -n $REMOTE_CTL maint-show $ID" </dev/null && printf x) ||
  die "could not fetch the request from the brain (refused, expired, used, or no connection)"
content=${content%x}
[ "${#content}" -le "$MAX_BYTES" ] || die "the request is too large to be a maintenance request"
[ "${#content}" -gt 0 ] || die "the brain returned nothing"

# 2. refuse anything that is not exactly the canonical eight lines.
others=$(printf '%s' "$content" | tr -d '\n -~' | wc -c | tr -d ' ')
[ "$others" -eq 0 ] || die "the request holds bytes other than printable ASCII and line feeds"
[ "${content: -1}" = $'\n' ] || die "the request does not end with a line feed"
lines=$(printf '%s' "$content" | tr -cd '\n' | wc -c | tr -d ' ')
[ "$lines" -eq 8 ] || die "the request is not exactly eight lines"
{
  IFS= read -r l_tag
  IFS= read -r l_node
  IFS= read -r l_id
  IFS= read -r l_minutes
  IFS= read -r l_created
  IFS= read -r l_boot
  IFS= read -r l_valid
  IFS= read -r l_grant
} <<<"${content%$'\n'}"
re_node='^node=[0-9a-f]{32}$'
re_lid='^id=[0-9a-f]{64}$'
re_min='^minutes=[1-9][0-9]?$'
re_created='^created_unix=[1-9][0-9]{8,11}$'
re_boot='^boot=[0-9a-f]{32}$'
[ "$l_tag" = "$REQUEST_TAG" ] || die "line 1 is not the maintenance request tag"
[[ $l_node =~ $re_node ]] || die "line 2 (node) is malformed"
[[ $l_id =~ $re_lid ]] || die "line 3 (id) is malformed"
[ "$l_id" = "id=$ID" ] || die "the request the brain returned is not the one you asked for"
[[ $l_minutes =~ $re_min ]] || die "line 4 (minutes) is malformed"
[[ $l_created =~ $re_created ]] || die "line 5 (creation time) is malformed"
[[ $l_boot =~ $re_boot ]] || die "line 6 (boot) is malformed"
[ "$l_valid" = "valid_seconds=$VALID_SECONDS" ] || die "line 7 (validity) is not $VALID_SECONDS seconds"
minutes=${l_minutes#minutes=}
[ "$minutes" -le 60 ] || die "more than 60 minutes: refused"
[ "$l_grant" = "approving=Approving this request gives the agent full root on this brain for $minutes minutes." ] ||
  die "line 8 does not say what approving gives, for the minutes on line 4"
node=${l_node#node=}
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
  #  THIS GRANTS FULL ROOT ON THE SAWBONES BRAIN FOR $minutes MINUTES
  #  Root for a window is total trust for that window.
  ################################################################

  Minutes       $minutes
  Bench node    $node$([ -n "$PIN" ] && [ "$node" = "$PIN" ] && printf ' (matches the node you pinned)' || printf ' (NOT PINNED: compare it with the node you know)')
  Requested     $when (this request is valid for $left more seconds)
  Request id    $ID
  Namespace     $NAMESPACE

  While the window is open the agent can do anything on the brain. When it
  closes, the agent's sessions end, the bench program and the configuration
  are checked again, and the configuration needs your signature again. It
  cannot prove that nothing else was changed.

SHOW

if [ "$SHOW_ONLY" -eq 1 ]; then
  exit 0
fi

[ -x "$KEYGEN" ] || die "$KEYGEN is missing"
[ -e "$PROVIDER" ] || die "$PROVIDER is missing (needs the macOS Secure Enclave provider)"
[ -f "$KEY" ] || die "the key stub is not a file"

# 3. the answer comes from your terminal, never from standard input.
# The terminal is read through one descriptor and written through another, opened by two separate commands.
exec 3<"$TTY" || die "approving needs your terminal ($TTY)"
exec 4>>"$TTY" || die "approving needs your terminal ($TTY)"
printf 'Type the number of minutes (%s) to grant root and sign with your key, anything else cancels: ' "$minutes" >&4
answer=""
IFS= read -r answer <&3 || true
exec 3<&- 4>&-
[ "$answer" = "$minutes" ] || die "cancelled; nothing signed"

# 4. sign the exact bytes that were shown (the trailing newline included).
sig=$(printf '%s' "$content" |
  SSH_SK_PROVIDER="$PROVIDER" "$KEYGEN" -w "$PROVIDER" -Y sign -n "$NAMESPACE" -f "$KEY" -) ||
  die "signing failed; nothing sent"
case "$sig" in
  "-----BEGIN SSH SIGNATURE-----"*"-----END SSH SIGNATURE-----") ;;
  *) die "the signing tool returned something that is not a signature; nothing sent" ;;
esac

# 5. send it to the brain on standard input. Never printed, never stored.
if printf '%s\n' "$sig" | "$SSH" -o BatchMode=yes -o ClearAllForwardings=yes -- "$HOST" "$REMOTE_SUDO -n $REMOTE_CTL maint-open $ID"; then
  printf 'The brain said the window opened for %s minutes (it closes by itself). That message came through the agent'"'"'s own login: confirm with saw-ctl maint-status in a session you trust.\n' "$minutes"
else
  die "the brain refused the signature or the request (see its message above)"
fi
