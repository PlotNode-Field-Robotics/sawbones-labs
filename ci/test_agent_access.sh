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
not() { ! "$@"; }
check() { # check NAME COMMAND...  (a failing check keeps the command's exit status and first output lines for the final list)
    local name=$1 rc=0 out
    shift
    "$@" >"$WORK/check.out" 2>&1 || rc=$?
    out=$(head -c 2000 "$WORK/check.out")
    if [ "$rc" -eq 0 ]; then
        ok "$name"
    else
        bad "$name" "exit $rc; command: ${*:1:4}; output: $(printf '%s' "$out" | head -n 4 | tr '\n' ' ' | cut -c1-300); last saw-ctl run: rc=${RC:-?} $(printf '%s' "${OUT:-}" | head -n 3 | tr '\n' ' ' | cut -c1-300)"
    fi
}

MYUID=$(id -u)
SUDOERS_FOR_LOGS="$KIT/sawbones-agent.sudoers"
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
"enable saw-maint-boot.service"*) : >"$FAKE_CTL/boot-unit-enabled" ;;
"disable saw-maint-boot.service"*) rm -f "$FAKE_CTL/boot-unit-enabled" ;;
"show -p LoadState --value ssh.service" | "show -p LoadState --value sshd.service" | "show -p LoadState --value ssh.socket") echo loaded; exit 0 ;;
"show -p LoadState --value sshd.socket") echo not-found; exit 0 ;;
"show -p Id --value ssh.service" | "show -p Id --value sshd.service") echo ssh.service; exit 0 ;; # sshd.service is an alias of ssh.service
"show -p Id --value ssh.socket") echo ssh.socket; exit 0 ;;
"is-enabled --quiet saw-maint-boot.service") [ -f "$FAKE_CTL/boot-unit-enabled" ] || exit 1 ;;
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
        -e "s#^readonly LOCK_WAIT=30#readonly LOCK_WAIT=2#" \
        -e "s#^readonly TRUST_ANCHOR=\"\"#readonly TRUST_ANCHOR=\"$FAKE\"#" \
        -e "s#^readonly \\([A-Za-z_]*\\)=/#readonly \\1=$FAKE/#" \
        -e "s#^    \"/#    \"$FAKE/#" "$1" >"$2"
    chmod 0755 "$2"
}

# What OpenSSH allows after "Match" (sshd_config(5), the keyword list of OpenSSH 9.6 to 10.x, lower case).
# The fake sshd and the static checks below share this one list.
MATCH_ALLOWED="acceptenv allowagentforwarding allowgroups allowstreamlocalforwarding allowtcpforwarding allowusers authenticationmethods authorizedkeyscommand authorizedkeyscommanduser authorizedkeysfile authorizedprincipalscommand authorizedprincipalscommanduser authorizedprincipalsfile banner casignaturealgorithms channeltimeout chrootdirectory clientalivecountmax clientaliveinterval denygroups denyusers disableforwarding exposeauthinfo forcecommand gatewayports gssapiauthentication hostbasedacceptedalgorithms hostbasedauthentication hostbasedusesnamefrompacketonly ignorerhosts include ipqos kbdinteractiveauthentication kerberosauthentication loglevel maxauthtries maxsessions pamservicename passwordauthentication permitemptypasswords permitlisten permitopen permitrootlogin permittty permittunnel permituserrc pubkeyacceptedalgorithms pubkeyauthentication pubkeyauthoptions refuseconnection rekeylimit revokedkeys setenv streamlocalbindmask streamlocalbindunlink trustedusercakeys unusedconnectiontimeout x11displayoffset x11forwarding x11uselocalhost"
export FAKE_LOG="$LOG" FAKE_CTL="$CTLDIR" FAKE_ROOT="$FAKE" MATCH_ALLOWED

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
no_window() { [ ! -e "$FAKE/run/saw-grant/saw-window" ] && [ ! -e "$FAKE/run/sawbones/maintenance" ]; }
window_is_open() { [ -f "$FAKE/run/saw-grant/saw-window" ] && [ -f "$FAKE/run/sawbones/maintenance" ]; }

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
        "SAW_REQUEST_VALID_SECONDS:VALID_SECONDS" "SAW_CLOSE_TIMER:CLOSE_TIMER" "SAW_CLOSE_SERVICE:CLOSE_SERVICE" "SAW_SERVICE:SERVICE_UNIT" "SAW_WINDOW_RUN_DIR:WINDOW_RUN_DIR"; do
        a=${pair%%:*}; b=${pair#*:}
        eval "va=\${$a}"
        grep -qE "^readonly $b=$va\$" "$1/saw-ctl" || { echo "saw-ctl: $b != $va" >&2; exit 1; }
    done
    for pair in "SAW_AGENT_USER:AGENT_USER" "SAW_AGENT_HOME:AGENT_HOME" "SAW_CTL:SAW_CTL_DEST" "SAW_AGENT_SUDOERS:SUDOERS_DEST" "SAW_SSHD_SNIPPET:SSHD_SNIPPET" \
        "SAW_AUTHKEYS:AUTHKEYS" "SAW_AUTHKEYS_DIR:AUTHKEYS_DIR" "SAW_CRON_DENY:CRON_DENY" "SAW_AT_DENY:AT_DENY" "SAW_POLKIT_RULE:POLKIT_RULE" \
        "SAW_BOOT_UNIT_FILE:BOOT_UNIT_DEST" "SAW_BOOT_UNIT:BOOT_UNIT_NAME" "SAW_INSTALL_RECORD:RECORD" "SAW_MAINT_DIR:MAINT_DIR" "SAW_SLICE_DROPIN_NAME:SLICE_DROPIN_NAME" "SAW_WINDOW_RUN_DIR:GRANT_DIR" "SAW_SWEEP_UNIT:SWEEP_UNIT_NAME" "SAW_SWEEP_UNIT_FILE:SWEEP_UNIT_DEST"; do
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
check "the root rule exists" test -f "$FAKE/run/saw-grant/saw-window"
check "the root rule is for sawagent only, mode 0440, and expires at the closing time (NOTAFTER, UTC)" bash -c '
    closes=$(sed -n "s/^closes_unix=//p" "$2")
    want=$(date -u -d "@$closes" +%Y%m%d%H%M%SZ)
    grep -qxF "sawagent ALL=(ALL:ALL) NOTAFTER=$want NOPASSWD: ALL" "$1" && [ "$(stat -c %a "$1")" = 440 ]' _ "$FAKE/run/saw-grant/saw-window" "$FAKE/run/sawbones/maintenance"
check "R364-1 the root rule is under /run/saw-grant (a reboot clears it) and not under /etc/sudoers.d" bash -c '[ -f "$1/run/saw-grant/saw-window" ] && [ -z "$(ls "$1/etc/sudoers.d" | grep -i window)" ]' _ "$FAKE"
check "the flag exists and holds the closing time and the request" bash -c 'grep -qE "^closes_unix=[0-9]{10}$" "$1" && grep -qxF "request=$2" "$1"' _ "$FAKE/run/sawbones/maintenance" "$ID"
check "the flag is mode 0644" test "$(stat -c %a "$FAKE/run/sawbones/maintenance")" = 644
check "at the moment ssh-keygen verified, the request was already marked used" logged '^STATE-AT-VERIFY used=1 request=0 flag=0 dropin=0$'
check "ssh-keygen verified with the fixed identity and the maintenance namespace" logged '^ssh-keygen -Y verify -f .*/maint_allowed_signers -I sawbones-owner -n sawbones-maintenance -s '
check "the order is: verify, then the timer, then the sudoers check" bash -c '
    v=$(grep -n "^ssh-keygen -Y verify" "$1" | cut -d: -f1); t=$(grep -n "^systemd-run" "$1" | cut -d: -f1); s=$(grep -n "^visudo -cf" "$1" | cut -d: -f1)
    [ -n "$v" ] && [ -n "$t" ] && [ -n "$s" ] && [ "$v" -lt "$t" ] && [ "$t" -lt "$s" ]' _ "$LOG"
check "the timer is scheduled for the window with one-second accuracy" logged '^systemd-run --quiet --unit=saw-maint-close --on-active=[0-9]+s --timer-property=AccuracySec=1s .* maint-close-forced$'
check "the sudoers rule was validated with visudo -cf before it was moved" logged '^visudo -cf .*/run/saw-grant/\.saw-window\.'
check "no temporary file is left in the sudoers directory" bash -c '[ -z "$(ls -A "$1" | grep -E "^\\.saw")" ]' _ "$FAKE/run/saw-grant"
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
bash -c 'rm -f "$1/run/saw-grant/saw-window" "$1/run/sawbones/maintenance"' _ "$FAKE"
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
before=$(sha256sum "$FAKE/run/saw-grant/saw-window" "$FAKE/run/sawbones/maintenance" | sha256sum)
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
check "a second maint-open while a window is open: refused" test "$RC" -ne 0
check "a second maint-open: no timer and no sudoers check" no_grant_commands
check "a second maint-open: the open window is untouched" test "$(sha256sum "$FAKE/run/saw-grant/saw-window" "$FAKE/run/sawbones/maintenance" | sha256sum)" = "$before"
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
check "...and nothing is left: no root rule, no flag, no manifest" bash -c '[ ! -e "$1/run/saw-grant/saw-window" ] && [ ! -e "$1/run/sawbones/maintenance" ] && [ ! -e "$1/var/lib/sawbones-maint/manifest-before" ]' _ "$FAKE"
check "...and the sudoers rule was never validated or moved in (the timer comes first)" log_lacks '^visudo'
reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
touch "$CTLDIR/visudo.fail"
run_ctl -i "$REQ.sig" maint-open "$ID"
check "if visudo refuses the rule the open fails" test "$RC" -ne 0
check "...and nothing is left: no root rule, no flag, no temporary file" bash -c '[ ! -e "$1/run/saw-grant/saw-window" ] && [ ! -e "$1/run/sawbones/maintenance" ] && [ -z "$(ls -A "$1/etc/sudoers.d" | grep "^\\.saw")" ]' _ "$FAKE"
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
check "the root rule is gone" test ! -e "$FAKE/run/saw-grant/saw-window"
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
mkdir -p "$FAKE/run/saw-grant" "$FAKE/run/sawbones"
printf '# stale\nsawagent ALL=(ALL:ALL) NOPASSWD: ALL\n' >"$FAKE/run/saw-grant/saw-window"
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
chmod 0555 "$FAKE/run/saw-grant"
if [ "$MYUID" -ne 0 ]; then
    run_ctl maint-close
    check "if the grant cannot be removed, maint-close fails and says so" bash -c '[ "$1" -ne 0 ] && grep -q "could not be removed" <<<"$2"' _ "$RC" "$OUT"
    check "...and the control: the grant really is still there (the directory was the thing that was locked)" test -f "$FAKE/run/saw-grant/saw-window"
else
    printf 'ok    (running as root: a read-only directory cannot be simulated; skipped, not passed)\n'
fi
chmod 0755 "$FAKE/run/saw-grant" "$FAKE/etc/sudoers.d"

# ---- 4b. the review of PR #364 (R364-n) and the boundary check (AB-n) --------

section "review findings: what the limited user can hold, the boot and close paths, the tripwire, clean-up"
SLICE_PROCS="$FAKE/sys/fs/cgroup/user.slice/user-4242.slice/cgroup.procs"

# block_on_pipe [-i STDIN_FILE] ARGS...: run saw-ctl with stdout and stderr in a pipe that is already full and that
# nobody reads (what a client that stops reading looks like). Sets BLK_PY and BLK_PID.
block_on_pipe() {
    local in=/dev/null
    if [ "${1:-}" = -i ]; then in=$2; shift 2; fi
    rm -f "$WORK/blk.pid"
    BLK_PIDFILE="$WORK/blk.pid" BLK_STDIN="$in" python3 -I -c '
import os, sys, fcntl, subprocess
r, w = os.pipe()
fcntl.fcntl(w, fcntl.F_SETFL, os.O_NONBLOCK)
try:
    while True:
        os.write(w, b"x" * 4096)
except BlockingIOError:
    pass
fcntl.fcntl(w, fcntl.F_SETFL, 0)
p = subprocess.Popen(sys.argv[1:], stdin=open(os.environ["BLK_STDIN"], "rb"), stdout=w, stderr=w, close_fds=True)
open(os.environ["BLK_PIDFILE"], "w").write(str(p.pid))
p.wait()
' "$CTL" "$@" &
    BLK_PY=$!
    for _ in $(seq 1 50); do [ -s "$WORK/blk.pid" ] && break; sleep 0.1; done
    BLK_PID=$(cat "$WORK/blk.pid")
    sleep 0.7
}
blk_cleanup() {
    kill "$BLK_PID" "$BLK_PY" 2>/dev/null || true
    wait "$BLK_PY" 2>/dev/null || true
}
proc_state() { sed 's/.*) //;s/ .*//' "/proc/$1/stat" 2>/dev/null || echo gone; }

# R364-1: nothing the limited user can hold may keep the root grant in place
reset_state
open_window 5
new_request 3
PENDING=$ID
for victim in "maint-status" "maint-show $PENDING" "maint-request 3"; do
    reset_state
    open_window 5
    new_request 3
    PENDING=$ID
    case "$victim" in "maint-show "*) victim="maint-show $PENDING" ;; esac
    # shellcheck disable=SC2086
    block_on_pipe $victim
    check "R364-1 control ($victim): the command is really stuck writing to a full pipe" is_alive "$BLK_PID"
    run_ctl maint-close-forced
    check "R364-1 ($victim blocked on a full pipe) the timer's forced close succeeds" test "$RC" -eq 0
    check "R364-1 ($victim blocked on a full pipe) the root grant and flag are gone" no_window
    blk_cleanup
