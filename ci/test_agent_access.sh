#!/usr/bin/env bash
# test_agent_access.sh: self-tests for the "three doors" access kit (#328),
# deploy/brain/access/ and deploy/approve/saw-grant-root.sh. No root, no
# systemd, no network: the root-run scripts are copied with ONLY their
# BEGIN-CONSTANTS block rewritten (paths into a scratch tree, the "root" uid
# set to the current user) and run against logging fakes for systemctl,
# systemd-run, visudo, logger, id, pkill, pgrep, getcap, findmnt, date and a
# wrapper around the REAL ssh-keygen (so signatures are really made and really
# verified). What this cannot show (the real sudo, sshd, the kernel device
# filter, systemd ordering) is checked on a GitHub runner by
# ci/agent_access_checks.sh.
#
# Usage: ci/test_agent_access.sh [REPO_ROOT]
# One line per check ("ok" or "FAIL"), then a markdown table; exit 1 on any FAIL.

# The bash -c bodies below are single-quoted on purpose: they expand in the child.
# shellcheck disable=SC2016
set -euo pipefail
umask 022 # the checks must not depend on the caller's umask (scratch files are made group-writable by 0002)

ROOT=$(cd "${1:-$(dirname "$0")/..}" && pwd -P)
KIT="$ROOT/deploy/brain/access"
GRANT="$ROOT/deploy/approve/saw-grant-root.sh"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/sawbones-access-test.XXXXXX")
trap 'rm -rf "$WORK"' EXIT

PASSED=0
FAILED=0
declare -a SECTIONS=()
declare -A SPASS=() SFAIL=()
SECTION=''
section() {
    SECTION=$1
    SECTIONS+=("$1")
    SPASS[$1]=0
    SFAIL[$1]=0
    printf '\n== %s\n' "$1"
}
ok() {
    PASSED=$((PASSED + 1))
    SPASS[$SECTION]=$((SPASS[$SECTION] + 1))
    printf 'ok    %s\n' "$1"
}
FAILURES=()
bad() { # bad NAME [DETAIL]
    FAILED=$((FAILED + 1))
    SFAIL[$SECTION]=$((SFAIL[$SECTION] + 1))
    printf 'FAIL  %s\n' "$1"
    FAILURES+=("[$SECTION] $1${2:+ :: $2}")
}
check() { # check NAME COMMAND...  (a failing check keeps the command's exit status and first output lines for the final list)
    local name=$1 rc=0 out
    shift
    "$@" >"$WORK/check.out" 2>&1 || rc=$?
    out=$(head -c 2000 "$WORK/check.out")
    if [ "$rc" -eq 0 ]; then
        ok "$name"
    else
        bad "$name" "exit $rc; command: ${*:1:4}; output: $(printf '%s' "$out" | head -n 4 | tr '\n' ' ' | cut -c1-300)"
    fi
}

MYUID=$(id -u)
FAKE="$WORK/root"
CTLDIR="$WORK/ctl" # switches the fakes read
LOG="$WORK/log"
mkdir -p "$CTLDIR"

# ---- the scratch "root" and the fakes ---------------------------------------

link_real() { # link_real DIR NAME...
    local d=$1 n p
    shift
    for n in "$@"; do
        p=$(command -v "$n") || { echo "test setup: no $n on this machine" >&2; exit 2; }
        ln -sf "$p" "$d/$n"
    done
}

make_fakes() {
    local b="$FAKE/usr/bin" s="$FAKE/usr/sbin"
    link_real "$b" stat mv rm mkdir mktemp chmod od head wc tr cut sort comm find sha256sum sync flock sleep readlink install cmp grep rmdir
    cat >"$b/systemctl" <<'EOF'
#!/bin/bash
echo "systemctl $*" >>"$FAKE_LOG"
echo "ENV SYSTEMD_PAGER=[${SYSTEMD_PAGER-unset}] PAGER=[${PAGER-unset}] SYSTEMD_LESS=[${SYSTEMD_LESS-unset}]" >>"$FAKE_LOG"
case "$*" in
"show -p ControlGroup --value user-4242.slice") echo /user.slice/user-4242.slice; exit 0 ;;
"stop saw-maint-close.timer"*) [ ! -f "$FAKE_CTL/timer-stop.fail" ] || exit 1 ;;
esac
case "$*" in *" status "*) echo "fake status output" ;; esac
exit 0
EOF
    cat >"$b/journalctl" <<'EOF'
#!/bin/bash
echo "journalctl $*" >>"$FAKE_LOG"
echo "ENV SYSTEMD_PAGER=[${SYSTEMD_PAGER-unset}] PAGER=[${PAGER-unset}]" >>"$FAKE_LOG"
echo "fake journal"
EOF
    cat >"$b/systemd-run" <<'EOF'
#!/bin/bash
echo "systemd-run $*" >>"$FAKE_LOG"
[ ! -f "$FAKE_CTL/systemd-run.fail" ] || exit 1
exit 0
EOF
    cat >"$s/visudo" <<'EOF'
#!/bin/bash
echo "visudo $*" >>"$FAKE_LOG"
[ "$1" = -cf ] && grep -v '^#' "$2" | sed 's/^/visudo-content: /' >>"$FAKE_LOG"
[ ! -f "$FAKE_CTL/visudo.fail" ] || exit 1
exit 0
EOF
    cat >"$b/logger" <<'EOF'
#!/bin/bash
echo "JOURNAL ${*: -1}" >>"$FAKE_LOG"
EOF
    cat >"$b/id" <<'EOF'
#!/bin/bash
if [ "$1 $2" = "-u sawagent" ]; then echo 4242; exit 0; fi
exec /usr/bin/id "$@"
EOF
    cat >"$b/pkill" <<'EOF'
#!/bin/bash
echo "pkill $*" >>"$FAKE_LOG"
exit 0
EOF
    cat >"$b/pgrep" <<'EOF'
#!/bin/bash
echo "pgrep $*" >>"$FAKE_LOG"
# pgrep.alive holds the pid of a live process that "cannot be killed" (the fakes never kill it)
if [ -f "$FAKE_CTL/pgrep.alive" ]; then cat "$FAKE_CTL/pgrep.alive"; exit 0; fi
exit 1
EOF
    cat >"$s/getcap" <<'EOF'
#!/bin/bash
[ ! -f "$FAKE_CTL/caps" ] || cat "$FAKE_CTL/caps"
exit 0
EOF
    cat >"$b/findmnt" <<EOF
#!/bin/bash
echo "$FAKE"
EOF
    cat >"$b/date" <<'EOF'
#!/bin/bash
if [ "$1" = "+%s" ] && [ -f "$FAKE_CTL/now" ]; then cat "$FAKE_CTL/now"; exit 0; fi
exec /usr/bin/date "$@"
EOF
    cat >"$b/ssh-keygen" <<'EOF'
#!/bin/bash
echo "ssh-keygen $*" >>"$FAKE_LOG"
d="$FAKE_ROOT/var/lib/sawbones-maint"
echo "STATE-AT-VERIFY used=$(ls "$d"/used-* 2>/dev/null | wc -l) request=$(ls "$d"/request-* 2>/dev/null | wc -l) flag=$([ -e "$FAKE_ROOT/run/sawbones/maintenance" ] && echo 1 || echo 0) dropin=$(ls "$FAKE_ROOT"/etc/sudoers.d/zz-* 2>/dev/null | wc -l)" >>"$FAKE_LOG"
exec /usr/bin/ssh-keygen "$@"
EOF
    chmod +x "$b"/systemctl "$b"/journalctl "$b"/systemd-run "$s"/visudo "$b"/logger "$b"/id "$b"/pkill "$b"/pgrep "$s"/getcap "$b"/findmnt "$b"/date "$b"/ssh-keygen
}

# reset_state: a bench with no window, no requests, no log.
reset_state() {
    rm -rf "$FAKE"
    mkdir -p "$FAKE"/{usr/bin,usr/sbin,usr/local/bin,usr/local/sbin,etc/sudoers.d,etc/sawbones,etc/ssh,etc/systemd/system,etc/udev/rules.d,etc/cron.d,var/lib,run,proc/sys/kernel/random,sys/fs/cgroup/user.slice/user-4242.slice,dev,home/someone/.ssh,root/.ssh}
    find "$FAKE" -type d -exec chmod 0755 {} +
    ln -s /dev/urandom "$FAKE/dev/urandom"
    printf 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee\n' >"$FAKE/proc/sys/kernel/random/boot_id"
    printf '0123456789abcdef0123456789abcdef\n' >"$FAKE/etc/machine-id"
    printf 'root:x:0:0:root:%s/root:/bin/bash\nsomeone:x:1000:1000::%s/home/someone:/bin/bash\n' "$FAKE" "$FAKE" >"$FAKE/etc/passwd"
    printf 'root:x:0:\n' >"$FAKE/etc/group"
    printf 'root:!:19000::::::\n' >"$FAKE/etc/shadow"
    printf 'root ALL=(ALL:ALL) ALL\n' >"$FAKE/etc/sudoers"
    printf 'ssh-ed25519 AAAAFAKE someone@x\n' >"$FAKE/home/someone/.ssh/authorized_keys"
    printf 'cdc_acm 1 0 - Live 0x0\nusbcore 2 1 - Live 0x0\n' >"$FAKE/proc/modules"
    printf 'fake saw-bench binary\n' >"$FAKE/usr/local/bin/saw-bench"
    chmod 0755 "$FAKE/usr/local/bin/saw-bench"
    printf '#!/bin/sh\n' >"$FAKE/usr/local/sbin/saw-ctl"
    chmod 0755 "$FAKE/usr/local/sbin/saw-ctl"
    make_fakes
    printf 'sawbones-owner namespaces="sawbones-maintenance" %s\n' "$(cut -d' ' -f1,2 "$WORK/owner.pub")" >"$FAKE/etc/sawbones/maint_allowed_signers"
    chmod 0644 "$FAKE/etc/sawbones/maint_allowed_signers"
    rm -f "$CTLDIR"/*
    : >"$LOG"
}

# xform SRC DST: copy with only the constants block rewritten.
xform() {
    sed -e "s#^readonly REQUIRE_EUID=0#readonly REQUIRE_EUID=$MYUID#" \
        -e "s#^readonly ROOT_UID=0#readonly ROOT_UID=$MYUID#" \
        -e "s#^readonly TRUST_ANCHOR=\"\"#readonly TRUST_ANCHOR=\"$FAKE\"#" \
        -e "s#^readonly \\([A-Za-z_]*\\)=/#readonly \\1=$FAKE/#" \
        -e "s#^    \"/#    \"$FAKE/#" "$1" >"$2"
    chmod 0755 "$2"
}

export FAKE_LOG="$LOG" FAKE_CTL="$CTLDIR" FAKE_ROOT="$FAKE"

# ---- keys -------------------------------------------------------------------

ssh-keygen -q -t ed25519 -N '' -C 'synthetic owner' -f "$WORK/owner"
ssh-keygen -q -t ed25519 -N '' -C 'synthetic other' -f "$WORK/other"

CTL="$WORK/saw-ctl.test"
xform "$KIT/saw-ctl" "$CTL"
reset_state

# run_ctl [-i FILE] ARGS...: sets OUT and RC; standard input is FILE or empty.
run_ctl() {
    local in=/dev/null
    if [ "${1:-}" = -i ]; then in=$2; shift 2; fi
    RC=0
    OUT=$("$CTL" "$@" 2>&1 <"$in") || RC=$?
}
logged() { grep -qE -- "$1" "$LOG"; }
log_lacks() { ! grep -qE -- "$1" "$LOG"; }
no_grant_commands() { ! grep -qE '^(visudo|systemd-run)' "$LOG"; }
no_window() { [ ! -e "$FAKE/etc/sudoers.d/zz-sawbones-maint-window" ] && [ ! -e "$FAKE/run/sawbones/maintenance" ]; }
window_is_open() { [ -f "$FAKE/etc/sudoers.d/zz-sawbones-maint-window" ] && [ -f "$FAKE/run/sawbones/maintenance" ]; }

# is_dead PID: gone, or a zombie (a killed child of this test is a zombie until reaped).
is_dead() {
    local st
    st=$(sed 's/.*) //;s/ .*//' "/proc/$1/stat" 2>/dev/null || true)
    [ -z "$st" ] || [ "$st" = Z ]
}
is_alive() { ! is_dead "$1"; }
# new_request MINUTES: sets ID and REQ (the canonical text file).
new_request() {
    run_ctl maint-request "$1"
    ID=$OUT
    REQ="$WORK/req-$ID.txt"
    "$CTL" maint-show "$ID" >"$REQ"
}
# sign FILE KEY NAMESPACE: writes FILE.sig
sign() {
    rm -f "$1.sig"
    ssh-keygen -q -Y sign -n "$3" -f "$2" "$1" >/dev/null 2>&1
}

