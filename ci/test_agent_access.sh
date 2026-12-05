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

# check_sh NAME ARGS...: like check, but the body of a child bash (its $1, $2... are ARGS) is read from
# standard input, as a quoted here-document, so it needs no quoting of its own (R364-24: no shellcheck
# directive is needed for the dollar signs in it).
check_sh() {
    local name=$1 body
    shift
    body=$(cat)
    check "$name" bash -c "$body" _ "$@"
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

# write_fake_sudo DEST: `sudo -V` answers like the implementation the test selects; anything else is logged
# (the setup test replaces this fake with one that also answers `sudo -l`).
write_fake_sudo() {
    cat >"$1" <<'EOF'
#!/bin/bash
if [ "$1" = -V ]; then
    case "${FAKE_SUDO_STYLE:-c}" in
    rs) echo "sudo-rs 0.2.13" ;;
    *) echo "Sudo version ${FAKE_SUDO_VERSION:-1.9.16p2}"; echo "Sudoers policy plugin version ${FAKE_SUDO_VERSION:-1.9.16p2}" ;;
    esac
    exit 0
fi
echo "sudo $*" >>"$FAKE_LOG"
exit 0
EOF
    chmod +x "$1"
}
# write_fake_usermod DEST: logs, can be made to fail, and keeps the account-expiry field (8) of the agent's /etc/shadow line.
write_fake_usermod() {
    cat >"$1" <<'EOF'
#!/bin/bash
echo "usermod $*" >>"$FAKE_LOG"
[ ! -f "$FAKE_CTL/usermod.fail" ] || exit 1
[ ! -f "$FAKE_CTL/usermod.noop" ] || exit 0 # exits 0 and changes nothing (the account is then not expired when read back)
if [ "$1" = --expiredate ]; then
    exp=$2
    [ "$exp" != -1 ] || exp=""
    sh="$FAKE_ROOT/etc/shadow"
    # like shadow-utils: the previous contents become /etc/shadow-
    cp -p "$sh" "$sh-"
    { grep -v '^sawagent:' "$sh" || true; echo "sawagent:*:19000:0:99999:7::$exp:"; } >"$sh.new"
    chmod --reference="$sh" "$sh.new"
    mv -f "$sh.new" "$sh"
    echo "SHADOW-EXPIRE=[$exp]" >>"$FAKE_LOG"
fi
exit 0
EOF
    chmod +x "$1"
}

make_fakes() {
    local b="$FAKE/usr/bin" s="$FAKE/usr/sbin"
    link_real "$b" timeout stat mv rm mkdir mktemp chmod od head wc tr cut sort comm find sha256sum sync flock sleep readlink install cmp grep rmdir touch
    cat >"$b/systemctl" <<'EOF'
#!/bin/bash
echo "systemctl $*" >>"$FAKE_LOG"
echo "ENV SYSTEMD_PAGER=[${SYSTEMD_PAGER-unset}] PAGER=[${PAGER-unset}] SYSTEMD_LESS=[${SYSTEMD_LESS-unset}]" >>"$FAKE_LOG"
case "$*" in
"show -p ControlGroup --value user-4242.slice") echo /user.slice/user-4242.slice; exit 0 ;;
"stop saw-maint-close.timer"*) [ ! -f "$FAKE_CTL/timer-stop.fail" ] || exit 1 ;;
"enable saw-maint-boot.service"*) : >"$FAKE_CTL/boot-unit-enabled" ;;
"disable saw-maint-boot.service"*) rm -f "$FAKE_CTL/boot-unit-enabled" ;;
"show -p LoadState --value saw-maint-sweep.service") cat "$FAKE_CTL/sweep-loadstate" 2>/dev/null || echo loaded; exit 0 ;;
"show -p Result --value saw-maint-sweep.service") cat "$FAKE_CTL/sweep-result" 2>/dev/null || echo success; exit 0 ;;
"show -p LoadState --value ssh.service" | "show -p LoadState --value sshd.service" | "show -p LoadState --value ssh.socket") echo loaded; exit 0 ;;
"show -p LoadState --value sshd.socket") echo not-found; exit 0 ;;
"show -p Id --value ssh.service" | "show -p Id --value sshd.service") echo ssh.service; exit 0 ;; # sshd.service is an alias of ssh.service
"show -p Id --value ssh.socket") echo ssh.socket; exit 0 ;;
"mask "*) : >"$FAKE_CTL/masked.$2" ;;
"unmask "*) rm -f "$FAKE_CTL/masked.$2" ;;
"show -p LoadState --value systemd-soft-reboot.service" | "show -p LoadState --value soft-reboot.target") if [ -f "$FAKE_CTL/masked.${5}" ]; then echo masked; else echo loaded; fi; exit 0 ;;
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
# `visudo -V` answers like the implementation the test selects (FAKE_SUDO_STYLE=rs: sudo-rs; FAKE_SUDO_VERSION: classic version)
if [ "$1" = -V ]; then
    case "${FAKE_SUDO_STYLE:-c}" in
    rs) echo "visudo-rs 0.2.13" ;;
    *) echo "visudo version ${FAKE_VISUDO_VERSION:-${FAKE_SUDO_VERSION:-1.9.16p2}}"; echo "Configuration options: --fake" ;;
    esac
    exit 0
fi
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
if [ "$1 $2" = "-u sawbones" ]; then [ -f "$FAKE_CTL/bench-uid" ] || exit 1; cat "$FAKE_CTL/bench-uid"; exit 0; fi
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
    cat >"$s/sshd" <<'EOF'
#!/bin/bash
# what saw-ctl asks sshd (round 7, R364-31): sshd -T -C user=sawagent,... Switches: sshd-T.fail (refused), sshd-T.keysfile
# (AuthorizedKeysFile says this), sshd-T.keyscmd (an AuthorizedKeysCommand is set), sshd-T.drop (this keyword is missing)
echo "sshd $*" >>"$FAKE_LOG"
if [ "$1" = -T ] && [ "$2" = -C ]; then
    [ ! -f "$FAKE_CTL/sshd-T.fail" ] || exit 1
    printf '%s\n' 'port 22' 'allowtcpforwarding no' 'allowagentforwarding no' 'allowstreamlocalforwarding no' 'x11forwarding no' 'permittunnel no' 'gatewayports no' \
        'permituserenvironment no' 'permituserrc no' 'passwordauthentication no' 'kbdinteractiveauthentication no' 'pubkeyauthentication yes' 'strictmodes yes' 'usepam yes' \
        'disableforwarding yes' 'authenticationmethods publickey' "authorizedkeysfile $(cat "$FAKE_CTL/sshd-T.keysfile" 2>/dev/null || echo "$FAKE_ROOT/run/saw-agent-keys/%u")" \
        "authorizedkeyscommand $(cat "$FAKE_CTL/sshd-T.keyscmd" 2>/dev/null || echo none)" 'trustedusercakeys none' 'authorizedprincipalsfile none' |
        { if [ -f "$FAKE_CTL/sshd-T.drop" ]; then grep -v "^$(cat "$FAKE_CTL/sshd-T.drop") "; else cat; fi; }
fi
exit 0
EOF
    cat >"$s/getcap" <<'EOF'
#!/bin/bash
echo "getcap $*" >>"$FAKE_LOG"
[ ! -f "$FAKE_CTL/getcap.sleep" ] || sleep "$(cat "$FAKE_CTL/getcap.sleep")"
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
    write_fake_sudo "$b/sudo"
    write_fake_usermod "$s/usermod"
    cat >"$b/loginctl" <<'EOF'
#!/bin/bash
# logind knows: session 7 (user 1000, scope session-7.scope), session 8 (the agent, uid 4242), user 1000 (slice and manager)
echo "loginctl $*" >>"$FAKE_LOG"
case "$*" in
"show-session 7 -p Scope --value") echo session-7.scope ;;
"show-session 7 -p User --value") echo 1000 ;;
"show-session 8 -p Scope --value") echo session-8.scope ;;
"show-session 8 -p User --value") echo 4242 ;;
"show-user 1000 -p Slice --value") echo user-1000.slice ;;
"show-user 1000 -p Service --value") echo user@1000.service ;;
*) echo "Failed to get session/user: no such session or user" >&2; exit 1 ;;
esac
EOF
    chmod +x "$b"/loginctl "$b"/systemctl "$b"/journalctl "$b"/systemd-run "$s"/visudo "$b"/logger "$b"/id "$b"/pkill "$b"/pgrep "$s"/getcap "$b"/findmnt "$b"/date "$b"/ssh-keygen "$s"/sshd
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
    printf 'root:!:19000::::::\nsawagent:*:19000:0:99999:7:::\n' >"$FAKE/etc/shadow"
    printf 'root ALL=(ALL:ALL) ALL\n' >"$FAKE/etc/sudoers"
    printf 'no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-user-rc ssh-ed25519 AAAAFAKEKEYBLOB\n' >"$FAKE/etc/sawbones/agent.pub"
    chmod 0600 "$FAKE/etc/sawbones/agent.pub"
    printf 'ssh-ed25519 AAAAFAKE someone@x\n' >"$FAKE/home/someone/.ssh/authorized_keys"
    printf 'cdc_acm 1 0 - Live 0x0\nusbcore 2 1 - Live 0x0\n' >"$FAKE/proc/modules"
    printf 'fake saw-bench binary\n' >"$FAKE/usr/local/bin/saw-bench"
    chmod 0755 "$FAKE/usr/local/bin/saw-bench"
    printf '#!/bin/sh\n' >"$FAKE/usr/local/sbin/saw-ctl"
    chmod 0755 "$FAKE/usr/local/sbin/saw-ctl"
    make_fakes
    printf 'sawbones-owner namespaces="sawbones-maintenance" %s\n' "$(cut -d' ' -f1,2 "$WORK/owner.pub")" >"$FAKE/etc/sawbones/maint_allowed_signers"
    chmod 0644 "$FAKE/etc/sawbones/maint_allowed_signers"
    printf 'sawbones-owner-unlock namespaces="sawbones-agent-unlock" %s\n' "$(cut -d' ' -f1,2 "$WORK/unlock.pub")" >"$FAKE/etc/sawbones/unlock_allowed_signers"
    chmod 0644 "$FAKE/etc/sawbones/unlock_allowed_signers"
    rm -f "$CTLDIR"/*
    : >"$CTLDIR/masked.systemd-soft-reboot.service" # R364-41
    : >"$CTLDIR/masked.soft-reboot.target" # : the installer masks the soft-reboot units
    BOOT_ACTIVE=0
    "$CTL" sshd-record >/dev/null 2>&1 || true # what the installer does: the sshd configuration as it is now
    rm -rf "$FAKE/var/lib/sawbones-maint" # the lock directory sshd-record made: a fresh machine has none
    : >"$LOG"
}

# xform SRC DST: copy with only the constants block rewritten.
xform() {
    sed -e "s#^readonly REQUIRE_EUID=0#readonly REQUIRE_EUID=$MYUID#" \
        -e "s#^readonly ROOT_UID=0#readonly ROOT_UID=$MYUID#" \
        -e "s#^readonly LOCK_WAIT=30#readonly LOCK_WAIT=2#" \
        -e "s#^readonly SCAN_STEP_SECONDS=240#readonly SCAN_STEP_SECONDS=2#" \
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
ssh-keygen -q -t ed25519 -N '' -C 'synthetic unlock' -f "$WORK/unlock"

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
check_sh "saw-ctl and setup read no test or override variable (no FAKE_, no SAW_ default expansion)" "$KIT/saw-ctl" "$KIT/setup-agent-access.sh" <<'SH'
! grep -nE "FAKE|\\$\\{SAW_[A-Z_]*:?[-=]" "$1" "$2"
SH
check_sh "saw-access.env agrees with saw-ctl and setup (every path)" "$KIT" <<'SH'

    set -e
    . "$1/saw-access.env"
    for pair in "SAW_AGENT_USER:AGENT_USER" "SAW_FLAG:FLAG_FILE" "SAW_WINDOW_SUDOERS:WINDOW_DROPIN" "SAW_ALLOWED_SIGNERS:ALLOWED_SIGNERS" \
        "SAW_ACCEPTED_BUILD:ACCEPTED_FILE" "SAW_MAINT_DIR:MAINT_DIR" "SAW_NAMESPACE:NAMESPACE" "SAW_SIGNER_IDENTITY:SIGNER_IDENTITY" \
        "SAW_RESIGN_MARKER:RESIGN_MARKER" "SAW_TRIPWIRE_CHANGES:CHANGES_FILE" "SAW_CTL:SAW_CTL_PATH" "SAW_BENCH_BIN:SAW_BENCH_BIN" \
        "SAW_REQUEST_VALID_SECONDS:VALID_SECONDS" "SAW_CLOSE_TIMER:CLOSE_TIMER" "SAW_CLOSE_SERVICE:CLOSE_SERVICE" "SAW_SERVICE:SERVICE_UNIT" "SAW_WINDOW_RUN_DIR:WINDOW_RUN_DIR" \
        "SAW_AGENT_KEY_STORE:KEY_STORE" "SAW_AGENT_KEYS_RUN_DIR:KEY_PUB_DIR" "SAW_AGENT_KEYS_PUBLISHED:KEY_PUB_FILE" "SAW_WINDOW_MARKER_DIR:MARKER_DIR" "SAW_WINDOW_MARKER:MARKER_FILE" \
        "SAW_UNLOCK_NAMESPACE:UNLOCK_NAMESPACE" "SAW_UNLOCK_IDENTITY:UNLOCK_IDENTITY" "SAW_UNLOCK_SIGNERS:UNLOCK_SIGNERS" "SAW_SSHD_RECORD:SSHD_RECORD"; do
        a=${pair%%:*}; b=${pair#*:}
        eval "va=\${$a}"
        grep -qE "^readonly $b=$va\$" "$1/saw-ctl" || { echo "saw-ctl: $b != $va" >&2; exit 1; }
    done
    for pair in "SAW_AGENT_USER:AGENT_USER" "SAW_AGENT_HOME:AGENT_HOME" "SAW_CTL:SAW_CTL_DEST" "SAW_AGENT_SUDOERS:SUDOERS_DEST" "SAW_SSHD_SNIPPET:SSHD_SNIPPET" \
        "SAW_AGENT_KEY_STORE:KEY_STORE" "SAW_AGENT_KEYS_RUN_DIR:KEY_PUB_DIR" "SAW_AGENT_KEYS_PATTERN:KEY_PUB_PATTERN" "SAW_WINDOW_MARKER_DIR:MARKER_DIR" "SAW_CRON_DENY:CRON_DENY" "SAW_AT_DENY:AT_DENY" "SAW_POLKIT_RULE:POLKIT_RULE" \
        "SAW_BOOT_UNIT_FILE:BOOT_UNIT_DEST" "SAW_BOOT_UNIT:BOOT_UNIT_NAME" "SAW_INSTALL_RECORD:RECORD" "SAW_MAINT_DIR:MAINT_DIR" "SAW_SLICE_DROPIN_NAME:SLICE_DROPIN_NAME" "SAW_WINDOW_RUN_DIR:GRANT_DIR" "SAW_SWEEP_UNIT:SWEEP_UNIT_NAME" "SAW_SWEEP_UNIT_FILE:SWEEP_UNIT_DEST" "SAW_SSHD_RECORD:SSHD_RECORD"; do
        a=${pair%%:*}; b=${pair#*:}
        eval "va=\${$a}"
        grep -qE "^readonly $b=$va\$" "$1/setup-agent-access.sh" || { echo "setup: $b != $va" >&2; exit 1; }
    done
SH

# ---- 1. the argument grammar ------------------------------------------------

section "saw-ctl: argument grammar (each hostile input refused with the fixed message, nothing run)"
LONG=$(printf 'a%.0s' $(seq 1 10000))
HEX64=$(printf 'a%.0s' $(seq 1 64))
declare -a HOSTILE_NUM=(
    '' ' ' '-1' '0' '00' '05' '+5' '5.0' '1e2' '0x10' ' 5' '5 ' '5;id' '5 id' '5&&id' '5|id' $'$(id)' $'`id`' $'${IFS}' '5'$'\n' '5'$'\n''6' $'\n5'
    '../5' '/5' '-n' '--help' '--' '-- 5' '501' '5000' '99999999999999999999' "$LONG" $'\xd9\xa3' $'\xef\xbc\x91\xef\xbc\x92' "'5'" '"5"' '5#' '*' '?' '[5]' '{5,6}' '~'
)
declare -a HOSTILE_ID=(
    '' "${HEX64:0:63}" "${HEX64}a" "${HEX64^^}" "A${HEX64:1}" "${HEX64:0:63}g" "${HEX64:0:62}/a" '../../etc/passwd' "../${HEX64:0:61}" "-${HEX64:1}"
    "${HEX64:0:32}"$'\n'"${HEX64:0:31}" "${HEX64}"$'\n' "$HEX64 x" "$HEX64;id" $'$(id)' "$LONG" "${HEX64:0:62}"$'\xc3\xa9' "${HEX64:0:30}.${HEX64:0:33}" '-h' '--' "'${HEX64}'"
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
for s in '' STATUS 'status;id' status' ' ' status' '-h' '--help' help install install-build ../status /bin/sh 'logs 5' $'status\n' $'$(id)'; do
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
printf '%s\n' "echo BASH_ENV-RAN >>\"\$FAKE_CTL/bashenv\"" >"$WORK/evil.sh"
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
check_sh "maint-request prints a 64-hex id" "$ID" <<'SH'
[[ $1 =~ ^[0-9a-f]{64}$ ]]
SH
RF="$FAKE/var/lib/sawbones-maint/request-$ID"
check_sh "the request file is root-owned, mode 0400, a regular file" "$RF" "$MYUID" <<'SH'
[ -f "$1" ] && [ ! -L "$1" ] && [ "$(stat -c "%a %u" "$1")" = "400 $2" ]
SH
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
check_sh "the node line never shows the machine id itself" "$RF" <<'SH'
! grep -q 0123456789abcdef0123456789abcdef "$1"
SH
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
check_sh "the root rule is for sawagent only, mode 0440, and expires at the closing time (NOTAFTER, UTC)" "$FAKE/run/saw-grant/saw-window" "$FAKE/run/sawbones/maintenance" <<'SH'

    closes=$(sed -n "s/^closes_unix=//p" "$2")
    want=$(date -u -d "@$closes" +%Y%m%d%H%M%SZ)
    grep -qxF "sawagent ALL=(ALL:ALL) NOTAFTER=$want NOPASSWD: ALL" "$1" && [ "$(stat -c %a "$1")" = 440 ]
SH
check_sh "R364-1 the root rule is under /run/saw-grant (a reboot clears it) and not under /etc/sudoers.d" "$FAKE" <<'SH'
[ -f "$1/run/saw-grant/saw-window" ] && [ -z "$(ls "$1/etc/sudoers.d" | grep -i window)" ]
SH
check_sh "the flag exists and holds the closing time and the request" "$FAKE/run/sawbones/maintenance" "$ID" <<'SH'
grep -qE "^closes_unix=[0-9]{10}$" "$1" && grep -qxF "request=$2" "$1"
SH
check "the flag is mode 0644" test "$(stat -c %a "$FAKE/run/sawbones/maintenance")" = 644
check "at the moment ssh-keygen verified, the request was already marked used" logged '^STATE-AT-VERIFY used=1 request=0 flag=0 dropin=0$'
check "ssh-keygen verified with the fixed identity and the maintenance namespace" logged '^ssh-keygen -Y verify -f .*/maint_allowed_signers -I sawbones-owner -n sawbones-maintenance -s '
check_sh "the order is: verify, then the timer, then the sudoers check" "$LOG" <<'SH'

    v=$(grep -n "^ssh-keygen -Y verify" "$1" | cut -d: -f1); t=$(grep -n "^systemd-run" "$1" | cut -d: -f1); s=$(grep -n "^visudo -cf" "$1" | cut -d: -f1)
    [ -n "$v" ] && [ -n "$t" ] && [ -n "$s" ] && [ "$v" -lt "$t" ] && [ "$t" -lt "$s" ]
SH
check "the timer is scheduled for the window with one-second accuracy" logged '^systemd-run --quiet --unit=saw-maint-close --on-active=[0-9]+s --timer-property=AccuracySec=1s .* maint-close-forced$'
check "the sudoers rule was validated with visudo -cf before it was moved" logged '^visudo -cf .*/run/saw-grant/\.saw-window\.'
check_sh "no temporary file is left in the sudoers directory" "$FAKE/run/saw-grant" <<'SH'
[ -z "$(ls -A "$1" | grep -E "^\\.saw")" ]
SH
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
check_sh "...and nothing is left: no root rule, no flag, no manifest" "$FAKE" <<'SH'
[ ! -e "$1/run/saw-grant/saw-window" ] && [ ! -e "$1/run/sawbones/maintenance" ] && [ ! -e "$1/var/lib/sawbones-maint/manifest-before" ]
SH
check "...and the sudoers rule was never validated or moved in (the timer comes first)" log_lacks '^visudo'
reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
touch "$CTLDIR/visudo.fail"
run_ctl -i "$REQ.sig" maint-open "$ID"
check "if visudo refuses the rule the open fails" test "$RC" -ne 0
check_sh "...and nothing is left: no root rule, no flag, no temporary file" "$FAKE" <<'SH'
[ ! -e "$1/run/saw-grant/saw-window" ] && [ ! -e "$1/run/sawbones/maintenance" ] && [ -z "$(ls -A "$1/etc/sudoers.d" | grep "^\\.saw")" ]
SH
check_sh "...and the timer that was scheduled was stopped" "$LOG" <<'SH'
grep -c "^systemctl stop saw-maint-close.timer" "$1" | grep -qv "^0$"
SH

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
check_sh "the re-sign marker exists, root-owned, mode 0600" "$M" "$MYUID" <<'SH'
[ -f "$1" ] && [ "$(stat -c "%a %u" "$1")" = "600 $2" ]
SH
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
check_sh "the tripwire does NOT report the file it never changed (control)" "$C" <<'SH'
! grep -q "etc/machine-id\|etc/passwd" "$1"
SH
check "the marker counts the differences" grep -qE '^tripwire_differences=[5-9]$' "$M"
check "the journal got one close line with the count" logged '^JOURNAL maint-close: window closed .*tripwire differences: [5-9]'
run_ctl maint-status
check_sh "maint-status shows the window closed and the difference count" "$OUT" <<'SH'
grep -q "^window: closed" <<<"$1" && grep -qE "tripwire_differences=[5-9]" <<<"$1"
SH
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
check_sh "with the accepted hash equal, the marker says yes and shows both hashes" "$FAKE/var/lib/sawbones-maint/needs-owner-signature" "$(sha256sum <"$FAKE/usr/local/bin/saw-bench" | cut -d' ' -f1)" <<'SH'
grep -qx build_matches_accepted=yes "$1" && [ "$(grep -c "$2" "$1")" -eq 2 ]
SH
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
check_sh "maint-close with no window open does nothing and says so" "$RC" "$OUT" <<'SH'
[ "$1" -eq 0 ] && grep -q "no window is open" <<<"$2"
SH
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
    check_sh "if the grant cannot be removed, maint-close fails and says so" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "could not be removed" <<<"$2"