done
# a refused maint-open writing its refusal to a full pipe (the failure path must not hold the lock either)
reset_state
open_window 5
new_request 3
sign "$REQ" "$WORK/owner" sawbones-maintenance
BADOPEN=$(printf 'e%.0s' $(seq 1 64))
block_on_pipe -i "$REQ.sig" maint-open "$BADOPEN"
check "R364-1 control: the refused maint-open is stuck writing its refusal" is_alive "$BLK_PID"
run_ctl maint-close-forced
check "R364-1 (refused maint-open blocked on a full pipe) the forced close succeeds and the grant is gone" bash -c '[ "$1" -eq 0 ]' _ "$RC"
check "R364-1 (refused maint-open blocked) the grant is gone" no_window
blk_cleanup
# a maint-open whose signature never arrives must not hold the lock (the signature is read before the lock)
reset_state
open_window 5
new_request 3
mkfifo "$WORK/never.fifo"
sleep 60 >"$WORK/never.fifo" &
NEVER=$!
block_on_pipe -i "$WORK/never.fifo" maint-open "$ID"
run_ctl maint-close-forced
check "R364-1 a maint-open waiting for a signature that never comes: the forced close still succeeds, grant gone" bash -c '[ "$1" -eq 0 ]' _ "$RC"
no_window || bad "R364-1 the grant is still there"
blk_cleanup
kill "$NEVER" 2>/dev/null || true
# a stop signal must not freeze a lock holder
reset_state
block_on_pipe maint-status
kill -TSTP "$BLK_PID" 2>/dev/null || true
sleep 0.5
check "R364-1 SIGTSTP sent to a running saw-ctl does not stop it (state is not T)" test "$(proc_state "$BLK_PID")" != T
blk_cleanup
# the lock cannot be had at all: the close still ends with the grant removed, and says so
reset_state
open_window 5
flock "$FAKE/var/lib/sawbones-maint/lock" sleep 20 &
HOLDER=$!
sleep 0.3
run_ctl maint-close-forced
check "R364-1 with the lock held by something else, the forced close fails loudly" test "$RC" -ne 0
check "R364-1 ...but the root grant is gone anyway (removed before the lock was asked for)" no_window
run_ctl maint-close
check "R364-1 the same for an ordinary maint-close: grant gone even when the lock is unavailable" no_window
kill "$HOLDER" 2>/dev/null || true
wait "$HOLDER" 2>/dev/null || true
# defence in depth: the rule expires by itself and does not live in /etc
reset_state
open_window 5
check "R364-1 the root rule carries NOTAFTER (sudo itself stops honouring it) and lives under /run" bash -c 'grep -qE "^sawagent ALL=\(ALL:ALL\) NOTAFTER=[0-9]{14}Z NOPASSWD: ALL$" "$1"' _ "$FAKE/run/saw-grant/saw-window"
check "R364-1 the rule directory is root-only and the rule is not in /etc/sudoers.d" bash -c '[ "$(stat -c %a "$1")" = 700 ] && [ -z "$(ls "$2")" ]' _ "$FAKE/run/saw-grant" "$FAKE/etc/sudoers.d"
check "R364-1 the grant is written before visudo's check of the final text, and removing it needs no lock (static: revoke_grant runs before take_lock in cmd_close)" bash -c '
    a=$(grep -n "^cmd_close()" "$1" | cut -d: -f1)
    r=$(awk -v a="$a" "NR>a && /revoke_grant/ {print NR; exit}" "$1"); t=$(awk -v a="$a" "NR>a && /take_lock/ {print NR; exit}" "$1")
    [ -n "$r" ] && [ -n "$t" ] && [ "$r" -lt "$t" ]' _ "$KIT/saw-ctl"
run_ctl maint-close
# F: the grant directory must be root-only (0700); a wider one that already exists is refused and nothing is left
reset_state
mkdir -p "$FAKE/run/saw-grant"
chmod 0755 "$FAKE/run/saw-grant"
open_window 5 || true
check "F a grant directory that exists with mode 0755 is refused: no window opens" bash -c '[ "$1" -ne 0 ]' _ "$RC"
check "F ...and no rule, no flag and no timer are left" no_window
check "F control: a freshly created grant directory is mode 0700" bash -c 'rm -rf "$1/run/saw-grant"' _ "$FAKE"
open_window 5
check "F ...and the rule is written into it" bash -c '[ "$(stat -c %a "$1/run/saw-grant")" = 700 ] && [ -f "$1/run/saw-grant/saw-window" ]' _ "$FAKE"
run_ctl maint-close