# ---- 0. the harness changes only the constants --------------------------------

section "the test copies differ from the scripts only inside BEGIN-CONSTANTS"
for f in saw-ctl setup-agent-access.sh; do
    xform "$KIT/$f" "$WORK/x.$f"
    b=$(grep -n '^# BEGIN-CONSTANTS' "$KIT/$f" | cut -d: -f1)
    e=$(grep -n '^# END-CONSTANTS' "$KIT/$f" | cut -d: -f1)
    outside=$({ diff "$KIT/$f" "$WORK/x.$f" || true; } | grep -E '^[0-9]' | tr ',cd' '  ' | awk -v b="$b" -v e="$e" '{ if ($1 <= b || $1 >= e) print }' | wc -l)
    check "$f: no line outside the constants block is rewritten" test "$outside" -eq 0
    check "$f: the block has constants to rewrite (control)" test "$({ diff "$KIT/$f" "$WORK/x.$f" || true; } | grep -c '^>')" -gt 10
done
check "saw-ctl and setup read no test or override variable (no FAKE_, no SAW_ default expansion)" bash -c '! grep -nE "FAKE|\\$\\{SAW_[A-Z_]*:?[-=]" "$1" "$2"' _ "$KIT/saw-ctl" "$KIT/setup-agent-access.sh"
check "saw-access.env agrees with saw-ctl and setup (every path)" bash -c '
    set -e
    . "$1/saw-access.env"
    for pair in "SAW_AGENT_USER:AGENT_USER" "SAW_FLAG:FLAG_FILE" "SAW_WINDOW_SUDOERS:WINDOW_DROPIN" "SAW_ALLOWED_SIGNERS:ALLOWED_SIGNERS" \
        "SAW_ACCEPTED_BUILD:ACCEPTED_FILE" "SAW_MAINT_DIR:MAINT_DIR" "SAW_NAMESPACE:NAMESPACE" "SAW_SIGNER_IDENTITY:SIGNER_IDENTITY" \
        "SAW_RESIGN_MARKER:RESIGN_MARKER" "SAW_TRIPWIRE_CHANGES:CHANGES_FILE" "SAW_CTL:SAW_CTL_PATH" "SAW_BENCH_BIN:SAW_BENCH_BIN" \
        "SAW_REQUEST_VALID_SECONDS:VALID_SECONDS" "SAW_CLOSE_TIMER:CLOSE_TIMER" "SAW_CLOSE_SERVICE:CLOSE_SERVICE" "SAW_SERVICE:SERVICE_UNIT"; do
        a=${pair%%:*}; b=${pair#*:}
        eval "va=\${$a}"
        grep -qE "^readonly $b=$va\$" "$1/saw-ctl" || { echo "saw-ctl: $b != $va" >&2; exit 1; }
    done
    for pair in "SAW_AGENT_USER:AGENT_USER" "SAW_AGENT_HOME:AGENT_HOME" "SAW_CTL:SAW_CTL_DEST" "SAW_AGENT_SUDOERS:SUDOERS_DEST" "SAW_SSHD_SNIPPET:SSHD_SNIPPET" \
        "SAW_AUTHKEYS:AUTHKEYS" "SAW_AUTHKEYS_DIR:AUTHKEYS_DIR" "SAW_CRON_DENY:CRON_DENY" "SAW_AT_DENY:AT_DENY" "SAW_POLKIT_RULE:POLKIT_RULE" \
        "SAW_BOOT_UNIT_FILE:BOOT_UNIT_DEST" "SAW_BOOT_UNIT:BOOT_UNIT_NAME" "SAW_INSTALL_RECORD:RECORD" "SAW_MAINT_DIR:MAINT_DIR" "SAW_SLICE_DROPIN_NAME:SLICE_DROPIN_NAME"; do
        a=${pair%%:*}; b=${pair#*:}
        eval "va=\${$a}"
        grep -qE "^readonly $b=$va\$" "$1/setup-agent-access.sh" || { echo "setup: $b != $va" >&2; exit 1; }
    done' _ "$KIT"

# ---- 1. the argument grammar ------------------------------------------------

section "saw-ctl: argument grammar (each hostile input refused with the fixed message, nothing run)"
LONG=$(printf 'a%.0s' $(seq 1 10000))
HEX64=$(printf 'a%.0s' $(seq 1 64))
declare -a HOSTILE_NUM=(
    '' ' ' '-1' '0' '00' '05' '+5' '5.0' '1e2' '0x10' ' 5' '5 ' '5;id' '5 id' '5&&id' '5|id' '$(id)' '`id`' '${IFS}' '5'$'\n' '5'$'\n''6' $'\n5'
    '../5' '/5' '-n' '--help' '--' '-- 5' '501' '5000' '99999999999999999999' "$LONG" $'\xd9\xa3' $'\xef\xbc\x91\xef\xbc\x92' "'5'" '"5"' '5#' '*' '?' '[5]' '{5,6}' '~'
)
declare -a HOSTILE_ID=(
    '' "${HEX64:0:63}" "${HEX64}a" "${HEX64^^}" "A${HEX64:1}" "${HEX64:0:63}g" "${HEX64:0:62}/a" '../../etc/passwd' "../${HEX64:0:61}" "-${HEX64:1}"
    "${HEX64:0:32}"$'\n'"${HEX64:0:31}" "${HEX64}"$'\n' "$HEX64 x" "$HEX64;id" '$(id)' "$LONG" "${HEX64:0:62}"$'\xc3\xa9' "${HEX64:0:30}.${HEX64:0:33}" '-h' '--' "'${HEX64}'"
)
refused() { # refused ARGS...: usage error (exit 2, fixed message) and nothing run or written
    : >"$LOG"
    rm -rf "$FAKE/var/lib/sawbones-maint"
    run_ctl "$@"
    [ "$RC" -eq 2 ] && [[ $OUT == "saw-ctl: usage: "* ]] && [ ! -s "$LOG" ] && [ ! -e "$FAKE/var/lib/sawbones-maint" ]
}
for a in "${HOSTILE_NUM[@]}"; do
    check "logs refuses $(printf '%q' "${a:0:24}")" refused logs "$a"
    check "maint-request refuses $(printf '%q' "${a:0:24}")" refused maint-request "$a"
done
for a in "${HOSTILE_ID[@]}"; do
    check "maint-show refuses $(printf '%q' "${a:0:24}")" refused maint-show "$a"
    check "maint-open refuses $(printf '%q' "${a:0:24}")" refused maint-open "$a"
done
for sub in status restart maint-close maint-status maint-close-forced; do
    check "$sub refuses an extra argument" refused "$sub" x
    check "$sub refuses an option" refused "$sub" -h
    check "$sub refuses an empty argument" refused "$sub" ''
done
check "logs refuses two arguments" refused logs 5 6
check "maint-request refuses no argument" refused maint-request
check "maint-request refuses two arguments" refused maint-request 5 6
check "maint-show refuses no argument" refused maint-show
check "maint-open refuses two arguments" refused maint-open "$HEX64" x
for s in '' STATUS 'status;id' status' ' ' status' '-h' '--help' help install install-build ../status /bin/sh 'logs 5' $'status\n' '$(id)'; do
    check "unknown subcommand $(printf '%q' "$s") refused" refused "$s"
done
check "no arguments at all refused" refused

reset_state
run_ctl status
check "control: status runs the fixed command" logged '^systemctl --no-pager --plain --full -n 20 status saw-bench.service$'
check "control: status output is passed on" test "$RC" -eq 0 -a "$OUT" = "fake status output"
check "status: pager variables are set (no pager can start)" logged 'ENV SYSTEMD_PAGER=\[\] PAGER=\[cat\] SYSTEMD_LESS=\[\]'
: >"$LOG"
PAGER=evil SYSTEMD_PAGER=evil SYSTEMD_LESS=evil run_ctl status
check "status: a hostile PAGER in the caller's environment is overridden" logged 'ENV SYSTEMD_PAGER=\[\] PAGER=\[cat\] SYSTEMD_LESS=\[\]'
: >"$LOG"
run_ctl logs
check "control: logs defaults to 100 lines of the bench unit only" logged '^journalctl --no-pager -u saw-bench.service -n 100 -o short-iso$'
: >"$LOG"
run_ctl logs 500
check "control: logs 500 is accepted" logged '^journalctl --no-pager -u saw-bench.service -n 500 -o short-iso$'
: >"$LOG"
run_ctl logs 1
check "control: logs 1 is accepted" logged '^journalctl --no-pager -u saw-bench.service -n 1 -o short-iso$'
check "logs: no pager variable leaks (journalctl)" logged 'ENV SYSTEMD_PAGER=\[\] PAGER=\[cat\]'
: >"$LOG"
run_ctl restart
check "control: restart restarts the bench unit and nothing else" test "$(grep -c '^systemctl' "$LOG")" -eq 1 && logged '^systemctl restart saw-bench.service$'
echo 'echo BASH_ENV-RAN >>"$FAKE_CTL/bashenv"' >"$WORK/evil.sh"
BASH_ENV="$WORK/evil.sh" "$CTL" status >/dev/null 2>&1 || true
check "saw-ctl does not read BASH_ENV (bash -p)" test ! -e "$CTLDIR/bashenv"
BASH_ENV="$WORK/evil.sh" bash -c : || true
check "control: a plain bash would have read BASH_ENV" test -e "$CTLDIR/bashenv"
rm -f "$CTLDIR/bashenv"

# ---- 2. the request ---------------------------------------------------------

section "maint-request and maint-show"
reset_state
run_ctl maint-request 7
ID=$OUT
check "maint-request prints a 64-hex id" bash -c '[[ $1 =~ ^[0-9a-f]{64}$ ]]' _ "$ID"
RF="$FAKE/var/lib/sawbones-maint/request-$ID"
check "the request file is root-owned, mode 0400, a regular file" bash -c '[ -f "$1" ] && [ ! -L "$1" ] && [ "$(stat -c "%a %u" "$1")" = "400 $2" ]' _ "$RF" "$MYUID"
check "the maintenance directory is mode 0700" test "$(stat -c %a "$FAKE/var/lib/sawbones-maint")" = 700
run_ctl maint-show "$ID"
check "maint-show prints exactly the stored bytes" cmp -s "$RF" <(printf '%s' "$OUT"$'\n')
TXT=$(
    cat "$RF"
    printf x
)
TXT=${TXT%x}
check "the request has eight lines" test "$(printf '%s' "$TXT" | wc -l)" -eq 8
check "line 1 names the purpose and the format version" test "$(sed -n 1p "$RF")" = "sawbones-maintenance/request/v1"
check "the minutes are the ones asked for" test "$(sed -n 4p "$RF")" = "minutes=7"
check "the id line is the nonce" test "$(sed -n 3p "$RF")" = "id=$ID"
check "the boot line is this boot's id" test "$(sed -n 6p "$RF")" = "boot=aaaaaaaabbbbccccddddeeeeeeeeeeee"
check "it says validity is 120 seconds" test "$(sed -n 7p "$RF")" = "valid_seconds=120"
check "the last line says approving gives full root for 7 minutes" test "$(sed -n 8p "$RF")" = "approving=Approving this request gives the agent full root on this brain for 7 minutes."
check "the node line (no node-id file) is the first 32 hex of the machine id's SHA-256" test "$(sed -n 2p "$RF")" = "node=$(sha256sum <"$FAKE/etc/machine-id" | cut -c1-32)"
check "the node line never shows the machine id itself" bash -c '! grep -q 0123456789abcdef0123456789abcdef "$1"' _ "$RF"
mkdir -p "$FAKE/var/lib/sawbones"
printf '\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x10' >"$FAKE/var/lib/sawbones/node-id"
OLDID=$ID
new_request 3
check "the node line comes from the bench's node-id file when it is readable" test "$(sed -n 2p "$REQ")" = "node=0102030405060708090a0b0c0d0e0f10"
ID2=$ID
check "a new request replaces the old one (the old file is gone)" test ! -e "$RF"
run_ctl maint-show "$OLDID"
check "the replaced request cannot be shown" test "$RC" -ne 0
check "two requests have different ids (control: the random source works)" test "$ID" != "$OLDID"
run_ctl maint-show "$(printf 'b%.0s' $(seq 1 64))"
check "maint-show of an id that does not exist is refused" test "$RC" -ne 0
chmod 0666 "$FAKE/var/lib/sawbones-maint/request-$ID2"
run_ctl maint-show "$ID2"
check "a request file that is writable by others is refused" test "$RC" -ne 0
chmod 0400 "$FAKE/var/lib/sawbones-maint/request-$ID2"
run_ctl maint-show "$ID2"
check "control: restored to 0400 it shows again" test "$RC" -eq 0
printf 'aaaaaaaa-0000-0000-0000-000000000000\n' >"$FAKE/proc/sys/kernel/random/boot_id"
run_ctl maint-show "$ID2"
check "a request from another boot cannot be shown" test "$RC" -ne 0
printf 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee\n' >"$FAKE/proc/sys/kernel/random/boot_id"
mv "$FAKE/var/lib/sawbones-maint/request-$ID2" "$WORK/moved"
ln -s "$WORK/moved" "$FAKE/var/lib/sawbones-maint/request-$ID2"
run_ctl maint-show "$ID2"
check "a request that is a symbolic link is refused" test "$RC" -ne 0
rm -f "$FAKE/var/lib/sawbones-maint/request-$ID2"
mv "$FAKE/var/lib/sawbones-maint" "$WORK/mdir"
ln -s "$WORK/mdir" "$FAKE/var/lib/sawbones-maint"
run_ctl maint-request 5
check "a maintenance directory that is a symbolic link is refused" test "$RC" -ne 0
rm -f "$FAKE/var/lib/sawbones-maint"
mv "$WORK/mdir" "$FAKE/var/lib/sawbones-maint"
chmod 0755 "$FAKE/var/lib/sawbones-maint"
run_ctl maint-request 5
check "a maintenance directory that is not mode 0700 is refused" test "$RC" -ne 0
chmod 0700 "$FAKE/var/lib/sawbones-maint"
run_ctl maint-request 5
check "control: mode 0700 again, a request is made" test "$RC" -eq 0

# expiry: back-date the stored creation time, as root, in the stored file
new_request 5
now=$(date +%s)
old=$((now - 121))
sed -i "s/^created_unix=.*/created_unix=$old/" "$FAKE/var/lib/sawbones-maint/request-$ID"
run_ctl maint-show "$ID"
check "a request 121 seconds old is expired" test "$RC" -ne 0
sed -i "s/^created_unix=.*/created_unix=$((now - 100))/" "$FAKE/var/lib/sawbones-maint/request-$ID"
run_ctl maint-show "$ID"
check "control: 100 seconds old is still valid" test "$RC" -eq 0
sed -i "s/^created_unix=.*/created_unix=$((now + 400))/" "$FAKE/var/lib/sawbones-maint/request-$ID"
run_ctl maint-show "$ID"
check "a request dated in the future is refused" test "$RC" -ne 0
sed -i "s/^created_unix=.*/created_unix=$((now - 5))/;s/^minutes=.*/minutes=61/" "$FAKE/var/lib/sawbones-maint/request-$ID"
run_ctl maint-show "$ID"
check "a stored request with 61 minutes is refused" test "$RC" -ne 0
chmod u+w "$FAKE/var/lib/sawbones-maint/request-$ID"
printf 'extra=1\n' >>"$FAKE/var/lib/sawbones-maint/request-$ID"
run_ctl maint-show "$ID"
check "a stored request with a ninth line is refused" test "$RC" -ne 0

# ---- 3. maint-open: the order of checks -------------------------------------

section "maint-open: the order of checks, with logging fakes"
reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
check "a good signature opens the window (exit 0)" test "$RC" -eq 0
check "the root rule exists" test -f "$FAKE/etc/sudoers.d/zz-sawbones-maint-window"
check "the root rule is for sawagent only, and is mode 0440" bash -c 'grep -qxF "sawagent ALL=(ALL:ALL) NOPASSWD: ALL" "$1" && [ "$(stat -c %a "$1")" = 440 ]' _ "$FAKE/etc/sudoers.d/zz-sawbones-maint-window"
check "the flag exists and holds the closing time and the request" bash -c 'grep -qE "^closes_unix=[0-9]{10}$" "$1" && grep -qxF "request=$2" "$1"' _ "$FAKE/run/sawbones/maintenance" "$ID"
check "the flag is mode 0644" test "$(stat -c %a "$FAKE/run/sawbones/maintenance")" = 644
check "at the moment ssh-keygen verified, the request was already marked used" logged '^STATE-AT-VERIFY used=1 request=0 flag=0 dropin=0$'
check "ssh-keygen verified with the fixed identity and the maintenance namespace" logged '^ssh-keygen -Y verify -f .*/maint_allowed_signers -I sawbones-owner -n sawbones-maintenance -s '
check "the order is: verify, then the timer, then the sudoers check" bash -c '
    v=$(grep -n "^ssh-keygen -Y verify" "$1" | cut -d: -f1); t=$(grep -n "^systemd-run" "$1" | cut -d: -f1); s=$(grep -n "^visudo -cf" "$1" | cut -d: -f1)
    [ -n "$v" ] && [ -n "$t" ] && [ -n "$s" ] && [ "$v" -lt "$t" ] && [ "$t" -lt "$s" ]' _ "$LOG"
check "the timer is scheduled for the window with one-second accuracy" logged '^systemd-run --quiet --unit=saw-maint-close --on-active=[0-9]+s --timer-property=AccuracySec=1s .* maint-close-forced$'
check "the sudoers rule was validated with visudo -cf before it was moved" logged '^visudo -cf .*/etc/sudoers.d/\.saw-window\.'
check "no temporary file is left in the sudoers directory" bash -c '[ -z "$(ls -A "$1" | grep -E "^\\.saw")" ]' _ "$FAKE/etc/sudoers.d"
check "one line went to the journal naming the window" logged '^JOURNAL maint-open: ROOT WINDOW OPEN for 5 minutes'
check "the request is marked used, not deleted" test -f "$FAKE/var/lib/sawbones-maint/used-$ID"
check "the tripwire manifest was taken before the grant" test -s "$FAKE/var/lib/sawbones-maint/manifest-before"

# refusals: each on a fresh request; a refusal issues no grant command
refusal_case() { # NAME   (expects: RC nonzero, no grant command, no window)
    local name=$1
    check "$name: refused" test "$RC" -ne 0
    check "$name: no timer and no sudoers check was issued" no_grant_commands
    check "$name: no root rule and no flag exist" no_window
}
reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-serial-send
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
refusal_case "a signature for another namespace (sawbones-serial-send)"
check "the failed attempt burned the request (marked used before verifying)" test -f "$FAKE/var/lib/sawbones-maint/used-$ID"
sign "$REQ" "$WORK/owner" sawbones-maintenance
run_ctl -i "$REQ.sig" maint-open "$ID"
check "control: the right signature on the burned request is still refused" test "$RC" -ne 0 -a ! -e "$FAKE/run/sawbones/maintenance"

reset_state
new_request 5
cp "$REQ" "$WORK/altered.txt"
sed -i 's/^minutes=5/minutes=60/;s/for 5 minutes/for 60 minutes/' "$WORK/altered.txt"
sign "$WORK/altered.txt" "$WORK/owner" sawbones-maintenance
: >"$LOG"
run_ctl -i "$WORK/altered.txt.sig" maint-open "$ID"
refusal_case "a signature over altered text (minutes changed)"

reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
run_ctl -i "$REQ.sig" maint-open "$ID"
check "control: the first use of the signature opens the window" test "$RC" -eq 0
bash -c 'rm -f "$1/etc/sudoers.d/zz-sawbones-maint-window" "$1/run/sawbones/maintenance"' _ "$FAKE"
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
refusal_case "the same signature used twice"
check "the second use is reported as already used" grep -q 'already used' <<<"$OUT"

reset_state
new_request 5
sign "$REQ" "$WORK/other" sawbones-maintenance
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
refusal_case "a key that is not in the allowed-signers file"

reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
sed -i "s/^created_unix=.*/created_unix=$(($(date +%s) - 150))/" "$FAKE/var/lib/sawbones-maint/request-$ID" 2>/dev/null || sed -i "s/^created_unix=.*/created_unix=$(($(date +%s) - 150))/" "$FAKE/var/lib/sawbones-maint/request-$ID"
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
refusal_case "an expired request (creation time back-dated by root)"
check "an expired request is not marked used (it never got that far)" test ! -e "$FAKE/var/lib/sawbones-maint/used-$ID"

reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$(printf 'c%.0s' $(seq 1 64))"
refusal_case "a request id that does not exist"
check "an unknown id issued no ssh-keygen call either" log_lacks '^ssh-keygen'

reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
run_ctl -i "$REQ.sig" maint-open "$ID"
check "control: the first window opens" test "$RC" -eq 0
before=$(sha256sum "$FAKE/etc/sudoers.d/zz-sawbones-maint-window" "$FAKE/run/sawbones/maintenance" | sha256sum)
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
check "a second maint-open while a window is open: refused" test "$RC" -ne 0
check "a second maint-open: no timer and no sudoers check" no_grant_commands
check "a second maint-open: the open window is untouched" test "$(sha256sum "$FAKE/etc/sudoers.d/zz-sawbones-maint-window" "$FAKE/run/sawbones/maintenance" | sha256sum)" = "$before"
check "a second maint-open: the new request was not burned" test ! -e "$FAKE/var/lib/sawbones-maint/used-$ID"

reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
printf 'aaaaaaaa-0000-0000-0000-000000000000\n' >"$FAKE/proc/sys/kernel/random/boot_id"
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
refusal_case "a request made in another boot"

reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
chmod 0666 "$FAKE/etc/sawbones/maint_allowed_signers"
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
refusal_case "an allowed-signers file writable by others"
check "...and the request was not burned" test ! -e "$FAKE/var/lib/sawbones-maint/used-$ID"
chmod 0644 "$FAKE/etc/sawbones/maint_allowed_signers"
mv "$FAKE/etc/sawbones/maint_allowed_signers" "$WORK/signers.real"
ln -s "$WORK/signers.real" "$FAKE/etc/sawbones/maint_allowed_signers"
run_ctl -i "$REQ.sig" maint-open "$ID"
refusal_case "an allowed-signers file that is a symbolic link"
rm -f "$FAKE/etc/sawbones/maint_allowed_signers"
run_ctl -i "$REQ.sig" maint-open "$ID"
refusal_case "no allowed-signers file at all"
mv "$WORK/signers.real" "$FAKE/etc/sawbones/maint_allowed_signers"
run_ctl -i "$REQ.sig" maint-open "$ID"
check "control: with the file back, the same request opens" test "$RC" -eq 0

reset_state
new_request 5
: >"$LOG"
for bad_sig in '' 'not a signature' "-----BEGIN SSH SIGNATURE-----"$'\n'"AAAA"$'\n'; do
    printf '%s' "$bad_sig" >"$WORK/bad.sig"
    run_ctl -i "$WORK/bad.sig" maint-open "$ID"
    check "garbage on stdin $(printf '%q' "${bad_sig:0:20}") is refused" test "$RC" -ne 0
done
head -c 5000 /dev/zero | tr '\0' 'A' >"$WORK/big.sig"
run_ctl -i "$WORK/big.sig" maint-open "$ID"
check "an oversized signature is refused" test "$RC" -ne 0
check "garbage did not burn the request" test ! -e "$FAKE/var/lib/sawbones-maint/used-$ID"
check "garbage issued no ssh-keygen, timer or sudoers command" test ! -s "$LOG" -o "$(grep -cE '^(ssh-keygen|visudo|systemd-run)' "$LOG")" -eq 0
sign "$REQ" "$WORK/owner" sawbones-maintenance
run_ctl -i "$REQ.sig" maint-open "$ID"
check "control: the real signature on the same request still opens it" test "$RC" -eq 0

reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
touch "$CTLDIR/systemd-run.fail"
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
check "if the timer cannot be scheduled the open fails" test "$RC" -ne 0
check "...and nothing is left: no root rule, no flag, no manifest" bash -c '[ ! -e "$1/etc/sudoers.d/zz-sawbones-maint-window" ] && [ ! -e "$1/run/sawbones/maintenance" ] && [ ! -e "$1/var/lib/sawbones-maint/manifest-before" ]' _ "$FAKE"
check "...and the sudoers rule was never validated or moved in (the timer comes first)" log_lacks '^visudo'
reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
touch "$CTLDIR/visudo.fail"
run_ctl -i "$REQ.sig" maint-open "$ID"
check "if visudo refuses the rule the open fails" test "$RC" -ne 0
check "...and nothing is left: no root rule, no flag, no temporary file" bash -c '[ ! -e "$1/etc/sudoers.d/zz-sawbones-maint-window" ] && [ ! -e "$1/run/sawbones/maintenance" ] && [ -z "$(ls -A "$1/etc/sudoers.d" | grep "^\\.saw")" ]' _ "$FAKE"
check "...and the timer that was scheduled was stopped" bash -c 'grep -c "^systemctl stop saw-maint-close.timer" "$1" | grep -qv "^0$"' _ "$LOG"

# ---- 4. closing and the tripwire --------------------------------------------

section "maint-close, the re-sign marker, the processes, the tripwire"
open_window() { # open_window MINUTES: leaves a window open
    new_request "$1"
    sign "$REQ" "$WORK/owner" sawbones-maintenance
    run_ctl -i "$REQ.sig" maint-open "$ID"
    [ "$RC" -eq 0 ]
}
reset_state
sleep 300 &
VICTIM=$!
sleep 300 &
BYSTANDER=$!
echo "$VICTIM" >"$FAKE/sys/fs/cgroup/user.slice/user-4242.slice/cgroup.procs"
open_window 5
check "control: the window is open" window_is_open
# things a root session might leave behind
cp /bin/sh "$FAKE/usr/local/bin/sh-copy"
chmod 4755 "$FAKE/usr/local/bin/sh-copy"
printf 'intruder ALL=(ALL) NOPASSWD: ALL\n' >"$FAKE/etc/sudoers.d/zz-planted"
printf 'ssh-ed25519 AAAAEVIL attacker@x\n' >>"$FAKE/home/someone/.ssh/authorized_keys"
printf 'evilmod 1 0 - Live 0x0\n' >>"$FAKE/proc/modules"
printf 'x' >"$FAKE/usr/local/sbin/planted-tool"
: >"$LOG"
run_ctl maint-close
check "maint-close exits 0" test "$RC" -eq 0
check "the root rule is gone" test ! -e "$FAKE/etc/sudoers.d/zz-sawbones-maint-window"
check "the flag is gone" test ! -e "$FAKE/run/sawbones/maintenance"
sleep 0.2
check "a process in the agent's slice (a root shell started in the window) was ended" is_dead "$VICTIM"
check "control: a process outside the slice survived" is_alive "$BYSTANDER"
check "the timer was stopped" logged '^systemctl stop saw-maint-close.timer'
M="$FAKE/var/lib/sawbones-maint/needs-owner-signature"
check "the re-sign marker exists, root-owned, mode 0600" bash -c '[ -f "$1" ] && [ "$(stat -c "%a %u" "$1")" = "600 $2" ]' _ "$M" "$MYUID"
check "the marker says the configuration needs the owner's signature again" grep -qxF 'needs_owner_signature=configuration' "$M"
check "the marker holds the saw-bench hash at closing" grep -qxF "saw_bench_sha256=$(sha256sum <"$FAKE/usr/local/bin/saw-bench" | cut -d' ' -f1)" "$M"
check "with no accepted-build file it says so" grep -qxF 'last_accepted_sha256=no accepted build recorded' "$M"
check "the build match is unknown then" grep -qxF 'build_matches_accepted=unknown' "$M"
C="$FAKE/var/lib/sawbones-maint/changes"
check "the tripwire reports the planted set-user-id copy of a shell" grep -q '^+ setid.*sh-copy' "$C"
check "the tripwire reports the planted sudoers file" grep -q '^+ file.*etc/sudoers.d/zz-planted' "$C"
check "the tripwire reports the added authorized_keys line (hash changed)" grep -q 'home/someone/.ssh/authorized_keys' "$C"
check "the tripwire reports the new kernel module" grep -q '^+ module.evilmod' "$C"
check "the tripwire reports a new file in /usr/local/sbin" grep -q '^+ file.*usr/local/sbin/planted-tool' "$C"
check "the tripwire does NOT report the file it never changed (control)" bash -c '! grep -q "etc/machine-id\|etc/passwd" "$1"' _ "$C"
check "the marker counts the differences" grep -qE '^tripwire_differences=[5-9]$' "$M"
check "the journal got one close line with the count" logged '^JOURNAL maint-close: window closed .*tripwire differences: [5-9]'
run_ctl maint-status
check "maint-status shows the window closed and the difference count" bash -c 'grep -q "^window: closed" <<<"$1" && grep -qE "tripwire_differences=[5-9]" <<<"$1"' _ "$OUT"
check "the manifest taken at opening is removed after the close" test ! -e "$FAKE/var/lib/sawbones-maint/manifest-before"
kill "$BYSTANDER" 2>/dev/null || true

# a window with nothing changed: zero differences (the control for the tripwire)
reset_state
open_window 5
run_ctl maint-close
check "control: a window in which nothing changed reports 0 differences" grep -qxF 'tripwire_differences=0' "$FAKE/var/lib/sawbones-maint/needs-owner-signature"
check "control: and its changes file is empty" test ! -s "$FAKE/var/lib/sawbones-maint/changes"

# accepted build match
reset_state
printf '%s  saw-bench\n' "$(sha256sum <"$FAKE/usr/local/bin/saw-bench" | cut -d' ' -f1)" >"$FAKE/etc/sawbones/accepted_saw_bench.sha256"
open_window 5
run_ctl maint-close
check "with the accepted hash equal, the marker says yes and shows both hashes" bash -c 'grep -qx build_matches_accepted=yes "$1" && [ "$(grep -c "$2" "$1")" -eq 2 ]' _ "$FAKE/var/lib/sawbones-maint/needs-owner-signature" "$(sha256sum <"$FAKE/usr/local/bin/saw-bench" | cut -d' ' -f1)"
reset_state
printf '%s  saw-bench\n' "$(printf 'x' | sha256sum | cut -d' ' -f1)" >"$FAKE/etc/sawbones/accepted_saw_bench.sha256"
open_window 5
run_ctl maint-close
check "with another accepted hash, the marker says no" grep -qx build_matches_accepted=no "$FAKE/var/lib/sawbones-maint/needs-owner-signature"
reset_state
printf '%s  saw-bench\n' "$(sha256sum <"$FAKE/usr/local/bin/saw-bench" | cut -d' ' -f1)" >"$FAKE/etc/sawbones/accepted_saw_bench.sha256"
chmod 0666 "$FAKE/etc/sawbones/accepted_saw_bench.sha256"
open_window 5
run_ctl maint-close
check "an accepted-build file writable by others is not believed" grep -qx 'last_accepted_sha256=no accepted build recorded' "$FAKE/var/lib/sawbones-maint/needs-owner-signature"

# closing when nothing is open
reset_state
sleep 300 &
V2=$!
echo "$V2" >"$FAKE/sys/fs/cgroup/user.slice/user-4242.slice/cgroup.procs"
run_ctl maint-close
check "maint-close with no window open does nothing and says so" bash -c '[ "$1" -eq 0 ] && grep -q "no window is open" <<<"$2"' _ "$RC" "$OUT"
check "...and does not end the agent's processes (control for the kill)" is_alive "$V2"
check "...and writes no marker" test ! -e "$FAKE/var/lib/sawbones-maint/needs-owner-signature"
# the boot and timer path: forced, with a stale grant planted as root
mkdir -p "$FAKE/run/sawbones"
printf '# stale\nsawagent ALL=(ALL:ALL) NOPASSWD: ALL\n' >"$FAKE/etc/sudoers.d/zz-sawbones-maint-window"
printf 'closes_unix=1700000000\nrequest=%s\n' "$(printf 'd%.0s' $(seq 1 64))" >"$FAKE/run/sawbones/maintenance"
run_ctl maint-close-forced
check "maint-close-forced removes a stale grant and flag" no_window
sleep 0.2
check "maint-close-forced ends the agent's processes" is_dead "$V2"
check "maint-close-forced records that the owner's signature is needed" grep -qxF 'needs_owner_signature=configuration' "$FAKE/var/lib/sawbones-maint/needs-owner-signature"
check "a stale close with no opening manifest says the count is unknown" grep -qxF 'tripwire_differences=unknown' "$FAKE/var/lib/sawbones-maint/needs-owner-signature"
# a process that cannot be ended: the close still removes the grant, and fails loudly
reset_state
open_window 5
sleep 300 &
STUBBORN=$!
echo "$STUBBORN" >"$CTLDIR/pgrep.alive"
run_ctl maint-close
check "if processes survive, maint-close exits nonzero" test "$RC" -ne 0
check "...but the grant and the flag are already gone" no_window
check "...and the journal says processes survived" logged 'JOURNAL maint-close: .*survived'
rm -f "$CTLDIR/pgrep.alive"
kill "$STUBBORN" 2>/dev/null || true
# a grant that cannot be removed
reset_state
open_window 5
chmod 0555 "$FAKE/etc/sudoers.d"
if [ "$MYUID" -ne 0 ]; then
    run_ctl maint-close
    check "if the grant cannot be removed, maint-close fails and says so" bash -c '[ "$1" -ne 0 ] && grep -q "could not be removed" <<<"$2"' _ "$RC" "$OUT"
else
    printf 'ok    (running as root: a read-only directory cannot be simulated; skipped, not passed)\n'
fi
chmod 0755 "$FAKE/etc/sudoers.d"

# ---- 5. static files --------------------------------------------------------

section "the installed files"
SUDOERS="$KIT/sawbones-agent.sudoers"
visudo_check() { # a hosted runner user may have no sbin on PATH: look in the usual places, then try sudo
    local v=''
    for c in /usr/sbin/visudo /sbin/visudo /usr/local/sbin/visudo; do [ -x "$c" ] && { v=$c; break; }; done
    [ -n "$v" ] || v=$(command -v visudo) || { echo "no visudo found" >&2; return 1; }
    "$v" -cf "$1" || { [ "$MYUID" -ne 0 ] && sudo -n "$v" -cf "$1"; }
}
check "the sudoers file passes visudo -cf" visudo_check "$SUDOERS"
check "the sudoers file has no NOEXEC (it would break saw-ctl) and no SETENV" bash -c '! grep -vE "^#" "$1" | grep -qE "NOEXEC|SETENV"' _ "$SUDOERS"
check "the sudoers file says !setenv and env_reset" grep -q '^Defaults:sawagent env_reset, !setenv' "$SUDOERS"
check "the sudoers file lists no ALL command and no unanchored wildcard" bash -c '! grep -vE "^#|^Defaults" "$1" | grep -qE "NOPASSWD: ALL|\\*"' _ "$SUDOERS"
check "every argument regex in the sudoers file is anchored at both ends" bash -c '! grep -vE "^#|^Defaults" "$1" | grep -E "saw-ctl [\^]" | grep -vE "saw-ctl [\^][^ ]+ .*[$]$"' _ "$SUDOERS"
check "control: the sudoers file does contain anchored regex rules (4)" test "$(grep -cE 'saw-ctl [\^][^ ]+ .*[$]$' "$SUDOERS")" -eq 4
check "the sudoers file lists only the documented subcommands" bash -c '
    . "$2/saw-access.env"
    for s in $(grep -vE "^#|^Defaults" "$1" | sed -E "s#.*saw-ctl \\^?([a-z-]+).*#\\1#" | sort -u); do
        case " $SAW_CTL_SUBCOMMANDS " in *" $s "*) ;; *) echo "extra: $s" >&2; exit 1 ;; esac
    done' _ "$SUDOERS" "$KIT"