SH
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
    read -r -a vargs <<<"$victim"
    block_on_pipe "${vargs[@]}"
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
check_sh "R364-1 (refused maint-open blocked on a full pipe) the forced close succeeds and the grant is gone" "$RC" <<'SH'
[ "$1" -eq 0 ]
SH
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
check_sh "R364-1 a maint-open waiting for a signature that never comes: the forced close still succeeds, grant gone" "$RC" <<'SH'
[ "$1" -eq 0 ]
SH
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
check_sh "R364-1 the root rule carries NOTAFTER (sudo itself stops honouring it) and lives under /run" "$FAKE/run/saw-grant/saw-window" <<'SH'
grep -qE "^sawagent ALL=\(ALL:ALL\) NOTAFTER=[0-9]{14}Z NOPASSWD: ALL$" "$1"
SH
check_sh "R364-1 the rule directory is root-only and the rule is not in /etc/sudoers.d" "$FAKE/run/saw-grant" "$FAKE/etc/sudoers.d" <<'SH'
[ "$(stat -c %a "$1")" = 700 ] && [ -z "$(ls "$2")" ]
SH
check_sh "R364-1 the grant is written before visudo's check of the final text, and removing it needs no lock (static: revoke_grant runs before take_lock in cmd_close)" "$KIT/saw-ctl" <<'SH'

    a=$(grep -n "^cmd_close()" "$1" | cut -d: -f1)
    r=$(awk -v a="$a" "NR>a && /revoke_grant/ {print NR; exit}" "$1"); t=$(awk -v a="$a" "NR>a && /take_lock/ {print NR; exit}" "$1")
    [ -n "$r" ] && [ -n "$t" ] && [ "$r" -lt "$t" ]
SH
run_ctl maint-close
# F: the grant directory must be root-only (0700); a wider one that already exists is refused and nothing is left
reset_state
mkdir -p "$FAKE/run/saw-grant"
chmod 0755 "$FAKE/run/saw-grant"
open_window 5 || true
check_sh "F a grant directory that exists with mode 0755 is refused: no window opens" "$RC" <<'SH'
[ "$1" -ne 0 ]
SH
check "F ...and no rule, no flag and no timer are left" no_window
check_sh "F control: a freshly created grant directory is mode 0700" "$FAKE" <<'SH'
rm -rf "$1/run/saw-grant"
SH
open_window 5
check_sh "F ...and the rule is written into it" "$FAKE" <<'SH'
[ "$(stat -c %a "$1/run/saw-grant")" = 700 ] && [ -f "$1/run/saw-grant/saw-window" ]
SH
run_ctl maint-close

# R364-5: the boot-time close removes the grant even when a later step fails; sshd waits for it
reset_state
open_window 5
chmod 0755 "$FAKE/var/lib/sawbones-maint"
run_ctl maint-close-forced
check_sh "R364-5 a forced close whose maintenance directory is untrusted fails, but the grant is already gone" "$RC" <<'SH'
[ "$1" -ne 0 ]
SH
check "R364-5 ...the grant and flag are gone" no_window
chmod 0700 "$FAKE/var/lib/sawbones-maint"
check_sh "R364-5 the boot unit is required by ssh (a rule that cannot be removed keeps sshd down)" "$KIT/saw-maint-boot.service" <<'SH'
grep -qE "^RequiredBy=.*ssh.service" "$1" && grep -qE "^RequiredBy=.*ssh.socket" "$1"
SH
reset_state
run_ctl maint-close-forced
check_sh "R364-5 a forced close with nothing open does nothing (no marker, no logout of anyone)" "$RC" "$FAKE" "$OUT" <<'SH'
[ "$1" -eq 0 ] && [ ! -e "$2/var/lib/sawbones-maint/needs-owner-signature" ] && grep -q "no window is open" <<<"$3"
SH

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
check_sh "R364-13 no /proc/N/stat errors reach the caller (a process that has gone is not an error)" "$OUT" <<'SH'
! grep -q "/proc/" <<<"$1"
SH
reset_state
open_window 5
sleep 300 &
STUBBORN2=$!
echo "$STUBBORN2" >"$CTLDIR/pgrep.alive"
follow_ctl
run_ctl maint-close
kill "$FOLLOW" 2>/dev/null || true
wait "$FOLLOW" 2>/dev/null || true
check_sh "R364-6 control: with a real survivor in the slice the same close still fails and names it" "$RC" "$LOG" <<'SH'
[ "$1" -ne 0 ] && grep -q "survived" "$2"
SH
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
    check_sh "R364-3 ...and the marker counts at least one difference ($1)" "$FAKE/var/lib/sawbones-maint/needs-owner-signature" <<'SH'
! grep -qxF tripwire_differences=0 "$1" && ! grep -qxF tripwire_differences=unknown "$1"
SH
}
tripwire_case "ssh-keygen (a program saw-ctl runs as root) replaced" 'prog.*usr/bin/ssh-keygen' '' $'printf "# replaced\\n" >>"$1/usr/bin/ssh-keygen"'
tripwire_case "visudo replaced" 'prog.*usr/sbin/visudo' '' $'printf "# replaced\\n" >>"$1/usr/sbin/visudo"'
tripwire_case "a root crontab" 'var/spool/cron/crontabs/root' '' $'mkdir -p "$1/var/spool/cron/crontabs"; echo "* * * * * x" >"$1/var/spool/cron/crontabs/root"'
tripwire_case "a polkit rule" 'etc/polkit-1/rules.d/00-evil.rules' '' $'mkdir -p "$1/etc/polkit-1/rules.d"; echo x >"$1/etc/polkit-1/rules.d/00-evil.rules"'
tripwire_case "/etc/sudo.conf" 'etc/sudo.conf' '' $'echo "Plugin x y" >"$1/etc/sudo.conf"'
tripwire_case "a PAM file" 'etc/pam.d/sshd' $'mkdir -p "$1/etc/pam.d"; echo a >"$1/etc/pam.d/sshd"' $'echo b >>"$1/etc/pam.d/sshd"'
tripwire_case "a unit in /usr/lib/systemd/system" 'usr/lib/systemd/system/evil.service' '' $'mkdir -p "$1/usr/lib/systemd/system"; echo x >"$1/usr/lib/systemd/system/evil.service"'
tripwire_case "a transient unit started with systemd-run" 'run/systemd/transient/evil.service' '' $'mkdir -p "$1/run/systemd/transient"; echo x >"$1/run/systemd/transient/evil.service"'
tripwire_case "/etc/ld.so.preload" 'etc/ld.so.preload' '' $'echo /x.so >"$1/etc/ld.so.preload"'
tripwire_case "a new program in /usr/bin" 'meta.*usr/bin/newtool' '' $'echo x >"$1/usr/bin/newtool"'
tripwire_case "a PAM module" 'meta.*security/pam_evil.so' $'mkdir -p "$1/usr/lib/x86_64-linux-gnu/security"' $'echo x >"$1/usr/lib/x86_64-linux-gnu/security/pam_evil.so"'
tripwire_case "a profile script" 'etc/profile.d/evil.sh' '' $'mkdir -p "$1/etc/profile.d"; echo x >"$1/etc/profile.d/evil.sh"'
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
check_sh "AB-16 the close exits 0 and says how many changes it undid and how many it could not" "$RC" "$OUT" <<'SH'
[ "$1" -eq 0 ] && grep -qE "undone [0-9]+, not undone [0-9]+" <<<"$2"
SH
check_sh "AB-16 the units started in the window were stopped (systemctl stop) and their files removed" "$LOG" "$FAKE" <<'SH'
grep -q "^systemctl stop -- evil-job.service" "$1" && grep -q "^systemctl stop -- evil-job.timer" "$1" && [ ! -e "$2/run/systemd/transient/evil-job.service" ] && [ ! -e "$2/run/systemd/transient/evil-job.timer" ]
SH
quarantined() { find "$Q" -mindepth 2 -path "$Q/*$1" -print -quit 2>/dev/null; }
check_sh "AB-16 the new sudoers drop-in is gone from /etc/sudoers.d and is in the quarantine" "$FAKE" "$(quarantined "$FAKE/etc/sudoers.d/zz-intruder")" <<'SH'
[ ! -e "$1/etc/sudoers.d/zz-intruder" ] && [ -n "$2" ] && [ -f "$2" ]
SH
check_sh "AB-16 the new cron.d file was taken back" "$FAKE" "$(quarantined "$FAKE/etc/cron.d/evil")" <<'SH'
[ ! -e "$1/etc/cron.d/evil" ] && [ -n "$2" ] && [ -f "$2" ]
SH
check_sh "AB-16 the new set-id file was taken back and its set-id bit removed" "$FAKE" "$(quarantined "$FAKE/tmp-suid/sh-copy")" <<'SH'
[ ! -e "$1/tmp-suid/sh-copy" ] && [ -n "$2" ] && [ -z "$(find "$2" -perm /6000)" ]
SH
check "AB-16 control: the quarantined set-id copy really had the set-id bit before (the tripwire reported it as set-id)" grep -q "^+ setid.*sh-copy" "$FAKE/var/lib/sawbones-maint/changes"
check "AB-16 the quarantine is root-only (mode 0700)" test "$(stat -c %a "$Q")" = 700
check "AB-16 an authorized_keys file that CHANGED is not restored: it is reported as not undone" grep -q '^not undone: changed.*home/someone/.ssh/authorized_keys' "$CL"
check "AB-16 a kernel module that was loaded is reported as not undone" grep -q '^not undone: kernel module loaded: evilmod' "$CL"
check_sh "AB-16 a new file in /usr/local/bin is NOT removed (installing a build is what a window is for) and is reported" "$FAKE" "$CL" <<'SH'
[ -f "$1/usr/local/bin/new-build" ] && grep -q "^not undone: new file outside the places this close cleans.*usr/local/bin/new-build" "$2"
SH
check "AB-16 the cleanup record lists what was undone" grep -c '^undone: ' "$CL"
check_sh "AB-16 the marker carries both counts" "$FAKE/var/lib/sawbones-maint/needs-owner-signature" <<'SH'
grep -qE "^window_changes_undone=[1-9][0-9]*$" "$1" && grep -qE "^window_changes_not_undone=[1-9][0-9]*$" "$1"
SH
check_sh "AB-16 the changes file still lists every difference (the clean-up does not hide them)" "$FAKE/var/lib/sawbones-maint/changes" <<'SH'
grep -q "zz-intruder" "$1" && grep -q "evil-job.service" "$1" && grep -q "sh-copy" "$1"
SH
run_ctl maint-status
check_sh "AB-16 maint-status shows the counts" "$OUT" <<'SH'
grep -q "window_changes_undone=" <<<"$1" && grep -q "window_changes_not_undone=" <<<"$1"
SH
# a new set-id copy inside a hashed tree has two lines in the changes (setid and file): one clean-up entry only
reset_state
open_window 5
cp /usr/bin/true "$FAKE/usr/local/bin/ci-suid-copy"
chmod 4755 "$FAKE/usr/local/bin/ci-suid-copy"
run_ctl maint-close
check_sh "AB-16 a set-id copy in /usr/local/bin: moved to the quarantine once, listed as undone, never also as not undone" "$FAKE" "$FAKE/var/lib/sawbones-maint/cleanup" <<'SH'
[ ! -e "$1/usr/local/bin/ci-suid-copy" ] && [ "$(grep -c "ci-suid-copy" "$2")" -eq 1 ] && grep -q "^undone: moved the new file .*ci-suid-copy" "$2"
SH
# a window in which nothing changed leaves no stale clean-up record
reset_state
open_window 5
run_ctl maint-close
check_sh "AB-16 control: a window with no change writes no clean-up record and moves nothing" "$FAKE" <<'SH'
[ ! -e "$1/var/lib/sawbones-maint/cleanup" ] && [ ! -e "$1/var/lib/sawbones-maint/quarantine" ]
SH
# R364-16: a file whose name has a space or another unusual character is named in the clean-up line and quarantined like the others
reset_state
open_window 5
bash -c 'mkdir -p "$1/etc/sudoers.d"; echo x >"$1/etc/sudoers.d/odd name"; echo x >"$1/etc/sudoers.d/semi;colon"; echo x >"$1/usr/local/bin/odd file2"' _ "$FAKE"
run_ctl maint-close
CL="$FAKE/var/lib/sawbones-maint/cleanup"
Q="$FAKE/var/lib/sawbones-maint/quarantine"
cleanup_names() { grep -qF -- "$1" "$CL"; }
check_sh "R364-16 the sudoers file with a space in its name is no longer in /etc/sudoers.d" "$FAKE" <<'SH'
[ ! -e "$1/etc/sudoers.d/odd name" ] && [ ! -e "$1/etc/sudoers.d/semi;colon" ]
SH
check_sh "R364-16 ...both are in the quarantine, under fixed names" "$Q" <<'SH'
[ "$(find "$1" -type f -path "*/etc/sudoers.d/unusual-*" | wc -l)" -eq 2 ]
SH
check "R364-16 ...and the clean-up line names the first one" cleanup_names 'odd\ name'
check "R364-16 ...and the second" cleanup_names 'semi\;colon'
check_sh "R364-16 ...as undone, not as not undone" "$CL" <<'SH'
[ "$(grep -c "^undone: moved the new file .*unusual name" "$1")" -eq 2 ]
SH
check_sh "R364-16 control: an unusual name outside the cleaned places is left in place AND named in the line" "$FAKE" "$CL" <<'SH'
[ -f "$1/usr/local/bin/odd file2" ] && grep -qF "not undone: a path with an unusual name (type file): /" "$2" && grep -qF "odd\\ file2" "$2"
SH
check_sh "R364-16 the marker counts both groups" "$FAKE/var/lib/sawbones-maint/needs-owner-signature" <<'SH'
grep -qE "^window_changes_undone=[2-9]$" "$1" && grep -qE "^window_changes_not_undone=[1-9]$" "$1"
SH

# R364-14: logind's own units are never stopped by a close (the owner's SSH session, a user slice, a user manager)
reset_state
mkdir -p "$FAKE/run/systemd/transient"
open_window 5
bash -c 'for u in session-7.scope user-1000.slice user@1000.service evil-job2.service; do echo x >"$1/run/systemd/transient/$u"; done' _ "$FAKE"
: >"$LOG"
run_ctl maint-close
CL="$FAKE/var/lib/sawbones-maint/cleanup"
check_sh "R364-14 control: a unit that is not logind's is stopped and removed" "$LOG" "$FAKE" <<'SH'
grep -q "^systemctl stop -- evil-job2.service" "$1" && [ ! -e "$2/run/systemd/transient/evil-job2.service" ]
SH
check "R364-14 session-*.scope is not stopped" log_lacks '^systemctl stop -- session-7\.scope'
check "R364-14 user-*.slice is not stopped" log_lacks '^systemctl stop -- user-1000\.slice'
check "R364-14 user@*.service is not stopped" log_lacks '^systemctl stop -- user@1000\.service'
check_sh "R364-14 their files are left for systemd (not deleted by the close)" "$FAKE" <<'SH'
[ -f "$1/run/systemd/transient/session-7.scope" ] && [ -f "$1/run/systemd/transient/user-1000.slice" ] && [ -f "$1/run/systemd/transient/user@1000.service" ]
SH
check_sh "R364-14 the clean-up line says they were left alone, and they are not counted as not undone" "$CL" <<'SH'
[ "$(grep -c "^left alone: logind unit" "$1")" -eq 3 ] && ! grep -q "^not undone" "$1"
SH

# the sudoers pattern and the wrapper agree on `logs` (1 to 500, no leading zero)
LOGS_RE=$(grep -E 'saw-ctl \^logs ' "$SUDOERS_FOR_LOGS" | sed -E 's#.*saw-ctl \^##')
check_sh "the sudoers file has exactly one anchored logs pattern (control for the loops below)" "$SUDOERS_FOR_LOGS" "$LOGS_RE" <<'SH'
[ "$(grep -cE "saw-ctl \^logs " "$1")" -eq 1 ] && [ -n "$2" ]
SH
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
check_sh "AB: maint-show on the replaced id says it was replaced by a newer request" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "replaced by a newer request" <<<"$2"
SH
run_ctl maint-show "$NEWID"
check "AB: control: the newer request still shows" test "$RC" -eq 0
sign "$WORK/req-$OLDID.txt" "$WORK/owner" sawbones-maintenance
: >"$LOG"
run_ctl -i "$WORK/req-$OLDID.txt.sig" maint-open "$OLDID"
check_sh "AB: the replaced request cannot be opened, even with a valid signature over its bytes" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "replaced by a newer request" <<<"$2"
SH
check "AB: ...and no grant command ran" no_grant_commands
for _ in $(seq 1 25); do new_request 3; done
check "AB: replaced markers are pruned to 20" test "$(find "$FAKE/var/lib/sawbones-maint" -maxdepth 1 -name 'replaced-*' | wc -l)" -le 20
check_sh "AB: restricting who may ask for a window is one sudoers line (maint-request has its own rule, and saw-ctl checks no caller name)" "$KIT/sawbones-agent.sudoers" "$KIT/saw-ctl" <<'SH'
[ "$(grep -c "saw-ctl \^maint-request " "$1")" -eq 1 ] && ! grep -nE "SUDO_USER|caller" "$2" | grep -vE "jlog|caller\(\)|local c=|printf" | grep -q "if\|\[\["
SH

# getcap is bounded (not run on /)
check_sh "AB: the tripwire runs getcap on the listed directories, not on /" "$KIT/saw-ctl" <<'SH'
! grep -nE "GETCAP\" -r /( |\\\\\"|$)" "$1" && grep -qF '"$P_GETCAP" -r "${cap_scan[@]}"' "$1" && grep -qF 'for cp in "${CAP_PATHS[@]}"' "$1"
SH
reset_state
run_ctl maint-status

# ---- 4c. review-364-3: the agent's login, the sweep, sudo, logind, the sshd reader ------------------