# R364-5: the boot-time close removes the grant even when a later step fails; sshd waits for it
reset_state
open_window 5
chmod 0755 "$FAKE/var/lib/sawbones-maint"
run_ctl maint-close-forced
check "R364-5 a forced close whose maintenance directory is untrusted fails, but the grant is already gone" bash -c '[ "$1" -ne 0 ]' _ "$RC"
check "R364-5 ...the grant and flag are gone" no_window
chmod 0700 "$FAKE/var/lib/sawbones-maint"
check "R364-5 the boot unit is required by ssh (a rule that cannot be removed keeps sshd down)" bash -c 'grep -qE "^RequiredBy=.*ssh.service" "$1" && grep -qE "^RequiredBy=.*ssh.socket" "$1"' _ "$KIT/saw-maint-boot.service"
reset_state
run_ctl maint-close-forced
check "R364-5 a forced close with nothing open does nothing (no marker, no logout of anyone)" bash -c '[ "$1" -eq 0 ] && [ ! -e "$2/var/lib/sawbones-maint/needs-owner-signature" ] && grep -q "no window is open" <<<"$3"' _ "$RC" "$FAKE" "$OUT"

# R364-6 and R364-13: a close run from inside the slice does not count itself; no noise on stderr
follow_ctl() { # keep the fake slice listing every process whose command line names the saw-ctl test copy
    ( while :; do pgrep -f "$CTL" >"$SLICE_PROCS.new" 2>/dev/null || true; mv -f "$SLICE_PROCS.new" "$SLICE_PROCS"; sleep 0.02; done ) &
    FOLLOW=$!
}
reset_state
open_window 5
echo 999999 >"$SLICE_PROCS"
follow_ctl
run_ctl maint-close
kill "$FOLLOW" 2>/dev/null || true
wait "$FOLLOW" 2>/dev/null || true
check "R364-6 a maint-close run from inside the agent's slice reports success (it does not count its own processes as survivors)" test "$RC" -eq 0
check "R364-6 ...and the journal does not say processes survived" log_lacks 'JOURNAL maint-close: .*survived'
check "R364-13 no /proc/N/stat errors reach the caller (a process that has gone is not an error)" bash -c '! grep -q "/proc/" <<<"$1"' _ "$OUT"
reset_state
open_window 5
sleep 300 &
STUBBORN2=$!
echo "$STUBBORN2" >"$CTLDIR/pgrep.alive"
follow_ctl
run_ctl maint-close
kill "$FOLLOW" 2>/dev/null || true
wait "$FOLLOW" 2>/dev/null || true
check "R364-6 control: with a real survivor in the slice the same close still fails and names it" bash -c '[ "$1" -ne 0 ] && grep -q "survived" "$2"' _ "$RC" "$LOG"
rm -f "$CTLDIR/pgrep.alive"
kill "$STUBBORN2" 2>/dev/null || true

# R364-11: an untrusted node-id file is not believed
reset_state
mkdir -p "$FAKE/var/lib/sawbones"
chmod 0755 "$FAKE/var/lib/sawbones"
printf '0123456789abcdef' >"$FAKE/var/lib/sawbones/node-id"
chmod 0600 "$FAKE/var/lib/sawbones/node-id"
new_request 3
check "R364-11 control: a trusted node-id file is used (hex of its 16 bytes)" grep -qx 'node=30313233343536373839616263646566' "$REQ"
chmod 0666 "$FAKE/var/lib/sawbones/node-id"
new_request 3
check "R364-11 a world-writable node-id file is not believed: the node is the machine id's hash" grep -qx "node=$(sha256sum <"$FAKE/etc/machine-id" | cut -c1-32)" "$REQ"

# R364-3: the tripwire sees what the kit itself trusts and the usual footholds
tripwire_case() { # tripwire_case NAME PATTERN SETUP-SNIPPET MUTATION-SNIPPET
    reset_state
    [ -z "$3" ] || bash -c "$3" _ "$FAKE"
    open_window 5
    bash -c "$4" _ "$FAKE"
    run_ctl maint-close
    check "R364-3 the tripwire reports: $1" grep -q -- "$2" "$FAKE/var/lib/sawbones-maint/changes"
    check "R364-3 ...and the marker counts at least one difference ($1)" bash -c '! grep -qxF tripwire_differences=0 "$1" && ! grep -qxF tripwire_differences=unknown "$1"' _ "$FAKE/var/lib/sawbones-maint/needs-owner-signature"
}
tripwire_case "ssh-keygen (a program saw-ctl runs as root) replaced" 'prog.*usr/bin/ssh-keygen' '' 'printf "# replaced\n" >>"$1/usr/bin/ssh-keygen"'
tripwire_case "visudo replaced" 'prog.*usr/sbin/visudo' '' 'printf "# replaced\n" >>"$1/usr/sbin/visudo"'
tripwire_case "a root crontab" 'var/spool/cron/crontabs/root' '' 'mkdir -p "$1/var/spool/cron/crontabs"; echo "* * * * * x" >"$1/var/spool/cron/crontabs/root"'
tripwire_case "a polkit rule" 'etc/polkit-1/rules.d/00-evil.rules' '' 'mkdir -p "$1/etc/polkit-1/rules.d"; echo x >"$1/etc/polkit-1/rules.d/00-evil.rules"'
tripwire_case "/etc/sudo.conf" 'etc/sudo.conf' '' 'echo "Plugin x y" >"$1/etc/sudo.conf"'
tripwire_case "a PAM file" 'etc/pam.d/sshd' 'mkdir -p "$1/etc/pam.d"; echo a >"$1/etc/pam.d/sshd"' 'echo b >>"$1/etc/pam.d/sshd"'
tripwire_case "a unit in /usr/lib/systemd/system" 'usr/lib/systemd/system/evil.service' '' 'mkdir -p "$1/usr/lib/systemd/system"; echo x >"$1/usr/lib/systemd/system/evil.service"'
tripwire_case "a transient unit started with systemd-run" 'run/systemd/transient/evil.service' '' 'mkdir -p "$1/run/systemd/transient"; echo x >"$1/run/systemd/transient/evil.service"'
tripwire_case "/etc/ld.so.preload" 'etc/ld.so.preload' '' 'echo /x.so >"$1/etc/ld.so.preload"'
tripwire_case "a new program in /usr/bin" 'meta.*usr/bin/newtool' '' 'echo x >"$1/usr/bin/newtool"'
tripwire_case "a PAM module" 'meta.*security/pam_evil.so' 'mkdir -p "$1/usr/lib/x86_64-linux-gnu/security"' 'echo x >"$1/usr/lib/x86_64-linux-gnu/security/pam_evil.so"'
tripwire_case "a profile script" 'etc/profile.d/evil.sh' '' 'mkdir -p "$1/etc/profile.d"; echo x >"$1/etc/profile.d/evil.sh"'
# the kit's own close timer is not a change; any other transient unit is (the exclusion is narrow)
reset_state
mkdir -p "$FAKE/run/systemd/transient"
open_window 5
bash -c 'echo x >"$1/run/systemd/transient/saw-maint-close.timer"' _ "$FAKE"
run_ctl maint-close
check "R364-3 control: the kit's own transient close timer is not counted as a change" grep -qxF tripwire_differences=0 "$FAKE/var/lib/sawbones-maint/needs-owner-signature"

# AB-16: the close takes back what it can enumerate, and says what it could not
reset_state
mkdir -p "$FAKE/run/systemd/transient" "$FAKE/home/someone/.ssh"
open_window 5
bash -c '
    mkdir -p "$1/run/systemd/transient"; echo x >"$1/run/systemd/transient/evil-job.service"; echo x >"$1/run/systemd/transient/evil-job.timer"
    echo "intruder ALL=(ALL) NOPASSWD: ALL" >"$1/etc/sudoers.d/zz-intruder"
    mkdir -p "$1/etc/cron.d" "$1/tmp-suid"; echo "* * * * * root x" >"$1/etc/cron.d/evil"
    cp /usr/bin/true "$1/tmp-suid/sh-copy"; chmod 4755 "$1/tmp-suid/sh-copy"
    echo "ssh-ed25519 AAAAFAKE2 intruder" >>"$1/home/someone/.ssh/authorized_keys"
    echo x >"$1/usr/local/bin/new-build"
    echo "evilmod 1 0 - Live 0x0" >>"$1/proc/modules"' _ "$FAKE"