check "every sudoers rule names the one program /usr/local/sbin/saw-ctl" bash -c '! grep -vE "^#|^Defaults|^$" "$1" | grep -vE "^sawagent ALL=\\(root\\) NOPASSWD: /usr/local/sbin/saw-ctl "' _ "$SUDOERS"
SSHC="$KIT/50-sawbones-agent.conf"
for opt in 'AllowTcpForwarding no' 'AllowAgentForwarding no' 'X11Forwarding no' 'PermitTunnel no' 'PermitUserEnvironment no' 'PermitUserRC no' 'DisableForwarding yes' \
    'AuthorizedKeysFile /etc/ssh/sawbones-agent/authorized_keys' 'AuthenticationMethods publickey' 'PasswordAuthentication no' 'AuthorizedKeysCommand none' 'StrictModes yes'; do
    check "sshd block: $opt" grep -qx "    $opt" "$SSHC"
done
check "the sshd block is one Match User sawagent block and nothing before it applies globally" bash -c '[ "$(grep -vE "^#|^$" "$1" | head -n1)" = "Match User sawagent" ] && [ "$(grep -c "^Match" "$1")" -eq 1 ]' _ "$SSHC"
SL="$KIT/sawbones-agent-slice.conf"
check "the device filter is a closed policy" grep -qx 'DevicePolicy=closed' "$SL"
check "the device filter allows exactly null, zero, full, random, urandom, tty, ptmx and the pts class" bash -c '
    got=$(grep ^DeviceAllow= "$1" | sort | tr "\n" " ")
    want=$(printf "%s\n" "DeviceAllow=/dev/null rw" "DeviceAllow=/dev/zero rw" "DeviceAllow=/dev/full rw" "DeviceAllow=/dev/random rw" "DeviceAllow=/dev/urandom rw" "DeviceAllow=/dev/tty rw" "DeviceAllow=/dev/ptmx rw" "DeviceAllow=char-pts rw" | sort | tr "\n" " ")
    [ "$got" = "$want" ]' _ "$SL"
