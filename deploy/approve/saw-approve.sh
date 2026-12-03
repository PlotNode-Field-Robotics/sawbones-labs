#!/bin/bash
# saw-approve.sh: approve ONE serial message for the Sawbones bench, on the
# owner's Mac, with the Touch ID key. PROVISIONAL. See docs/serial-send.md.
#
#   saw-approve.sh <request file> --key <key stub>   show, confirm, sign
#   saw-approve.sh <request file> --show             show only, sign nothing
#
# The request file is the bench's canonical request (ten lines, version 3:
# it names the device path the message may go to, and states that the port
# is declared free of energy). This
# script reads it once into memory, refuses anything it cannot show in
# full, computes the digest itself from what it shows, asks you to type the
# port name at your terminal, then signs the digest's statement with
#   /usr/bin/ssh-keygen -w /usr/lib/ssh-keychain.dylib -Y sign -n sawbones-serial-send
# which prompts Touch ID. The approval goes to <request file>.approval,
# never over an existing file.
#
# Bash 3.2 (macOS's /bin/bash). No key material, no hostnames, no network.
set -euo pipefail
export LC_ALL=C

readonly NAMESPACE="sawbones-serial-send"
readonly REQUEST_TAG="sawbones-serial-send/request/v3"
readonly APPROVE_TAG="sawbones-serial-send/approve/v1"
readonly APPROVAL_TAG="sawbones-serial-send/approval/v1"
readonly KEYGEN=/usr/bin/ssh-keygen
readonly PROVIDER=/usr/lib/ssh-keychain.dylib
readonly SHASUM=/usr/bin/shasum
readonly MAX_FILE_BYTES=1536
readonly MAX_MESSAGE_BYTES=256
readonly MAX_LIFETIME_S=900

die() {
  printf 'saw-approve: %s\n' "$*" >&2
  exit 1
}

usage() {
  die "usage: saw-approve.sh <request file> (--key <key stub> | --show)"
}

[ "$#" -ge 2 ] || usage
REQ=$1
shift
KEY=""
SHOW_ONLY=0
case "$1" in
  --show)
    [ "$#" -eq 1 ] || usage
    SHOW_ONLY=1
    ;;
  --key)
    [ "$#" -eq 2 ] || usage
    KEY=$2
    ;;
  *) usage ;;
esac

if [ ! -f "$REQ" ] || [ -L "$REQ" ]; then
  die "the request must be a regular file"
fi
size=$(wc -c <"$REQ" | tr -d ' ')
[ "$size" -le "$MAX_FILE_BYTES" ] || die "the request is too large to be a serial request"

# Read the file once; every check below is on this copy. The trailing "x"
# keeps the final line feed through the command substitution.
content=$(cat "$REQ" && printf x)
content=${content%x}
[ "${#content}" -eq "$size" ] || die "the request holds bytes that cannot be shown (NUL)"

others=$(printf '%s' "$content" | tr -d '\n -~' | wc -c | tr -d ' ')
[ "$others" -eq 0 ] || die "the request holds bytes other than printable ASCII and line feeds"
[ "${content: -1}" = $'\n' ] || die "the request does not end with a line feed"
lines=$(printf '%s' "$content" | tr -cd '\n' | wc -c | tr -d ' ')
[ "$lines" -eq 10 ] || die "the request is not exactly ten lines (version 1 and 2 requests are refused)"

{
  IFS= read -r l_tag
  IFS= read -r l_node
  IFS= read -r l_nonce
  IFS= read -r l_port
  IFS= read -r l_device
  IFS= read -r l_energy
  IFS= read -r l_settings
  IFS= read -r l_expires
  IFS= read -r l_purpose
  IFS= read -r l_bytes
} <<<"${content%$'\n'}"

re_node='^node=[0-9a-f]{32}$'
re_nonce='^nonce=[0-9a-f]{64}$'
re_port='^port=[A-Za-z0-9_./-]{1,64}$'
re_device='^device=(/[A-Za-z0-9_.:+@=#,-]+)+$'
re_settings='^settings=[1-9][0-9]{1,7}-8[NEO][12]$'
re_expires='^expires_at_unix_nanos=[1-9][0-9]{0,18}$'
re_purpose='^purpose=[ -~]{1,200}$'
re_bytes='^bytes=[0-9a-f]+$'

[ "$l_tag" = "$REQUEST_TAG" ] || die "line 1 is not the request tag"
[[ $l_node =~ $re_node ]] || die "line 2 (node) is malformed"
[[ $l_nonce =~ $re_nonce ]] || die "line 3 (nonce) is malformed"
[[ $l_port =~ $re_port ]] || die "line 4 (port) is malformed"
[[ $l_device =~ $re_device ]] || die "line 5 (device) is malformed"
[ "$l_energy" = "energy=none" ] || die "line 6 is not energy=none: only ports declared free of energy can send"
[[ $l_settings =~ $re_settings ]] || die "line 7 (settings) is malformed"
[[ $l_expires =~ $re_expires ]] || die "line 8 (expiry) is malformed"
[[ $l_purpose =~ $re_purpose ]] || die "line 9 (purpose) is malformed"
[[ $l_bytes =~ $re_bytes ]] || die "line 10 (bytes) is malformed"