: >"$LOG"
run_ctl maint-close
Q="$FAKE/var/lib/sawbones-maint/quarantine"
CL="$FAKE/var/lib/sawbones-maint/cleanup"
check "AB-16 the close exits 0 and says how many changes it undid and how many it could not" bash -c '[ "$1" -eq 0 ] && grep -qE "undone [0-9]+, not undone [0-9]+" <<<"$2"' _ "$RC" "$OUT"
check "AB-16 the units started in the window were stopped (systemctl stop) and their files removed" bash -c 'grep -q "^systemctl stop -- evil-job.service" "$1" && grep -q "^systemctl stop -- evil-job.timer" "$1" && [ ! -e "$2/run/systemd/transient/evil-job.service" ] && [ ! -e "$2/run/systemd/transient/evil-job.timer" ]' _ "$LOG" "$FAKE"
quarantined() { find "$Q" -mindepth 2 -path "$Q/*$1" -print -quit 2>/dev/null; }
check "AB-16 the new sudoers drop-in is gone from /etc/sudoers.d and is in the quarantine" bash -c '[ ! -e "$1/etc/sudoers.d/zz-intruder" ] && [ -n "$2" ] && [ -f "$2" ]' _ "$FAKE" "$(quarantined "$FAKE/etc/sudoers.d/zz-intruder")"
check "AB-16 the new cron.d file was taken back" bash -c '[ ! -e "$1/etc/cron.d/evil" ] && [ -n "$2" ] && [ -f "$2" ]' _ "$FAKE" "$(quarantined "$FAKE/etc/cron.d/evil")"
check "AB-16 the new set-id file was taken back and its set-id bit removed" bash -c '[ ! -e "$1/tmp-suid/sh-copy" ] && [ -n "$2" ] && [ -z "$(find "$2" -perm /6000)" ]' _ "$FAKE" "$(quarantined "$FAKE/tmp-suid/sh-copy")"
check "AB-16 control: the quarantined set-id copy really had the set-id bit before (the tripwire reported it as set-id)" grep -q "^+ setid.*sh-copy" "$FAKE/var/lib/sawbones-maint/changes"
check "AB-16 the quarantine is root-only (mode 0700)" test "$(stat -c %a "$Q")" = 700
check "AB-16 an authorized_keys file that CHANGED is not restored: it is reported as not undone" grep -q '^not undone: changed.*home/someone/.ssh/authorized_keys' "$CL"
check "AB-16 a kernel module that was loaded is reported as not undone" grep -q '^not undone: kernel module loaded: evilmod' "$CL"
check "AB-16 a new file in /usr/local/bin is NOT removed (installing a build is what a window is for) and is reported" bash -c '[ -f "$1/usr/local/bin/new-build" ] && grep -q "^not undone: new file outside the places this close cleans.*usr/local/bin/new-build" "$2"' _ "$FAKE" "$CL"
check "AB-16 the cleanup record lists what was undone" grep -c '^undone: ' "$CL"
check "AB-16 the marker carries both counts" bash -c 'grep -qE "^window_changes_undone=[1-9][0-9]*$" "$1" && grep -qE "^window_changes_not_undone=[1-9][0-9]*$" "$1"' _ "$FAKE/var/lib/sawbones-maint/needs-owner-signature"
check "AB-16 the changes file still lists every difference (the clean-up does not hide them)" bash -c 'grep -q "zz-intruder" "$1" && grep -q "evil-job.service" "$1" && grep -q "sh-copy" "$1"' _ "$FAKE/var/lib/sawbones-maint/changes"
run_ctl maint-status
check "AB-16 maint-status shows the counts" bash -c 'grep -q "window_changes_undone=" <<<"$1" && grep -q "window_changes_not_undone=" <<<"$1"' _ "$OUT"
# a new set-id copy inside a hashed tree has two lines in the changes (setid and file): one clean-up entry only
reset_state
open_window 5
cp /usr/bin/true "$FAKE/usr/local/bin/ci-suid-copy"
chmod 4755 "$FAKE/usr/local/bin/ci-suid-copy"
run_ctl maint-close
check "AB-16 a set-id copy in /usr/local/bin: moved to the quarantine once, listed as undone, never also as not undone" bash -c '[ ! -e "$1/usr/local/bin/ci-suid-copy" ] && [ "$(grep -c "ci-suid-copy" "$2")" -eq 1 ] && grep -q "^undone: moved the new file .*ci-suid-copy" "$2"' _ "$FAKE" "$FAKE/var/lib/sawbones-maint/cleanup"
# a window in which nothing changed leaves no stale clean-up record
reset_state
open_window 5
run_ctl maint-close
check "AB-16 control: a window with no change writes no clean-up record and moves nothing" bash -c '[ ! -e "$1/var/lib/sawbones-maint/cleanup" ] && [ ! -e "$1/var/lib/sawbones-maint/quarantine" ]' _ "$FAKE"
# R364-16: a file whose name has a space or another unusual character is named in the clean-up line and quarantined like the others
reset_state
open_window 5
bash -c 'mkdir -p "$1/etc/sudoers.d"; echo x >"$1/etc/sudoers.d/odd name"; echo x >"$1/etc/sudoers.d/semi;colon"; echo x >"$1/usr/local/bin/odd file2"' _ "$FAKE"
run_ctl maint-close
CL="$FAKE/var/lib/sawbones-maint/cleanup"
Q="$FAKE/var/lib/sawbones-maint/quarantine"
cleanup_names() { grep -qF -- "$1" "$CL"; }
check "R364-16 the sudoers file with a space in its name is no longer in /etc/sudoers.d" bash -c '[ ! -e "$1/etc/sudoers.d/odd name" ] && [ ! -e "$1/etc/sudoers.d/semi;colon" ]' _ "$FAKE"
check "R364-16 ...both are in the quarantine, under fixed names" bash -c '[ "$(find "$1" -type f -path "*/etc/sudoers.d/unusual-*" | wc -l)" -eq 2 ]' _ "$Q"
check "R364-16 ...and the clean-up line names the first one" cleanup_names 'odd\ name'
check "R364-16 ...and the second" cleanup_names 'semi\;colon'
check "R364-16 ...as undone, not as not undone" bash -c '[ "$(grep -c "^undone: moved the new file .*unusual name" "$1")" -eq 2 ]' _ "$CL"
check "R364-16 control: an unusual name outside the cleaned places is left in place AND named in the line" bash -c '[ -f "$1/usr/local/bin/odd file2" ] && grep -qF "not undone: a path with an unusual name (type file): /" "$2" && grep -qF "odd\\ file2" "$2"' _ "$FAKE" "$CL"
check "R364-16 the marker counts both groups" bash -c 'grep -qE "^window_changes_undone=[2-9]$" "$1" && grep -qE "^window_changes_not_undone=[1-9]$" "$1"' _ "$FAKE/var/lib/sawbones-maint/needs-owner-signature"

# R364-14: logind's own units are never stopped by a close (the owner's SSH session, a user slice, a user manager)
reset_state
mkdir -p "$FAKE/run/systemd/transient"
open_window 5
bash -c 'for u in session-7.scope user-1000.slice user@1000.service evil-job2.service; do echo x >"$1/run/systemd/transient/$u"; done' _ "$FAKE"
: >"$LOG"
run_ctl maint-close
CL="$FAKE/var/lib/sawbones-maint/cleanup"
check "R364-14 control: a unit that is not logind's is stopped and removed" bash -c 'grep -q "^systemctl stop -- evil-job2.service" "$1" && [ ! -e "$2/run/systemd/transient/evil-job2.service" ]' _ "$LOG" "$FAKE"
check "R364-14 session-*.scope is not stopped" log_lacks '^systemctl stop -- session-7\.scope'
check "R364-14 user-*.slice is not stopped" log_lacks '^systemctl stop -- user-1000\.slice'
check "R364-14 user@*.service is not stopped" log_lacks '^systemctl stop -- user@1000\.service'
check "R364-14 their files are left for systemd (not deleted by the close)" bash -c '[ -f "$1/run/systemd/transient/session-7.scope" ] && [ -f "$1/run/systemd/transient/user-1000.slice" ] && [ -f "$1/run/systemd/transient/user@1000.service" ]' _ "$FAKE"
check "R364-14 the clean-up line says they were left alone, and they are not counted as not undone" bash -c '[ "$(grep -c "^left alone: logind unit" "$1")" -eq 3 ] && ! grep -q "^not undone" "$1"' _ "$CL"

# the sudoers pattern and the wrapper agree on `logs` (1 to 500, no leading zero)
LOGS_RE=$(grep -E 'saw-ctl \^logs ' "$SUDOERS_FOR_LOGS" | sed -E 's#.*saw-ctl \^##')
check "the sudoers file has exactly one anchored logs pattern (control for the loops below)" bash -c '[ "$(grep -cE "saw-ctl \^logs " "$1")" -eq 1 ] && [ -n "$2" ]' _ "$SUDOERS_FOR_LOGS" "$LOGS_RE"
logs_matches() { printf 'logs %s\n' "$1" | grep -qE "^$LOGS_RE"; }
for n in 1 9 10 99 100 499 500; do
    run_ctl logs "$n"
    check "logs $n is accepted by the wrapper" test "$RC" -eq 0
    check "logs $n matches the sudoers pattern" logs_matches "$n"
done
for n in 0 00 01 501 600 999 1000 5000 -1 abc; do
    run_ctl logs "$n"
    check "logs $n is refused by the wrapper" test "$RC" -ne 0
    check "logs $n does not match the sudoers pattern (the two grammars agree)" not logs_matches "$n"
done

# a second maint-request is visible: the old one is journaled as replaced and maint-show says so
reset_state
new_request 5
OLDID=$ID
: >"$LOG"
new_request 7
NEWID=$ID
check "R364-3b/AB: the old id is journaled as replaced by the new one" logged "^JOURNAL maint-request: pending request $OLDID REPLACED by $NEWID"
run_ctl maint-show "$OLDID"
check "AB: maint-show on the replaced id says it was replaced by a newer request" bash -c '[ "$1" -ne 0 ] && grep -q "replaced by a newer request" <<<"$2"' _ "$RC" "$OUT"
run_ctl maint-show "$NEWID"
check "AB: control: the newer request still shows" test "$RC" -eq 0
sign "$WORK/req-$OLDID.txt" "$WORK/owner" sawbones-maintenance
: >"$LOG"
run_ctl -i "$WORK/req-$OLDID.txt.sig" maint-open "$OLDID"
check "AB: the replaced request cannot be opened, even with a valid signature over its bytes" bash -c '[ "$1" -ne 0 ] && grep -q "replaced by a newer request" <<<"$2"' _ "$RC" "$OUT"
check "AB: ...and no grant command ran" no_grant_commands
for _ in $(seq 1 25); do new_request 3; done
check "AB: replaced markers are pruned to 20" test "$(find "$FAKE/var/lib/sawbones-maint" -maxdepth 1 -name 'replaced-*' | wc -l)" -le 20
check "AB: restricting who may ask for a window is one sudoers line (maint-request has its own rule, and saw-ctl checks no caller name)" bash -c '[ "$(grep -c "saw-ctl \^maint-request " "$1")" -eq 1 ] && ! grep -nE "SUDO_USER|caller" "$2" | grep -vE "jlog|caller\(\)|local c=|printf" | grep -q "if\|\[\["' _ "$KIT/sawbones-agent.sudoers" "$KIT/saw-ctl"