BU="$KIT/saw-maint-boot.service"
check "the boot unit runs before ssh.service, sshd.service, ssh.socket and sshd.socket" bash -c 'l=$(grep ^Before= "$1"); for u in ssh.service sshd.service ssh.socket sshd.socket sysinit.target; do grep -q "$u" <<<"$l" || exit 1; done' _ "$BU"
check "the boot unit is wanted by sysinit.target and runs the forced close" bash -c 'grep -qx "WantedBy=sysinit.target" "$1" && grep -qx "ExecStart=/usr/local/sbin/saw-ctl maint-close-forced" "$1" && grep -qx "Type=oneshot" "$1"' _ "$BU"
check "the polkit rule denies the one user" bash -c 'grep -q "subject.user == \"sawagent\"" "$1" && grep -q "polkit.Result.NO" "$1"' _ "$KIT/49-sawbones-agent-deny.rules"
check "no key, address or secret in the kit (private-key header, ssh-ed25519 blob)" bash -c '! grep -rEl "BEGIN (OPENSSH|RSA|EC) PRIVATE|AAAAC3Nza" "$1"' _ "$KIT"

# ---- 6. setup-agent-access.sh -----------------------------------------------

section "setup-agent-access.sh (against a scratch root and fakes)"
mkfakes_setup() {
    local b="$FAKE/usr/bin" s="$FAKE/usr/sbin"
    cat >"$b/id" <<'EOF'
#!/bin/bash
case "$*" in
"-u sawagent") [ -f "$FAKE_CTL/user-exists" ] || exit 1; echo 4242 ;;
"-Gn sawagent") echo "${FAKE_GROUPS:-sawagent}" ;;
"-G sawagent") echo "${FAKE_GIDS:-4242}" ;;
"-g sawagent") echo 4242 ;;
*) exec /usr/bin/id "$@" ;;
esac
EOF
    cat >"$s/useradd" <<'EOF'