node=${l_node#node=}
port=${l_port#port=}
device=${l_device#device=}
settings=${l_settings#settings=}
nanos=${l_expires#expires_at_unix_nanos=}
purpose=${l_purpose#purpose=}
hex=${l_bytes#bytes=}

# One spelling only, as the bench requires: no "." or ".." component.
case "/$device/" in
  */./* | */../*) die "the device path has a . or .. component" ;;
esac
[ "${#device}" -le 255 ] || die "the device path is too long"

case "$purpose" in
  " "* | *" ") die "the purpose starts or ends with a space" ;;
esac
[ $((${#hex} % 2)) -eq 0 ] || die "the bytes are an odd number of hex digits"
count=$((${#hex} / 2))
[ "$count" -le "$MAX_MESSAGE_BYTES" ] || die "more than $MAX_MESSAGE_BYTES bytes: too many to show"
# Keep well inside 64-bit arithmetic: refuse 9e18 ns and above (year 2255).
if [ "${#nanos}" -eq 19 ] && [ "${nanos:0:1}" = 9 ]; then
  die "the expiry is out of range"
fi

secs=$((nanos / 1000000000))
now=$(date +%s)
left=$((secs - now))
[ "$left" -gt 0 ] || die "the request has expired; nothing signed"
[ "$left" -le "$MAX_LIFETIME_S" ] || die "the request expires more than 15 minutes from now; nothing signed"
when=$(date -u -r "$secs" '+%Y-%m-%d %H:%M:%S UTC' 2>/dev/null ||
  date -u -d "@$secs" '+%Y-%m-%d %H:%M:%S UTC')

# The bytes as spaced hex and as escaped text.
spaced=""
escaped=""
i=0
while [ "$i" -lt "${#hex}" ]; do
  pair=${hex:$i:2}
  v=$((16#$pair))
  spaced="$spaced$pair "
  case "$v" in
    9) escaped="$escaped\\t" ;;
    10) escaped="$escaped\\n" ;;
    13) escaped="$escaped\\r" ;;
    92) escaped="$escaped\\\\" ;;
    *)
      if [ "$v" -ge 32 ] && [ "$v" -le 126 ]; then
        escaped="$escaped$(printf '%b' "\\0$(printf '%03o' "$v")")"
      else
        escaped="$escaped\\x$pair"
      fi
      ;;
  esac
  i=$((i + 2))
done

digest=$(printf '%s' "$content" | "$SHASUM" -a 256 | cut -d' ' -f1)
[[ $digest =~ ^[0-9a-f]{64}$ ]] || die "could not compute the digest"

cat <<SHOW

  Sawbones bench: approve ONE serial message

  Port        $port
  Device      $device
  Energy      none (the owner declared this port free of energy)
  Settings    $settings
  Bytes       $count
  Hex         ${spaced% }
  As text     $escaped
  Purpose     $purpose
  Expires     $when (in $((left / 60)) min $((left % 60)) s)
  Bench node  $node
  Digest      $digest

SHOW

if [ "$SHOW_ONLY" -eq 1 ]; then
  printf 'digest=%s\n' "$digest"
  exit 0
fi

[ -x "$KEYGEN" ] || die "$KEYGEN is missing"
[ -e "$PROVIDER" ] || die "$PROVIDER is missing (needs the macOS Secure Enclave provider)"
[ -f "$KEY" ] || die "the key stub is not a file"
OUT="$REQ.approval"
if [ -e "$OUT" ] || [ -L "$OUT" ]; then
  die "$OUT already exists; nothing signed"
fi

# The answer comes from your terminal, never from standard input, so a
# program cannot pipe a yes.
exec 3<>/dev/tty || die "approving needs your terminal (/dev/tty)"
[ -t 3 ] || die "approving needs your terminal"
printf 'Type the port name (%s) to sign with Touch ID, anything else cancels: ' "$port" >&3
answer=""
IFS= read -r answer <&3 || true
exec 3>&-
[ "$answer" = "$port" ] || die "cancelled; nothing signed"

statement="$APPROVE_TAG sha256=$digest"
sig=$(printf '%s\n' "$statement" |
  SSH_SK_PROVIDER="$PROVIDER" "$KEYGEN" -w "$PROVIDER" -Y sign -n "$NAMESPACE" -f "$KEY" -) ||
  die "signing failed; nothing written"

tmp=$(mktemp "${TMPDIR:-/tmp}/saw-approve.XXXXXX") || die "mktemp failed"
trap 'rm -f "$tmp"' EXIT
printf '%s\n' "$sig" >"$tmp"
printf '%s\n' "$statement" | "$KEYGEN" -Y check-novalidate -n "$NAMESPACE" -s "$tmp" >/dev/null 2>&1 ||
  die "the new signature does not check out; nothing written"

set -o noclobber
{
  printf '%s\n' "$APPROVAL_TAG" "digest=$digest"
  printf '%s\n' "$sig"
} >"$OUT" || die "could not write $OUT"
printf 'Approved. Wrote %s\n' "$OUT"