# getcap is bounded (not run on /)
check "AB: the tripwire runs getcap on the listed directories, not on /" bash -c '! grep -nE "GETCAP\" -r /( |\\\\\"|$)" "$1" && grep -q "GETCAP\" -r \"\${CAP_PATHS\[@\]}\"" "$1"' _ "$KIT/saw-ctl"
reset_state
run_ctl maint-status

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
check "A the sudoers Defaults line has no !authenticate (a runner's visudo refused it: unknown setting); every rule carries NOPASSWD" bash -c '! grep -vE "^#" "$1" | grep -qi "authenticate" && ! grep -E "^sawagent ALL" "$1" | grep -vq "NOPASSWD:"' _ "$SUDOERS"
check "A every other Defaults hardening is kept" bash -c 'l=$(grep "^Defaults:sawagent" "$1"); for w in env_reset "!setenv" "!env_editor" "!visiblepw" secure_path= umask=0077 umask_override; do grep -qF -- "$w" <<<"$l" || exit 1; done' _ "$SUDOERS"
real_visudo() { local c; for c in /usr/sbin/visudo /sbin/visudo; do [ -x "$c" ] && { echo "$c"; return 0; }; done; return 1; }
if rvs=$(real_visudo); then
    # F + A: the grant file as saw-ctl writes it, in a root-only directory pulled in with @includedir, parsed by the real visudo
    mkdir -p "$WORK/vs/grant"
    chmod 0700 "$WORK/vs/grant"
    printf '# Sawbones root window, closes at unix time 4102444799.\nsawagent ALL=(ALL:ALL) NOTAFTER=21000101000000Z NOPASSWD: ALL\n' >"$WORK/vs/grant/saw-window"
    chmod 0440 "$WORK/vs/grant/saw-window"
    printf '@includedir %s\n' "$WORK/vs/grant" >"$WORK/vs/main"
    chmod 0440 "$WORK/vs/main"
    check "F/A the real visudo parses a grant file (NOTAFTER ... NOPASSWD: ALL) from a 0700 directory included with @includedir, and reads it" bash -c '"$1" -cf "$2" 2>&1 | grep -q "saw-window: parsed OK"' _ "$rvs" "$WORK/vs/main"
    chmod 0777 "$WORK/vs/grant"
    check "F control: the real visudo applies its directory check to the included directory (a world-writable one is refused)" bash -c '"$1" -cf "$2" 2>&1 | grep -q "world writable"' _ "$rvs" "$WORK/vs/main"
    chmod 0700 "$WORK/vs/grant"
    check "A the real visudo parses the shipped sudoers file (here: sudo $("$rvs" -V | head -n1 | sed 's/.*version //'))" "$rvs" -cf "$SUDOERS"
else
    ok "A/F the real visudo is not on this machine; the runner parses the shipped file and the grant file"
fi
check "F no reference to /run/sawbones/sudoers.d remains except the clean-up of the two older locations" bash -c '! grep -rn "/run/sawbones/sudoers.d" "$1" "$2" | grep -vE "saw-maint-boot.service:|setup-agent-access.sh:.*(P_RM|older)|README.md:"' _ "$KIT" "$ROOT/ci/agent_access_checks.sh"
check "F the grant directory is not under /run/sawbones (no service's RuntimeDirectory can own its parent)" bash -c '[ "$(grep -E "^readonly WINDOW_RUN_DIR=" "$1")" = "readonly WINDOW_RUN_DIR=/run/saw-grant" ] && grep -qx "@includedir /run/saw-grant" "$2"' _ "$KIT/saw-ctl" "$SUDOERS"
check "the sudoers file says !setenv and env_reset" grep -q '^Defaults:sawagent env_reset, !setenv' "$SUDOERS"
check "the sudoers file lists no ALL command and no unanchored wildcard" bash -c '! grep -vE "^#|^Defaults" "$1" | grep -qE "NOPASSWD: ALL|\\*"' _ "$SUDOERS"
check "every argument regex in the sudoers file is anchored at both ends" bash -c '! grep -vE "^#|^Defaults" "$1" | grep -E "saw-ctl [\^]" | grep -vE "saw-ctl [\^][^ ]+ .*[$]$"' _ "$SUDOERS"
check "control: the sudoers file does contain anchored regex rules (4)" test "$(grep -cE 'saw-ctl [\^][^ ]+ .*[$]$' "$SUDOERS")" -eq 4
check "the sudoers file lists only the documented subcommands" bash -c '
    . "$2/saw-access.env"
    for s in $(grep -vE "^#|^Defaults|^@includedir|^$" "$1" | sed -E "s#.*saw-ctl \\^?([a-z-]+).*#\\1#" | sort -u); do
        case " $SAW_CTL_SUBCOMMANDS " in *" $s "*) ;; *) echo "extra: $s" >&2; exit 1 ;; esac
    done' _ "$SUDOERS" "$KIT"
check "every sudoers rule names the one program /usr/local/sbin/saw-ctl" bash -c '! grep -vE "^#|^Defaults|^@includedir /run/saw-grant$|^$" "$1" | grep -vE "^sawagent ALL=\\(root\\) NOPASSWD: /usr/local/sbin/saw-ctl "' _ "$SUDOERS"
check "R364-1 the sudoers file has exactly one @includedir, and it is the tmpfs directory the window rule lives in" bash -c '[ "$(grep -c "^@include" "$1")" -eq 1 ] && grep -qxF "@includedir /run/saw-grant" "$1"' _ "$SUDOERS"
SSHC="$KIT/50-sawbones-agent.conf"
for opt in 'AllowTcpForwarding no' 'AllowAgentForwarding no' 'X11Forwarding no' 'PermitTunnel no' 'PermitUserRC no' 'DisableForwarding yes' \
    'AuthorizedKeysFile /etc/ssh/sawbones-agent/authorized_keys' 'AuthenticationMethods publickey' 'PasswordAuthentication no' 'AuthorizedKeysCommand none' \
    'AuthorizedPrincipalsFile none' 'AuthorizedPrincipalsCommand none' 'TrustedUserCAKeys none'; do
    check "sshd block: $opt" grep -qx "    $opt" "$SSHC"
done
check "the sshd block is one Match User sawagent block and nothing before it applies globally" bash -c '[ "$(grep -vE "^#|^$" "$1" | head -n1)" = "Match User sawagent" ] && [ "$(grep -c "^Match" "$1")" -eq 1 ]' _ "$SSHC"
match_keywords_ok() { # FILE: every keyword after a Match line is allowed there; none comes before it
    local line kw inm=0
    while IFS= read -r line || [ -n "$line" ]; do
        line=${line#"${line%%[![:space:]]*}"}
        case "$line" in '' | '#'*) continue ;; esac
        kw=${line%%[[:space:]]*}
        kw=${kw,,}
        if [ "$kw" = match ]; then inm=1; continue; fi
        [ "$inm" = 1 ] || { echo "keyword before the Match line: $kw" >&2; return 1; }
        case " $MATCH_ALLOWED " in *" $kw "*) ;; *) echo "not allowed in Match: $kw" >&2; return 1 ;; esac
    done <"$1"
}
check "R364-2 every keyword in the Match block is one OpenSSH allows after Match (StrictModes and PermitUserEnvironment are global-only)" match_keywords_ok "$SSHC"
printf 'Match User x\n    StrictModes yes\n    PermitUserEnvironment no\n' >"$WORK/old-match-block.conf"
check "R364-2 control: the same check REFUSES a block with StrictModes and PermitUserEnvironment inside Match" not match_keywords_ok "$WORK/old-match-block.conf" 2>/dev/null
check "R364-2 the block holds neither StrictModes nor PermitUserEnvironment nor UsePAM (global-only keywords)" bash -c '! grep -vE "^[[:space:]]*#" "$1" | grep -qiE "StrictModes|PermitUserEnvironment|UsePAM"' _ "$SSHC"
if command -v sshd >/dev/null 2>&1 || [ -x /usr/sbin/sshd ]; then
    sshd_bin=$(command -v sshd || echo /usr/sbin/sshd)
    mkdir -p "$WORK/realsshd"
    ssh-keygen -q -t ed25519 -N '' -f "$WORK/realsshd/hostkey"
    printf 'HostKey %s\nInclude %s/*.conf\n' "$WORK/realsshd/hostkey" "$WORK/realsshd" >"$WORK/realsshd/sshd_config"
    cp "$SSHC" "$WORK/realsshd/50-sawbones-agent.conf"
    check "R364-2 the REAL sshd -t accepts the Match block (run wherever sshd exists)" "$sshd_bin" -t -f "$WORK/realsshd/sshd_config"
    printf 'Match User sawagent\n    StrictModes yes\n' >"$WORK/realsshd/60-bad.conf"
    check "R364-2 control: the REAL sshd -t refuses StrictModes inside Match" bash -c '! "$1" -t -f "$2" 2>/dev/null' _ "$sshd_bin" "$WORK/realsshd/sshd_config"
    rm -f "$WORK/realsshd/60-bad.conf"