#!/bin/bash
echo "useradd $*" >>"$FAKE_LOG"
touch "$FAKE_CTL/user-exists"
EOF
    cat >"$s/usermod" <<'EOF'
#!/bin/bash
echo "usermod $*" >>"$FAKE_LOG"
EOF
    cat >"$s/userdel" <<'EOF'
#!/bin/bash
echo "userdel $*" >>"$FAKE_LOG"
rm -f "$FAKE_CTL/user-exists"
EOF
    cat >"$b/loginctl" <<'EOF'
#!/bin/bash
echo "loginctl $*" >>"$FAKE_LOG"
EOF
    cat >"$s/sshd" <<'EOF'
#!/bin/bash
echo "sshd $*" >>"$FAKE_LOG"
case "$1" in
-t) [ ! -f "$FAKE_CTL/sshd-t.fail" ] ;;
-T)
    printf '%s\n' 'port 22' 'allowtcpforwarding no' 'allowagentforwarding no' 'allowstreamlocalforwarding no' 'x11forwarding no' 'permittunnel no' 'gatewayports no' \
        'permituserenvironment no' 'permituserrc no' 'passwordauthentication no' 'kbdinteractiveauthentication no' 'pubkeyauthentication yes' 'strictmodes yes' \
        'disableforwarding yes' 'authenticationmethods publickey' "authorizedkeysfile $FAKE_ROOT/etc/ssh/sawbones-agent/authorized_keys" 'authorizedkeyscommand none' |
        { if [ -f "$FAKE_CTL/sshd-T.bad" ]; then grep -v '^allowtcpforwarding'; else cat; fi; }
    ;;