section "review-364-3: R364-20 and R364-22 (the agent's login is locked), R364-21 (logind), R364-23 (sudo)"
shadow_expire() { cut -d: -f8 < <(grep '^sawagent:' "$FAKE/etc/shadow"); }
agent_login_refused() { [ "$(shadow_expire)" = 1 ]; }
# run_boot_unit: what systemd does with saw-maint-boot.service, against the scratch root. Each ExecStart is run with its
# paths moved into the scratch root; a "-" in front tolerates a failure, as in systemd. Sets BOOT_RC (nonzero: the unit failed).
BOOT_ACTIVE=0 # the unit is RemainAfterExit=yes: once it has run it stays active, and starting an active unit does nothing
run_boot_unit() { # a reboot, or a soft reboot (which stops and starts every unit again, keeping /run): the unit runs
    BOOT_ACTIVE=0
    start_boot_unit
}
start_boot_unit() { # `systemctl start` / what Requires= does when ssh starts: a no-op while the unit is active
    local line cmd tol rc
    BOOT_RC=0
    BOOT_RAN=0
    [ "$BOOT_ACTIVE" != 1 ] || return 0
    BOOT_RAN=1
    BOOT_ACTIVE=1
    while IFS= read -r line; do
        cmd=${line#Exec*=}
        tol=0
        case "$cmd" in -*) tol=1; cmd=${cmd#-} ;; esac
        cmd=$(sed -e "s#^/#$FAKE/#" -e "s# /# $FAKE/#g" <<<"$cmd")
        rc=0
        bash -c "set -f; $cmd" >/dev/null 2>&1 || rc=$?
        if [ "$rc" -ne 0 ] && [ "$tol" = 0 ]; then BOOT_RC=$rc; return 0; fi
    done < <(grep -E '^Exec(Start|StartPost)=' "$KIT/saw-maint-boot.service")
}
# the fake getcap runs during the manifests: it records what a login attempt would meet at that moment
cat >"$WORK/getcap.rec" <<'EOF'
#!/bin/bash
exp=$(grep '^sawagent:' "$FAKE_ROOT/etc/shadow" | cut -d: -f8)
echo "GETCAP-STATE expire=[$exp] planted=$(ls "$FAKE_ROOT"/etc/sudoers.d/zz-planted 2>/dev/null | wc -l) grant=$(ls "$FAKE_ROOT"/run/saw-grant/saw-window 2>/dev/null | wc -l) key=$(ls "$FAKE_ROOT"/run/saw-agent-keys/sawagent 2>/dev/null | wc -l)" >>"$FAKE_LOG"
[ ! -f "$FAKE_CTL/caps" ] || cat "$FAKE_CTL/caps"
exit 0
EOF
chmod +x "$WORK/getcap.rec"
install_recorder() { cp "$WORK/getcap.rec" "$FAKE/usr/sbin/getcap"; }

# R364-22: the account is locked from the very start of the close, before the slow manifest; it comes back after a clean result
reset_state
install_recorder
open_window 5
printf 'intruder ALL=(ALL) NOPASSWD: ALL\n' >"$FAKE/etc/sudoers.d/zz-planted"
check "R364-22 control: while the window is open the agent's account is not locked" test -z "$(shadow_expire)"
: >"$LOG"
run_ctl maint-close
check "R364-22 the close exits 0" test "$RC" -eq 0
check "R364-22 the account was locked at the first slow step (the second manifest): a login attempt at that moment is refused" logged 'GETCAP-STATE expire=\[1\] planted=1 grant=0'
check "R364-22 ...while the planted sudoers file was still in /etc/sudoers.d (it is moved only after the manifest)" logged 'GETCAP-STATE expire=\[1\] planted=1'
check_sh "R364-22 ...and the lock came before the processes were ended and before the manifest (order in the log)" "$LOG" <<'SH'
[ "$(grep -n "^usermod --expiredate 1 sawagent" "$1" | head -n1 | cut -d: -f1)" -lt "$(grep -n "^pkill" "$1" | head -n1 | cut -d: -f1)" ] && [ "$(grep -n "^usermod --expiredate 1" "$1" | head -n1 | cut -d: -f1)" -lt "$(grep -n "GETCAP-STATE" "$1" | head -n1 | cut -d: -f1)" ]
SH
check "R364-22 the planted file was taken back after the manifest" test ! -e "$FAKE/etc/sudoers.d/zz-planted"
check_sh "R364-22 a clean result (everything quarantined, nothing unexplained): the account is open again and the hold record is gone" "$(shadow_expire)" "$FAKE" <<'SH'
[ -z "$1" ] && [ ! -e "$2/var/lib/sawbones-maint/agent-hold" ]
SH
check "R364-22 the message says so" grep -q "the agent's login is open again" <<<"$OUT"
run_ctl maint-status
check "R364-22 maint-status says the login is open" grep -q '^agent login: open' <<<"$OUT"
# not clean: a change that cannot be taken back (a new file in /usr/local/bin is reported, not removed) keeps the login locked
reset_state
open_window 5
printf 'x' >"$FAKE/usr/local/bin/new-build"
run_ctl maint-close
check "R364-22 a close with something it cannot take back leaves the account LOCKED" agent_login_refused
check "R364-22 ...and keeps the hold record" test -f "$FAKE/var/lib/sawbones-maint/agent-hold"
check_sh "R364-22 ...and the message says it, and what the owner does" "$OUT" <<'SH'
grep -q "stays LOCKED" <<<"$1" && grep -q "saw-ctl agent-unlock" <<<"$1"
SH
run_ctl maint-status
check_sh "R364-22 maint-status says LOCKED and shows the hold" "$OUT" <<'SH'
grep -q "^agent login: LOCKED" <<<"$1" && grep -q "^agent hold: yes" <<<"$1"
SH
# a reboot does not lift it: the boot unit locks again and the sweep leaves a held account alone
run_boot_unit
run_ctl maint-sweep
check_sh "R364-22 after a reboot and the sweep, a held account is still locked, and the sweep says why" "$(shadow_expire)" "$OUT" <<'SH'
agent=$1; [ "$agent" = 1 ] && grep -q "earlier close was not clean" <<<"$2"
SH
run_ctl agent-unlock
check_sh "R364-22 the owner's agent-unlock (root only, not in sudoers) opens it again and removes the hold" "$RC" "$(shadow_expire)" "$FAKE" <<'SH'
[ "$1" -eq 0 ] && [ -z "$2" ] && [ ! -e "$3/var/lib/sawbones-maint/agent-hold" ]
SH
check_sh "R364-22 agent-unlock is not in the sudoers file (the agent cannot call it)" "$KIT/sawbones-agent.sudoers" <<'SH'
! grep -q "agent-unlock\|maint-sweep" "$1"
SH
# the lock is impossible (usermod fails): the close still finishes, but it is NOT clean (R364-25): the hold stays
reset_state
open_window 5
: >"$CTLDIR/usermod.fail"
run_ctl maint-close
check "R364-22 usermod failing does not stop the close (it exits 0)" test "$RC" -eq 0
check_sh "R364-25 ...but it says the close was NOT clean and never says the login is open again" "$OUT" <<'SH'
grep -q "NOT clean" <<<"$1" && grep -q "could not be locked\|lock did not take" <<<"$1" && ! grep -q "login is open again" <<<"$1"
SH
check "R364-25 ...journal" logged '^JOURNAL agent login could NOT be locked'
check "R364-25 ...the hold record is kept" test -f "$FAKE/var/lib/sawbones-maint/agent-hold"
rm -f "$CTLDIR/usermod.fail"
# R364-20: a reboot in the middle of a window, with a planted sudoers file and the sweep masked
reset_state
install_recorder
open_window 5
printf 'intruder ALL=(ALL) NOPASSWD: ALL\n' >"$FAKE/etc/sudoers.d/zz-planted"
# the reboot: the tmpfs is empty, the boot unit runs; the sweep never does (masked)
rm -rf "$FAKE/run/saw-grant" "$FAKE/run/sawbones"
mkdir -p "$FAKE/run/saw-grant" "$FAKE/run/sawbones"
printf '# stale grant\nsawagent ALL=(ALL:ALL) NOPASSWD: ALL\n' >"$FAKE/run/saw-grant/saw-window"
run_boot_unit
echo masked >"$CTLDIR/sweep-loadstate"
check_sh "R364-20 the boot unit succeeds and removed the stale grant" "$BOOT_RC" "$FAKE" <<'SH'
[ "$1" -eq 0 ] && [ ! -e "$2/run/saw-grant" ]
SH
check "R364-20 with the sweep masked, the agent's account is LOCKED (it stays so: fail closed)" agent_login_refused
check "R364-20 the planted sudoers file is still there (nothing has swept) but no login can use it" test -f "$FAKE/etc/sudoers.d/zz-planted"
run_ctl maint-status
check_sh "R364-20 maint-status says: login LOCKED, window interrupted, sweep MASKED" "$OUT" <<'SH'
grep -q "^agent login: LOCKED" <<<"$1" && grep -q "^interrupted window: yes" <<<"$1" && grep -q "^sweep unit: MASKED" <<<"$1"
SH
echo failed >"$CTLDIR/sweep-result"
echo loaded >"$CTLDIR/sweep-loadstate"
run_ctl maint-status
check_sh "R364-20 a sweep that failed is shown as failed, and the login is still locked" "$OUT" <<'SH'
grep -q "^sweep unit: last run FAILED" <<<"$1" && grep -q "^agent login: LOCKED" <<<"$1"
SH
rm -f "$CTLDIR/sweep-result" "$CTLDIR/sweep-loadstate"
# maint-open refuses while the interrupted window's manifest exists; the request is not burned
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
check_sh "R364-20 maint-open refuses while an interrupted window's opening manifest is on disk" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "never closed" <<<"$2"
SH
check_sh "R364-20 ...nothing was granted, the request is not marked used and the old manifest is still there" "$FAKE" "$ID" <<'SH'
[ ! -e "$1/var/lib/sawbones-maint/used-$2" ] && [ -f "$1/var/lib/sawbones-maint/manifest-before" ]
SH
check "R364-20 ...no grant command ran" no_grant_commands
# the sweep then finishes the close: the planted file is quarantined and, being everything, the login comes back
run_ctl maint-sweep
check "R364-20 the sweep exits 0" test "$RC" -eq 0
check_sh "R364-20 ...the planted sudoers file is in the quarantine and gone from /etc/sudoers.d" "$FAKE" <<'SH'
[ ! -e "$1/etc/sudoers.d/zz-planted" ] && [ -n "$(find "$1/var/lib/sawbones-maint/quarantine" -name zz-planted)" ]
SH
check_sh "R364-20 ...a clean sweep gives the login back, and the old manifest is gone" "$(shadow_expire)" "$FAKE" <<'SH'
[ -z "$1" ] && [ ! -e "$2/var/lib/sawbones-maint/manifest-before" ]
SH
run_ctl -i "$REQ.sig" maint-open "$ID"
check "R364-20 control: the request the refused try did not burn now opens a window, because the sweep is done" test "$RC" -eq 0
run_ctl maint-close
# nothing interrupted: the boot lock is lifted by the sweep
reset_state
run_boot_unit
check "R364-20 control: the boot unit alone locks the account (before the sweep has looked)" agent_login_refused
run_ctl maint-sweep
check_sh "R364-20 a boot with nothing interrupted: the sweep lifts the boot lock" "$RC" "$(shadow_expire)" <<'SH'
[ "$1" -eq 0 ] && [ -z "$2" ]
SH
# the boot unit cannot be made to fail by the lock
reset_state
: >"$CTLDIR/usermod.fail"
mkdir -p "$FAKE/run/saw-grant"
echo stale >"$FAKE/run/saw-grant/saw-window"
run_boot_unit
check_sh "R364-20 usermod failing at boot: the unit still succeeds (SSH is not blocked) and still removes the grant" "$BOOT_RC" "$FAKE" <<'SH'
[ "$1" -eq 0 ] && [ ! -e "$2/run/saw-grant" ]
SH
check "R364-20 ...the account is as it was (not locked: the lock itself was impossible; the README says what protects the bench then)" test -z "$(shadow_expire)"
rm -f "$CTLDIR/usermod.fail"
mkdir -p "$FAKE/run/saw-grant"
echo stale >"$FAKE/run/saw-grant/saw-window"
rm -f "$FAKE/usr/sbin/usermod"
run_boot_unit
check_sh "R364-20 usermod missing at boot: the unit still succeeds and still removes the grant" "$BOOT_RC" "$FAKE" <<'SH'
[ "$1" -eq 0 ] && [ ! -e "$2/run/saw-grant" ]
SH
# a sweep that cannot take its lock leaves the account locked (fail closed)
reset_state
open_window 5
run_boot_unit
flock "$FAKE/var/lib/sawbones-maint/lock" sleep 20 &
HOLDER2=$!
sleep 0.3
run_ctl maint-sweep
check "R364-20 a sweep that cannot get the lock fails (so systemd restarts it)" test "$RC" -ne 0
check "R364-20 ...and the account stays locked" agent_login_refused
kill "$HOLDER2" 2>/dev/null || true
wait "$HOLDER2" 2>/dev/null || true
for a in maint-sweep agent-unlock; do
    check "$a refuses an extra argument" refused "$a" x
done

# R364-21: the logind skip applies only to what logind itself knows
reset_state
mkdir -p "$FAKE/run/systemd/transient"
open_window 5
bash -c 'for u in session-7.scope user-1000.slice user@1000.service session-4242.scope user-4242.slice session-8.scope x-backdoor.service; do echo x >"$1/run/systemd/transient/$u"; done' _ "$FAKE"
: >"$LOG"
run_ctl maint-close
CL="$FAKE/var/lib/sawbones-maint/cleanup"
check_sh "R364-21 a scope that only has a session name (logind does not know it) is stopped and removed like any other unit" "$LOG" "$FAKE" <<'SH'
grep -q "^systemctl stop -- session-4242.scope" "$1" && [ ! -e "$2/run/systemd/transient/session-4242.scope" ]
SH
check_sh "R364-21 the same for a user slice name logind does not know" "$LOG" "$FAKE" <<'SH'
grep -q "^systemctl stop -- user-4242.slice" "$1" && [ ! -e "$2/run/systemd/transient/user-4242.slice" ]
SH
check_sh "R364-21 a session of the AGENT is not left alone even though logind knows it" "$LOG" <<'SH'
grep -q "^systemctl stop -- session-8.scope" "$1"
SH
check_sh "R364-21 control: the sessions and slices logind does know (user 1000) are left alone and not stopped" "$LOG" "$CL" <<'SH'
! grep -qE "^systemctl stop -- (session-7.scope|user-1000.slice|user@1000.service)" "$1" && [ "$(grep -c "^left alone: logind unit" "$2")" -eq 3 ]
SH
check "R364-21 the close asked logind (loginctl show-session / show-user)" logged '^loginctl show-session 7 -p Scope --value'
check_sh "R364-21 the spoofed names are counted as undone (stopped and removed), not as left alone" "$CL" <<'SH'
! grep -q "left alone: logind unit session-4242" "$1" && grep -q "undone: stopped and removed the unit started in the window: session-4242.scope" "$1"
SH

# R364-23: the capability of sudo and visudo, not a name
reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
: >"$LOG"
FAKE_SUDO_STYLE=rs run_ctl -i "$REQ.sig" maint-open "$ID"
check_sh "R364-23 with sudo-rs (sudo -V says sudo-rs, visudo -V says visudo-rs) maint-open is refused with a clear message" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "not classic" <<<"$2" && grep -q "sudo-rs" <<<"$2"
SH
check_sh "R364-23 ...nothing was granted and the request is not burned" "$FAKE" "$ID" <<'SH'
[ ! -e "$1/var/lib/sawbones-maint/used-$2" ] && [ ! -e "$1/var/lib/sawbones-maint/manifest-before" ]
SH
check "R364-23 ...no grant command ran" no_grant_commands
FAKE_SUDO_VERSION=1.9.9 run_ctl -i "$REQ.sig" maint-open "$ID"
check_sh "R364-23 a classic sudo older than 1.9.10 is refused" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "older than 1.9.10" <<<"$2"
SH
FAKE_VISUDO_VERSION=1.9.15p5 run_ctl -i "$REQ.sig" maint-open "$ID"
check_sh "R364-23 sudo and visudo of different versions are refused (not the same implementation)" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "not the same implementation" <<<"$2"
SH
FAKE_SUDO_VERSION=1.9.10 FAKE_VISUDO_VERSION=1.9.10 run_ctl -i "$REQ.sig" maint-open "$ID"
check "R364-23 control: classic sudo 1.9.10 exactly is accepted" test "$RC" -eq 0
run_ctl maint-close
reset_state
open_window 5
run_ctl maint-close
check "R364-23 control: the default fake (classic 1.9.16p2) opens a window" test -f "$FAKE/var/lib/sawbones-maint/needs-owner-signature"
# the grant itself re-checks: sudo is classic for the first look and sudo-rs for the second (switched meanwhile)
reset_state
cat >"$FAKE/usr/bin/sudo" <<'EOF'
#!/bin/bash
if [ "$1" = -V ]; then
    n=$(cat "$FAKE_CTL/sudoV.n" 2>/dev/null || echo 0)
    echo $((n + 1)) >"$FAKE_CTL/sudoV.n"
    if [ "$n" -ge 1 ]; then echo "sudo-rs 0.2.13"; else echo "Sudo version 1.9.16p2"; fi
    exit 0
fi
exit 0
EOF
chmod +x "$FAKE/usr/bin/sudo"
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
check_sh "R364-23 sudo switched between the first look and the grant: grant() re-checks, refuses, and nothing is left" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "the grant failed and was removed" <<<"$2"
SH
check_sh "R364-23 ...no flag, no rule, no timer, no visudo run" "$FAKE" <<'SH'
[ ! -e "$1/run/sawbones/maintenance" ] && [ ! -e "$1/run/saw-grant/saw-window" ]
SH
check "R364-23 ...and no systemd-run" log_lacks '^systemd-run'
check_sh "R364-23 saw-ctl calls the capability check in cmd_open and in grant() (static)" "$KIT/saw-ctl" <<'SH'
[ "$(grep -c "sudo_capability_ok ||" "$1")" -eq 2 ]
SH

# ---- round 6: review-364-4 (R364-25, R364-26, R364-27) and the signed unlock -------------------

section "review-364-4: R364-25 (a failed lock is not clean), R364-26 (window marker), R364-27 (key under /run)"
KPUB="$FAKE/run/saw-agent-keys/sawagent"
key_published() { [ -f "$KPUB" ] && [ ! -L "$KPUB" ]; }
unclean_close_said() { grep -qi "not clean" <<<"$OUT" && ! grep -q "login is open again" <<<"$OUT"; }

# the key: published by a sweep when nothing is pending, root-only store, correct modes and content
reset_state
check "R364-27 control: before any sweep the key is not under /run (a fresh boot)" not key_published
run_ctl maint-sweep
check "R364-27 a sweep with nothing pending publishes the key" key_published
check_sh "R364-27 ...the published file is root's, mode 0644, in a directory of mode 0755, and equals the stored key" "$KPUB" "$FAKE/etc/sawbones/agent.pub" <<'SH'
[ "$(stat -c %a "$1")" = 644 ] && [ "$(stat -c %a "${1%/*}")" = 755 ] && cmp -s "$1" "$2" && [ "$(stat -c %a "$2")" = 600 ]
SH
check "R364-27 ...no other file in the directory" test "$(find "$FAKE/run/saw-agent-keys" -type f | wc -l)" -eq 1
# a close withdraws it before the slow work; a clean close publishes it again
reset_state
install_recorder
run_ctl maint-sweep
open_window 5
check "R364-27 the key is still published while the window is open (the agent is logged in with it)" key_published
: >"$LOG"
run_ctl maint-close
check "R364-27 the key was gone at the first slow step of the close (the second manifest)" logged 'GETCAP-STATE .* key=0$'
check "R364-27 a clean close publishes the key again" key_published
# the boot unit removes it by a plain rm of the fixed path
run_boot_unit
check "R364-27 the boot unit removes the published key" not key_published
# whatever root did to usermod: after a reboot with the sweep masked, no key, no login
reset_state
run_ctl maint-sweep
open_window 5
printf 'intruder ALL=(ALL) NOPASSWD: ALL\n' >"$FAKE/etc/sudoers.d/zz-planted"
: >"$CTLDIR/usermod.fail"
rm -rf "$FAKE/run/saw-grant" "$FAKE/run/sawbones" "$FAKE/run/saw-agent-keys"
run_boot_unit
echo masked >"$CTLDIR/sweep-loadstate"
check "R364-27 usermod sabotaged, reboot, sweep masked: the account was NOT locked (the second layer failed)" test -z "$(shadow_expire)"
check "R364-27 ...but the key is not under /run, so sshd has nothing to accept" not key_published
run_ctl maint-status
check_sh "R364-27 ...and maint-status says the key is withdrawn" "$OUT" <<'SH'
grep -q "^agent key: withdrawn" <<<"$1"
SH
rm -f "$CTLDIR/usermod.fail" "$CTLDIR/sweep-loadstate"
# the sweep at the next boot finishes the close, quarantines, and publishes only after a clean result
run_ctl maint-sweep
check "R364-27 a sweep that finishes cleanly publishes the key" key_published
# an unclean close does not publish
reset_state
run_ctl maint-sweep
open_window 5
printf 'x' >"$FAKE/usr/local/bin/new-build"
run_ctl maint-close
check "R364-27 an unclean close (a change it cannot take back) leaves the key withdrawn" not key_published
# the stored key is validated: an extra option or a second line is refused, nothing is published
reset_state
printf 'command="/bin/sh" ssh-ed25519 AAAAFAKEKEYBLOB\n' >"$FAKE/etc/sawbones/agent.pub"
run_ctl maint-sweep
check_sh "R364-27 a stored key with an option the kit did not write is refused: nothing published, the sweep fails" "$RC" <<'SH'
[ "$1" -ne 0 ]
SH
check "R364-27 ...no key" not key_published
printf 'no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-user-rc ssh-ed25519 AAAAFAKEKEYBLOB\nssh-ed25519 AAAAOTHER\n' >"$FAKE/etc/sawbones/agent.pub"
run_ctl maint-sweep
check "R364-27 a stored file with a second key is refused" not key_published
# the owner's own login is untouched
reset_state
h_owner=$(sha256sum <"$FAKE/home/someone/.ssh/authorized_keys")
run_ctl maint-sweep
open_window 5
run_ctl maint-close
check "R364-27 the owner's own authorized_keys is untouched by publish, withdraw and close" test "$(sha256sum <"$FAKE/home/someone/.ssh/authorized_keys")" = "$h_owner"
check_sh "R364-27 the sshd block names the published path, only for the agent, and nothing but Match keywords follow" "$KIT/50-sawbones-agent.conf" <<'SH'
[ "$(grep -c "^Match" "$1")" -eq 1 ] && grep -qx "Match User sawagent" "$1" && grep -qx "    AuthorizedKeysFile /run/saw-agent-keys/%u" "$1"
SH

# R364-25: the lock did not take (usermod exits 0 and does nothing): read back, not clean
reset_state
run_ctl maint-sweep
open_window 5
: >"$CTLDIR/usermod.noop"
run_ctl maint-close
check "R364-25 usermod that exits 0 but leaves the account unexpired (read back): the close exits 0" test "$RC" -eq 0
check "R364-25 ...says NOT clean and never says the login is open" unclean_close_said
check "R364-25 ...the hold is kept" test -f "$FAKE/var/lib/sawbones-maint/agent-hold"
check "R364-25 ...the key is withdrawn" not key_published
run_ctl maint-status
check_sh "R364-25 ...maint-status reports the lock that did not take, and the hold" "$OUT" <<'SH'
grep -q "^agent lock: DID NOT TAKE" <<<"$1" && grep -q "^agent hold: yes" <<<"$1" && ! grep -q "^agent login: LOCKED" <<<"$1"
SH
check "R364-25 ...the re-sign marker records agent_lock_ok=0" grep -qx 'agent_lock_ok=0' "$FAKE/var/lib/sawbones-maint/needs-owner-signature"
rm -f "$CTLDIR/usermod.noop"
# the same at a sweep: usermod broken, a window was interrupted
reset_state
run_ctl maint-sweep
open_window 5
: >"$CTLDIR/usermod.fail"
run_ctl maint-sweep
check "R364-25 a sweep whose lock fails is not clean: no 'open again', hold kept, key withdrawn" unclean_close_said
check "R364-25 ...hold" test -f "$FAKE/var/lib/sawbones-maint/agent-hold"
check "R364-25 ...key" not key_published
rm -f "$CTLDIR/usermod.fail"
# maint-open refuses when usermod does not work (a close could not lock): the request is used, nothing granted
reset_state
run_ctl maint-sweep
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
: >"$CTLDIR/usermod.fail"
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
check_sh "R364-25 maint-open refuses when usermod cannot change the agent's account (a close could not lock it)" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "usermod could not change" <<<"$2"
SH
check "R364-25 ...no grant command ran, no marker, no manifest" test "$(no_grant_commands && [ ! -e "$FAKE/var/lib/sawbones-window/open" ] && [ ! -e "$FAKE/var/lib/sawbones-maint/manifest-before" ] && echo y)" = y
rm -f "$CTLDIR/usermod.fail"
# lock files and backups are in the manifest (/etc/shadow- is hashed too, but usermod's own lock rewrites it, so a change to it alone cannot show)
for lf in etc/passwd.lock etc/shadow.lock etc/group.lock etc/gshadow.lock etc/.pwd.lock etc/passwd- etc/group- etc/gshadow-; do
    reset_state
    run_ctl maint-sweep
    open_window 5
    printf '1\n' >"$FAKE/$lf"
    run_ctl maint-close
    check "R364-25 a window that leaves /$lf is reported: the close is NOT clean and the hold stays" test "$(unclean_close_said && [ -f "$FAKE/var/lib/sawbones-maint/agent-hold" ] && grep -q "$lf" "$FAKE/var/lib/sawbones-maint/changes" && echo y)" = y
done
# control: the same with no leftover is clean (the manifest has no false positive from usermod's own /etc/shadow- rewrite)
reset_state
run_ctl maint-sweep
open_window 5
run_ctl maint-close
check "R364-25 control: a window that changes nothing closes clean even though usermod rewrote /etc/shadow-" grep -q "login is open again" <<<"$OUT"

# R364-26: the window marker
reset_state
run_ctl maint-sweep
open_window 5
check "R364-26 maint-open writes the window marker (root-only directory of its own, not the maintenance directory)" test "$(stat -c %a "$FAKE/var/lib/sawbones-window")$(stat -c %a "$FAKE/var/lib/sawbones-window/open")" = 700600
run_ctl maint-close
check "R364-26 a clean close removes the marker" test ! -e "$FAKE/var/lib/sawbones-window/open"
# root deletes the opening manifest, plants a rule, reboots
reset_state
run_ctl maint-sweep
open_window 5
rm -f "$FAKE/var/lib/sawbones-maint/manifest-before"
printf 'intruder ALL=(ALL) NOPASSWD: ALL\n' >"$FAKE/etc/sudoers.d/zz-planted"
rm -rf "$FAKE/run/saw-grant" "$FAKE/run/sawbones" "$FAKE/run/saw-agent-keys"
run_boot_unit
run_ctl maint-sweep
check_sh "R364-26 the sweep that finds the marker without its manifest does NOT say nothing was interrupted" "$OUT" <<'SH'
! grep -q "nothing was interrupted" <<<"$1" && grep -q "NOT clean\|not clean\|stays LOCKED" <<<"$1"
SH
check "R364-26 ...the agent stays locked, the hold is kept and the key is not published" test "$(agent_login_refused && [ -f "$FAKE/var/lib/sawbones-maint/agent-hold" ] && ! key_published && echo y)" = y
check "R364-26 ...(with no opening manifest there is nothing to compare with, so the planted rule is only reported as unknown, but no login can reach it)" test -f "$FAKE/etc/sudoers.d/zz-planted"
run_ctl maint-status
check_sh "R364-26 ...maint-status shows the hold and the withdrawn key" "$OUT" <<'SH'
grep -q "^agent hold: yes" <<<"$1" && grep -q "^agent key: withdrawn" <<<"$1" && grep -q "no manifest was taken at opening\|manifest_pending\|tripwire_differences=unknown" <<<"$1"
SH
run_boot_unit
run_ctl maint-sweep
check "R364-26 a later boot does not lift it: still locked, and the sweep says an earlier close was not clean" test "$(agent_login_refused && grep -q 'earlier close was not clean' <<<"$OUT" && echo y)" = y
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
run_ctl -i "$REQ.sig" maint-open "$ID"
check "R364-26 maint-open is refused while the account is locked" test "$RC" -ne 0
run_ctl agent-unlock
check_sh "R364-26 the owner's agent-unlock clears the hold and the marker and publishes the key" "$RC" "$FAKE" <<'SH'
[ "$1" -eq 0 ] && [ ! -e "$2/var/lib/sawbones-maint/agent-hold" ] && [ ! -e "$2/var/lib/sawbones-window/open" ] && [ -f "$2/run/saw-agent-keys/sawagent" ]
SH
# only the marker deleted (the manifest is intact): the closing manifest sees the marker removed
reset_state
run_ctl maint-sweep
open_window 5
rm -f "$FAKE/var/lib/sawbones-window/open"
run_ctl maint-close
check "R364-26 a window whose marker was deleted (manifest intact) is reported: not clean" unclean_close_said
# the marker is not removed by an unclean close; the next boot's sweep reports without clobbering the record
reset_state
run_ctl maint-sweep
open_window 5
printf 'x' >"$FAKE/usr/local/bin/new-build"
run_ctl maint-close
check "R364-26 an unclean close keeps the marker (only a clean close or agent-unlock removes it)" test -f "$FAKE/var/lib/sawbones-window/open"
cp "$FAKE/var/lib/sawbones-maint/cleanup" "$WORK/cleanup.keep"
run_boot_unit
run_ctl maint-sweep
check "R364-26 ...and a later sweep leaves the clean-up record of that close alone" cmp -s "$WORK/cleanup.keep" "$FAKE/var/lib/sawbones-maint/cleanup"
check "R364-26 a stray maint-close with only a hold and a marker does nothing (no window is open)" test "$( { "$CTL" maint-close; } 2>&1 | grep -c 'no window is open')" -eq 1


section "the owner's signed unlock (a second kind of approval: its own namespace, its own key)"
UNLOCK_NS=sawbones-agent-unlock
# make_hold: a window that ends unclean (a new build in /usr/local/bin cannot be taken back): the account is held
make_hold() {
    reset_state
    run_ctl maint-sweep
    open_window 5
    printf 'x' >"$FAKE/usr/local/bin/new-build"
    run_ctl maint-close
}
# new_unlock_request: sets UREQ_ID and UREQ_FILE
new_unlock_request() {
    run_ctl unlock-request
    UREQ_ID=$OUT
    UREQ_FILE="$WORK/ureq-$UREQ_ID.txt"
    "$CTL" unlock-show "$UREQ_ID" >"$UREQ_FILE"
}
make_hold
check "unlock setup: the close was unclean and the account is held, key withdrawn" test "$(agent_login_refused && [ -f "$FAKE/var/lib/sawbones-maint/agent-hold" ] && ! key_published && echo y)" = y
new_unlock_request
check_sh "unlock-request prints a 64-hex id; the request is eight lines, tagged, 120 seconds, says what approving does" "$UREQ_ID" "$UREQ_FILE" <<'SH'
[[ $1 =~ ^[0-9a-f]{64}$ ]] && [ "$(wc -l <"$2")" -eq 8 ] && [ "$(head -n1 "$2")" = "sawbones-agent-unlock/request/v1" ] && grep -q "^hold=[0-9a-f]\{64\}$" "$2" && grep -q "^valid_seconds=120$" "$2" && grep -q "unlocks the agent after the window" "$2"
SH
check_sh "the request names the hash of the hold record on the brain" "$UREQ_FILE" "$FAKE/var/lib/sawbones-maint/agent-hold" <<'SH'
[ "$(grep ^hold= "$1" | cut -d= -f2)" = "$(sha256sum <"$2" | cut -d' ' -f1)" ]
SH
check "the request names this brain's node (the hash of its machine id)" grep -qx "node=$(sha256sum <"$FAKE/etc/machine-id" | cut -c1-32)" "$UREQ_FILE"
# wrong namespace: the unlock key, signed for a root window
sign "$UREQ_FILE" "$WORK/unlock" sawbones-maintenance
run_ctl -i "$UREQ_FILE.sig" unlock-open "$UREQ_ID"
check "unlock: a signature in the root-window namespace is refused (wrong namespace); the hold stays" test "$(test "$RC" -ne 0 && agent_login_refused && ! key_published && [ -f "$FAKE/var/lib/sawbones-maint/agent-hold" ] && echo y)" = y
# a root-window signature: the owner's ROOT-window key, in either namespace
new_unlock_request
sign "$UREQ_FILE" "$WORK/owner" sawbones-maintenance
run_ctl -i "$UREQ_FILE.sig" unlock-open "$UREQ_ID"
check "unlock: a root-window signature (the window key, the window namespace) cannot unlock" test "$(test "$RC" -ne 0 && agent_login_refused && echo y)" = y
new_unlock_request
sign "$UREQ_FILE" "$WORK/owner" "$UNLOCK_NS"
run_ctl -i "$UREQ_FILE.sig" unlock-open "$UREQ_ID"
check "unlock: the root-window key signing in the unlock namespace is refused (one key per kind)" test "$(test "$RC" -ne 0 && agent_login_refused && echo y)" = y
# the other way round: an unlock signature cannot open a window
reset_state
run_ctl maint-sweep
new_request 5
sign "$REQ" "$WORK/unlock" "$UNLOCK_NS"
: >"$LOG"
run_ctl -i "$REQ.sig" maint-open "$ID"
check "unlock: an unlock signature can never open a root window (maint-open refuses it, nothing granted)" test "$(test "$RC" -ne 0 && no_grant_commands && no_window && echo y)" = y
sign "$REQ" "$WORK/unlock" sawbones-maintenance
run_ctl -i "$REQ.sig" maint-open "$ID"
check "unlock: the unlock KEY under the window namespace cannot open a window either" test "$(test "$RC" -ne 0 && no_window && echo y)" = y
# wrong node: the brain's identity changed after the request was raised
make_hold
new_unlock_request
printf 'fedcba9876543210fedcba9876543210\n' >"$FAKE/etc/machine-id"
sign "$UREQ_FILE" "$WORK/unlock" "$UNLOCK_NS"
run_ctl -i "$UREQ_FILE.sig" unlock-open "$UREQ_ID"
check_sh "unlock: a request that names another node is refused, the hold stays" "$RC" "$OUT" "$FAKE" <<'SH'
[ "$1" -ne 0 ] && grep -q "another node" <<<"$2" && [ -f "$3/var/lib/sawbones-maint/agent-hold" ]
SH
# stale
make_hold
new_unlock_request
date +%s | awk '{print $1 + 300}' >"$CTLDIR/now"
sign "$UREQ_FILE" "$WORK/unlock" "$UNLOCK_NS"
run_ctl -i "$UREQ_FILE.sig" unlock-open "$UREQ_ID"
check_sh "unlock: a request older than 120 seconds is refused" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "expired" <<<"$2"
SH
rm -f "$CTLDIR/now"
# the good path, then a replay
make_hold
new_unlock_request
sign "$UREQ_FILE" "$WORK/unlock" "$UNLOCK_NS"
: >"$LOG"
run_ctl -i "$UREQ_FILE.sig" unlock-open "$UREQ_ID"
check "unlock: a signature over the request, in its own namespace by its own key, unlocks (exit 0)" test "$RC" -eq 0
check_sh "unlock: ...the expiry is cleared, the key is published, the hold and the marker are gone" "$(shadow_expire)" "$FAKE" <<'SH'
[ -z "$1" ] && [ -f "$2/run/saw-agent-keys/sawagent" ] && [ ! -e "$2/var/lib/sawbones-maint/agent-hold" ] && [ ! -e "$2/var/lib/sawbones-window/open" ]
SH
check "unlock: ...journaled with the request id" logged '^JOURNAL unlock-open: AGENT LOGIN UNLOCKED by the owner'
check "unlock: ...the request is marked used" test -f "$FAKE/var/lib/sawbones-maint/unlock-used-$UREQ_ID"
# a second unclean window, then the SAME signature again: replay refused and journaled
open_window 5
printf 'y' >"$FAKE/usr/local/bin/new-build2"
run_ctl maint-close
: >"$LOG"
run_ctl -i "$UREQ_FILE.sig" unlock-open "$UREQ_ID"
check_sh "unlock: replaying the same request and signature is refused; the new hold stays" "$RC" "$OUT" "$FAKE" <<'SH'
[ "$1" -ne 0 ] && grep -q "already used" <<<"$2" && [ -f "$3/var/lib/sawbones-maint/agent-hold" ]
SH
check "unlock: ...the replay is in the journal" logged '^JOURNAL unlock-open: refused \(the unlock request was already used\)'
# only the named hold: a request raised for hold A does not clear hold B
make_hold
new_unlock_request
A_ID=$UREQ_ID
A_REQ=$UREQ_FILE
run_ctl agent-unlock
open_window 5
printf 'z' >"$FAKE/usr/local/bin/new-build3"
run_ctl maint-close
sign "$A_REQ" "$WORK/unlock" "$UNLOCK_NS"
run_ctl -i "$A_REQ.sig" unlock-open "$A_ID"
check_sh "unlock: a request raised for an earlier hold does not clear the hold now on record" "$RC" "$OUT" "$FAKE" <<'SH'
[ "$1" -ne 0 ] && grep -q "not the one on record" <<<"$2" && [ -f "$3/var/lib/sawbones-maint/agent-hold" ]
SH
check "unlock: ...the account stays locked and the key withdrawn" test "$(agent_login_refused && ! key_published && echo y)" = y
# nothing held: no request; the limited login can only raise and show
reset_state
run_ctl maint-sweep
run_ctl unlock-request
check "unlock-request refuses when nothing is held" test "$RC" -ne 0
check_sh "the sudoers file lets the limited login only raise and show an unlock request (never unlock-open)" "$KIT/sawbones-agent.sudoers" <<'SH'
grep -qE "^sawagent ALL=\(root\) NOPASSWD: /usr/local/sbin/saw-ctl unlock-request$" "$1" && grep -qF "saw-ctl ^unlock-show [0-9a-f]{64}\$" "$1" && ! grep -vE "^#" "$1" | grep -q "unlock-open"
SH
for a in "${HOSTILE_ID[@]:0:8}"; do
    check "unlock-show refuses $(printf '%q' "${a:0:24}")" refused unlock-show "$a"
    check "unlock-open refuses $(printf '%q' "${a:0:24}")" refused unlock-open "$a"
done
check "unlock-request refuses an argument" refused unlock-request x
# unlock-open without its own allowed-signers file
make_hold
new_unlock_request
rm -f "$FAKE/etc/sawbones/unlock_allowed_signers"
sign "$UREQ_FILE" "$WORK/unlock" "$UNLOCK_NS"
run_ctl -i "$UREQ_FILE.sig" unlock-open "$UREQ_ID"
check_sh "unlock-open with no unlock allowed-signers file is refused (the window file is never used for it)" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "unlock allowed-signers" <<<"$2"
SH
check_sh "the installer never writes the unlock allowed-signers file (owner-supplied, like the window file)" "$KIT/setup-agent-access.sh" <<'SH'
! grep -q "unlock_allowed_signers" "$1"
SH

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
check_sh "the sudoers file has no NOEXEC (it would break saw-ctl) and no SETENV" "$SUDOERS" <<'SH'
! grep -vE "^#" "$1" | grep -qE "NOEXEC|SETENV"
SH
check_sh "A the sudoers Defaults line has no !authenticate (a runner's visudo refused it: unknown setting); every rule carries NOPASSWD" "$SUDOERS" <<'SH'
! grep -vE "^#" "$1" | grep -qi "authenticate" && ! grep -E "^sawagent ALL" "$1" | grep -vq "NOPASSWD:"
SH
check_sh "A every other Defaults hardening is kept" "$SUDOERS" <<'SH'
l=$(grep "^Defaults:sawagent" "$1"); for w in env_reset "!setenv" "!env_editor" "!visiblepw" secure_path= umask=0077 umask_override; do grep -qF -- "$w" <<<"$l" || exit 1; done
SH
real_visudo() { local c; for c in /usr/sbin/visudo /sbin/visudo; do [ -x "$c" ] && { echo "$c"; return 0; }; done; return 1; }
if rvs=$(real_visudo); then
    # F + A: the grant file as saw-ctl writes it, in a root-only directory pulled in with @includedir, parsed by the real visudo
    mkdir -p "$WORK/vs/grant"
    chmod 0700 "$WORK/vs/grant"
    printf '# Sawbones root window, closes at unix time 4102444799.\nsawagent ALL=(ALL:ALL) NOTAFTER=21000101000000Z NOPASSWD: ALL\n' >"$WORK/vs/grant/saw-window"
    chmod 0440 "$WORK/vs/grant/saw-window"
    printf '@includedir %s\n' "$WORK/vs/grant" >"$WORK/vs/main"
    chmod 0440 "$WORK/vs/main"
    check_sh "F/A the real visudo parses a grant file (NOTAFTER ... NOPASSWD: ALL) from a 0700 directory included with @includedir, and reads it" "$rvs" "$WORK/vs/main" <<'SH'
"$1" -cf "$2" 2>&1 | grep -q "saw-window: parsed OK"
SH
    chmod 0777 "$WORK/vs/grant"
    check_sh "F control: the real visudo applies its directory check to the included directory (a world-writable one is refused)" "$rvs" "$WORK/vs/main" <<'SH'
"$1" -cf "$2" 2>&1 | grep -q "world writable"
SH
    chmod 0700 "$WORK/vs/grant"
    check "A the real visudo parses the shipped sudoers file (here: sudo $("$rvs" -V | head -n1 | sed 's/.*version //'))" "$rvs" -cf "$SUDOERS"
else
    ok "A/F the real visudo is not on this machine; the runner parses the shipped file and the grant file"
fi
check_sh "F no reference to /run/sawbones/sudoers.d remains except the clean-up of the two older locations" "$KIT" "$ROOT/ci/agent_access_checks.sh" <<'SH'
! grep -rn "/run/sawbones/sudoers.d" "$1" "$2" | grep -vE "saw-maint-boot.service:|setup-agent-access.sh:.*(P_RM|older)|README.md:"
SH
check_sh "F the grant directory is not under /run/sawbones (no service's RuntimeDirectory can own its parent)" "$KIT/saw-ctl" "$SUDOERS" <<'SH'
[ "$(grep -E "^readonly WINDOW_RUN_DIR=" "$1")" = "readonly WINDOW_RUN_DIR=/run/saw-grant" ] && grep -qx "@includedir /run/saw-grant" "$2"
SH
check "the sudoers file says !setenv and env_reset" grep -q '^Defaults:sawagent env_reset, !setenv' "$SUDOERS"
check_sh "the sudoers file lists no ALL command and no unanchored wildcard" "$SUDOERS" <<'SH'
! grep -vE "^#|^Defaults" "$1" | grep -qE "NOPASSWD: ALL|\\*"
SH
check_sh "every argument regex in the sudoers file is anchored at both ends" "$SUDOERS" <<'SH'
! grep -vE "^#|^Defaults" "$1" | grep -E "saw-ctl [\^]" | grep -vE "saw-ctl [\^][^ ]+ .*[$]$"
SH
check "control: the sudoers file does contain anchored regex rules (5)" test "$(grep -cE 'saw-ctl [\^][^ ]+ .*[$]$' "$SUDOERS")" -eq 5
check_sh "the sudoers file lists only the documented subcommands" "$SUDOERS" "$KIT" <<'SH'

    . "$2/saw-access.env"
    for s in $(grep -vE "^#|^Defaults|^@includedir|^$" "$1" | sed -E "s#.*saw-ctl \\^?([a-z-]+).*#\\1#" | sort -u); do
        case " $SAW_CTL_SUBCOMMANDS " in *" $s "*) ;; *) echo "extra: $s" >&2; exit 1 ;; esac
    done
SH
check_sh "every sudoers rule names the one program /usr/local/sbin/saw-ctl" "$SUDOERS" <<'SH'
! grep -vE "^#|^Defaults|^@includedir /run/saw-grant$|^$" "$1" | grep -vE "^sawagent ALL=\\(root\\) NOPASSWD: /usr/local/sbin/saw-ctl "
SH
check_sh "R364-1 the sudoers file has exactly one @includedir, and it is the tmpfs directory the window rule lives in" "$SUDOERS" <<'SH'
[ "$(grep -c "^@include" "$1")" -eq 1 ] && grep -qxF "@includedir /run/saw-grant" "$1"
SH
SSHC="$KIT/50-sawbones-agent.conf"
for opt in 'AllowTcpForwarding no' 'AllowAgentForwarding no' 'X11Forwarding no' 'PermitTunnel no' 'PermitUserRC no' 'DisableForwarding yes' \
    'AuthorizedKeysFile /run/saw-agent-keys/%u' 'AuthenticationMethods publickey' 'PasswordAuthentication no' 'AuthorizedKeysCommand none' \
    'AuthorizedPrincipalsFile none' 'AuthorizedPrincipalsCommand none' 'TrustedUserCAKeys none'; do
    check "sshd block: $opt" grep -qx "    $opt" "$SSHC"
done
check_sh "the sshd block is one Match User sawagent block and nothing before it applies globally" "$SSHC" <<'SH'
[ "$(grep -vE "^#|^$" "$1" | head -n1)" = "Match User sawagent" ] && [ "$(grep -c "^Match" "$1")" -eq 1 ]
SH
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
check_sh "R364-2 the block holds neither StrictModes nor PermitUserEnvironment nor UsePAM (global-only keywords)" "$SSHC" <<'SH'
! grep -vE "^[[:space:]]*#" "$1" | grep -qiE "StrictModes|PermitUserEnvironment|UsePAM"
SH
if command -v sshd >/dev/null 2>&1 || [ -x /usr/sbin/sshd ]; then
    sshd_bin=$(command -v sshd || echo /usr/sbin/sshd)
    mkdir -p "$WORK/realsshd"
    ssh-keygen -q -t ed25519 -N '' -f "$WORK/realsshd/hostkey"
    printf 'HostKey %s\nInclude %s/*.conf\n' "$WORK/realsshd/hostkey" "$WORK/realsshd" >"$WORK/realsshd/sshd_config"
    cp "$SSHC" "$WORK/realsshd/50-sawbones-agent.conf"
    # sshd -t needs its privilege separation directory (/run/sshd on Debian and Ubuntu). Make it when we can; else say NOT PROVEN.
    sshd_ready=1
    if [ ! -d /run/sshd ]; then
        if [ "$MYUID" -eq 0 ]; then mkdir -p /run/sshd 2>/dev/null || true
        elif sudo -n true 2>/dev/null; then sudo -n mkdir -p /run/sshd 2>/dev/null || true; fi
        [ -d /run/sshd ] || sshd_ready=0
    fi
    if [ "$sshd_ready" = 1 ]; then
        check "R364-2 the REAL sshd -t accepts the Match block (run wherever sshd exists)" "$sshd_bin" -t -f "$WORK/realsshd/sshd_config"
        printf 'Match User sawagent\n    StrictModes yes\n' >"$WORK/realsshd/60-bad.conf"
        check_sh "R364-2 control: the REAL sshd -t refuses StrictModes inside Match (and its output names StrictModes)" "$sshd_bin" "$WORK/realsshd/sshd_config" <<'SH'
out=$("$1" -t -f "$2" 2>&1) && exit 1
grep -qi 'StrictModes' <<<"$out"
SH
    else
        ok "R364-2 the real sshd -t checks are NOT PROVEN here: /run/sshd (sshd's privilege separation directory) is missing and could not be created (not root, no sudo -n)"
    fi
    rm -f "$WORK/realsshd/60-bad.conf"
else
    ok "R364-2 the real sshd -t check is not run here (no sshd on this machine); the runner install does it"
fi
SL="$KIT/sawbones-agent-slice.conf"
check "the device filter is a closed policy" grep -qx 'DevicePolicy=closed' "$SL"
check_sh "the device filter allows exactly null, zero, full, random, urandom, tty, ptmx and the pts class" "$SL" <<'SH'

    got=$(grep ^DeviceAllow= "$1" | sort | tr "\n" " ")
    want=$(printf "%s\n" "DeviceAllow=/dev/null rw" "DeviceAllow=/dev/zero rw" "DeviceAllow=/dev/full rw" "DeviceAllow=/dev/random rw" "DeviceAllow=/dev/urandom rw" "DeviceAllow=/dev/tty rw" "DeviceAllow=/dev/ptmx rw" "DeviceAllow=char-pts rw" | sort | tr "\n" " ")
    [ "$got" = "$want" ]
SH
# Round 7 (real runner, install job on 95f651f): ssh Requires the boot unit, so a unit that had not run in this boot was
# started by the first restart of ssh and locked the agent after the installer's sweep had opened it.
section "round 7: the boot unit runs once per boot (an ssh restart never locks the agent; a reboot does)"
reset_state
start_boot_unit # the installer starts the unit itself, before its final sweep
check "regression_328_boot_unit_once_per_boot: the unit ran and locked the account (first start in this boot)" test "$BOOT_RAN" = 1
run_ctl maint-sweep
check "regression_328_boot_unit_once_per_boot: the sweep then opened the agent (expiry cleared)" test -z "$(shadow_expire)"
check "regression_328_boot_unit_once_per_boot: ...and published its key" test -f "$FAKE/run/saw-agent-keys/sawagent"
start_boot_unit # ssh is restarted after the install: systemd starts the Required unit again
check "regression_328_boot_unit_once_per_boot: a second start of the boot unit in the same boot does nothing" test "$BOOT_RAN" = 0
check "regression_328_boot_unit_once_per_boot: ssh restarted after install leaves the agent open" test -z "$(shadow_expire)"
check "regression_328_boot_unit_once_per_boot: ...and its key is still published" test -f "$FAKE/run/saw-agent-keys/sawagent"
rm -rf "$FAKE/run/saw-agent-keys" # a real reboot: /run is a tmpfs (run_boot_unit also removes the marker)
run_boot_unit
check "regression_328_boot_unit_once_per_boot: after a reboot the unit runs again" test "$BOOT_RAN" = 1
check "regression_328_boot_unit_once_per_boot: ...and locks the agent" agent_login_refused
# R364-35: `systemctl soft-reboot` keeps /run and starts every unit again. The unit must run again and take away the
# published key and the grant that are still in /run; a marker in /run would have made it skip.
reset_state
start_boot_unit
run_ctl maint-sweep
mkdir -p "$FAKE/run/saw-grant" "$FAKE/run/sawbones"
printf '# stale grant\nsawagent ALL=(ALL:ALL) NOPASSWD: ALL\n' >"$FAKE/run/saw-grant/saw-window"
printf 'closes_unix=1700000000\n' >"$FAKE/run/sawbones/maintenance"
check "regression_328_soft_reboot: control: before the soft reboot the key and the grant are in /run" test "$([ -f "$FAKE/run/saw-agent-keys/sawagent" ] && [ -f "$FAKE/run/saw-grant/saw-window" ] && echo y)" = y
run_boot_unit # soft reboot: /run is kept, every unit is started again
check "regression_328_soft_reboot: the boot unit ran again (a soft reboot is not skipped)" test "$BOOT_RAN" = 1
check "regression_328_soft_reboot: ...it removed the published key, the grant and the flag" test "$([ ! -e "$FAKE/run/saw-agent-keys" ] && [ ! -e "$FAKE/run/saw-grant" ] && [ ! -e "$FAKE/run/sawbones/maintenance" ] && echo y)" = y
check "regression_328_soft_reboot: ...and locked the agent's account" agent_login_refused
check_sh "regression_328_soft_reboot: the unit has no marker or condition that a kept /run could satisfy" "$KIT/saw-maint-boot.service" <<'SH'
! grep -vE "^#" "$1" | grep -qE "Condition|Assert|boot\.done|touch" && grep -qx "RemainAfterExit=yes" "$1"
SH

# ---- round 7: review-364-5 (R364-31 sshd's effective settings and content hashes, R364-32 hold blocks maint-open) ----
section "round 7: R364-31 (sshd's settings and hashes), R364-32 (a hold blocks maint-open), R364-33 (--remove over a hold)"
hold_file="$FAKE/var/lib/sawbones-maint/agent-hold"
# each sshd side door: the close is unclean, the hold stays, the key stays withdrawn, status says why
sshd_door() { # sshd_door NAME SWITCH-FILE CONTENT
    reset_state
    run_ctl maint-sweep
    open_window 5
    printf '%s\n' "$3" >"$CTLDIR/$2"
    run_ctl maint-close
    check "regression_328_sshd_side_door: $1: the close says the lock is NOT EFFECTIVE and gives the agent no login" test "$(grep -q "NOT EFFECTIVE" <<<"$OUT" && ! grep -q "login is open again" <<<"$OUT" && echo y)" = y
    check "regression_328_sshd_side_door: $1: the hold is kept, the key is withdrawn, the account stays expired" test "$([ -f "$hold_file" ] && ! key_published && agent_login_refused && echo y)" = y
    run_ctl maint-status
    check "regression_328_sshd_side_door: $1: maint-status says why" test "$(grep -q "^agent lock: NOT EFFECTIVE" <<<"$OUT" && echo y)" = y
    run_ctl agent-unlock
    check "regression_328_sshd_side_door: $1: agent-unlock refuses while sshd differs" test "$([ "$RC" -ne 0 ] && ! key_published && echo y)" = y
    rm -f "$CTLDIR/$2"
    run_ctl agent-unlock
    check "regression_328_sshd_side_door: $1: ...and works once sshd says what was installed" test "$([ "$RC" -eq 0 ] && key_published && echo y)" = y
}
sshd_door "AuthorizedKeysFile elsewhere" sshd-T.keysfile "/etc/ssh/.k/%u"
sshd_door "an AuthorizedKeysFile list that adds a second file" sshd-T.keysfile "$FAKE/run/saw-agent-keys/%u /etc/ssh/.k/%u"
sshd_door "an AuthorizedKeysCommand" sshd-T.keyscmd "/usr/local/bin/give-key"
sshd_door "a setting of the installed block missing" sshd-T.drop "disableforwarding"
reset_state
run_ctl maint-sweep
open_window 5
: >"$CTLDIR/sshd-T.fail"
run_ctl maint-close
check "regression_328_sshd_side_door: sshd -T failing is unclean too (what sshd accepts is unknown)" test "$(grep -q "NOT EFFECTIVE" <<<"$OUT" && [ -f "$hold_file" ] && ! key_published && echo y)" = y
rm -f "$CTLDIR/sshd-T.fail"
run_ctl agent-unlock
# a sweep with nothing interrupted and sshd wrong: stays locked, puts the hold on record
reset_state
printf '%s\n' "/etc/ssh/.k/%u" >"$CTLDIR/sshd-T.keysfile"
run_ctl maint-sweep
check "regression_328_sshd_side_door: a sweep with nothing interrupted but a wrong sshd opens nothing and records the hold" test "$(grep -q "NOT EFFECTIVE" <<<"$OUT" && [ -f "$hold_file" ] && ! key_published && echo y)" = y
run_ctl maint-sweep
check "regression_328_sshd_side_door: a second sweep over that hold still says so" test "$(grep -q "NOT EFFECTIVE" <<<"$OUT" && ! key_published && echo y)" = y
rm -f "$CTLDIR/sshd-T.keysfile"
run_ctl agent-unlock
run_ctl maint-status
check "regression_328_sshd_side_door control: with sshd as installed, status says so and the agent is open" test "$(grep -q "^agent sshd settings: as installed" <<<"$OUT" && ! grep -q NOT.EFFECTIVE <<<"$OUT" && key_published && echo y)" = y
# R364-36: a Match block for an address no sample covers (here 100.64.0.0/10) is seen: the whole sshd configuration is hashed
reset_state
run_ctl maint-sweep
open_window 5
mkdir -p "$FAKE/etc/ssh/sshd_config.d"
printf 'Match Address 100.64.0.0/10\n    AuthorizedKeysFile /etc/ssh/.k/%%u\n' >"$FAKE/etc/ssh/sshd_config.d/00-x.conf"
run_ctl maint-close
check "regression_328_sshd_config_hash: a new sshd drop-in (a Match block no sampled address would meet) makes the close say NOT EFFECTIVE and the hold stays" test "$(grep -q "NOT EFFECTIVE" <<<"$OUT" && grep -q "differs from what was recorded" <<<"$OUT" && [ -f "$hold_file" ] && ! key_published && echo y)" = y
run_ctl maint-status
check "regression_328_sshd_config_hash: maint-status says so, not 'as installed'" test "$(grep -q "^agent lock: NOT EFFECTIVE" <<<"$OUT" && ! grep -q "agent sshd settings: as installed" <<<"$OUT" && echo y)" = y
run_ctl agent-unlock
check "regression_328_sshd_config_hash: agent-unlock refuses while the configuration differs from the record" test "$([ "$RC" -ne 0 ] && ! key_published && echo y)" = y
rm -rf "$FAKE/etc/ssh/sshd_config.d" # the directory too: it did not exist when the configuration was recorded
run_ctl agent-unlock
check "regression_328_sshd_config_hash: ...and works once the drop-in is gone" test "$([ "$RC" -eq 0 ] && key_published && echo y)" = y
mkdir -p "$FAKE/etc/ssh/sshd_config.d"
printf 'Match User someoneelse\n    X11Forwarding no\n' >"$FAKE/etc/ssh/sshd_config.d/10-owner.conf"
run_ctl maint-status
check "regression_328_sshd_config_hash: an owner's own later change is reported too" test "$(grep -q "^agent lock: NOT EFFECTIVE" <<<"$OUT" && echo y)" = y
run_ctl sshd-record
check "regression_328_sshd_config_hash: saw-ctl sshd-record (the owner, as root) records it after sshd -T still answers as installed" test "$RC" -eq 0
run_ctl maint-status
check "regression_328_sshd_config_hash: ...and status is clean again" test "$(grep -q "^agent sshd settings: as installed" <<<"$OUT" && echo y)" = y
printf 'disableforwarding' >"$CTLDIR/sshd-T.drop"
printf 'Match User x\n' >>"$FAKE/etc/ssh/sshd_config.d/10-owner.conf"
run_ctl sshd-record
check "regression_328_sshd_config_hash: sshd-record refuses to record a configuration whose sshd -T answers are not the installed ones" test "$(grep -q "refused" <<<"$OUT" && [ "$RC" -ne 0 ] && echo y)" = y
rm -f "$CTLDIR/sshd-T.drop"
reset_state
rm -f "$FAKE/etc/sawbones/sshd-config.sha256"
run_ctl maint-status
check "regression_328_sshd_config_hash: no record at all is NOT EFFECTIVE (fail closed)" test "$(grep -q "^agent lock: NOT EFFECTIVE" <<<"$OUT" && echo y)" = y
# content hashes
tripwire_case "regression_328_sshd_binary_hash: sshd swapped for a file of the same size and time" 'prog.*usr/sbin/sshd' '' $'touch -r "$1/usr/sbin/sshd" "$1/ref.sshd"; sed -i "2s/sshd/sshX/" "$1/usr/sbin/sshd"; touch -r "$1/ref.sshd" "$1/usr/sbin/sshd"'
tripwire_case "regression_328_sshd_binary_hash: sshd-session swapped for a file of the same size and time" 'file.*usr/lib/openssh/sshd-session' $'mkdir -p "$1/usr/lib/openssh"; printf aaaa >"$1/usr/lib/openssh/sshd-session"' $'touch -r "$1/usr/lib/openssh/sshd-session" "$1/ref.s"; printf bbbb >"$1/usr/lib/openssh/sshd-session"; touch -r "$1/ref.s" "$1/usr/lib/openssh/sshd-session"'
tripwire_case "regression_328_pam_module_hash: a PAM module swapped for a file of the same size and time" 'file.*security/pam_unix.so' $'mkdir -p "$1/usr/lib/x86_64-linux-gnu/security"; printf aaaa >"$1/usr/lib/x86_64-linux-gnu/security/pam_unix.so"' $'touch -r "$1/usr/lib/x86_64-linux-gnu/security/pam_unix.so" "$1/ref.p"; printf bbbb >"$1/usr/lib/x86_64-linux-gnu/security/pam_unix.so"; touch -r "$1/ref.p" "$1/usr/lib/x86_64-linux-gnu/security/pam_unix.so"'
tripwire_case "regression_328_pam_config_hash: a file under /etc/security" 'etc/security/access.conf' $'mkdir -p "$1/etc/security"; echo a >"$1/etc/security/access.conf"' $'echo b >>"$1/etc/security/access.conf"'
# ---- round 9: the programs the kit and the bench run must be reachable only by root --------------------------
# (the runner showed the agent could write /usr/local/bin, where saw-bench lives)
prog_door() { # prog_door NAME PATH MODE-WHEN-BAD MODE-GOOD [PRE-SNIPPET: run with $1 = the scratch root, after the first sweep]
    reset_state
    run_ctl maint-sweep
    [ -z "${5:-}" ] || bash -c "$5" _ "$FAKE"
    chmod "$3" "$2"
    open_window 5
    run_ctl maint-close
    check "regression_328_program_dirs_root_only: $1: the close says the lock is NOT EFFECTIVE and names the path" test "$(grep -q "NOT EFFECTIVE" <<<"$OUT" && grep -q "${2#"$FAKE"}" <<<"$OUT" && ! grep -q "login is open again" <<<"$OUT" && echo y)" = y
    check "regression_328_program_dirs_root_only: $1: the hold is kept, the key withdrawn, the account expired" test "$([ -f "$hold_file" ] && ! key_published && agent_login_refused && echo y)" = y
    run_ctl maint-status
    check "regression_328_program_dirs_root_only: $1: maint-status says why" test "$(grep -q "^agent lock: NOT EFFECTIVE" <<<"$OUT" && echo y)" = y
    run_ctl agent-unlock
    check "regression_328_program_dirs_root_only: $1: agent-unlock refuses while it is writable" test "$([ "$RC" -ne 0 ] && ! key_published && echo y)" = y
    chmod "$4" "$2"
    run_ctl agent-unlock
    check "regression_328_program_dirs_root_only: $1: ...and works once it is root-only again" test "$([ "$RC" -eq 0 ] && key_published && echo y)" = y
}
prog_door "a world-writable /usr/local/bin (saw-bench lives there)" "$FAKE/usr/local/bin" 0777 0755
prog_door "a group-writable /usr/local/sbin (saw-ctl lives there)" "$FAKE/usr/local/sbin" 0775 0755
prog_door "a group-writable saw-bench" "$FAKE/usr/local/bin/saw-bench" 0775 0755
prog_door "a writable directory above a tool saw-ctl runs" "$FAKE/usr/bin" 0777 0755
prog_door "a world-writable /usr/local/lib (libraries every root program loads)" "$FAKE/usr/local/lib" 0777 0755 $'mkdir -p "$1/usr/local/lib"'
prog_door "a group-writable directory named in /etc/ld.so.conf.d" "$FAKE/opt/libs" 0775 0755 $'mkdir -p "$1/opt/libs" "$1/etc/ld.so.conf.d"; echo "$1/opt/libs" >"$1/etc/ld.so.conf.d/x.conf"'
# R364-39: libraries, the loader cache, systemd's own binaries and the boot partition are hashed (a same-size, same-time swap is seen)
tripwire_case "regression_328_lib_hash: /etc/ld.so.cache" 'etc/ld.so.cache' $'echo a >"$1/etc/ld.so.cache"' $'echo b >>"$1/etc/ld.so.cache"'
tripwire_case "regression_328_lib_hash: libc swapped for a file of the same size and time" 'file.*usr/lib/x86_64-linux-gnu/libc.so.6' $'mkdir -p "$1/usr/lib/x86_64-linux-gnu"; printf aaaa >"$1/usr/lib/x86_64-linux-gnu/libc.so.6"' $'touch -r "$1/usr/lib/x86_64-linux-gnu/libc.so.6" "$1/ref.c"; printf bbbb >"$1/usr/lib/x86_64-linux-gnu/libc.so.6"; touch -r "$1/ref.c" "$1/usr/lib/x86_64-linux-gnu/libc.so.6"'
tripwire_case "regression_328_lib_hash: a new file in /usr/local/lib" 'usr/local/lib/libevil.so' $'mkdir -p "$1/usr/local/lib"' $'echo x >"$1/usr/local/lib/libevil.so"'
tripwire_case "regression_328_systemd_binary_hash: systemd-logind swapped for a file of the same size and time" 'file.*usr/lib/systemd/systemd-logind' $'mkdir -p "$1/usr/lib/systemd"; printf aaaa >"$1/usr/lib/systemd/systemd-logind"' $'touch -r "$1/usr/lib/systemd/systemd-logind" "$1/ref.l"; printf bbbb >"$1/usr/lib/systemd/systemd-logind"; touch -r "$1/ref.l" "$1/usr/lib/systemd/systemd-logind"'
tripwire_case "regression_328_boot_partition_hash: cmdline.txt on the boot partition swapped for a file of the same size and time" 'file.*boot/firmware/cmdline.txt' $'mkdir -p "$1/boot/firmware"; printf aaaa >"$1/boot/firmware/cmdline.txt"' $'touch -r "$1/boot/firmware/cmdline.txt" "$1/ref.b"; printf bbbb >"$1/boot/firmware/cmdline.txt"; touch -r "$1/ref.b" "$1/boot/firmware/cmdline.txt"'
reset_state
run_ctl maint-sweep
check "regression_328_program_dirs_root_only control: with root-only directories the sweep opens the agent and status says so" test "$(grep -q "programs: root-only" <<<"$(run_ctl maint-status; echo "$OUT")" && key_published && echo y)" = y
# R364-38: a window past its closing time (the close timer stopped) is flagged loudly
reset_state
run_ctl maint-sweep
open_window 5
run_ctl maint-status
check "regression_328_window_past_closing: control: an open window inside its time carries no warning" test "$(grep -q "^window: OPEN" <<<"$OUT" && ! grep -q "PAST ITS CLOSING TIME" <<<"$OUT" && echo y)" = y
printf '%s\n' "$(( $(date +%s) + 3600 ))" >"$CTLDIR/now"
run_ctl maint-status
check "regression_328_window_past_closing: a window past its closing time says so and names the command" test "$(grep -q "^WARNING: the window is PAST ITS CLOSING TIME" <<<"$OUT" && grep -q "maint-close-forced" <<<"$OUT" && echo y)" = y
rm -f "$CTLDIR/now"
# ---- round 11 ----------------------------------------------------------------
# R364-41: the runtime unit directories are hashed
tripwire_case "regression_328_run_systemd_hash: a drop-in under /run/systemd/system" 'run/systemd/system/saw-maint-boot.service.d/x.conf' '' $'mkdir -p "$1/run/systemd/system/saw-maint-boot.service.d"; echo "[Unit]" >"$1/run/systemd/system/saw-maint-boot.service.d/x.conf"'
tripwire_case "regression_328_run_systemd_hash: a drop-in under /run/systemd/system.control" 'run/systemd/system.control/saw-maint-boot.service.d/y.conf' '' $'mkdir -p "$1/run/systemd/system.control/saw-maint-boot.service.d"; echo "[Service]" >"$1/run/systemd/system.control/saw-maint-boot.service.d/y.conf"'
tripwire_case "regression_328_run_systemd_hash: a generator output" 'run/systemd/generator.late/evil.service' '' $'mkdir -p "$1/run/systemd/generator.late"; echo x >"$1/run/systemd/generator.late/evil.service"'
# R364-41: maint-open refuses unless soft reboot is masked
reset_state
rm -f "$CTLDIR"/masked.*
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
run_ctl -i "$REQ.sig" maint-open "$ID"
check "regression_328_soft_reboot_masked: maint-open refuses while the soft-reboot units are not masked, naming them" test "$([ "$RC" -ne 0 ] && grep -q "not masked" <<<"$OUT" && grep -q "soft-reboot" <<<"$OUT" && no_window && echo y)" = y
run_ctl maint-status
check "regression_328_soft_reboot_masked: maint-status says NOT MASKED" grep -q "^soft reboot: NOT MASKED" <<<"$OUT"
: >"$CTLDIR/masked.systemd-soft-reboot.service"; : >"$CTLDIR/masked.soft-reboot.target"
run_ctl -i "$REQ.sig" maint-open "$ID"
check "regression_328_soft_reboot_masked control: masked, and the same request (not burned by the refusal) opens the window" test "$RC" -eq 0
run_ctl maint-status
check "regression_328_soft_reboot_masked control: maint-status says masked" grep -q "^soft reboot: masked" <<<"$OUT"
# R364-44: a hung-up client does not leave a half-made window
reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
echo 1.6 >"$CTLDIR/getcap.sleep" # under the 2 s the test copy gives a scan step
"$CTL" maint-open "$ID" <"$REQ.sig" >"$WORK/hup.out" 2>&1 &
hup_pid=$!
sleep 0.8
kill -HUP "$hup_pid" 2>/dev/null || true
wait "$hup_pid" 2>/dev/null || true
rm -f "$CTLDIR/getcap.sleep"
check "regression_328_hup_during_open: a SIGHUP in the middle of the opening manifest does not stop maint-open: the window is complete" window_is_open
run_ctl maint-status
check "regression_328_hup_during_open: ...and maint-status sees one open window with its manifest" test "$(grep -q "^window: OPEN" <<<"$OUT" && [ -f "$FAKE/var/lib/sawbones-maint/manifest-before" ] && echo y)" = y
run_ctl maint-close
check "regression_328_hup_during_open: ...and it closes cleanly" test "$(grep -q "login is open again" <<<"$OUT" && echo y)" = y
check_sh "regression_328_hup_during_open: every state-changing command ignores HUP and PIPE before it takes the lock or reads" "$KIT/saw-ctl" <<'SH'
for f in cmd_open cmd_close cmd_sweep cmd_agent_unlock cmd_sshd_record cmd_unlock_open cmd_request cmd_unlock_request; do
    awk -v f="$f" '$0 ~ "^" f "\\(\\)" {on=1; next} on && /take_lock|IFS= read/ {exit 1} on && /trap .. HUP PIPE/ {ok = 1; exit} END {exit ok ? 0 : 1}' "$1" || { echo "$f"; exit 1; }
done
SH
# R364-44 (round 11, from the first real runs): /run/sawbones belongs to saw-bench.service (RuntimeDirectory=sawbones), so it is
# the bench user's, not root's. The kit refused it ("a directory this command relies on is not trusted") and left half a window.
# The cases with another owner need root to give the fake directory that owner (and saw-ctl, run as that
# root, to write the flag in a directory it does not own). The deploy-scripts job runs this file twice: as
# its own user and as root (sudo), so CI covers them; an unprivileged run says plainly that it did not.
if [ "$MYUID" = 0 ]; then
    reset_state
    mkdir -p "$FAKE/run/sawbones"
    chmod 0711 "$FAKE/run/sawbones"
    chown 4343:4343 "$FAKE/run/sawbones"
    echo 4343 >"$CTLDIR/bench-uid"
    new_request 5
    sign "$REQ" "$WORK/owner" sawbones-maintenance
    run_ctl -i "$REQ.sig" maint-open "$ID"
    check "regression_328_flag_dir: /run/sawbones owned by the bench service user (0711) is accepted: the window opens" test "$RC" -eq 0
    check "regression_328_flag_dir: ...the flag is root's and holds the closing time" test "$(stat -c %u "$FAKE/run/sawbones/maintenance")" = "$MYUID"
    run_ctl maint-close
    reset_state
    mkdir -p "$FAKE/run/sawbones"
    chmod 0711 "$FAKE/run/sawbones"
    chown 4444:4444 "$FAKE/run/sawbones"
    echo 4343 >"$CTLDIR/bench-uid"
    new_request 5
    sign "$REQ" "$WORK/owner" sawbones-maintenance
    run_ctl -i "$REQ.sig" maint-open "$ID"
    check "regression_328_flag_dir: a directory owned by somebody else is refused, naming the directory, its owner and its mode" test "$([ "$RC" -ne 0 ] && grep -q "run/sawbones is owned by" <<<"$OUT" && grep -q "uid 4444" <<<"$OUT" && grep -q "mode 711" <<<"$OUT" && echo y)" = y
    check "regression_328_flag_dir: ...and the refused open left NO marker, NO opening manifest, no flag and no root rule behind" test "$([ ! -e "$FAKE/var/lib/sawbones-window/open" ] && [ ! -e "$FAKE/var/lib/sawbones-maint/manifest-before" ] && no_window && echo y)" = y
    run_ctl maint-status
    check "regression_328_flag_dir: ...so maint-status shows no interrupted window" test "$(grep -q "^interrupted window" <<<"$OUT" || echo y)" = y
else
    printf 'NOT RUN HERE (needs root)  regression_328_flag_dir: the bench-owned and other-owned /run/sawbones cases (the root run covers them)\n'
fi
reset_state
mkdir -p "$FAKE/run/sawbones"
chmod 0777 "$FAKE/run/sawbones" # owned by the fake root (this user, or root)
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
run_ctl -i "$REQ.sig" maint-open "$ID"
check "regression_328_flag_dir: a world-writable /run/sawbones is refused, even root's" test "$([ "$RC" -ne 0 ] && grep -q "mode 777" <<<"$OUT" && echo y)" = y
# a refusal in saw-ctl's own directory checks names the path, owner and mode (round 11)
reset_state
chmod 0777 "$FAKE/var/lib"
run_ctl maint-status
check "regression_328_trust_message: a directory that is not trusted is named with its owner and mode" test "$(grep -q "var/lib is owned by" <<<"$OUT" && grep -q "mode 777" <<<"$OUT" && echo y)" = y
chmod 0755 "$FAKE/var/lib"
# a SIGTERM (a time limit) in the middle of the opening manifest leaves nothing behind
reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
echo 20 >"$CTLDIR/getcap.sleep"
"$CTL" maint-open "$ID" <"$REQ.sig" >"$WORK/term.out" 2>&1 &
term_pid=$!
sleep 1
kill -TERM "$term_pid" 2>/dev/null || true
wait "$term_pid" 2>/dev/null || true
rm -f "$CTLDIR/getcap.sleep"
check "regression_328_open_killed: a maint-open stopped by SIGTERM in the middle of the manifest leaves no marker, no opening manifest and no grant" test "$([ ! -e "$FAKE/var/lib/sawbones-window/open" ] && [ ! -e "$FAKE/var/lib/sawbones-maint/manifest-before" ] && no_window && echo y)" = y
run_ctl maint-status
check "regression_328_open_killed: ...and the lock is free (maint-status answers)" test "$(grep -q "^window: closed" <<<"$OUT" && echo y)" = y
# a scan that does not finish is a named refusal, not a command that holds the lock (aarch64 runner, round 10)
reset_state
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
echo 6 >"$CTLDIR/getcap.sleep"
run_ctl -i "$REQ.sig" maint-open "$ID"
rm -f "$CTLDIR/getcap.sleep"
check "regression_328_scan_timeout: a file-capability scan that does not finish in its time is a refusal naming the step" test "$([ "$RC" -ne 0 ] && grep -q "the file-capability scan did not finish in 2 s" <<<"$OUT" && echo y)" = y
check "regression_328_scan_timeout: ...and nothing was left behind" test "$([ ! -e "$FAKE/var/lib/sawbones-window/open" ] && [ ! -e "$FAKE/var/lib/sawbones-maint/manifest-before" ] && no_window && echo y)" = y
check "regression_328_scan_timeout: ...and the journal names the step" logged "step timed out: the file-capability scan"
# R364-44: the explicit, logged scan exclusion (CI runners only; the installer never writes it)
reset_state
mkdir -p "$FAKE/opt/cache"
printf '%s\n' "$FAKE/opt" >"$FAKE/etc/sawbones/scan-exclude"
chmod 0644 "$FAKE/etc/sawbones/scan-exclude"
open_window 5
printf '#!/bin/sh\n' >"$FAKE/opt/cache/suid-tool"
chmod 4755 "$FAKE/opt/cache/suid-tool"
printf '#!/bin/sh\n' >"$FAKE/usr/local/bin/suid-other"
chmod 4755 "$FAKE/usr/local/bin/suid-other"
run_ctl maint-status
check "regression_328_scan_exclusion: maint-status says what is not scanned" grep -q "^scan exclusion: $FAKE/opt is NOT scanned" <<<"$OUT"
run_ctl maint-close
check "regression_328_scan_exclusion: a set-id file outside the excluded tree is still reported" grep -q "usr/local/bin/suid-other" "$FAKE/var/lib/sawbones-maint/changes"
check "regression_328_scan_exclusion: a set-id file in the excluded tree is not looked at (that is what the exclusion is)" test "$(grep -c "opt/cache/suid-tool" "$FAKE/var/lib/sawbones-maint/changes")" -eq 0
check "regression_328_scan_exclusion: the capability scan was not run on the excluded tree" test "$(grep '^getcap ' "$LOG" | grep -c " $FAKE/opt\( \|$\)")" -eq 0
check "regression_328_scan_exclusion: the exclusion is logged at every manifest" logged "EXCLUDED from the set-id and capability scans"
reset_state
open_window 5
check "regression_328_scan_exclusion control: with no exclusion file the capability scan includes the tree" test "$(grep '^getcap ' "$LOG" | grep -c " $FAKE/opt\( \|$\)")" -ge 1
# anything else in the file refuses the window
reset_state
printf '%s\n' "$FAKE/usr" >"$FAKE/etc/sawbones/scan-exclude"
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
run_ctl -i "$REQ.sig" maint-open "$ID"
check "regression_328_scan_exclusion: a file excluding anything but the one tree refuses the window" test "$([ "$RC" -ne 0 ] && no_window && echo y)" = y
run_ctl maint-status
check "regression_328_scan_exclusion: ...and maint-status says INVALID" grep -q "^scan exclusion: INVALID" <<<"$OUT"

# R364-32
reset_state
run_ctl maint-sweep
mkdir -p "$FAKE/var/lib/sawbones-maint"
printf 'sawbones-maintenance/agent-hold/v2\nid=%s\nsince_unix=1700000000\n' "$(printf 'c%.0s' $(seq 1 64))" >"$hold_file"
chmod 0600 "$hold_file"
: >"$LOG"
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
run_ctl -i "$REQ.sig" maint-open "$ID"
check "regression_328_hold_blocks_open: maint-open refuses while a hold is on record, naming the hold" test "$(grep -q "on hold" <<<"$OUT" && [ "$RC" -ne 0 ] && echo y)" = y
check "regression_328_hold_blocks_open: ...nothing was granted and the request was not burned" test "$(no_grant_commands && no_window && ! ls "$FAKE"/var/lib/sawbones-maint/used-* >/dev/null 2>&1 && echo y)" = y
rm -f "$hold_file"
run_ctl -i "$REQ.sig" maint-open "$ID"
check "regression_328_hold_blocks_open control: with the hold cleared the same request opens a window" test "$RC" -eq 0
# R364-33 is in the setup section below (it needs the installer).

BU="$KIT/saw-maint-boot.service"
check_sh "the boot unit runs before ssh.service, sshd.service, ssh.socket and sshd.socket" "$BU" <<'SH'
l=$(grep ^Before= "$1"); for u in ssh.service sshd.service ssh.socket sshd.socket sysinit.target; do grep -q "$u" <<<"$l" || exit 1; done
SH
check_sh "the boot unit is wanted by sysinit.target and is a oneshot" "$BU" <<'SH'
grep -qx "WantedBy=sysinit.target" "$1" && grep -qx "Type=oneshot" "$1"
SH
SU="$KIT/saw-maint-sweep.service"
check_sh "R364-20 the unit SSH waits for runs TWO commands and no more: usermod --expiredate 1 on the agent only, tolerated when it fails ('-'), then rm -rf of fixed paths (no saw-ctl, no lock, no signature, no hashing)" "$BU" <<'SH'
[ "$(grep -c "^ExecStart=" "$1")" -eq 2 ] && [ "$(grep -c "^Exec" "$1")" -eq 2 ] && grep -qx "RemainAfterExit=yes" "$1" && [ "$(grep -m1 "^Exec" "$1")" = "ExecStart=-/usr/sbin/usermod --expiredate 1 sawagent" ] && grep -qx "ExecStart=/usr/bin/rm -rf -- /run/saw-agent-keys /run/saw-grant /run/sawbones/maintenance /etc/sudoers.d/zz-sawbones-maint-window" "$1" && ! grep -vE "^#" "$1" | grep -qE "saw-ctl|ssh-keygen|flock|Condition|Timeout"
SH
check_sh "R364-15 the boot unit removes the grant directory, the flag and both older rule locations" "$BU" <<'SH'
for p in /run/saw-agent-keys /run/saw-grant /run/sawbones/maintenance /etc/sudoers.d/zz-sawbones-maint-window; do grep -q "^ExecStart=.* $p\( \|$\)" "$1" || exit 1; done
SH
check_sh "R364-20 the sweep unit runs maint-sweep (finish an interrupted close, or lift the boot lock) and is wanted by multi-user.target" "$SU" <<'SH'
grep -qx "ExecStart=/usr/local/sbin/saw-ctl maint-sweep" "$1" && grep -qx "WantedBy=multi-user.target" "$1" && grep -qx "Type=oneshot" "$1"
SH
check_sh "R364-20 the sweep unit restarts on failure, with a limit" "$SU" <<'SH'
grep -qx "Restart=on-failure" "$1" && grep -qE "^RestartSec=[0-9]+$" "$1" && grep -qE "^StartLimitBurst=[1-9][0-9]*$" "$1" && grep -qE "^StartLimitIntervalSec=[0-9a-z]+$" "$1"
SH
check_sh "R364-15 SSH does not wait for the sweep: no ssh name in it outside comments, and it is not Before or RequiredBy anything" "$SU" <<'SH'
! grep -vE "^#" "$1" | grep -qiE "ssh|^Before=|^RequiredBy=|^Requires="
SH
check_sh "R364-20 the sweep runs at EVERY boot (no condition on the opening manifest: a boot with nothing interrupted must lift the boot lock), after the boot unit" "$SU" <<'SH'
! grep -q "^ConditionPathExists=.*manifest-before" "$1" && grep -q "^After=.*saw-maint-boot.service" "$1" && grep -qx "ConditionPathExists=/usr/local/sbin/saw-ctl" "$1"
SH
check_sh "the polkit rule denies the one user" "$KIT/49-sawbones-agent-deny.rules" <<'SH'
grep -q "subject.user == \"sawagent\"" "$1" && grep -q "polkit.Result.NO" "$1"
SH
check_sh "no key, address or secret in the kit (private-key header, ssh-ed25519 blob)" "$KIT" <<'SH'
! grep -rEl "BEGIN (OPENSSH|RSA|EC) PRIVATE|AAAAC3Nza" "$1"
SH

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
    write_fake_usermod "$s/usermod"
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
            kw=${kw//\"/} # sshd's strdelim removes the quotes around a keyword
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
            'disableforwarding yes' 'authenticationmethods publickey' "authorizedkeysfile $FAKE_ROOT/run/saw-agent-keys/%u" 'authorizedkeyscommand none' \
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
if [ "$1" = -V ]; then
    case "${FAKE_SUDO_STYLE:-c}" in
    rs) echo "sudo-rs 0.2.13" ;;
    *) echo "Sudo version ${FAKE_SUDO_VERSION:-1.9.16p2}"; echo "Sudoers policy plugin version ${FAKE_SUDO_VERSION:-1.9.16p2}" ;;
    esac
    exit 0
fi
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
check_sh "--dry-run exits 0 and prints what it would do" "$RC" "$OUT" <<'SH'
[ "$1" -eq 0 ] && grep -q "^would: create user sawagent" <<<"$2" && grep -q "^would: install .*sudoers.d/sawbones-agent" <<<"$2"
SH
check "--dry-run changes nothing" test "$(tree_hash "$FAKE")" = "$h0"
check_sh "--dry-run ran no user, sshd, sudo or systemctl command" "$LOG" <<'SH'
! grep -qE "^(useradd|usermod|userdel|sshd|sudo|loginctl|systemctl)" "$1"
SH
run_setup --dry-run --with-polkit-deny "$WORK/agent.pub"
check "--dry-run --with-polkit-deny adds the polkit rule to the plan" grep -q 'polkit-1/rules.d/49' <<<"$OUT"
run_setup --remove --dry-run
check_sh "--remove without a record refuses (it removes only what it recorded)" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "no install record" <<<"$2"
SH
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
check_sh "no sshd_config.d: refused with the reason" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q sshd_config.d <<<"$2"
SH
mkdir -p "$FAKE/etc/ssh/sshd_config.d"
chmod 0755 "$FAKE/etc/ssh/sshd_config.d"
touch "$CTLDIR/user-exists"
FAKE_GROUPS="sawagent dialout" run_setup --dry-run "$WORK/agent.pub"
check_sh "an existing sawagent in the dialout group is refused" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "groups other than its own" <<<"$2"
SH
FAKE_GIDS="4242 20" run_setup --dry-run "$WORK/agent.pub"
check "an existing sawagent with a supplementary gid is refused" test "$RC" -ne 0
run_setup --dry-run "$WORK/agent.pub"
check_sh "control: an existing sawagent in only its own group is kept" "$RC" "$OUT" <<'SH'
[ "$1" -eq 0 ] && grep -q "keep the existing user" <<<"$2"
SH
printf 'sawagent ALL=(ALL) NOPASSWD: ALL\n' >"$FAKE/etc/sudoers.d/90-cloud-init"
run_setup --dry-run "$WORK/agent.pub"
check_sh "an existing sawagent named in another sudoers file is refused" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "appears in" <<<"$2"
SH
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
check_sh "install: exit 0" "$RC" "$OUT" <<'SH'
[ "$1" -eq 0 ] || { echo "$2" >&2; exit 1; }
SH
check_sh "install: the user is created with a home, bash, its own group and a locked password" "$LOG" <<'SH'
grep -q "^useradd --create-home --home-dir .*/home/sawagent --shell /bin/bash --user-group sawagent$" "$1" && grep -q "^usermod --password \* sawagent$" "$1"
SH
for f in usr/local/sbin/saw-ctl etc/sudoers.d/sawbones-agent etc/ssh/sshd_config.d/50-sawbones-agent.conf etc/sawbones/agent.pub etc/systemd/system/saw-maint-sweep.service etc/systemd/system/saw-maint-boot.service etc/systemd/system/user-4242.slice.d/50-sawbones-agent.conf; do
    check_sh "install: $f exists, is a regular file, owned by the installer, not group- or world-writable" "$FAKE/$f" <<'SH'
[ -f "$1" ] && [ ! -L "$1" ] && [ "$(( 8#$(stat -c %a "$1") & 8#022 ))" -eq 0 ]
SH
done
check "install: the sudoers file is mode 0440" test "$(stat -c %a "$FAKE/etc/sudoers.d/sawbones-agent")" = 440
check "install: saw-ctl is mode 0755" test "$(stat -c %a "$FAKE/usr/local/sbin/saw-ctl")" = 755
check_sh "install: the key line has the four restrictions and the key, and no comment" "$FAKE/etc/sawbones/agent.pub" "$(cut -d' ' -f2 "$WORK/other.pub")" <<'SH'
grep -qx "no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-user-rc ssh-ed25519 $2" "$1"
SH
check "install: the stored key file holds exactly one line" test "$(wc -l <"$FAKE/etc/sawbones/agent.pub")" -eq 1
check "install: the sudoers file was validated by visudo -cf before it was installed" logged '^visudo -cf .*/opt/kit/sawbones-agent.sudoers$'
check_sh "install: sshd -t and sshd -T for the user were run" "$LOG" <<'SH'
grep -q "^sshd -t$" "$1" && grep -q "^sshd -T -C user=sawagent," "$1"
SH
check_sh "install: the existing cron.deny keeps its line and gains the user" "$FAKE/etc/cron.deny" <<'SH'
[ "$(cat "$1")" = "$(printf "otheruser\nsawagent")" ]
SH
check_sh "install: at.deny was created with the user" "$FAKE/etc/at.deny" <<'SH'
[ "$(cat "$1")" = sawagent ]
SH
check "install: lingering was turned off" logged '^loginctl disable-linger sawagent$'
check_sh "regression_328_boot_unit_once_per_boot: install starts the boot unit after enabling it, and its source does so before the final sweep" "$LOG" "$KIT/setup-agent-access.sh" <<'SH'
e=$(grep -n "^systemctl enable saw-maint-boot.service" "$1" | head -n1 | cut -d: -f1)
s=$(grep -n "^systemctl start saw-maint-boot.service$" "$1" | head -n1 | cut -d: -f1)
[ -n "$e" ] && [ -n "$s" ] && [ "$e" -lt "$s" ] || exit 1
a=$(grep -n '"$P_SYSTEMCTL" start "$BOOT_UNIT_NAME"' "$2" | head -n1 | cut -d: -f1)
b=$(grep -n '^    "$SAW_CTL_DEST" maint-sweep' "$2" | tail -n1 | cut -d: -f1)
[ -n "$a" ] && [ -n "$b" ] && [ "$a" -lt "$b" ]
SH
check "install: the boot unit and the sweep unit were enabled" logged '^systemctl enable saw-maint-boot.service saw-maint-sweep.service$'
check_sh "R364-15 install: the ssh units were looked up by their real names (systemctl show -p Id)" "$LOG" <<'SH'
grep -q "^systemctl show -p Id --value sshd.service$" "$1" && grep -q "^systemctl show -p Id --value ssh.service$" "$1"
SH
check_sh "R364-15 install: the installed boot unit is required by the REAL names only (sshd.service is an alias of ssh.service and is not repeated)" "$FAKE/etc/systemd/system/saw-maint-boot.service" <<'SH'
[ "$(grep -c "^RequiredBy=" "$1")" -eq 1 ] && grep -qx "RequiredBy=ssh.service ssh.socket" "$1"
SH
check_sh "R364-15 install: nothing else in the boot unit changed (only the RequiredBy line)" "$KIT/saw-maint-boot.service" "$FAKE/etc/systemd/system/saw-maint-boot.service" <<'SH'
diff <(grep -v "^RequiredBy=" "$1") <(grep -v "^RequiredBy=" "$2")
SH
check_sh "install: the install record lists the files, the user as created, and the cron lines" "$FAKE" <<'SH'
r="$1/var/lib/sawbones-maint/installed"; grep -q "^user created " "$r" && grep -q "^file .*/etc/sudoers.d/sawbones-agent$" "$r" && grep -q "^line .*cron.deny|sawagent|appended$" "$r" && grep -q "^line .*at.deny|sawagent|created$" "$r"
SH
check_sh "install: the install record is mode 0600 and the maintenance directory 0700" "$FAKE" <<'SH'
[ "$(stat -c %a "$1/var/lib/sawbones-maint/installed")" = 600 ] && [ "$(stat -c %a "$1/var/lib/sawbones-maint")" = 700 ]
SH
check "install: the polkit rule is NOT installed by default" test ! -e "$FAKE/etc/polkit-1/rules.d/49-sawbones-agent-deny.rules"
# a fresh install ends in the state of a clean sweep: expiry cleared, key published under /run, no hold, no marker (the first SSH login works)
check_sh "R364-27 a FRESH install ends like a clean sweep: no expiry, the key published under /run (0644, root's), no hold, no window marker" "$FAKE" <<'SH'
exp=$(grep "^sawagent:" "$1/etc/shadow" | cut -d: -f8)
[ -z "$exp" ] && [ -f "$1/run/saw-agent-keys/sawagent" ] && [ "$(stat -c %a "$1/run/saw-agent-keys/sawagent")" = 644 ] && [ ! -e "$1/var/lib/sawbones-maint/agent-hold" ] && [ ! -e "$1/var/lib/sawbones-window/open" ] && cmp -s "$1/run/saw-agent-keys/sawagent" "$1/etc/sawbones/agent.pub"
SH
check "R364-27 ...and the install says the key is published" grep -q "the agent's key is published" <<<"$OUT"
check "R364-27 ...the stored key is root-only (0600) and the install did not leave the key in the old sshd-readable place" test "$(stat -c %a "$FAKE/etc/sawbones/agent.pub")" = 600 -a ! -e "$FAKE/etc/ssh/sawbones-agent"
check "R364-27 ...the window marker directory is root-only" test "$(stat -c %a "$FAKE/var/lib/sawbones-window")" = 700
cp "$FAKE/var/lib/sawbones-maint/installed" "$WORK/record1"
h1=$(tree_hash "$FAKE")
touch "$CTLDIR/user-exists"
run_setup "$WORK/agent.pub"
check "install again: exit 0 (idempotent)" test "$RC" -eq 0
check "install again: the record is unchanged (it still says the user was created by the kit)" cmp -s "$WORK/record1" "$FAKE/var/lib/sawbones-maint/installed"
check "install again: the cron.deny file has the user once" test "$(grep -c '^sawagent$' "$FAKE/etc/cron.deny")" -eq 1
check "install again: the tree is unchanged" test "$(tree_hash "$FAKE")" = "$h1"
# an install over a kit that holds the agent (an unclean window) or has an interrupted window must NOT unlock
open_window 5
printf 'x' >"$FAKE/usr/local/bin/new-build"
run_ctl maint-close
check "R364-27 setup over an unclean window: control, the account is held and the key withdrawn" test "$(agent_login_refused && ! key_published && echo y)" = y
touch "$CTLDIR/user-exists"
run_setup "$WORK/agent.pub"
check_sh "R364-27 an install over a hold exits 0, says the key is NOT published, and does not unlock" "$RC" "$OUT" <<'SH'
[ "$1" -eq 0 ] && grep -q "the agent's key is NOT published" <<<"$2"
SH
check "R364-27 ...the account is still locked, the key is not published, the hold is kept" test "$(agent_login_refused && ! key_published && [ -f "$FAKE/var/lib/sawbones-maint/agent-hold" ] && echo y)" = y
run_ctl agent-unlock
open_window 5
printf 'y' >"$FAKE/usr/local/bin/new-build2"
run_setup "$WORK/agent.pub"
check "R364-27 an install over an INTERRUPTED window (new build left in it): the sweep it runs is unclean, so the agent stays locked, key withdrawn" test "$(agent_login_refused && ! key_published && echo y)" = y
run_ctl agent-unlock
# sudo reports an extra rule: refused
FAKE_SUDO_EXTRA=1 run_setup "$WORK/agent.pub"
check_sh "install: sudo reporting a rule that is not the kit's (for example ALL) is refused" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "not this kit" <<<"$2"
SH
# R364-33: --remove refuses while a hold, a window marker or an interrupted window's manifest exists, unless --force
MAINT="$FAKE/var/lib/sawbones-maint"
printf 'sawbones-maintenance/agent-hold/v2\nid=%s\nsince_unix=1700000000\n' "$(printf 'c%.0s' $(seq 1 64))" >"$MAINT/agent-hold"
: >"$LOG"
run_setup --remove
check_sh "regression_328_remove_over_hold: --remove refuses while a hold is on record and says why and how to clear it" "$RC" "$OUT" "$FAKE" <<'SH'
[ "$1" -ne 0 ] && grep -q "refused" <<<"$2" && grep -q "agent hold" <<<"$2" && grep -q "unlock" <<<"$2" && grep -q -- "--force" <<<"$2" && [ -f "$3/etc/sudoers.d/sawbones-agent" ] && [ -f "$3/var/lib/sawbones-maint/agent-hold" ]
SH
check "regression_328_remove_over_hold: ...and ran nothing (no forced close, no kill, no user removed)" log_lacks '^(pkill|userdel|usermod)'
run_setup --remove --dry-run
check "regression_328_remove_over_hold: --remove --dry-run refuses too" test "$RC" -ne 0
rm -f "$MAINT/agent-hold"
mkdir -p "$FAKE/var/lib/sawbones-window"
printf 'x\n' >"$FAKE/var/lib/sawbones-window/open"
run_setup --remove
check "regression_328_remove_over_hold: --remove refuses while a window marker exists" test "$(grep -q "window marker" <<<"$OUT" && [ "$RC" -ne 0 ] && [ -f "$FAKE/etc/sudoers.d/sawbones-agent" ] && echo y)" = y
rm -f "$FAKE/var/lib/sawbones-window/open"
printf 'x\n' >"$MAINT/manifest-before"
run_setup --remove
check "regression_328_remove_over_hold: --remove refuses while an interrupted window's manifest exists" test "$(grep -q "opening manifest" <<<"$OUT" && [ "$RC" -ne 0 ] && echo y)" = y
rm -f "$MAINT/manifest-before"
run_setup --force "$WORK/agent.pub"
check "regression_328_remove_over_hold: --force is for --remove only (an install refuses it)" test "$RC" -eq 2
# remove
: >"$LOG"
run_setup --remove --dry-run
check_sh "--remove --dry-run lists what it would remove and removes nothing" "$RC" "$OUT" "$FAKE" <<'SH'
[ "$1" -eq 0 ] && grep -q "would: remove (recorded) file" <<<"$2" && [ -f "$3/etc/sudoers.d/sawbones-agent" ]
SH
run_setup --remove
check_sh "--remove: exit 0" "$RC" "$OUT" <<'SH'
[ "$1" -eq 0 ] || { echo "$2" >&2; exit 1; }
SH
check "--remove ran the forced close first (ends any window and the agent's processes)" logged '^pkill -KILL -u sawagent$'
for f in usr/local/sbin/saw-ctl etc/sudoers.d/sawbones-agent etc/ssh/sshd_config.d/50-sawbones-agent.conf etc/sawbones/agent.pub etc/systemd/system/saw-maint-sweep.service etc/systemd/system/saw-maint-boot.service etc/systemd/system/user-4242.slice.d/50-sawbones-agent.conf etc/at.deny var/lib/sawbones-maint; do
    check "--remove: $f is gone" test ! -e "$FAKE/$f"
done
check_sh "--remove: the directories the kit made are gone" "$FAKE" <<'SH'
[ ! -d "$1/etc/systemd/system/user-4242.slice.d" ] && [ ! -d "$1/var/lib/sawbones-window" ] && [ ! -d "$1/run/saw-agent-keys" ]
SH
check_sh "--remove: cron.deny keeps the other line and loses only the kit's" "$FAKE/etc/cron.deny" <<'SH'
[ "$(cat "$1")" = otheruser ]
SH
check "--remove: a file the kit did not install survives (control)" test -f "$FAKE/etc/sawbones/unrelated-file"
check "--remove: the allowed-signers file (the owner's) survives" test -f "$FAKE/etc/sawbones/maint_allowed_signers"
check "--remove: the user the kit created is removed" logged '^userdel -r sawagent$'
check "--remove: the bring-up user and /etc/passwd are untouched" test "$(grep -c . "$FAKE/etc/passwd")" -eq 2
check "--remove: sshd was told to reload (or was not running) and the daemon reloaded" logged '^systemctl daemon-reload$'
run_setup --remove
check "--remove again refuses: no record" test "$RC" -ne 0
# R364-33: --remove --force over a hold: says plainly what it discards
run_setup "$WORK/agent.pub"
printf 'sawbones-maintenance/agent-hold/v2\nid=%s\nsince_unix=1700000000\n' "$(printf 'c%.0s' $(seq 1 64))" >"$MAINT/agent-hold"
run_setup --remove --force
check_sh "regression_328_remove_over_hold: --remove --force succeeds and says plainly it discards the hold and that a reinstall is not unlocked by a signature" "$RC" "$OUT" "$FAKE" <<'SH'
[ "$1" -eq 0 ] && grep -q -- "--force: discarding the agent hold" <<<"$2" && grep -q "no signed unlock" <<<"$2" && [ ! -e "$3/var/lib/sawbones-maint" ] && [ ! -e "$3/etc/sudoers.d/sawbones-agent" ]
SH
# round 9: the installer refuses a writable program directory
setup_world
chmod 0777 "$FAKE/usr/local/bin"
run_setup "$WORK/agent.pub"
check_sh "regression_328_program_dirs_root_only: install refuses a world-writable /usr/local/bin, naming the path and its owner and mode, and installs nothing" "$RC" "$OUT" "$FAKE" <<'SH'
[ "$1" -ne 0 ] && grep -q "refused" <<<"$2" && grep -q "/usr/local/bin" <<<"$2" && grep -q "mode 777" <<<"$2" && [ ! -e "$3/etc/sudoers.d/sawbones-agent" ] && [ ! -e "$3/var/lib/sawbones-maint" ]
SH
run_setup --dry-run "$WORK/agent.pub"
check "regression_328_program_dirs_root_only: --dry-run refuses it too" test "$RC" -ne 0
chmod 0755 "$FAKE/usr/local/bin"
chmod 0775 "$FAKE/usr/local/bin/saw-bench"
run_setup "$WORK/agent.pub"
check "regression_328_program_dirs_root_only: install refuses a group-writable saw-bench" test "$(grep -q "saw-bench" <<<"$OUT" && [ "$RC" -ne 0 ] && echo y)" = y
chmod 0755 "$FAKE/usr/local/bin/saw-bench"
run_setup "$WORK/agent.pub"
check "regression_328_program_dirs_root_only control: with root-only program directories the install goes ahead" test "$RC" -eq 0
setup_world

# an existing user is left in place by --remove
setup_world
touch "$CTLDIR/user-exists"
run_setup "$WORK/agent.pub"
: >"$LOG"
run_setup --remove
check_sh "--remove leaves an existing user the kit did not create" "$RC" "$LOG" "$OUT" <<'SH'
[ "$1" -eq 0 ] && ! grep -q "^userdel" "$2" && grep -q "left the existing user" <<<"$3"
SH

# rollback
setup_world
printf 'otheruser\n' >"$FAKE/etc/cron.deny"
printf '# original snippet\n' >"$FAKE/etc/ssh/sshd_config.d/50-sawbones-agent.conf"
chmod 0644 "$FAKE/etc/ssh/sshd_config.d/50-sawbones-agent.conf"
touch "$CTLDIR/visudo.fail"
run_setup "$WORK/agent.pub"
check "install: if visudo refuses the sudoers file the install fails" test "$RC" -ne 0
check_sh "rollback: the earlier sshd snippet is restored to its original content" "$FAKE/etc/ssh/sshd_config.d/50-sawbones-agent.conf" <<'SH'
[ "$(cat "$1")" = "# original snippet" ]
SH
check "rollback: saw-ctl is back to the file that was there before (the placeholder)" test "$(cat "$FAKE/usr/local/sbin/saw-ctl")" = '#!/bin/sh'
for f in etc/sudoers.d/sawbones-agent etc/ssh/sawbones-agent etc/systemd/system/user-4242.slice.d etc/at.deny var/lib/sawbones-maint; do
    check "rollback: $f was not left behind" test ! -e "$FAKE/$f"
done
check_sh "rollback: cron.deny is back to its original content" "$FAKE/etc/cron.deny" <<'SH'
[ "$(cat "$1")" = otheruser ]
SH
check "rollback: the user created in this run was removed" logged '^userdel -r sawagent$'
rm -f "$CTLDIR/visudo.fail"
setup_world
touch "$CTLDIR/sshd-T.bad"
run_setup "$WORK/agent.pub"
check_sh "install: if sshd -T does not show the limits for the user, the install fails and says which" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "allowtcpforwarding no" <<<"$2"
SH
check "rollback after a failed sshd check: the snippet is gone again" test ! -e "$FAKE/etc/ssh/sshd_config.d/50-sawbones-agent.conf"
setup_world
touch "$CTLDIR/sshd-t.fail"
run_setup "$WORK/agent.pub"
check_sh "install: if sshd -t refuses, the install fails and restores" "$RC" "$FAKE" <<'SH'
[ "$1" -ne 0 ] && [ ! -e "$2/etc/ssh/sshd_config.d/50-sawbones-agent.conf" ]
SH
setup_world
run_setup --with-polkit-deny "$WORK/agent.pub"
check "--with-polkit-deny without polkit's rules directory is refused" test "$RC" -ne 0
setup_world
mkdir -p "$FAKE/etc/polkit-1/rules.d"
chmod 0755 "$FAKE/etc/polkit-1" "$FAKE/etc/polkit-1/rules.d"
run_setup --with-polkit-deny "$WORK/agent.pub"
check_sh "--with-polkit-deny installs the rule and records it" "$RC" "$FAKE" <<'SH'
[ "$1" -eq 0 ] && [ -f "$2/etc/polkit-1/rules.d/49-sawbones-agent-deny.rules" ] && grep -q "49-sawbones-agent-deny.rules" "$2/var/lib/sawbones-maint/installed"
SH

# ---- 6b. the review of PR #364: setup ---------------------------------------------

# R364-2 at install level: the sshd block as shipped passes the fake sshd (which, like OpenSSH, refuses
# global-only keywords inside Match), and a block that holds them fails the install WITH sshd's own message
setup_world
run_setup "$WORK/agent.pub"
check "R364-2 control: the shipped sshd block installs under an sshd that refuses global-only keywords in Match" test "$RC" -eq 0
setup_world
printf 'Match User sawagent\n    StrictModes yes\n    PermitUserEnvironment no\n' >"$FAKE/opt/kit/50-sawbones-agent.conf"
run_setup "$WORK/agent.pub"
check_sh "R364-2 a block with StrictModes inside Match: the install fails and prints sshd's own reason" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "not allowed within a Match block" <<<"$2"
SH
check "R364-2 ...and the snippet is not left behind" test ! -e "$FAKE/etc/ssh/sshd_config.d/50-sawbones-agent.conf"
setup_world
touch "$CTLDIR/sshd-t.fail"
run_setup "$WORK/agent.pub"
check_sh "R364-2 when sshd -t refuses, its output is in the message (so the CI log shows the reason)" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "configuration refused" <<<"$2"
SH
# the three settings that only the owner's own sshd_config can hold are CHECKED, never changed
for setting in strictmodes permituserenvironment usepam; do
    setup_world
    h0=$(tree_hash "$FAKE")
    printf '%s' "$setting" >"$CTLDIR/sshd-global.bad"
    run_setup "$WORK/agent.pub"
    check_sh "R364-2/8 sshd's global $setting is not as required: refused, naming it" "$RC" "$OUT" "$setting" <<'SH'
[ "$1" -ne 0 ] && grep -q "global setting" <<<"$2" && grep -qi "$3" <<<"$2"
SH
    check "R364-2/8 ...and nothing was installed or changed ($setting)" test "$(tree_hash "$FAKE")" = "$h0"
    rm -f "$CTLDIR/sshd-global.bad"
done
setup_world
sshd_config_hash=$(sha256sum <"$FAKE/etc/ssh/sshd_config")
run_setup "$WORK/agent.pub"
check_sh "R364-2/8 control: with all three correct the install succeeds, and the script never wrote to sshd_config itself" "$RC" "$FAKE" "$sshd_config_hash" <<'SH'
[ "$1" -eq 0 ] && [ "$(sha256sum <"$2/etc/ssh/sshd_config")" = "$3" ]
SH
# R364-8: pam_systemd must be in the SSH session stack
setup_world
h0=$(tree_hash "$FAKE")
printf '# PAM configuration for the Secure Shell service\n' >"$FAKE/etc/pam.d/sshd"
printf 'session\toptional\tpam_unix.so\n' >"$FAKE/etc/pam.d/common-session"
run_setup "$WORK/agent.pub"
h1=$(tree_hash "$FAKE")
check_sh "R364-8 pam_systemd missing from the SSH session stack: refused with the reason" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "pam_systemd" <<<"$2"
SH
check_sh "R364-8 ...and nothing was installed" "$FAKE" <<'SH'
[ ! -e "$1/etc/sudoers.d/sawbones-agent" ] && [ ! -e "$1/usr/local/sbin/saw-ctl.new" ]
SH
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
check_sh "R364-10 sshd -T -C was run for the loopback and for two private-network addresses" "$LOG" <<'SH'
grep -q "^sshd -T -C user=sawagent,host=localhost,addr=127.0.0.1" "$1" && grep -q "addr=192.168.1.10" "$1" && grep -q "addr=10.0.0.10" "$1"
SH
setup_world
touch "$CTLDIR/sshd-T.badaddr"
run_setup "$WORK/agent.pub"
check_sh "R364-10 an earlier block that overrides the kit's for one network address makes the install fail, naming the address" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "192.168" <<<"$2"
SH
check_sh "R364-10 the block turns off user CAs and principals files (a certificate cannot log in as the agent)" "$KIT/50-sawbones-agent.conf" <<'SH'
grep -qx "    TrustedUserCAKeys none" "$1" && grep -qx "    AuthorizedPrincipalsFile none" "$1"
SH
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
        check_sh "R364-10 $name: the install is refused and names a Match block" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "Match block that could apply to sawagent" <<<"$2"
SH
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
match_case "a Match block in sshd_config itself, before the Include" refuse 10-none.conf '# x\n' 'Match Address 192.0.2.0/24\n    AllowTcpForwarding yes\nInclude '"$FAKE/etc/ssh/sshd_config.d/zz*.conf"'\n'
match_case "an Include inside such a block (cannot be analysed)" refuse 10-none.conf '# x\n' 'Match Address 192.0.2.0/24\nInclude '"$FAKE/etc/ssh/sshd_config.d/zz*.conf"'\n'
match_case "control: Match User for someone else" accept 10-owner.conf 'Match User someone\n    PasswordAuthentication yes\n'
match_case "control: Match Group of a group the agent is not in" accept 10-owner.conf 'Match Group wheel\n    AllowTcpForwarding yes\n'
match_case "control: Match User with the agent excluded" accept 10-owner.conf 'Match User *,!sawagent\n    PasswordAuthentication yes\n'
match_case "control: Match Address that sets only something the kit does not rely on" accept 10-owner.conf 'Match Address 172.16.0.0/12\n    MaxAuthTries 3\n'
match_case "control: a Match block AFTER the kit's block cannot override it (the first value wins)" accept 90-late.conf 'Match Address 172.16.0.0/12\n    PasswordAuthentication yes\n'
match_case "control: a Match block at the end of sshd_config, after the Include" accept 10-none.conf '# x\n' "Include $FAKE/etc/ssh/sshd_config.d/*.conf\nMatch Address 172.16.0.0/12\n    PasswordAuthentication yes\n"
check_sh "R364-10 the check is not tied to any address (no 172., 100.64 or 192.168 in the Match reader)" "$KIT/setup-agent-access.sh" <<'SH'
! sed -n "/^mb_walk()/,/^check_sshd_match_blocks()/p" "$1" | grep -qE "172\.|100\.64|192\.168|10\.0\.0"
SH

# R364-4: a failed re-run never leaves less protection than the run started with
setup_world
run_setup "$WORK/agent.pub"
check_sh "R364-4 control: the first run installs and enables the boot unit" "$RC" "$CTLDIR" <<'SH'
[ "$1" -eq 0 ] && [ -f "$2/boot-unit-enabled" ]
SH
check "R364-4 control: the first run logged the agent out once, because it installed the device filter" logged '^loginctl terminate-user sawagent$'
: >"$LOG"
run_setup "$WORK/agent.pub"
check "R364-4 an idempotent re-run succeeds" test "$RC" -eq 0
check "R364-9 an idempotent re-run does not log the agent out (the filter did not change)" log_lacks '^loginctl terminate-user'
: >"$LOG"
run_setup --with-polkit-deny "$WORK/agent.pub"
check "R364-4 a re-run that fails after the boot-unit step fails" test "$RC" -ne 0
check "R364-4 ...and does NOT disable the boot unit that the first run enabled" log_lacks '^systemctl disable saw-maint-boot.service'
check_sh "R364-4 ...the unit is still enabled, its file is still there, and the record still lists it" "$CTLDIR" "$FAKE" <<'SH'
[ -f "$1/boot-unit-enabled" ] && [ -f "$2/etc/systemd/system/saw-maint-boot.service" ] && grep -qx "unit saw-maint-boot.service" "$2/var/lib/sawbones-maint/installed"
SH
check_sh "R364-4 ...and the sudoers rule, saw-ctl and the sshd block of the first run are all still in place" "$FAKE" <<'SH'
[ -f "$1/etc/sudoers.d/sawbones-agent" ] && [ -x "$1/usr/local/sbin/saw-ctl" ] && [ -f "$1/etc/ssh/sshd_config.d/50-sawbones-agent.conf" ]
SH
setup_world
: >"$LOG"
run_setup --with-polkit-deny "$WORK/agent.pub"
check_sh "R364-4 control: a FIRST run that fails after the boot-unit step does disable it again (nothing to keep)" "$RC" "$LOG" "$CTLDIR" <<'SH'
[ "$1" -ne 0 ] && grep -q "^systemctl disable saw-maint-boot.service" "$2" && [ ! -e "$3/boot-unit-enabled" ]
SH
# rollback keeps the mode of the files it edits
setup_world
printf 'otheruser\n' >"$FAKE/etc/cron.deny"
chmod 0644 "$FAKE/etc/cron.deny"
touch "$CTLDIR/visudo.fail"
run_setup "$WORK/agent.pub"
check_sh "R364-9 rollback: cron.deny is back with its original content AND mode (644, not 600)" "$FAKE/etc/cron.deny" <<'SH'
[ "$(cat "$1")" = otheruser ] && [ "$(stat -c %a "$1")" = 644 ]
SH
rm -f "$CTLDIR/visudo.fail"

# ---- 6c. review-364-3: the installer (sudo capability, the sshd reader, remove) ------------------------

section "review-364-3: setup-agent-access.sh (R364-23 sudo capability, R364-19 sshd reader)"
sudo_case() { # sudo_case NAME ENV-ASSIGNMENT... : the install and the dry run are both refused with the sudo message, nothing changes
    local name=$1 h
    shift
    setup_world
    h=$(tree_hash "$FAKE")
    : >"$LOG"
    env "$@" "$SETUP" "$WORK/agent.pub" >"$WORK/su.out" 2>&1 </dev/null && RC=0 || RC=$?
    OUT=$(<"$WORK/su.out")
    check "R364-23 $name: the install is refused" test "$RC" -ne 0
    check "R364-23 $name: the message says why (sudo, not classic or too old)" grep -qE "not classic|older than 1.9.10|not the same implementation" <<<"$OUT"
    check "R364-23 $name: nothing was installed or changed" test "$(tree_hash "$FAKE")" = "$h"
    check_sh "R364-23 $name: no user, sshd, systemctl or visudo command ran" "$LOG" <<'SH'
! grep -qE "^(useradd|usermod|sshd|systemctl|visudo)" "$1"
SH
    env "$@" "$SETUP" --dry-run "$WORK/agent.pub" >"$WORK/su.out" 2>&1 </dev/null && RC=0 || RC=$?
    check "R364-23 $name: the dry run is refused too" test "$RC" -ne 0
}
sudo_case "sudo-rs (sudo-rs 0.2.13 and visudo-rs 0.2.13)" FAKE_SUDO_STYLE=rs
sudo_case "sudo 1.9.9" FAKE_SUDO_VERSION=1.9.9
sudo_case "sudo 1.8.32" FAKE_SUDO_VERSION=1.8.32
sudo_case "sudo and visudo of different versions" FAKE_VISUDO_VERSION=1.9.15p5
for v in 1.9.10 1.9.16p2 1.10.0 2.0.0; do
    setup_world
    FAKE_SUDO_VERSION=$v run_setup --dry-run "$WORK/agent.pub"
    check "R364-23 control: classic sudo $v passes the capability check" test "$RC" -eq 0
done
RS_OUT=$(FAKE_SUDO_STYLE=rs "$SETUP" --dry-run "$WORK/agent.pub" 2>&1 </dev/null || true)
check_sh "R364-23 the message shows what sudo -V said and the way out (select a classic sudo for both sudo and visudo)" "$RS_OUT" <<'SH'
grep -q "sudo-rs 0.2.13" <<<"$1" && grep -q "update-alternatives" <<<"$1"
SH

# R364-19: the sshd reader refuses what it cannot read the way sshd reads it
refuse_case() { # refuse_case NAME FILE-NAME FILE-TEXT MESSAGE-PATTERN [MAIN-SSHD-CONFIG-TEXT]
    local name=$1 fname=$2 text=$3 pat=$4 main=${5:-} h want_file
    want_file=$fname
    [ -z "$main" ] || want_file=sshd_config
    setup_world
    printf '%b' "$text" >"$FAKE/etc/ssh/sshd_config.d/$fname"
    chmod 0644 "$FAKE/etc/ssh/sshd_config.d/$fname"
    if [ -n "$main" ]; then printf '%b' "$main" >"$FAKE/etc/ssh/sshd_config"; fi
    h=$(tree_hash "$FAKE")
    run_setup "$WORK/agent.pub"
    check "R364-19 $name: the install is refused" test "$RC" -ne 0
    check_sh "R364-19 $name: the message names the file and the line, and the reason" "$OUT" "$want_file" "$pat" <<'SH'
grep -q "$2" <<<"$1" && grep -q "$3" <<<"$1" && grep -qE "line [0-9]+" <<<"$1"
SH
    check "R364-19 $name: nothing was left installed" test "$(tree_hash "$FAKE")" = "$h"
}
match_case "R364-19 CRLF line endings: a Match block that could apply (Address and User), seen as sshd sees it" refuse 10-owner.conf 'Match Address 172.16.0.0/12 User sawagent\r\n    PasswordAuthentication yes\r\n'
match_case "R364-19 CRLF, a keyword in the block with trailing spaces and a carriage return" refuse 10-owner.conf 'Match User sawagent  \r\n    AllowTcpForwarding yes \t\r\n'
match_case "R364-19 control: CRLF endings and a harmless block for someone else are accepted" accept 10-owner.conf 'Match User someone\r\n    PasswordAuthentication yes\r\n'
refuse_case "a quoted keyword (\"AllowTcpForwarding\" yes) in a block that could apply" 10-owner.conf 'Match Address 172.16.0.0/12\n    "AllowTcpForwarding" yes\n' 'quoted keyword'
refuse_case "a quoted Match keyword" 10-owner.conf '"Match" Address 172.16.0.0/12\n    PasswordAuthentication yes\n' 'quoted keyword'
refuse_case "a quoted keyword outside any block" 10-owner.conf '"PasswordAuthentication" yes\n' 'quoted keyword'
refuse_case "a quoted Include path with a space" 10-none.conf '# x\n' 'quoted path' 'Include "/etc/ssh/my conf.d/*.conf"\n'
refuse_case "a quoted Include path without a space" 10-none.conf '# x\n' 'quoted path' 'Include "/etc/ssh/conf.d/*.conf"\n'
refuse_case "an Include pattern with a character the glob step cannot expand safely (a dollar sign)" 10-none.conf '# x\n' 'cannot expand safely' "Include /etc/ssh/a\$b/*.conf\\n"
refuse_case "an Include pattern with braces" 10-none.conf '# x\n' 'cannot expand safely' 'Include /etc/ssh/{a,b}/*.conf\n'
refuse_case "an Include pattern with a tilde" 10-none.conf '# x\n' 'cannot expand safely' 'Include ~/x.conf\n'
refuse_case "an Include pattern with a bracket range" 10-none.conf '# x\n' 'cannot expand safely' 'Include /etc/ssh/[a-b].conf\n'
match_case "R364-19 control: an Include with only letters, digits and _ . / - * ?" accept 10-none.conf '# x\n' "Include $FAKE/etc/ssh/sshd_config.d/*.conf\nInclude $FAKE/etc/ssh/sshd_config.d/a_b-c.d/?.conf\n"
# R364-42: an Include may only name files the recorded hash covers; a symbolic link among them is refused
refuse_case "R364-42 an Include of a file outside /etc/ssh" 10-none.conf '# x\n' 'outside' "Include /etc/other/*.conf\n"
refuse_case "R364-42 an Include of another file in /etc/ssh (not hashed)" 10-none.conf '# x\n' 'outside' "Include $FAKE/etc/ssh/extra.conf\n"
refuse_case "R364-42 an Include with .. in the path" 10-none.conf '# x\n' 'with .. in it' "Include $FAKE/etc/ssh/sshd_config.d/../extra.conf\n"
setup_world
printf '# x\n' >"$WORK/elsewhere.conf"
ln -s "$WORK/elsewhere.conf" "$FAKE/etc/ssh/sshd_config.d/20-link.conf"
h=$(tree_hash "$FAKE")
run_setup "$WORK/agent.pub"
check_sh "R364-42 a symbolic link in sshd_config.d: the install is refused, names the link, and installs nothing" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "20-link.conf is a symbolic link" <<<"$2"
SH
check "R364-42 ...nothing was left installed" test "$(tree_hash "$FAKE")" = "$h"
# R364-41: the installer masks the soft-reboot units, records it, and --remove unmasks them
setup_world
rm -f "$CTLDIR"/masked.*
run_setup "$WORK/agent.pub"
check_sh "R364-41 the install masks systemd-soft-reboot.service and soft-reboot.target" "$LOG" <<'SH'
grep -qx "systemctl mask systemd-soft-reboot.service" "$1" && grep -qx "systemctl mask soft-reboot.target" "$1"
SH
check "R364-41 ...so the fake reports them masked and the record lists them" test "$([ -f "$CTLDIR/masked.soft-reboot.target" ] && [ -f "$CTLDIR/masked.systemd-soft-reboot.service" ] && grep -qx "mask systemd-soft-reboot.service" "$FAKE/var/lib/sawbones-maint/installed" && echo y)" = y

# --remove gives an account that the kit locked back (a user the kit did not create stays, as an ordinary account)
setup_world
touch "$CTLDIR/user-exists"
run_setup "$WORK/agent.pub"
run_ctl maint-sweep
printf 'root:!:19000::::::\nsawagent:*:19000:0:99999:7::1:\n' >"$FAKE/etc/shadow"
: >"$LOG"
run_setup --remove
check_sh "R364-20 --remove lifts an expiry the kit set on an existing account" "$RC" "$LOG" <<'SH'
[ "$1" -eq 0 ] && grep -q "^usermod --expiredate  sawagent$" "$2"
SH
check "R364-20 ...and the account's expiry field is empty afterwards" test -z "$(grep '^sawagent:' "$FAKE/etc/shadow" | cut -d: -f8)"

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
check_sh "the banner says this grants root and for how long" "$OUT" <<'SH'
grep -q "THIS GRANTS FULL ROOT ON THE SAWBONES BRAIN FOR 5 MINUTES" <<<"$1" && grep -q "total trust" <<<"$1"
SH
check_sh "the whole request is shown (node, id, minutes, namespace)" "$OUT" "$ID" <<'SH'
grep -q "Bench node" <<<"$1" && grep -q "$2" <<<"$1" && grep -q "Namespace     sawbones-maintenance" <<<"$1"
SH
check_sh "the signature is never printed" "$OUT" <<'SH'
! grep -q "SSH SIGNATURE\|AAAAC3Nza" <<<"$1"
SH
check "the brain verified the signature after marking the request used" logged '^STATE-AT-VERIFY used=1 request=0'
check_sh "the script issued exactly one maint-show then one maint-open, both to the fixed command shape" "$LOG" <<'SH'
[ "$(grep -c "^ssh " "$1")" -eq 2 ] && grep "^ssh " "$1" | sed -n 1p | grep -q "maint-show" && grep "^ssh " "$1" | sed -n 2p | grep -q "maint-open"
SH

reset_state
new_request 5
: >"$LOG"
run_grant 6 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check "a wrong confirmation cancels" test "$RC" -ne 0
check_sh "a wrong confirmation sends nothing to maint-open" "$LOG" <<'SH'
! grep -q maint-open "$1"
SH
check_sh "a wrong confirmation leaves no window and the request unused" "$FAKE" "$ID" <<'SH'
[ ! -e "$1/run/sawbones/maintenance" ] && [ ! -e "$1/var/lib/sawbones-maint/used-$2" ]
SH
run_grant "" --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check "an empty confirmation cancels" test "$RC" -ne 0
run_grant "5 " --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check "a confirmation with a trailing space cancels (exact match only)" test "$RC" -ne 0
run_grant 5 --host brain --id "$ID" --show
check_sh "--show prints the banner and signs nothing" "$RC" "$OUT" "$LOG" <<'SH'
[ "$1" -eq 0 ] && grep -q "THIS GRANTS FULL ROOT" <<<"$2" && ! grep -q maint-open "$3"
SH
run_grant 5 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check "control: the right confirmation on the same request opens the window" test "$RC" -eq 0

for t in id extra nonascii; do
    reset_state
    new_request 5
    : >"$LOG"
    FAKE_SSH_TAMPER=$t run_grant 5 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
    check_sh "the brain's text is tampered ($t): refused on the Mac, nothing sent to maint-open" "$RC" "$LOG" "$FAKE" <<'SH'
[ "$1" -ne 0 ] && ! grep -q maint-open "$2" && [ ! -e "$3/run/sawbones/maintenance" ]
SH
done
reset_state
new_request 5
: >"$LOG"
FAKE_SSH_TAMPER=minutes run_grant 60 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check_sh "a consistent lie about the minutes (60 for 5): the brain refuses the signature over text it did not store" "$RC" "$FAKE" "$LOG" <<'SH'
[ "$1" -ne 0 ] && [ ! -e "$2/run/sawbones/maintenance" ] && ! grep -q visudo "$3"
SH
check "...and the Mac did sign and send (so the refusal came from the brain, not from the Mac)" logged 'maint-open'

reset_state
new_request 5
sed -i "s/^created_unix=.*/created_unix=$(($(date +%s) - 200))/" "$FAKE/var/lib/sawbones-maint/request-$ID"
: >"$LOG"
run_grant 5 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check_sh "an expired request: nothing signed, nothing sent to maint-open" "$RC" "$LOG" <<'SH'
[ "$1" -ne 0 ] && ! grep -q maint-open "$2"
SH
for badid in "${HEX64:0:63}" "${HEX64^^}" "$HEX64;id" $'$(id)' ''; do
    : >"$LOG"
    run_grant 5 --host brain --id "$badid" --node "$NODE" --key "$WORK/owner"
    check_sh "a bad id $(printf '%q' "${badid:0:20}") is refused before any ssh" "$RC" "$LOG" <<'SH'
[ "$1" -ne 0 ] && [ ! -s "$2" ]
SH
done
for badhost in '-oProxyCommand=id' 'a b' 'a;id' $'$(id)' '' $'a`id`'; do
    : >"$LOG"
    run_grant 5 --host "$badhost" --id "$HEX64" --node "$NODE" --key "$WORK/owner"
    check_sh "a bad ssh destination $(printf '%q' "$badhost") is refused before any ssh" "$RC" "$LOG" <<'SH'
[ "$1" -ne 0 ] && [ ! -s "$2" ]
SH
done
run_grant 5 --host brain --id "$HEX64"
check "neither --key nor --show: usage" test "$RC" -ne 0

# R364-7: a request from another brain (another node) is refused on the Mac, and signing needs the pin
reset_state
new_request 5
: >"$LOG"
run_grant 5 --host brain --id "$ID" --node "$(printf 'a%.0s' $(seq 1 32))" --key "$WORK/owner"
check_sh "R364-7 a request that names another bench node than the pinned one: refused, nothing signed or sent to maint-open" "$RC" "$OUT" "$LOG" "$FAKE" <<'SH'
[ "$1" -ne 0 ] && grep -q "not the node you pinned" <<<"$2" && ! grep -q maint-open "$3" && [ ! -e "$4/run/sawbones/maintenance" ]
SH
run_grant 5 --host brain --id "$ID" --key "$WORK/owner"
check_sh "R364-7 signing without --node is refused (it could not tell a relayed request from this brain's)" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q -- "--node" <<<"$2"
SH
run_grant 5 --host brain --id "$ID" --node "NOTHEX" --key "$WORK/owner"
check "R364-7 a malformed --node is refused" test "$RC" -ne 0
run_grant 5 --host brain --id "$ID" --show
check_sh "R364-7 control: --show works without --node and says the node is not pinned" "$RC" "$OUT" <<'SH'
[ "$1" -eq 0 ] && grep -q "NOT PINNED" <<<"$2"
SH
run_grant 5 --host brain --id "$ID" --node "$NODE" --key "$WORK/owner"
check_sh "R364-7 control: with the right node pinned the same request is signed and the window opens" "$RC" "$OUT" <<'SH'
[ "$1" -eq 0 ] && grep -q "matches the node you pinned" <<<"$2"
SH
check "R364-7 the Mac says the success message came through the agent's login and to confirm elsewhere" grep -q "confirm with saw-ctl maint-status in a session you trust" <<<"$OUT"
check "R364-7 the script names the second residual in its header" grep -q "STATED RESIDUAL 2" "$GRANT"
check_sh "no argument takes the request text (the script has no file or text option)" "$GRANT" <<'SH'
! grep -nE -- "--(request|file|text)" "$1"
SH
check "the header states the residual about the agent's client on the same Mac" grep -q "STATED RESIDUAL" "$GRANT"


# ---- the owner's Mac script for the signed unlock ------------------------------

section "saw-unlock-agent.sh (owner's side), end to end against saw-ctl"
UG="$WORK/unlock-agent.test"
cat >"$FB/ssh-unlock" <<'EOF'
#!/bin/bash
cmd="${*: -1}"
echo "ssh $*" >>"$FAKE_LOG"
re='^/usr/bin/sudo -n /usr/local/sbin/saw-ctl (unlock-request|unlock-show [0-9a-f]{64}|unlock-open [0-9a-f]{64})$'
[[ $cmd =~ $re ]] || { echo "fake ssh: unexpected remote command" >&2; exit 99; }
case "$*" in
"-o BatchMode=yes -o ClearAllForwardings=yes -- "*) ;;
*) echo "fake ssh: unexpected options" >&2; exit 99 ;;
esac
read -r -a words <<<"${cmd#/usr/bin/sudo -n /usr/local/sbin/saw-ctl }"
exec "$FAKE_CTL_BIN" "${words[@]}"
EOF
chmod +x "$FB/ssh-unlock"
sed -e "s#^readonly SSH=.*#readonly SSH=$FB/ssh-unlock#" -e "s#^readonly KEYGEN=.*#readonly KEYGEN=$FB/ssh-keygen#" \
    -e "s#^readonly PROVIDER=.*#readonly PROVIDER=$FB/provider#" -e "s#^readonly TTY=.*#readonly TTY=$WORK/tty#" "$ROOT/deploy/approve/saw-unlock-agent.sh" >"$UG"
chmod +x "$UG"
check "the unlock script test copy differs from the script in exactly four lines" test "$({ diff "$ROOT/deploy/approve/saw-unlock-agent.sh" "$UG" || true; } | grep -c '^>')" -eq 4
run_unlock() { # run_unlock ANSWER ARGS...
    local answer=$1
    shift
    printf '%s\n' "$answer" >"$WORK/tty"
    RC=0
    OUT=$("$UG" "$@" 2>&1 </dev/null) || RC=$?
}
make_hold
run_unlock x --host owner --raise
check_sh "--raise asks the brain for a request and prints only its id" "$RC" "$OUT" <<'SH'
[ "$1" -eq 0 ] && [[ $2 =~ ^[0-9a-f]{64}$ ]]
SH
RID=$OUT
run_unlock unlock --host owner --id "$RID" --show
check_sh "--show prints the banner naming the kind ('unlock the agent after the window'), the node, the hold and the namespace, and that it grants no root" "$RC" "$OUT" <<'SH'
[ "$1" -eq 0 ] && grep -q "UNLOCK THE AGENT AFTER THE WINDOW" <<<"$2" && grep -q "does NOT grant root" <<<"$2" && grep -q "Namespace     sawbones-agent-unlock" <<<"$2" && grep -q "Hold  " <<<"$2"
SH
run_unlock nope --host owner --id "$RID" --node "$NODE" --key "$WORK/unlock"
check "a wrong answer at the prompt cancels: nothing signed, the hold stays" test "$(test "$RC" -ne 0 && agent_login_refused && echo y)" = y
run_unlock unlock --host owner --id "$RID" --node "$(printf 'a%.0s' $(seq 1 32))" --key "$WORK/unlock"
check_sh "a request naming another node than the pinned one is refused on the Mac" "$RC" "$OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "not the node you pinned" <<<"$2"
SH
run_unlock unlock --host owner --id "$RID" --key "$WORK/unlock"
check "signing without --node is refused" test "$RC" -ne 0
run_unlock unlock --host owner --id "$RID" --node "$NODE" --key "$WORK/unlock"
check "typing unlock signs under the unlock namespace and the brain unlocks (exit 0)" test "$RC" -eq 0
check_sh "...the account is open, the key published, the hold cleared" "$(shadow_expire)" "$FAKE" <<'SH'
[ -z "$1" ] && [ -f "$2/run/saw-agent-keys/sawagent" ] && [ ! -e "$2/var/lib/sawbones-maint/agent-hold" ]
SH
# the same signature script run again on a used request: refused by the brain
run_unlock unlock --host owner --id "$RID" --node "$NODE" --key "$WORK/unlock"
check "running it again on the used request is refused" test "$RC" -ne 0
for badhost in '-oProxyCommand=id' 'a b' 'a;id' ''; do
    : >"$LOG"
    run_unlock unlock --host "$badhost" --raise
    check_sh "a bad ssh destination $(printf '%q' "$badhost") is refused before any ssh" "$RC" "$LOG" <<'SH'
[ "$1" -ne 0 ] && [ ! -s "$2" ]
SH
done
check_sh "the unlock script has no file or text option and uses its own namespace, not the root window's" "$ROOT/deploy/approve/saw-unlock-agent.sh" <<'SH'
! grep -nE -- "--(request|file|text)" "$1" && grep -qx 'readonly NAMESPACE="sawbones-agent-unlock"' "$1" && ! grep -q "sawbones-maintenance" "$1"
SH

# R364-15 (round 14 log): the close hung 24 minutes in undo; it must never stop the unit it runs in, and every stop is bounded
check_sh "regression_328_close_never_stops_its_own_scope: undo checks the unit's cgroup against its own before any stop, leaves the agent's own session scope alone, and every systemctl stop in undo runs under timeout and is logged with its duration" "$KIT/saw-ctl" <<'SH'
f=$1
grep -q '^unit_holds_self()' "$f" &&
grep -q '/proc/\$\$/cgroup' "$f" &&
grep -q 'ControlGroup --value -- "\$unit"' "$f" &&
grep -q 'holds the close itself (the agent' "$f" &&
grep -q 'the unit %s holds the close itself, so it was not stopped' "$f" &&
grep -q 'could not stop the unit %s in %s s' "$f" &&
grep -q '"\$P_TIMEOUT" --kill-after=5 "\$UNIT_STOP_SECS" "\$P_SYSTEMCTL" stop -- "\$unit"' "$f" &&
grep -q 'readonly UNIT_STOP_SECS=30' "$f" &&
grep -q 'stop of \$unit took' "$f" &&
! grep -nE '^[[:space:]]*(if )?"\$P_SYSTEMCTL" stop -- "\$unit"' "$f" &&
awk '/unit_holds_self "\$unit"/{a=NR} /UNIT_STOP_SECS" "\$P_SYSTEMCTL" stop/{b=NR} END{exit !(a && b && a<b)}' "$f"
SH

check_sh "regression_328_ended_login_not_a_change: a session scope of the agent that ended during the window is reported as left alone and not counted; any other vanished path still counts as not undone" "$KIT/saw-ctl" <<'SH'
f=$1
grep -q "left alone: a login session that ended during the window" "$f" &&
grep -qF '[[ $p =~ ^/run/systemd/transient/session-[0-9]+\.scope$ ]] && ! logind_knows' "$f" &&
grep -q "not undone: removed (nothing to restore it from)" "$f"
SH

check_sh "regression_328_flag_written_from_root_only_dir: the flag is made, written and chmod-ed in the root-only grant directory and renamed into the bench-owned directory; write_atomic checks that directory is root 0700 on the same filesystem; the flag is removed even if it was replaced by a directory" "$KIT/saw-ctl" <<'SH'
f=$1
grep -q '^write_atomic()' "$f" &&
grep -qF '"$WINDOW_RUN_DIR" || return 1' "$f" &&
grep -qF 'tmp=$("$P_MKTEMP" "$tdir/.saw-tmp.XXXXXX")' "$f" &&
grep -qF '"700 $ROOT_UID" ] && [ ! -L "$tdir" ]' "$f" &&
grep -qF "'%d' -- \"\$tdir\"" "$f" &&
grep -qF '"$P_MV" -T -- "$tmp" "$dest"' "$f" &&
grep -qF '"$P_RM" -rf --one-file-system -- "$FLAG_FILE"' "$f" &&
awk '!a && /ensure_dir "\$WINDOW_RUN_DIR" 0700/{a=NR} /write_atomic "\$FLAG_FILE"/{b=NR} END{exit !(a && b && a<b)}' "$f"
SH

check_sh "regression_328_flag_read_never_blocks: the close takes the request id from the root-only marker, and the bench-owned flag is only read through timeout and head with a size cap, never with a plain read" "$KIT/saw-ctl" <<'SH'
f=$1
grep -q '^marker_request()' "$f" &&
grep -q '^read_flag_text()' "$f" &&
grep -qF '"$P_TIMEOUT" --kill-after=1 2 "$P_HEAD" -c 4096 -- "$FLAG_FILE"' "$f" &&
grep -qF 'fl=$(marker_request)' "$f" &&
! grep -nE '<"\$FLAG_FILE"|\$\(<"\$FLAG_FILE"\)' "$f"
SH

check_sh "regression_364_agent_budget_fits_slow_runners: the agent checks' time budget is at least 2400 s (a slow arm64 runner needed about 1230 s) and stays under the job's 90-minute timeout" "$ROOT/ci/agent_access_checks.sh" <<'SH'
f=$1
b=$(sed -n 's/^AA_BUDGET=${AA_BUDGET:-\([0-9]*\)}.*/\1/p' "$f")
[ -n "$b" ] && [ "$b" -ge 2400 ] && [ "$b" -lt 5400 ]
SH

check_sh "regression_364_boot_unit_writes_no_marker: the boot-unit section judges the re-sign marker by its closed_unix staying unchanged (earlier real closes in the run leave a marker), not by the file being absent" "$ROOT/ci/agent_access_checks.sh" <<'SH'
f=$1
grep -qF 'boot_marker0=$(S sed -n' "$f" &&
grep -qF 'regression_364_boot_unit_writes_no_marker' "$f" &&
! grep -qF 'no re-sign marker, no close line' "$f"
SH

check_sh "regression_328_fake_session_scope_counts: a session-*.scope that holds the close is left alone only when logind says it is a session of the agent's uid; otherwise it is counted, and processes left in a unit left alone are counted as survivors" "$KIT/saw-ctl" <<'SH'
f=$1
grep -q '^logind_agent_session()' "$f" &&
grep -qF '[ "$uid" = "$agent" ]' "$f" &&
grep -qF 'if logind_agent_session "$unit"; then' "$f" &&
grep -qF 'holds the close itself (not a known login session of the agent)' "$f" &&
grep -q '^cgroup_pids()' "$f" &&
grep -qF 'is still running in %s, which was left alone because it holds the close' "$f" &&
grep -qF 'hpids=$(cgroup_pids "$CG_ROOT$hcg")' "$f" &&
! grep -qF '< <(cgroup_pids' "$f"
SH

# ---- #479: hardening follow-ups from the final review of #364 ---------------------------------------------------

section "regression_479: saw-ctl, sawbones-agent.sudoers and saw-maint-boot.service hardening"

# 1. the closing-time warning reads the root-only marker, not the bench-owned flag
reset_state
open_window 5
printf 'sawbones-maintenance/window-open/v1\nrequest=%s\nopened_unix=1699999000\ncloses_unix=1700000000\n' "$ID" >"$FAKE/var/lib/sawbones-window/open"
printf 'closes_unix=4000000000\nrequest=%s\n' "$ID" >"$FAKE/run/sawbones/maintenance" # the bench user hides the closing time
run_ctl maint-status
check "regression_479_status_reads_marker: the root-only closing-time file holds the closing time of the open window" grep -q '^closes_unix=[0-9]\{9,12\}$' "$FAKE/var/lib/sawbones-maint/window-closes"
check "regression_479_status_reads_marker: a flag rewritten by the bench user does not hide PAST ITS CLOSING TIME" grep -q 'PAST ITS CLOSING TIME' <<<"$OUT"

# 2. a flag re-created after the revoke does not make the close fail before the agent's processes are ended
check_sh "regression_479_close_ignores_flag: window_open looks only at root-only paths, never at the bench-owned flag" "$KIT/saw-ctl" <<'SH'
body=$(sed -n '/^window_open() {/,/^}/p' "$1")
[ -n "$body" ] && grep -qF 'WINDOW_DROPIN' <<<"$body" && ! grep -qF 'FLAG_FILE' <<<"$body"
SH
if [ "$MYUID" -ne 0 ]; then
    reset_state
    sleep 300 &
    V479=$!
    echo "$V479" >"$FAKE/sys/fs/cgroup/user.slice/user-4242.slice/cgroup.procs"
    open_window 5
    chmod 0555 "$FAKE/run/sawbones" # the flag cannot be removed (the bench user re-creating it has the same effect)
    run_ctl maint-close
    chmod 0755 "$FAKE/run/sawbones"
    sleep 0.2
    check "regression_479_close_ignores_flag: a flag that survives the revoke does not stop the close before the agent's processes are ended" is_dead "$V479"
    check "regression_479_close_ignores_flag: ...and the root rule is gone" test ! -e "$FAKE/run/saw-grant/saw-window"
fi

# 3. a flag the bench user pre-created does not refuse every maint-open
reset_state
mkdir -p "$FAKE/run/sawbones"
printf 'planted by the bench user\n' >"$FAKE/run/sawbones/maintenance"
new_request 5
sign "$REQ" "$WORK/owner" sawbones-maintenance
run_ctl -i "$REQ.sig" maint-open "$ID"
check "regression_479_preexisting_flag_no_denial: maint-open opens the window although the flag was pre-created" test "$RC" -eq 0
check "regression_479_preexisting_flag_no_denial: ...and the flag now holds the closing time" grep -q '^closes_unix=' "$FAKE/run/sawbones/maintenance"

# 4. the authorized_keys hash does not descend into, or wait on, user-controlled paths
reset_state
rm -f "$FAKE/home/someone/.ssh/authorized_keys"
mkdir -p "$FAKE/home/someone/.ssh/authorized_keys"
: >"$FAKE/home/someone/.ssh/authorized_keys/deeper-file-479"
open_window 5
check "regression_479_authkeys_hash_bounded: a directory named authorized_keys is not walked by the tripwire" test -f "$FAKE/var/lib/sawbones-maint/manifest-before" -a -z "$(grep 'deeper-file-479' "$FAKE/var/lib/sawbones-maint/manifest-before")"
check_sh "regression_479_authkeys_hash_bounded: the hash of a home key file runs under a time limit and find does not descend" "$KIT/saw-ctl" <<'SH'
grep -qF 'fargs=(-maxdepth 0); hcmd=("$P_TIMEOUT" --kill-after=1 10 "$P_SHA256SUM")' "$1" &&
grep -qF '"${hcmd[@]}" -- "$f"' "$1" &&
grep -qF '"$P_FIND" "$p" "${fargs[@]}" -print0' "$1"
SH

# 5. the undo does not follow a swapped ~/.ssh
check_sh "regression_479_undo_no_follow: the move of a new authorized_keys re-checks that ~/.ssh and the home are not links right before mv -T" "$KIT/saw-ctl" <<'SH'
grep -qF '[ ! -L "${p%/*}" ] && [ ! -L "${p%/*/*}" ]' "$1" &&
grep -qF '"$P_MV" -T -- "$p" "$dest"' "$1" &&
[ "$(grep -n 'authorized_keys | authorized_keys2) \[ ! -L' "$1" | head -n1 | cut -d: -f1)" -le "$(grep -n '"$P_MV" -T -- "$p" "$dest"' "$1" | head -n1 | cut -d: -f1)" ]
SH

# 6. the sudoers pattern allows exactly what saw-ctl accepts: 1 to 60
check_sh "regression_479_sudoers_minutes_1_to_60: the maint-request pattern matches 1 to 60 and nothing else (61 to 99, 0, 00, 05 are not matched)" "$KIT/sawbones-agent.sudoers" <<'SH'
pat=$(sed -n 's#^sawagent ALL=(root) NOPASSWD: /usr/local/sbin/saw-ctl \^\(maint-request .*\)\$$#^\1$#p' "$1")
[ -n "$pat" ] || exit 1
for n in $(seq 1 60); do printf 'maint-request %s\n' "$n" | grep -Eq "$pat" || exit 1; done
for n in $(seq 61 120) 0 00 05 01 ''; do printf 'maint-request %s\n' "$n" | grep -Eq "$pat" && exit 1; done
exit 0
SH

# 7. the boot unit no longer removes the dead /run/sawbones/sudoers.d
check_sh "regression_479_boot_unit_no_dead_path: saw-maint-boot.service does not mention /run/sawbones/sudoers.d" "$KIT/saw-maint-boot.service" <<'SH'
! grep -qF '/run/sawbones/sudoers.d' "$1"
SH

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