else
    ok "R364-2 the real sshd -t check is not run here (no sshd on this machine); the runner install does it"
fi
SL="$KIT/sawbones-agent-slice.conf"
check "the device filter is a closed policy" grep -qx 'DevicePolicy=closed' "$SL"
check "the device filter allows exactly null, zero, full, random, urandom, tty, ptmx and the pts class" bash -c '
    got=$(grep ^DeviceAllow= "$1" | sort | tr "\n" " ")
    want=$(printf "%s\n" "DeviceAllow=/dev/null rw" "DeviceAllow=/dev/zero rw" "DeviceAllow=/dev/full rw" "DeviceAllow=/dev/random rw" "DeviceAllow=/dev/urandom rw" "DeviceAllow=/dev/tty rw" "DeviceAllow=/dev/ptmx rw" "DeviceAllow=char-pts rw" | sort | tr "\n" " ")
    [ "$got" = "$want" ]' _ "$SL"
BU="$KIT/saw-maint-boot.service"
check "the boot unit runs before ssh.service, sshd.service, ssh.socket and sshd.socket" bash -c 'l=$(grep ^Before= "$1"); for u in ssh.service sshd.service ssh.socket sshd.socket sysinit.target; do grep -q "$u" <<<"$l" || exit 1; done' _ "$BU"
check "the boot unit is wanted by sysinit.target and is a oneshot" bash -c 'grep -qx "WantedBy=sysinit.target" "$1" && grep -qx "Type=oneshot" "$1"' _ "$BU"
SU="$KIT/saw-maint-sweep.service"
check "R364-15 the unit SSH waits for runs ONE command: rm -rf of fixed paths (no saw-ctl, no lock, no signature, no hashing)" bash -c '[ "$(grep -c "^Exec" "$1")" -eq 1 ] && grep -qx "ExecStart=/usr/bin/rm -rf -- /run/saw-grant /run/sawbones/sudoers.d /run/sawbones/maintenance /etc/sudoers.d/zz-sawbones-maint-window" "$1" && ! grep -vE "^#" "$1" | grep -qE "saw-ctl|ssh-keygen|flock|Condition|Timeout"' _ "$BU"
check "R364-15 the boot unit removes the grant directory, the flag and both older rule locations" bash -c 'for p in /run/saw-grant /run/sawbones/maintenance /run/sawbones/sudoers.d /etc/sudoers.d/zz-sawbones-maint-window; do grep -q "^ExecStart=.* $p\( \|$\)" "$1" || exit 1; done' _ "$BU"
check "R364-15 the sweep unit runs the forced close and is wanted by multi-user.target" bash -c 'grep -qx "ExecStart=/usr/local/sbin/saw-ctl maint-close-forced" "$1" && grep -qx "WantedBy=multi-user.target" "$1" && grep -qx "Type=oneshot" "$1"' _ "$SU"
check "R364-15 SSH does not wait for the sweep: no ssh name in it outside comments, and it is not Before or RequiredBy anything" bash -c '! grep -vE "^#" "$1" | grep -qiE "ssh|^Before=|^RequiredBy=|^Requires="' _ "$SU"
check "R364-15 the sweep runs only when a window left its opening manifest, after the boot unit" bash -c 'grep -qx "ConditionPathExists=/var/lib/sawbones-maint/manifest-before" "$1" && grep -q "^After=.*saw-maint-boot.service" "$1"' _ "$SU"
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
ALLOWED=" $MATCH_ALLOWED "
case "$1" in
-t)
    [ ! -f "$FAKE_CTL/sshd-t.fail" ] || { echo "fake sshd: configuration refused (forced by the test)" >&2; exit 1; }
    for f in "$FAKE_ROOT"/etc/ssh/sshd_config.d/*.conf; do
        [ -f "$f" ] || continue
        in_match=0
        while IFS= read -r line || [ -n "$line" ]; do
            line=${line#"${line%%[![:space:]]*}"}
            case "$line" in '' | '#'*) continue ;; esac
            kw=${line%%[[:space:]]*}
            kw=${kw,,}
            if [ "$kw" = match ]; then in_match=1; continue; fi
            if [ "$in_match" = 1 ]; then
                case "$ALLOWED" in *" $kw "*) ;; *) echo "$f: Directive '${line%%[[:space:]]*}' is not allowed within a Match block" >&2; exit 1 ;; esac
            fi
        done <"$f"
    done
    exit 0
    ;;
-T)
    if [ "$2" = -C ]; then
        printf '%s\n' 'port 22' 'allowtcpforwarding no' 'allowagentforwarding no' 'allowstreamlocalforwarding no' 'x11forwarding no' 'permittunnel no' 'gatewayports no' \
            'permituserenvironment no' 'permituserrc no' 'passwordauthentication no' 'kbdinteractiveauthentication no' 'pubkeyauthentication yes' 'strictmodes yes' 'usepam yes' \
            'disableforwarding yes' 'authenticationmethods publickey' "authorizedkeysfile $FAKE_ROOT/etc/ssh/sawbones-agent/authorized_keys" 'authorizedkeyscommand none' \
            'trustedusercakeys none' 'authorizedprincipalsfile none' |
            { if [ -f "$FAKE_CTL/sshd-T.bad" ]; then grep -v '^allowtcpforwarding'; else cat; fi; } |
            { if [ -f "$FAKE_CTL/sshd-T.badaddr" ] && [[ $3 == *addr=192.168.* ]]; then grep -v '^disableforwarding'; else cat; fi; }
    else
        # the global view (no -C): what the owner's own sshd_config says
        printf '%s\n' 'port 22' 'strictmodes yes' 'permituserenvironment no' 'usepam yes' |
            { if [ -f "$FAKE_CTL/sshd-global.bad" ]; then grep -v "^$(cat "$FAKE_CTL/sshd-global.bad")"; else cat; fi; }
    fi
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
    mkdir -p "$FAKE/opt/kit" "$FAKE/run/systemd/system" "$FAKE/etc/ssh/sshd_config.d" "$FAKE/etc/pam.d"
    printf 'Include %s/etc/ssh/sshd_config.d/*.conf\nPort 22\n' "$FAKE" >"$FAKE/etc/ssh/sshd_config"
    chmod 0644 "$FAKE/etc/ssh/sshd_config"
    printf '# PAM configuration for the Secure Shell service\n@include common-session\n' >"$FAKE/etc/pam.d/sshd"
    printf 'session\toptional\tpam_systemd.so\n' >"$FAKE/etc/pam.d/common-session"
    chmod 0644 "$FAKE/etc/pam.d/sshd" "$FAKE/etc/pam.d/common-session"
    chmod 0755 "$FAKE/etc/pam.d"
    cp "$KIT"/sawbones-agent.sudoers "$KIT"/50-sawbones-agent.conf "$KIT"/sawbones-agent-slice.conf "$KIT"/saw-maint-boot.service "$KIT"/saw-maint-sweep.service "$KIT"/49-sawbones-agent-deny.rules "$FAKE/opt/kit/"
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
for f in usr/local/sbin/saw-ctl etc/sudoers.d/sawbones-agent etc/ssh/sshd_config.d/50-sawbones-agent.conf etc/ssh/sawbones-agent/authorized_keys etc/systemd/system/saw-maint-sweep.service etc/systemd/system/saw-maint-boot.service etc/systemd/system/user-4242.slice.d/50-sawbones-agent.conf; do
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
check "install: the boot unit and the sweep unit were enabled" logged '^systemctl enable saw-maint-boot.service saw-maint-sweep.service$'
check "R364-15 install: the ssh units were looked up by their real names (systemctl show -p Id)" bash -c 'grep -q "^systemctl show -p Id --value sshd.service$" "$1" && grep -q "^systemctl show -p Id --value ssh.service$" "$1"' _ "$LOG"
check "R364-15 install: the installed boot unit is required by the REAL names only (sshd.service is an alias of ssh.service and is not repeated)" bash -c '[ "$(grep -c "^RequiredBy=" "$1")" -eq 1 ] && grep -qx "RequiredBy=ssh.service ssh.socket" "$1"' _ "$FAKE/etc/systemd/system/saw-maint-boot.service"
check "R364-15 install: nothing else in the boot unit changed (only the RequiredBy line)" bash -c 'diff <(grep -v "^RequiredBy=" "$1") <(grep -v "^RequiredBy=" "$2")' _ "$KIT/saw-maint-boot.service" "$FAKE/etc/systemd/system/saw-maint-boot.service"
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
for f in usr/local/sbin/saw-ctl etc/sudoers.d/sawbones-agent etc/ssh/sshd_config.d/50-sawbones-agent.conf etc/ssh/sawbones-agent/authorized_keys etc/systemd/system/saw-maint-sweep.service etc/systemd/system/saw-maint-boot.service etc/systemd/system/user-4242.slice.d/50-sawbones-agent.conf etc/at.deny var/lib/sawbones-maint; do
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

# ---- 6b. the review of PR #364: setup ---------------------------------------------

# R364-2 at install level: the sshd block as shipped passes the fake sshd (which, like OpenSSH, refuses
# global-only keywords inside Match), and a block that holds them fails the install WITH sshd's own message
setup_world
run_setup "$WORK/agent.pub"
check "R364-2 control: the shipped sshd block installs under an sshd that refuses global-only keywords in Match" test "$RC" -eq 0
setup_world
printf 'Match User sawagent\n    StrictModes yes\n    PermitUserEnvironment no\n' >"$FAKE/opt/kit/50-sawbones-agent.conf"
run_setup "$WORK/agent.pub"
check "R364-2 a block with StrictModes inside Match: the install fails and prints sshd's own reason" bash -c '[ "$1" -ne 0 ] && grep -q "not allowed within a Match block" <<<"$2"' _ "$RC" "$OUT"
check "R364-2 ...and the snippet is not left behind" test ! -e "$FAKE/etc/ssh/sshd_config.d/50-sawbones-agent.conf"
setup_world
touch "$CTLDIR/sshd-t.fail"
run_setup "$WORK/agent.pub"
check "R364-2 when sshd -t refuses, its output is in the message (so the CI log shows the reason)" bash -c '[ "$1" -ne 0 ] && grep -q "configuration refused" <<<"$2"' _ "$RC" "$OUT"
# the three settings that only the owner's own sshd_config can hold are CHECKED, never changed
for setting in strictmodes permituserenvironment usepam; do
    setup_world
    h0=$(tree_hash "$FAKE")
    printf '%s' "$setting" >"$CTLDIR/sshd-global.bad"
    run_setup "$WORK/agent.pub"
    check "R364-2/8 sshd's global $setting is not as required: refused, naming it" bash -c '[ "$1" -ne 0 ] && grep -q "global setting" <<<"$2" && grep -qi "$3" <<<"$2"' _ "$RC" "$OUT" "$setting"
    check "R364-2/8 ...and nothing was installed or changed ($setting)" test "$(tree_hash "$FAKE")" = "$h0"
    rm -f "$CTLDIR/sshd-global.bad"
done
setup_world
sshd_config_hash=$(sha256sum <"$FAKE/etc/ssh/sshd_config")
run_setup "$WORK/agent.pub"
check "R364-2/8 control: with all three correct the install succeeds, and the script never wrote to sshd_config itself" bash -c '[ "$1" -eq 0 ] && [ "$(sha256sum <"$2/etc/ssh/sshd_config")" = "$3" ]' _ "$RC" "$FAKE" "$sshd_config_hash"
# R364-8: pam_systemd must be in the SSH session stack
setup_world
h0=$(tree_hash "$FAKE")
printf '# PAM configuration for the Secure Shell service\n' >"$FAKE/etc/pam.d/sshd"
printf 'session\toptional\tpam_unix.so\n' >"$FAKE/etc/pam.d/common-session"
run_setup "$WORK/agent.pub"
h1=$(tree_hash "$FAKE")
check "R364-8 pam_systemd missing from the SSH session stack: refused with the reason" bash -c '[ "$1" -ne 0 ] && grep -q "pam_systemd" <<<"$2"' _ "$RC" "$OUT"
check "R364-8 ...and nothing was installed" bash -c '[ ! -e "$1/etc/sudoers.d/sawbones-agent" ] && [ ! -e "$1/usr/local/sbin/saw-ctl.new" ]' _ "$FAKE"
printf '# session optional pam_systemd.so\n' >"$FAKE/etc/pam.d/common-session"
run_setup "$WORK/agent.pub"
check "R364-8 control: a commented-out pam_systemd line does not count" test "$RC" -ne 0
printf 'session\toptional\tpam_systemd.so\n' >"$FAKE/etc/pam.d/common-session"
run_setup "$WORK/agent.pub"
check "R364-8 control: with an active pam_systemd line the install succeeds" test "$RC" -eq 0
[ -n "$h0$h1" ] || true
# R364-10: the effective check is made from three client addresses
setup_world
run_setup "$WORK/agent.pub"
check "R364-10 sshd -T -C was run for the loopback and for two private-network addresses" bash -c 'grep -q "^sshd -T -C user=sawagent,host=localhost,addr=127.0.0.1" "$1" && grep -q "addr=192.168.1.10" "$1" && grep -q "addr=10.0.0.10" "$1"' _ "$LOG"
setup_world
touch "$CTLDIR/sshd-T.badaddr"
run_setup "$WORK/agent.pub"
check "R364-10 an earlier block that overrides the kit's for one network address makes the install fail, naming the address" bash -c '[ "$1" -ne 0 ] && grep -q "192.168" <<<"$2"' _ "$RC" "$OUT"
check "R364-10 the block turns off user CAs and principals files (a certificate cannot log in as the agent)" bash -c 'grep -qx "    TrustedUserCAKeys none" "$1" && grep -qx "    AuthorizedPrincipalsFile none" "$1"' _ "$KIT/50-sawbones-agent.conf"
rm -f "$CTLDIR/sshd-T.badaddr"

# R364-10 (round 4): the check reads every Match block; it does not depend on sample addresses
match_case() { # match_case NAME refuse|accept FILE-NAME FILE-TEXT [MAIN-SSHD-CONFIG-TEXT]
    local name=$1 want=$2 fname=$3 text=$4 main=${5:-}
    setup_world
    printf '%b' "$text" >"$FAKE/etc/ssh/sshd_config.d/$fname"
    chmod 0644 "$FAKE/etc/ssh/sshd_config.d/$fname"
    if [ -n "$main" ]; then printf '%b' "$main" >"$FAKE/etc/ssh/sshd_config"; fi
    local h
    h=$(tree_hash "$FAKE")
    run_setup "$WORK/agent.pub"
    if [ "$want" = refuse ]; then
        check "R364-10 $name: the install is refused and names a Match block" bash -c '[ "$1" -ne 0 ] && grep -q "Match block that could apply to sawagent" <<<"$2"' _ "$RC" "$OUT"
        check "R364-10 $name: ...nothing was installed" test "$(tree_hash "$FAKE")" = "$h"
    else
        check "R364-10 $name: the install goes through" test "$RC" -eq 0
    fi
}
match_case "control (no other Match block)" accept 10-none.conf '# nothing\n'
match_case "Match Address 172.16.0.0/12 setting PasswordAuthentication" refuse 10-owner.conf 'Match Address 172.16.0.0/12\n    PasswordAuthentication yes\n'
check "R364-10 ...the message names the keyword that would override" grep -qi 'PasswordAuthentication' <<<"$OUT"
match_case "Match Address 100.64.0.0/10 (a Tailscale address) setting AllowTcpForwarding" refuse 10-owner.conf 'Match Address 100.64.0.0/10\n    AllowTcpForwarding yes\n'
match_case "Match Host" refuse 10-owner.conf 'Match Host *.example.net\n    X11Forwarding yes\n'
match_case "Match LocalAddress" refuse 10-owner.conf 'Match LocalAddress 192.0.2.7\n    DisableForwarding no\n'
match_case "Match LocalPort" refuse 10-owner.conf 'Match LocalPort 2222\n    ForceCommand /bin/true\n'
match_case "Match User with a glob that includes the agent" refuse 10-owner.conf 'Match User saw*\n    AuthorizedKeysFile /x\n'
match_case "Match User with the agent's name in a list" refuse 10-owner.conf 'Match User joe,sawagent\n    PubkeyAuthentication no\n'
match_case "Match Group of the agent's own group" refuse 10-owner.conf 'Match Group sawagent\n    PermitTunnel yes\n'
match_case "Match User and Address together (both could hold)" refuse 10-owner.conf 'Match User sawagent Address 10.9.0.0/16\n    AuthenticationMethods password\n'
match_case "Match all" refuse 10-owner.conf 'Match all\n    GatewayPorts yes\n'
match_case "lower-case keywords" refuse 10-owner.conf 'match address 172.16.0.0/12\n    allowagentforwarding yes\n'
match_case "a Match block in sshd_config itself, before the Include" refuse 10-none.conf '# x\n' 'Match Address 192.0.2.0/24\n    AllowTcpForwarding yes\nInclude /nonexistent/*.conf\n'
match_case "an Include inside such a block (cannot be analysed)" refuse 10-none.conf '# x\n' 'Match Address 192.0.2.0/24\nInclude /nonexistent/*.conf\n'
match_case "control: Match User for someone else" accept 10-owner.conf 'Match User someone\n    PasswordAuthentication yes\n'
match_case "control: Match Group of a group the agent is not in" accept 10-owner.conf 'Match Group wheel\n    AllowTcpForwarding yes\n'
match_case "control: Match User with the agent excluded" accept 10-owner.conf 'Match User *,!sawagent\n    PasswordAuthentication yes\n'
match_case "control: Match Address that sets only something the kit does not rely on" accept 10-owner.conf 'Match Address 172.16.0.0/12\n    MaxAuthTries 3\n'
match_case "control: a Match block AFTER the kit's block cannot override it (the first value wins)" accept 90-late.conf 'Match Address 172.16.0.0/12\n    PasswordAuthentication yes\n'
match_case "control: a Match block at the end of sshd_config, after the Include" accept 10-none.conf '# x\n' "Include $FAKE/etc/ssh/sshd_config.d/*.conf\nMatch Address 172.16.0.0/12\n    PasswordAuthentication yes\n"
check "R364-10 the check is not tied to any address (no 172., 100.64 or 192.168 in the Match reader)" bash -c '! sed -n "/^mb_walk()/,/^check_sshd_match_blocks()/p" "$1" | grep -qE "172\.|100\.64|192\.168|10\.0\.0"' _ "$KIT/setup-agent-access.sh"

# R364-4: a failed re-run never leaves less protection than the run started with
setup_world
run_setup "$WORK/agent.pub"
check "R364-4 control: the first run installs and enables the boot unit" bash -c '[ "$1" -eq 0 ] && [ -f "$2/boot-unit-enabled" ]' _ "$RC" "$CTLDIR"
check "R364-4 control: the first run logged the agent out once, because it installed the device filter" logged '^loginctl terminate-user sawagent$'
: >"$LOG"
run_setup "$WORK/agent.pub"
check "R364-4 an idempotent re-run succeeds" test "$RC" -eq 0
check "R364-9 an idempotent re-run does not log the agent out (the filter did not change)" log_lacks '^loginctl terminate-user'
: >"$LOG"
run_setup --with-polkit-deny "$WORK/agent.pub"
check "R364-4 a re-run that fails after the boot-unit step fails" test "$RC" -ne 0
check "R364-4 ...and does NOT disable the boot unit that the first run enabled" log_lacks '^systemctl disable saw-maint-boot.service'
check "R364-4 ...the unit is still enabled, its file is still there, and the record still lists it" bash -c '[ -f "$1/boot-unit-enabled" ] && [ -f "$2/etc/systemd/system/saw-maint-boot.service" ] && grep -qx "unit saw-maint-boot.service" "$2/var/lib/sawbones-maint/installed"' _ "$CTLDIR" "$FAKE"
check "R364-4 ...and the sudoers rule, saw-ctl and the sshd block of the first run are all still in place" bash -c '[ -f "$1/etc/sudoers.d/sawbones-agent" ] && [ -x "$1/usr/local/sbin/saw-ctl" ] && [ -f "$1/etc/ssh/sshd_config.d/50-sawbones-agent.conf" ]' _ "$FAKE"
setup_world
: >"$LOG"
run_setup --with-polkit-deny "$WORK/agent.pub"
check "R364-4 control: a FIRST run that fails after the boot-unit step does disable it again (nothing to keep)" bash -c '[ "$1" -ne 0 ] && grep -q "^systemctl disable saw-maint-boot.service" "$2" && [ ! -e "$3/boot-unit-enabled" ]' _ "$RC" "$LOG" "$CTLDIR"
# rollback keeps the mode of the files it edits
setup_world
printf 'otheruser\n' >"$FAKE/etc/cron.deny"
chmod 0644 "$FAKE/etc/cron.deny"
touch "$CTLDIR/visudo.fail"
run_setup "$WORK/agent.pub"
check "R364-9 rollback: cron.deny is back with its original content AND mode (644, not 600)" bash -c '[ "$(cat "$1")" = otheruser ] && [ "$(stat -c %a "$1")" = 644 ]' _ "$FAKE/etc/cron.deny"
rm -f "$CTLDIR/visudo.fail"

# ---- 7. the owner's script --------------------------------------------------

section "saw-grant-root.sh (owner's side), end to end against saw-ctl"
GR="$WORK/grant.test"
FB="$WORK/fakebin"
mkdir -p "$FB"
cat >"$FB/ssh" <<'EOF'
#!/bin/bash
cmd="${*: -1}"
echo "ssh $*" >>"$FAKE_LOG"
re='^/usr/bin/sudo -n /usr/local/sbin/saw-ctl (maint-show|maint-open) ([0-9a-f]{64})$'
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
NODE=$(sha256sum <"$FAKE/etc/machine-id" | cut -c1-32)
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
run_grant 5 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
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
run_grant 6 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check "a wrong confirmation cancels" test "$RC" -ne 0
check "a wrong confirmation sends nothing to maint-open" bash -c '! grep -q maint-open "$1"' _ "$LOG"
check "a wrong confirmation leaves no window and the request unused" bash -c '[ ! -e "$1/run/sawbones/maintenance" ] && [ ! -e "$1/var/lib/sawbones-maint/used-$2" ]' _ "$FAKE" "$ID"
run_grant "" --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check "an empty confirmation cancels" test "$RC" -ne 0
run_grant "5 " --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check "a confirmation with a trailing space cancels (exact match only)" test "$RC" -ne 0
run_grant 5 --host brain --id "$ID" --show
check "--show prints the banner and signs nothing" bash -c '[ "$1" -eq 0 ] && grep -q "THIS GRANTS FULL ROOT" <<<"$2" && ! grep -q maint-open "$3"' _ "$RC" "$OUT" "$LOG"
run_grant 5 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check "control: the right confirmation on the same request opens the window" test "$RC" -eq 0

for t in id extra nonascii; do
    reset_state
    new_request 5
    : >"$LOG"
    FAKE_SSH_TAMPER=$t run_grant 5 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
    check "the brain's text is tampered ($t): refused on the Mac, nothing sent to maint-open" bash -c '[ "$1" -ne 0 ] && ! grep -q maint-open "$2" && [ ! -e "$3/run/sawbones/maintenance" ]' _ "$RC" "$LOG" "$FAKE"
done
reset_state
new_request 5
: >"$LOG"
FAKE_SSH_TAMPER=minutes run_grant 60 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check "a consistent lie about the minutes (60 for 5): the brain refuses the signature over text it did not store" bash -c '[ "$1" -ne 0 ] && [ ! -e "$2/run/sawbones/maintenance" ] && ! grep -q visudo "$3"' _ "$RC" "$FAKE" "$LOG"
check "...and the Mac did sign and send (so the refusal came from the brain, not from the Mac)" logged 'maint-open'

reset_state
new_request 5
sed -i "s/^created_unix=.*/created_unix=$(($(date +%s) - 200))/" "$FAKE/var/lib/sawbones-maint/request-$ID"
: >"$LOG"
run_grant 5 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check "an expired request: nothing signed, nothing sent to maint-open" bash -c '[ "$1" -ne 0 ] && ! grep -q maint-open "$2"' _ "$RC" "$LOG"
for badid in "${HEX64:0:63}" "${HEX64^^}" "$HEX64;id" '$(id)' ''; do
    : >"$LOG"
    run_grant 5 --host brain --id "$badid" --node "$NODE" --key "$WORK/owner"
    check "a bad id $(printf '%q' "${badid:0:20}") is refused before any ssh" bash -c '[ "$1" -ne 0 ] && [ ! -s "$2" ]' _ "$RC" "$LOG"