esac
EOF
    cat >"$b/sudo" <<'EOF'
#!/bin/bash
echo "sudo $*" >>"$FAKE_LOG"
f="$FAKE_ROOT/etc/sudoers.d/sawbones-agent"
if [ -f "$f" ] || [ -n "${FAKE_SUDO_EXTRA:-}" ]; then
    echo "User sawagent may run the following commands on host:"
    if [ -f "$f" ]; then grep -E '^sawagent ALL=\(root\) NOPASSWD: ' "$f" | sed -E 's#^sawagent ALL=\(root\) NOPASSWD: #    (root) NOPASSWD: #'; fi
    [ -z "${FAKE_SUDO_EXTRA:-}" ] || echo "    (ALL : ALL) ALL"
else
    echo "User sawagent is not allowed to run sudo on host."
fi
EOF
    chmod +x "$b/id" "$s/useradd" "$s/usermod" "$s/userdel" "$b/loginctl" "$s/sshd" "$b/sudo"
}
setup_world() { # a fresh scratch root with the kit copied in (saw-ctl is the TEST copy: --remove runs the installed one)
    reset_state
    mkfakes_setup
    mkdir -p "$FAKE/opt/kit" "$FAKE/run/systemd/system" "$FAKE/etc/ssh/sshd_config.d"
    cp "$KIT"/sawbones-agent.sudoers "$KIT"/50-sawbones-agent.conf "$KIT"/sawbones-agent-slice.conf "$KIT"/saw-maint-boot.service "$KIT"/49-sawbones-agent-deny.rules "$FAKE/opt/kit/"
    cp "$CTL" "$FAKE/opt/kit/saw-ctl"
    chmod 0644 "$FAKE/opt/kit"/*
    chmod 0755 "$FAKE/opt/kit" "$FAKE/run/systemd/system" "$FAKE/etc/ssh/sshd_config.d"
    xform "$KIT/setup-agent-access.sh" "$FAKE/opt/kit/setup.test"
    SETUP="$FAKE/opt/kit/setup.test"
    printf 'ssh-ed25519 %s synthetic agent\n' "$(cut -d' ' -f2 "$WORK/other.pub")" >"$WORK/agent.pub"
    rm -f "$CTLDIR/user-exists"
}
run_setup() { RC=0; OUT=$("$SETUP" "$@" 2>&1 </dev/null) || RC=$?; }
tree_hash() { (cd "$1" && { find . -type f -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum; find . -type l -printf '%p -> %l\n' | LC_ALL=C sort; } | sha256sum); }

setup_world
h0=$(tree_hash "$FAKE")
run_setup --dry-run "$WORK/agent.pub"
check "--dry-run exits 0 and prints what it would do" bash -c '[ "$1" -eq 0 ] && grep -q "^would: create user sawagent" <<<"$2" && grep -q "^would: install .*sudoers.d/sawbones-agent" <<<"$2"' _ "$RC" "$OUT"
check "--dry-run changes nothing" test "$(tree_hash "$FAKE")" = "$h0"
check "--dry-run ran no user, sshd, sudo or systemctl command" bash -c '! grep -qE "^(useradd|usermod|userdel|sshd|sudo|loginctl|systemctl)" "$1"' _ "$LOG"
run_setup --dry-run --with-polkit-deny "$WORK/agent.pub"
check "--dry-run --with-polkit-deny adds the polkit rule to the plan" grep -q 'polkit-1/rules.d/49' <<<"$OUT"
run_setup --remove --dry-run
check "--remove without a record refuses (it removes only what it recorded)" bash -c '[ "$1" -ne 0 ] && grep -q "no install record" <<<"$2"' _ "$RC" "$OUT"
run_setup
check "no arguments: usage error" test "$RC" -eq 2
run_setup --dry-run
check "no key: usage error" test "$RC" -eq 2
run_setup --dry-run --bogus "$WORK/agent.pub"
check "an unknown option: usage error" test "$RC" -eq 2
run_setup --remove "$WORK/agent.pub"
check "--remove with a key argument: usage error" test "$RC" -eq 2
printf 'command="/bin/sh" ssh-ed25519 AAAAxx x\n' >"$WORK/optkey.pub"
run_setup --dry-run "$WORK/optkey.pub"
check "a key line that starts with options is refused" test "$RC" -ne 0
printf 'ssh-ed25519 AAAAxx\nssh-ed25519 AAAAyy\n' >"$WORK/twokeys.pub"
run_setup --dry-run "$WORK/twokeys.pub"
check "a file with two keys is refused" test "$RC" -ne 0
printf 'not a key\n' >"$WORK/junk.pub"
run_setup --dry-run "$WORK/junk.pub"
check "a file that is not a key is refused" test "$RC" -ne 0
chmod 0777 "$FAKE/opt/kit"
run_setup --dry-run "$WORK/agent.pub"
check "a kit directory writable by others is refused" test "$RC" -ne 0
chmod 0755 "$FAKE/opt/kit"
chmod 0666 "$FAKE/opt/kit/sawbones-agent.sudoers"
run_setup --dry-run "$WORK/agent.pub"
check "a kit file writable by others is refused" test "$RC" -ne 0
chmod 0644 "$FAKE/opt/kit/sawbones-agent.sudoers"
run_setup --dry-run "$WORK/agent.pub"
check "control: restored, the dry run passes again" test "$RC" -eq 0
chmod 0777 "$FAKE/etc/sudoers.d"
run_setup --dry-run "$WORK/agent.pub"
check "a sudoers directory writable by others is refused" test "$RC" -ne 0
chmod 0755 "$FAKE/etc/sudoers.d"
mv "$FAKE/etc/ssh" "$WORK/ssh-real"
ln -s "$WORK/ssh-real" "$FAKE/etc/ssh"
run_setup --dry-run "$WORK/agent.pub"
check "/etc/ssh as a symbolic link is refused" test "$RC" -ne 0
rm -f "$FAKE/etc/ssh"
mv "$WORK/ssh-real" "$FAKE/etc/ssh"
rmdir "$FAKE/etc/ssh/sshd_config.d"
run_setup --dry-run "$WORK/agent.pub"
check "no sshd_config.d: refused with the reason" bash -c '[ "$1" -ne 0 ] && grep -q sshd_config.d <<<"$2"' _ "$RC" "$OUT"
mkdir -p "$FAKE/etc/ssh/sshd_config.d"
chmod 0755 "$FAKE/etc/ssh/sshd_config.d"
touch "$CTLDIR/user-exists"
FAKE_GROUPS="sawagent dialout" run_setup --dry-run "$WORK/agent.pub"
check "an existing sawagent in the dialout group is refused" bash -c '[ "$1" -ne 0 ] && grep -q "groups other than its own" <<<"$2"' _ "$RC" "$OUT"
FAKE_GIDS="4242 20" run_setup --dry-run "$WORK/agent.pub"
check "an existing sawagent with a supplementary gid is refused" test "$RC" -ne 0
run_setup --dry-run "$WORK/agent.pub"
check "control: an existing sawagent in only its own group is kept" bash -c '[ "$1" -eq 0 ] && grep -q "keep the existing user" <<<"$2"' _ "$RC" "$OUT"
printf 'sawagent ALL=(ALL) NOPASSWD: ALL\n' >"$FAKE/etc/sudoers.d/90-cloud-init"
run_setup --dry-run "$WORK/agent.pub"
check "an existing sawagent named in another sudoers file is refused" bash -c '[ "$1" -ne 0 ] && grep -q "appears in" <<<"$2"' _ "$RC" "$OUT"
rm -f "$FAKE/etc/sudoers.d/90-cloud-init"
printf '# sawagent was here\n' >"$FAKE/etc/sudoers.d/90-comment"
run_setup --dry-run "$WORK/agent.pub"
check "control: a comment that mentions the name is not a rule" test "$RC" -eq 0
rm -f "$FAKE/etc/sudoers.d/90-comment"
mkdir -p "$FAKE/var/spool/cron/crontabs"
printf '* * * * * true\n' >"$FAKE/var/spool/cron/crontabs/sawagent"
run_setup --dry-run "$WORK/agent.pub"
check "an existing crontab for sawagent is refused" test "$RC" -ne 0
rm -f "$FAKE/var/spool/cron/crontabs/sawagent"
printf 'sawagent\n' >"$FAKE/etc/cron.allow"
run_setup --dry-run "$WORK/agent.pub"
check "sawagent in cron.allow is refused" test "$RC" -ne 0
rm -f "$FAKE/etc/cron.allow"

# a real (scratch-root) install
setup_world
printf 'otheruser\n' >"$FAKE/etc/cron.deny"
printf 'unrelated\n' >"$FAKE/etc/sawbones/unrelated-file"
: >"$LOG"
run_setup "$WORK/agent.pub"
check "install: exit 0" bash -c '[ "$1" -eq 0 ] || { echo "$2" >&2; exit 1; }' _ "$RC" "$OUT"
check "install: the user is created with a home, bash, its own group and a locked password" bash -c 'grep -q "^useradd --create-home --home-dir .*/home/sawagent --shell /bin/bash --user-group sawagent$" "$1" && grep -q "^usermod --password \* sawagent$" "$1"' _ "$LOG"
for f in usr/local/sbin/saw-ctl etc/sudoers.d/sawbones-agent etc/ssh/sshd_config.d/50-sawbones-agent.conf etc/ssh/sawbones-agent/authorized_keys etc/systemd/system/saw-maint-boot.service etc/systemd/system/user-4242.slice.d/50-sawbones-agent.conf; do
    check "install: $f exists, is a regular file, owned by the installer, not group- or world-writable" bash -c '[ -f "$1" ] && [ ! -L "$1" ] && [ "$(( 8#$(stat -c %a "$1") & 8#022 ))" -eq 0 ]' _ "$FAKE/$f"
done
check "install: the sudoers file is mode 0440" test "$(stat -c %a "$FAKE/etc/sudoers.d/sawbones-agent")" = 440
check "install: saw-ctl is mode 0755" test "$(stat -c %a "$FAKE/usr/local/sbin/saw-ctl")" = 755
check "install: the key line has the four restrictions and the key, and no comment" bash -c 'grep -qx "no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-user-rc ssh-ed25519 $2" "$1"' _ "$FAKE/etc/ssh/sawbones-agent/authorized_keys" "$(cut -d' ' -f2 "$WORK/other.pub")"
check "install: the authorized_keys file holds exactly one line" test "$(wc -l <"$FAKE/etc/ssh/sawbones-agent/authorized_keys")" -eq 1
check "install: the sudoers file was validated by visudo -cf before it was installed" logged '^visudo -cf .*/opt/kit/sawbones-agent.sudoers$'
check "install: sshd -t and sshd -T for the user were run" bash -c 'grep -q "^sshd -t$" "$1" && grep -q "^sshd -T -C user=sawagent," "$1"' _ "$LOG"
check "install: the existing cron.deny keeps its line and gains the user" bash -c '[ "$(cat "$1")" = "$(printf "otheruser\nsawagent")" ]' _ "$FAKE/etc/cron.deny"
check "install: at.deny was created with the user" bash -c '[ "$(cat "$1")" = sawagent ]' _ "$FAKE/etc/at.deny"
check "install: lingering was turned off" logged '^loginctl disable-linger sawagent$'
check "install: the boot unit was enabled" logged '^systemctl enable saw-maint-boot.service$'
check "install: the install record lists the files, the user as created, and the cron lines" bash -c 'r="$1/var/lib/sawbones-maint/installed"; grep -q "^user created " "$r" && grep -q "^file .*/etc/sudoers.d/sawbones-agent$" "$r" && grep -q "^line .*cron.deny|sawagent|appended$" "$r" && grep -q "^line .*at.deny|sawagent|created$" "$r"' _ "$FAKE"
check "install: the install record is mode 0600 and the maintenance directory 0700" bash -c '[ "$(stat -c %a "$1/var/lib/sawbones-maint/installed")" = 600 ] && [ "$(stat -c %a "$1/var/lib/sawbones-maint")" = 700 ]' _ "$FAKE"
check "install: the polkit rule is NOT installed by default" test ! -e "$FAKE/etc/polkit-1/rules.d/49-sawbones-agent-deny.rules"
cp "$FAKE/var/lib/sawbones-maint/installed" "$WORK/record1"
h1=$(tree_hash "$FAKE")
touch "$CTLDIR/user-exists"
run_setup "$WORK/agent.pub"
check "install again: exit 0 (idempotent)" test "$RC" -eq 0
check "install again: the record is unchanged (it still says the user was created by the kit)" cmp -s "$WORK/record1" "$FAKE/var/lib/sawbones-maint/installed"
check "install again: the cron.deny file has the user once" test "$(grep -c '^sawagent$' "$FAKE/etc/cron.deny")" -eq 1
check "install again: the tree is unchanged" test "$(tree_hash "$FAKE")" = "$h1"
# sudo reports an extra rule: refused
FAKE_SUDO_EXTRA=1 run_setup "$WORK/agent.pub"
check "install: sudo reporting a rule that is not the kit's (for example ALL) is refused" bash -c '[ "$1" -ne 0 ] && grep -q "not this kit" <<<"$2"' _ "$RC" "$OUT"
# remove
: >"$LOG"
run_setup --remove --dry-run
check "--remove --dry-run lists what it would remove and removes nothing" bash -c '[ "$1" -eq 0 ] && grep -q "would: remove (recorded) file" <<<"$2" && [ -f "$3/etc/sudoers.d/sawbones-agent" ]' _ "$RC" "$OUT" "$FAKE"
run_setup --remove
check "--remove: exit 0" bash -c '[ "$1" -eq 0 ] || { echo "$2" >&2; exit 1; }' _ "$RC" "$OUT"
check "--remove ran the forced close first (ends any window and the agent's processes)" logged '^pkill -KILL -u sawagent$'
for f in usr/local/sbin/saw-ctl etc/sudoers.d/sawbones-agent etc/ssh/sshd_config.d/50-sawbones-agent.conf etc/ssh/sawbones-agent/authorized_keys etc/systemd/system/saw-maint-boot.service etc/systemd/system/user-4242.slice.d/50-sawbones-agent.conf etc/at.deny var/lib/sawbones-maint; do
    check "--remove: $f is gone" test ! -e "$FAKE/$f"
done
check "--remove: the directories the kit made are gone" bash -c '[ ! -d "$1/etc/ssh/sawbones-agent" ] && [ ! -d "$1/etc/systemd/system/user-4242.slice.d" ]' _ "$FAKE"
check "--remove: cron.deny keeps the other line and loses only the kit's" bash -c '[ "$(cat "$1")" = otheruser ]' _ "$FAKE/etc/cron.deny"
check "--remove: a file the kit did not install survives (control)" test -f "$FAKE/etc/sawbones/unrelated-file"
check "--remove: the allowed-signers file (the owner's) survives" test -f "$FAKE/etc/sawbones/maint_allowed_signers"
check "--remove: the user the kit created is removed" logged '^userdel -r sawagent$'
check "--remove: the bring-up user and /etc/passwd are untouched" test "$(grep -c . "$FAKE/etc/passwd")" -eq 2
check "--remove: sshd was told to reload (or was not running) and the daemon reloaded" logged '^systemctl daemon-reload$'
run_setup --remove
check "--remove again refuses: no record" test "$RC" -ne 0

# an existing user is left in place by --remove
setup_world
touch "$CTLDIR/user-exists"
run_setup "$WORK/agent.pub"
: >"$LOG"
run_setup --remove
check "--remove leaves an existing user the kit did not create" bash -c '[ "$1" -eq 0 ] && ! grep -q "^userdel" "$2" && grep -q "left the existing user" <<<"$3"' _ "$RC" "$LOG" "$OUT"

# rollback
setup_world
printf 'otheruser\n' >"$FAKE/etc/cron.deny"
printf '# original snippet\n' >"$FAKE/etc/ssh/sshd_config.d/50-sawbones-agent.conf"
chmod 0644 "$FAKE/etc/ssh/sshd_config.d/50-sawbones-agent.conf"
touch "$CTLDIR/visudo.fail"
run_setup "$WORK/agent.pub"
check "install: if visudo refuses the sudoers file the install fails" test "$RC" -ne 0
check "rollback: the earlier sshd snippet is restored to its original content" bash -c '[ "$(cat "$1")" = "# original snippet" ]' _ "$FAKE/etc/ssh/sshd_config.d/50-sawbones-agent.conf"
check "rollback: saw-ctl is back to the file that was there before (the placeholder)" test "$(cat "$FAKE/usr/local/sbin/saw-ctl")" = '#!/bin/sh'
for f in etc/sudoers.d/sawbones-agent etc/ssh/sawbones-agent etc/systemd/system/user-4242.slice.d etc/at.deny var/lib/sawbones-maint; do
    check "rollback: $f was not left behind" test ! -e "$FAKE/$f"
done
check "rollback: cron.deny is back to its original content" bash -c '[ "$(cat "$1")" = otheruser ]' _ "$FAKE/etc/cron.deny"
check "rollback: the user created in this run was removed" logged '^userdel -r sawagent$'
rm -f "$CTLDIR/visudo.fail"
setup_world
touch "$CTLDIR/sshd-T.bad"
run_setup "$WORK/agent.pub"
check "install: if sshd -T does not show the limits for the user, the install fails and says which" bash -c '[ "$1" -ne 0 ] && grep -q "allowtcpforwarding no" <<<"$2"' _ "$RC" "$OUT"
check "rollback after a failed sshd check: the snippet is gone again" test ! -e "$FAKE/etc/ssh/sshd_config.d/50-sawbones-agent.conf"
setup_world
touch "$CTLDIR/sshd-t.fail"
run_setup "$WORK/agent.pub"
check "install: if sshd -t refuses, the install fails and restores" bash -c '[ "$1" -ne 0 ] && [ ! -e "$2/etc/ssh/sshd_config.d/50-sawbones-agent.conf" ]' _ "$RC" "$FAKE"
setup_world
run_setup --with-polkit-deny "$WORK/agent.pub"
check "--with-polkit-deny without polkit's rules directory is refused" test "$RC" -ne 0
setup_world
mkdir -p "$FAKE/etc/polkit-1/rules.d"
chmod 0755 "$FAKE/etc/polkit-1" "$FAKE/etc/polkit-1/rules.d"
run_setup --with-polkit-deny "$WORK/agent.pub"
check "--with-polkit-deny installs the rule and records it" bash -c '[ "$1" -eq 0 ] && [ -f "$2/etc/polkit-1/rules.d/49-sawbones-agent-deny.rules" ] && grep -q "49-sawbones-agent-deny.rules" "$2/var/lib/sawbones-maint/installed"' _ "$RC" "$FAKE"

# ---- 7. the owner's script --------------------------------------------------

section "saw-grant-root.sh (owner's side), end to end against saw-ctl"
GR="$WORK/grant.test"
FB="$WORK/fakebin"
mkdir -p "$FB"
cat >"$FB/ssh" <<'EOF'
#!/bin/bash
cmd="${*: -1}"
echo "ssh $*" >>"$FAKE_LOG"
re='^sudo -n /usr/local/sbin/saw-ctl (maint-show|maint-open) ([0-9a-f]{64})$'
[[ $cmd =~ $re ]] || { echo "fake ssh: unexpected remote command" >&2; exit 99; }
sub=${BASH_REMATCH[1]}
id=${BASH_REMATCH[2]}
case "$*" in
"-o BatchMode=yes -o ClearAllForwardings=yes -- "*) ;;
*) echo "fake ssh: unexpected options" >&2; exit 99 ;;
esac
if [ "$sub" = maint-open ]; then exec "$FAKE_CTL_BIN" maint-open "$id"; fi
out=$("$FAKE_CTL_BIN" maint-show "$id"; printf x) || exit 1
out=${out%x}
case "${FAKE_SSH_TAMPER:-}" in
minutes) out=$(printf '%s' "$out" | sed 's/^minutes=.*/minutes=60/;s/for [0-9]* minutes/for 60 minutes/'; printf x); out=${out%x} ;;
id) out=$(printf '%s' "$out" | sed "s/^id=.*/id=$(printf 'f%.0s' $(seq 1 64))/"; printf x); out=${out%x} ;;
extra) out="${out}extra=1"$'\n' ;;
nonascii) out=$(printf '%s' "$out" | sed 's/^node=./node=\xc3\xa9/'; printf x); out=${out%x} ;;
esac
printf '%s' "$out"
EOF
cat >"$FB/ssh-keygen" <<'EOF'
#!/bin/bash
args=()
while [ "$#" -gt 0 ]; do
    if [ "$1" = -w ]; then shift 2; continue; fi
    args+=("$1")
    shift
done
exec /usr/bin/ssh-keygen "${args[@]}"
EOF
chmod +x "$FB/ssh" "$FB/ssh-keygen"
: >"$FB/provider"
sed -e "s#^readonly SSH=.*#readonly SSH=$FB/ssh#" -e "s#^readonly KEYGEN=.*#readonly KEYGEN=$FB/ssh-keygen#" \
    -e "s#^readonly PROVIDER=.*#readonly PROVIDER=$FB/provider#" -e "s#^readonly TTY=.*#readonly TTY=$WORK/tty#" "$GRANT" >"$GR"
chmod +x "$GR"
check "the grant script test copy differs from the script in exactly four lines" test "$({ diff "$GRANT" "$GR" || true; } | grep -c '^>')" -eq 4
export FAKE_CTL_BIN="$CTL"
run_grant() { # run_grant ANSWER ARGS...
    local answer=$1
    shift
    printf '%s\n' "$answer" >"$WORK/tty"
    RC=0
    OUT=$("$GR" "$@" 2>&1 </dev/null) || RC=$?
}

reset_state
new_request 5
: >"$LOG"
run_grant 5 --host brain --id "$ID" --key "$WORK/owner"
check "approving: exit 0" test "$RC" -eq 0
check "approving: the window is open on the brain (root rule and flag)" window_is_open
check "the banner says this grants root and for how long" bash -c 'grep -q "THIS GRANTS FULL ROOT ON THE SAWBONES BRAIN FOR 5 MINUTES" <<<"$1" && grep -q "total trust" <<<"$1"' _ "$OUT"
check "the whole request is shown (node, id, minutes, namespace)" bash -c 'grep -q "Bench node" <<<"$1" && grep -q "$2" <<<"$1" && grep -q "Namespace     sawbones-maintenance" <<<"$1"' _ "$OUT" "$ID"
check "the signature is never printed" bash -c '! grep -q "SSH SIGNATURE\|AAAAC3Nza" <<<"$1"' _ "$OUT"
check "the brain verified the signature after marking the request used" logged '^STATE-AT-VERIFY used=1 request=0'
check "the script issued exactly one maint-show then one maint-open, both to the fixed command shape" bash -c '[ "$(grep -c "^ssh " "$1")" -eq 2 ] && grep "^ssh " "$1" | sed -n 1p | grep -q "maint-show" && grep "^ssh " "$1" | sed -n 2p | grep -q "maint-open"' _ "$LOG"