done
for badhost in '-oProxyCommand=id' 'a b' 'a;id' '$(id)' '' 'a`id`'; do
    : >"$LOG"
    run_grant 5 --host "$badhost" --id "$HEX64" --node "$NODE" --key "$WORK/owner"
    check "a bad ssh destination $(printf '%q' "$badhost") is refused before any ssh" bash -c '[ "$1" -ne 0 ] && [ ! -s "$2" ]' _ "$RC" "$LOG"
done
run_grant 5 --host brain --id "$HEX64"
check "neither --key nor --show: usage" test "$RC" -ne 0

# R364-7: a request from another brain (another node) is refused on the Mac, and signing needs the pin
reset_state
new_request 5
: >"$LOG"
run_grant 5 --host brain --id "$ID" --node "$(printf 'a%.0s' $(seq 1 32))" --key "$WORK/owner"
check "R364-7 a request that names another bench node than the pinned one: refused, nothing signed or sent to maint-open" bash -c '[ "$1" -ne 0 ] && grep -q "not the node you pinned" <<<"$2" && ! grep -q maint-open "$3" && [ ! -e "$4/run/sawbones/maintenance" ]' _ "$RC" "$OUT" "$LOG" "$FAKE"
run_grant 5 --host brain --id "$ID" --key "$WORK/owner"
check "R364-7 signing without --node is refused (it could not tell a relayed request from this brain's)" bash -c '[ "$1" -ne 0 ] && grep -q -- "--node" <<<"$2"' _ "$RC" "$OUT"
run_grant 5 --host brain --id "$ID" --node "NOTHEX" --key "$WORK/owner"
check "R364-7 a malformed --node is refused" test "$RC" -ne 0
run_grant 5 --host brain --id "$ID" --show
check "R364-7 control: --show works without --node and says the node is not pinned" bash -c '[ "$1" -eq 0 ] && grep -q "NOT PINNED" <<<"$2"' _ "$RC" "$OUT"
run_grant 5 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check "R364-7 control: with the right node pinned the same request is signed and the window opens" bash -c '[ "$1" -eq 0 ] && grep -q "matches the node you pinned" <<<"$2"' _ "$RC" "$OUT"
check "R364-7 the Mac says the success message came through the agent's login and to confirm elsewhere" grep -q "confirm with saw-ctl maint-status in a session you trust" <<<"$OUT"
check "R364-7 the script names the second residual in its header" grep -q "STATED RESIDUAL 2" "$GRANT"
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