reset_state
new_request 5
: >"$LOG"
run_grant 6 --host brain --id "$ID" --key "$WORK/owner"
check "a wrong confirmation cancels" test "$RC" -ne 0
check "a wrong confirmation sends nothing to maint-open" bash -c '! grep -q maint-open "$1"' _ "$LOG"
check "a wrong confirmation leaves no window and the request unused" bash -c '[ ! -e "$1/run/sawbones/maintenance" ] && [ ! -e "$1/var/lib/sawbones-maint/used-$2" ]' _ "$FAKE" "$ID"
run_grant "" --host brain --id "$ID" --key "$WORK/owner"
check "an empty confirmation cancels" test "$RC" -ne 0
run_grant "5 " --host brain --id "$ID" --key "$WORK/owner"
check "a confirmation with a trailing space cancels (exact match only)" test "$RC" -ne 0
run_grant 5 --host brain --id "$ID" --show
check "--show prints the banner and signs nothing" bash -c '[ "$1" -eq 0 ] && grep -q "THIS GRANTS FULL ROOT" <<<"$2" && ! grep -q maint-open "$3"' _ "$RC" "$OUT" "$LOG"
run_grant 5 --host brain --id "$ID" --key "$WORK/owner"
check "control: the right confirmation on the same request opens the window" test "$RC" -eq 0

for t in id extra nonascii; do
    reset_state
    new_request 5
    : >"$LOG"
    FAKE_SSH_TAMPER=$t run_grant 5 --host brain --id "$ID" --key "$WORK/owner"
    check "the brain's text is tampered ($t): refused on the Mac, nothing sent to maint-open" bash -c '[ "$1" -ne 0 ] && ! grep -q maint-open "$2" && [ ! -e "$3/run/sawbones/maintenance" ]' _ "$RC" "$LOG" "$FAKE"
done
reset_state
new_request 5
: >"$LOG"
FAKE_SSH_TAMPER=minutes run_grant 60 --host brain --id "$ID" --key "$WORK/owner"
check "a consistent lie about the minutes (60 for 5): the brain refuses the signature over text it did not store" bash -c '[ "$1" -ne 0 ] && [ ! -e "$2/run/sawbones/maintenance" ] && ! grep -q visudo "$3"' _ "$RC" "$FAKE" "$LOG"
check "...and the Mac did sign and send (so the refusal came from the brain, not from the Mac)" logged 'maint-open'

reset_state
new_request 5
sed -i "s/^created_unix=.*/created_unix=$(($(date +%s) - 200))/" "$FAKE/var/lib/sawbones-maint/request-$ID"
: >"$LOG"
run_grant 5 --host brain --id "$ID" --key "$WORK/owner"
check "an expired request: nothing signed, nothing sent to maint-open" bash -c '[ "$1" -ne 0 ] && ! grep -q maint-open "$2"' _ "$RC" "$LOG"
for badid in "${HEX64:0:63}" "${HEX64^^}" "$HEX64;id" '$(id)' ''; do
    : >"$LOG"
    run_grant 5 --host brain --id "$badid" --key "$WORK/owner"
    check "a bad id $(printf '%q' "${badid:0:20}") is refused before any ssh" bash -c '[ "$1" -ne 0 ] && [ ! -s "$2" ]' _ "$RC" "$LOG"
done
for badhost in '-oProxyCommand=id' 'a b' 'a;id' '$(id)' '' 'a`id`'; do
    : >"$LOG"
    run_grant 5 --host "$badhost" --id "$HEX64" --key "$WORK/owner"
    check "a bad ssh destination $(printf '%q' "$badhost") is refused before any ssh" bash -c '[ "$1" -ne 0 ] && [ ! -s "$2" ]' _ "$RC" "$LOG"
done
run_grant 5 --host brain --id "$HEX64"
check "neither --key nor --show: usage" test "$RC" -ne 0
check "no argument takes the request text (the script has no file or text option)" bash -c '! grep -nE -- "--(request|file|text)" "$1"' _ "$GRANT"
check "the header states the residual about the agent's client on the same Mac" grep -q "STATED RESIDUAL" "$GRANT"

# ---- summary ----------------------------------------------------------------

if [ "${#FAILURES[@]}" -gt 0 ]; then
    echo
    echo "FAILED CHECKS (${#FAILURES[@]}):"
    for f in "${FAILURES[@]}"; do echo "  - $f"; done
fi
echo
echo "| Section | Passed | Failed |"
echo "| --- | --- | --- |"
for s in "${SECTIONS[@]}"; do
    echo "| $s | ${SPASS[$s]} | ${SFAIL[$s]} |"
done
echo "| **Total** | **$PASSED** | **$FAILED** |"
[ "$FAILED" -eq 0 ]
