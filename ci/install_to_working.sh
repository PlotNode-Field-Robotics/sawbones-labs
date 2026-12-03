#!/usr/bin/env bash
# install_to_working.sh: from a clean machine to a working MCP session (#336).
#
# Treats the machine it runs on as a stand-in for the bench brain. It follows
# deploy/brain/README.md ("Order of use", steps 4 and 6) AS WRITTEN: the `sudo`
# commands are read out of that file and run word for word, from a staging
# folder whose file names are the ones the README uses. Then it starts the real
# unit with its real hardening and checks, in order:
#   - the service is active and stays active; its journal; its sandbox
#     (no capabilities, no new privileges, a seccomp filter, nothing writable
#     outside the state directory);
#   - the way the runbook tells an agent to connect (saw-bench --config
#     /etc/sawbones/saw-bench.toml on stdio, as a login user that is not the
#     service user): every tool called, replies checked by ci/smoke_saw_bench.py's
#     checkers;
#   - the export outbox under /var/lib/sawbones (saw-obs/1 entries, owner, mode);
#   - `systemctl restart` and a SIGKILL: the unit comes back, and the outbox
#     continues with no duplicate and no gap;
#   - negative checks: a missing binary (the unit is skipped), a missing, an
#     unreadable and an invalid configuration (the process exits 1 with its
#     message and systemd retries);
#   - cleanup of everything installed, then a check that it is gone.
#
# It installs into /etc, /usr/local/bin and /var/lib with sudo, so it refuses to
# run anywhere but a GitHub-hosted runner (CI=true, GITHUB_ACTIONS=true,
# RUNNER_ENVIRONMENT=github-hosted).
#
# Usage: ci/install_to_working.sh PATH_TO_SAW_BENCH
#        ci/install_to_working.sh --kit-only PATH_TO_SAW_BENCH
#        ci/install_to_working.sh --self-test    (anywhere, no root)
#
# --kit-only (#359): the same hosted-runner guard, steps 0 to 3 (machine, fake
# trees, the README's commands, the service up), then the three-doors kit is
# installed (sshd, throwaway keys, setup-agent-access.sh) and the script STOPS:
# no MCP walk-through, no negative checks and no clean-up, so the runner is left
# as a locked-down stand-in brain for ci/agent_boundary_check.py or an outside
# job. It prints plain key=value lines at the end: agent_user, agent_key (the
# throwaway private key), owner_key, other_key, workdir, since (epoch seconds,
# for the check's --since), definitions (ci/agent-boundary.json) and commit.
# See ci/README-agent-boundary.md.
# Environment: INSTALL_SUMMARY=FILE  a markdown table of the steps is written there.
#
# The runner is not a Raspberry Pi: no boot firmware, no GPIO, no real USB; the
# devices are fake trees of files. See the job summary in bench-mvp.yml.

set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
HELPER="$ROOT/ci/install_to_working.py"
README="$ROOT/deploy/brain/README.md"
# The access-kit checks (#328): functions, sourced. Step 8 runs them.
# shellcheck source=/dev/null
. "$ROOT/ci/agent_access_checks.sh"
FAKE=/opt/saw-bench-ci
CONFIG=/etc/sawbones/saw-bench.toml
BIN_PATH=/usr/local/bin/saw-bench
STATE=/var/lib/sawbones
LOGIN_USER=sawlogin
SERVICE_USER=sawbones
INSTALLED_BLUEZ=0
CLEANED=0
# CLEAN_CHECKED=1 only once the guard has shown that none of the paths, users or
# the group this script installs existed. Until then cleanup() does nothing: it
# must never remove an installation it did not make (R339-1).
CLEAN_CHECKED=0

# readme_commands: the `sudo` commands of README "Order of use", in order, with
# trailing comments removed. Indented three spaces in a fenced block.
readme_commands() {
    awk '/^## Order of use/ { on = 1; next } /^## / { on = 0 } on && /^   sudo / { sub(/^   /, ""); sub(/[ \t]+#.*$/, ""); print }' "$README"
}

say() { printf '\n== %s\n' "$*"; }
row() { # row STEP RESULT DETAIL
    printf '| %s | %s | %s |\n' "$1" "$2" "$3" >>"$ROWS"
    printf '   -> %s: %s %s\n' "$1" "$2" "$3"
}
journal() { sudo journalctl -u saw-bench --no-pager -n "${1:-80}" 2>&1 || true; }
die() {
    echo "install_to_working: FAILED: $*" >&2
    row "FAILED" "fail" "$*"
    exit 1
}
prop() { sudo systemctl show -p "$1" --value saw-bench; }

# wait_for SECONDS DESCRIPTION COMMAND...: poll once a second.
wait_for() {
    local secs=$1 what=$2 i
    shift 2
    for ((i = 0; i < secs; i++)); do
        if "$@" >/dev/null 2>&1; then return 0; fi
        sleep 1
    done
    die "timed out after ${secs} s waiting for $what"
}
is_active() { [ "$(sudo systemctl is-active saw-bench)" = active ]; }

# stays_active SECONDS: active now and every second after, with no restart.
stays_active() {
    local secs=$1 i before after
    before=$(prop NRestarts)
    for ((i = 0; i < secs; i++)); do
        is_active || die "saw-bench is not active ($(sudo systemctl is-active saw-bench)) ${i} s after it was seen active"
        sleep 1
    done
    after=$(prop NRestarts)
    [ "$before" = "$after" ] || die "saw-bench restarted by itself (NRestarts $before -> $after)"
}

cleanup() {
    # Nothing was made by this run until the clean-machine check has passed.
    [ "$CLEAN_CHECKED" = 1 ] || return 0
    [ "$CLEANED" = 0 ] || return 0
    CLEANED=1
    say "cleanup"
    # The access kit first (step 8): its own --remove, then what the checks made around it.
    if [ -x "$AA_KIT/setup-agent-access.sh" ] && getent passwd "$SAW_AGENT_USER" >/dev/null; then
        sudo "$AA_KIT/setup-agent-access.sh" --remove >/dev/null 2>&1 || echo "note: setup-agent-access.sh --remove did not finish; removing by hand"
    fi
    aa_cleanup
    sudo systemctl stop saw-bench 2>/dev/null || true
    sudo systemctl disable saw-bench 2>/dev/null || true
    sudo systemctl reset-failed saw-bench 2>/dev/null || true
    sudo rm -f /etc/systemd/system/saw-bench.service "$BIN_PATH" /etc/udev/rules.d/99-sawbones-bench.rules
    sudo rm -rf /etc/sawbones "$STATE" "$FAKE" /etc/systemd/system/multi-user.target.wants/saw-bench.service
    sudo systemctl daemon-reload || true
    sudo udevadm control --reload || true
    for u in "$LOGIN_USER" "$SERVICE_USER"; do
        if getent passwd "$u" >/dev/null; then sudo userdel "$u" || true; fi
    done
    if getent group "$LOGIN_USER" >/dev/null; then sudo groupdel "$LOGIN_USER" || true; fi
    if getent group sawbones >/dev/null; then sudo groupdel sawbones || true; fi
    if [ "$INSTALLED_BLUEZ" = 1 ]; then sudo apt-get remove -y bluez >/dev/null 2>&1 || echo "note: could not remove bluez"; fi
    local left=""
    for p in /etc/systemd/system/saw-bench.service "$BIN_PATH" /etc/udev/rules.d/99-sawbones-bench.rules /etc/sawbones "$STATE" "$FAKE"; do
        if [ -e "$p" ]; then left="$left $p"; fi
    done
    for u in "$LOGIN_USER" "$SERVICE_USER"; do
        if getent passwd "$u" >/dev/null; then left="$left user:$u"; fi
    done
    if getent group sawbones >/dev/null; then left="$left group:sawbones"; fi
    left="$left $(aa_present)"
    left=${left% }
    if [ -n "${left// /}" ]; then
        row "cleanup" "fail" "left behind:$left"
        return 1
    fi
    row "cleanup" "pass" "units, binary, rules, configuration, state, fake tree, users and group removed; the access kit, its user, sudo rules, sshd block, device filter and test sshd settings removed"
}

finish() {
    local status=$?
    if [ "$status" -ne 0 ] && [ "$CLEAN_CHECKED" = 1 ]; then
        echo "---- the first failure: the unit's journal ----" >&2
        journal 120 >&2
        sudo systemctl status saw-bench --no-pager 2>&1 | head -n 30 >&2 || true
    fi
    cleanup || status=1
    if [ -n "${INSTALL_SUMMARY:-}" ]; then
        {
            echo "| Step | Result | Detail |"
            echo "| --- | --- | --- |"
            cat "$ROWS"
        } >"$INSTALL_SUMMARY"
    fi
    rm -rf "$WORK"
    exit "$status"
}

# ---- the guard --------------------------------------------------------------

refuse() {
    echo "install_to_working: refusing to run: $1" >&2
    echo "It installs files into /etc, /usr/local/bin and /var/lib with sudo and only runs on a GitHub-hosted runner." >&2
    exit 3
}

# install_present: what this script installs that already exists here, as a
# space-separated list (empty on a machine where none of it does). Reads only;
# no sudo.
install_present() {
    local found="" p u
    for p in /etc/sawbones "$STATE" "$FAKE" "$BIN_PATH" /etc/systemd/system/saw-bench.service \
        /etc/udev/rules.d/99-sawbones-bench.rules /etc/systemd/system/multi-user.target.wants/saw-bench.service; do
        if [ -e "$p" ] || [ -L "$p" ]; then found="$found $p"; fi
    done
    for u in "$SERVICE_USER" "$LOGIN_USER"; do
        if getent passwd "$u" >/dev/null; then found="$found user:$u"; fi
    done
    if getent group sawbones >/dev/null; then found="$found group:sawbones"; fi
    found="$found $(aa_present)"
    found=${found# }
    printf '%s' "${found% }"
}

# guard_reason CI GITHUB_ACTIONS RUNNER_ENVIRONMENT RUNNER_OS UNAME USER
#              RUNNER_WORK(yes|no) WORKSPACE_REAL ROOT PRESENT
# Prints why this must not run and returns 1, or prints nothing and returns 0.
# The values are arguments so the self-test can try each refusal; the real
# guard passes this machine's own values. What it asks for is what only a
# GitHub-hosted runner has: the three variables, RUNNER_OS, the user "runner",
# /home/runner/work, a workspace equal to this repository, and none of the
# installation present. A Raspberry Pi has passwordless sudo, so this stands
# between a mistaken run and the bench.
guard_reason() {
    [ "$1" = true ] || { echo "CI=true is not set"; return 1; }
    [ "$2" = true ] || { echo "GITHUB_ACTIONS=true is not set"; return 1; }
    [ "$3" = github-hosted ] || { echo "RUNNER_ENVIRONMENT is not github-hosted"; return 1; }
    [ "$4" = Linux ] || { echo "RUNNER_OS is not Linux"; return 1; }
    [ "$5" = Linux ] || { echo "not Linux"; return 1; }
    [ "$6" = runner ] || { echo "the user is not runner (a hosted runner's user)"; return 1; }
    [ "$7" = yes ] || { echo "/home/runner/work does not exist"; return 1; }
    [ "$8" = "$9" ] || { echo "GITHUB_WORKSPACE is not this repository"; return 1; }
    [ -z "${10}" ] || { echo "this machine already has an installation: ${10}"; return 1; }
    return 0
}

# ---- self-test: no root, anywhere -------------------------------------------

self_test() {
    local fails=0
    t() { # t NAME COMMAND...
        local name=$1
        shift
        if "$@"; then printf 'ok    %s\n' "$name"; else printf 'FAIL  %s\n' "$name"; fails=$((fails + 1)); fi
    }
    # expect_refusal NAME EXPECTED_TEXT ENV...: the script, run with exactly
    # that environment, must exit 3 and say EXPECTED_TEXT.
    expect_refusal() {
        local name=$1 want=$2 out status=0
        shift 2
        out=$(env -i PATH="$PATH" "$@" "$ROOT/ci/install_to_working.sh" /bin/true 2>&1) || status=$?
        if [ "$status" -eq 3 ] && grep -qF -- "$want" <<<"$out"; then
            printf 'ok    %s\n' "$name"
        else
            printf 'FAIL  %s (exit %s)\n' "$name" "$status"
            fails=$((fails + 1))
        fi
    }
    t "the Python checkers refuse canned bad input" python3 -I "$HELPER" --self-test
    t "bash -n" bash -n "$0"
    t "the access-kit checks' own self-test (ci/agent_access_checks.sh)" bash "$ROOT/ci/agent_access_checks.sh" --self-test
    expect_refusal "refuses with no CI variable" "CI=true" HOME=/tmp
    expect_refusal "refuses with CI=true only" "GITHUB_ACTIONS" CI=true
    expect_refusal "refuses on a self-hosted runner" "github-hosted" CI=true GITHUB_ACTIONS=true RUNNER_ENVIRONMENT=self-hosted
    expect_refusal "--kit-only keeps the guard (no CI variable)" "CI=true" HOME=/tmp
    t "the --kit-only flag is documented in the header and handled" grep -q -- '--kit-only' "$0"
    kout=$(env -i PATH="$PATH" HOME=/tmp "$ROOT/ci/install_to_working.sh" --kit-only /bin/true 2>&1) && kst=0 || kst=$?
    # shellcheck disable=SC2016 # the body expands in the child
    t "--kit-only off a hosted runner exits 3 and says so" bash -c '[ "$1" = 3 ] && grep -q "refusing to run" <<<"$2"' _ "$kst" "$kout"
    expect_refusal "refuses with CI=false" "CI=true" CI=false GITHUB_ACTIONS=true RUNNER_ENVIRONMENT=github-hosted
    cmds=$(readme_commands)
    t "the README names the commands the script runs (groupadd)" grep -q '^sudo groupadd --system sawbones$' <<<"$cmds"
    t "the README names the commands the script runs (rules)" grep -q '^sudo install -m 0644 99-sawbones-bench.rules /etc/udev/rules.d/$' <<<"$cmds"
    t "the README names the commands the script runs (useradd)" grep -q '^sudo useradd --system --no-create-home --shell /usr/sbin/nologin --gid sawbones sawbones$' <<<"$cmds"
    t "the README names the commands the script runs (binary)" grep -q '^sudo install -m 0755 saw-bench /usr/local/bin/saw-bench$' <<<"$cmds"
    t "the README names the commands the script runs (config)" grep -q '^sudo install -m 0644 saw-bench.toml /etc/sawbones/saw-bench.toml$' <<<"$cmds"
    t "the README names the commands the script runs (unit)" grep -q '^sudo install -m 0644 saw-bench.service /etc/systemd/system/$' <<<"$cmds"
    t "the README names the commands the script runs (enable)" grep -q 'systemctl enable --now saw-bench' <<<"$cmds"

    # The guard: each refusal, with the other arguments good.
    local good=(true true github-hosted Linux Linux runner yes /w/repo /w/repo "")
    if guard_reason "${good[@]}" >/dev/null; then
        echo "ok    the guard accepts a hosted runner's values"
    else
        echo "FAIL  the guard refused a hosted runner's values"
        fails=$((fails + 1))
    fi
    local i bad
    for i in 0 1 2 3 4 5 6 7 9; do
        bad=("${good[@]}")
        case $i in
        0) bad[0]=false ;; 1) bad[1]=false ;; 2) bad[2]=self-hosted ;; 3) bad[3]=macOS ;; 4) bad[4]=Darwin ;;
        5) bad[5]=pi ;; 6) bad[6]=no ;; 7) bad[7]=/elsewhere ;; 9) bad[9]="/etc/sawbones user:sawbones" ;;
        esac
        if guard_reason "${bad[@]}" >/dev/null; then
            printf 'FAIL  the guard accepted case %s\n' "$i"
            fails=$((fails + 1))
        else
            printf 'ok    the guard refuses case %s\n' "$i"
        fi
    done

    # R339-1: an early exit never removes anything. A logging fake sudo records
    # every call; cleanup and finish, run before the clean-machine check has
    # passed, must make none. The control (flag set) must make calls, so the
    # fake is shown to log.
    local fake log fakepath
    fake=$(mktemp -d)
    fakepath="$fake:$PATH"
    log="$fake/log"
    printf '#!/bin/sh\nprintf "%%s\\n" "$*" >>"%s"\nexit 0\n' "$log" >"$fake/sudo"
    chmod +x "$fake/sudo"
    for cmd in userdel groupdel systemctl apt-get udevadm; do
        printf '#!/bin/sh\nprintf "%s %%s\\n" "$*" >>"%s"\nexit 0\n' "$cmd" "$log" >"$fake/$cmd"
        chmod +x "$fake/$cmd"
    done
    (
        set +e
        PATH=$fakepath
        WORK=$(mktemp -d)
        ROWS="$WORK/rows"
        : >"$ROWS"
        CLEAN_CHECKED=0
        INSTALLED_BLUEZ=1
        (exit 1)
        finish
    ) >/dev/null 2>&1 || true
    if [ ! -s "$log" ]; then
        printf 'ok    finish before the clean-machine check issues no sudo (so no rm), userdel, groupdel, systemctl or apt-get\n'
    else
        printf 'FAIL  finish before the clean-machine check made calls: %s\n' "$(tr '\n' ';' <"$log")"
        fails=$((fails + 1))
    fi
    (
        set +e
        PATH=$fakepath
        WORK=$(mktemp -d)
        ROWS="$WORK/rows"
        : >"$ROWS"
        CLEAN_CHECKED=1
        cleanup
    ) >/dev/null 2>&1 || true
    if grep -q 'rm -rf /etc/sawbones' "$log"; then
        printf 'ok    control: after the check, cleanup does call rm through the fake sudo\n'
    else
        printf 'FAIL  control: the fake sudo did not log the cleanup\n'
        fails=$((fails + 1))
    fi
    : >"$log"
    # The whole script, run for real: a guard refusal makes no sudo call.
    # GITHUB_WORKSPACE is set wrong on purpose, so this refuses on a hosted
    # runner too (where every other condition holds) and never installs.
    local e2e_status=0
    env -i PATH="$fakepath" CI=true GITHUB_ACTIONS=true RUNNER_ENVIRONMENT=github-hosted RUNNER_OS=Linux \
        GITHUB_WORKSPACE=/nonexistent-self-test "$ROOT/ci/install_to_working.sh" /bin/true >/dev/null 2>&1 || e2e_status=$?
    if [ ! -s "$log" ] && [ "$e2e_status" -eq 3 ]; then
        printf 'ok    the script refused (exit 3) with no sudo call at all\n'
    else
        printf 'FAIL  the script exited %s; calls before refusing: %s\n' "$e2e_status" "$(tr '\n' ';' <"$log")"
        fails=$((fails + 1))
    fi
    rm -rf "$fake"
    if [ "$fails" -ne 0 ]; then
        echo "self-test FAILED ($fails)" >&2
        return 1
    fi
    echo "self-test ok"
}

if [ "${1:-}" = "--self-test" ]; then
    self_test
    exit $?
fi

KIT_ONLY=0
if [ "${1:-}" = "--kit-only" ]; then
    KIT_ONLY=1
    shift
fi

if reason=$(guard_reason "${CI:-}" "${GITHUB_ACTIONS:-}" "${RUNNER_ENVIRONMENT:-}" "${RUNNER_OS:-}" "$(uname -s)" \
    "$(id -un)" "$([ -d /home/runner/work ] && echo yes || echo no)" \
    "$(readlink -f "${GITHUB_WORKSPACE:-/nonexistent}")" "$ROOT" "$(install_present)"); then
    :
else
    refuse "$reason"
fi
[ $# -eq 1 ] || {
    echo "usage: $0 [--kit-only] PATH_TO_SAW_BENCH | --self-test" >&2
    exit 2
}
BIN=$(readlink -f "$1")
[ -x "$BIN" ] || {
    echo "install_to_working: $1 is not an executable file" >&2
    exit 2
}

WORK=$(mktemp -d)
STAGE="$WORK/stage"
ROWS="$WORK/rows"
: >"$ROWS"

trap finish EXIT

as_login() { sudo -n -u "$LOGIN_USER" "$@"; }

# ---- 0. the machine ---------------------------------------------------------

say "0. the machine"
sudo -n true || die "passwordless sudo is not available"
[ -d /run/systemd/system ] || die "systemd is not the running init"
systemctl --version | head -n 1
uname -srm
row "machine" "info" "$(uname -m), $(systemctl --version | head -n 1)"
# The guard has shown that none of what this script installs existed. From here
# on everything at those paths is this run's, and only then may cleanup() remove it.
CLEAN_CHECKED=1

# ---- 1. the fake devices and the files the README names ----------------------

say "1. fake trees and the staging folder"
sudo install -d -m 0755 -o "$(id -un)" "$FAKE"
python3 -I "$HELPER" fake-tree "$FAKE"
mkdir -p "$STAGE"
cp "$BIN" "$STAGE/saw-bench"
cp "$ROOT/deploy/brain/saw-bench.service" "$ROOT/deploy/brain/99-sawbones-bench.rules" "$STAGE/"
python3 -I "$HELPER" config "$FAKE" >"$STAGE/saw-bench.toml"
chmod 0755 "$STAGE/saw-bench"
cat "$STAGE/saw-bench.toml"
row "fake trees" "pass" "powerz hwmon, SHT45, DS18B20, DHT22, brain health, USB tree, under $FAKE"

# SERIAL FAKES HOOK -------------------------------------------------------------
# The meter (xdm1241), the radar (ld2410) and the iron (pinecil) are left out of
# this first version. Another agent is building pty-backed fakes: a binary
# `saw-fake-bench --dir DIR` that writes DIR/bench.toml. When it exists, start it
# HERE (before the README commands run, so the configuration is complete when it
# is installed), background it, and append the instruments and pairs in
# DIR/bench.toml to "$STAGE/saw-bench.toml". Add its instrument ids to
# INSTRUMENTS and to EXPECTED_READINGS in ci/install_to_working.py, and add the
# "vbus" pair of the sim configuration. Kill the fake in cleanup().
#
# Two things to check when it goes in, because the unit's real hardening bites:
#   - A pty is /dev/pts/N (char-pts). The unit has DevicePolicy=closed and allows
#     only char-ttyUSB, char-ttyACM and char-ttyAMA, so the service cannot open a
#     pty. The fake will need a ttyUSB/ttyACM-class device (for example the
#     kernel's dummy_hcd/g_serial on a runner that has it) or this finding goes
#     in the report: the real unit refuses the fakes. Do not loosen the unit to
#     make a fake work.
#   - The login user needs the sawbones group to open /dev/sawbones/meter (0660),
#     which the README never adds the login user to (reported in #336).
say "1b. serial fakes: not in this version (hook above)"
row "serial fakes" "skipped" "meter, radar and iron are not backed in this version"

# ---- 2. README step 4 and step 6, word for word ------------------------------

say "2. the README's own commands (Order of use, steps 4 and 6)"
mapfile -t CMDS < <(readme_commands)
[ "${#CMDS[@]}" -ge 8 ] || die "found ${#CMDS[@]} sudo commands in $README, expected at least 8"
for c in "${CMDS[@]}"; do
    case "$c" in
    *"apt-get install"*bluez*)
        # The README says to run this only if `getent group bluetooth` prints nothing.
        if getent group bluetooth >/dev/null; then
            echo "skip (the bluetooth group exists): $c"
            continue
        fi
        INSTALLED_BLUEZ=1
        sudo apt-get update >/dev/null
        ;;
    esac
    echo "+ (in the staging folder) $c"
    (cd "$STAGE" && bash -e -c "$c") || die "README command failed: $c"
done
getent group bluetooth >/dev/null || die "the bluetooth group does not exist after the README's steps"
row "README commands" "pass" "${#CMDS[@]} sudo commands run as written (bluez installed: $INSTALLED_BLUEZ)"

# udev: the rules file loads. `udevadm verify` exists from systemd 254.
if udevadm verify --help >/dev/null 2>&1; then
    udevadm verify /etc/udev/rules.d/99-sawbones-bench.rules || die "udevadm verify refused the rules file"
    row "udev rules" "pass" "udevadm verify accepts 99-sawbones-bench.rules"
else
    row "udev rules" "skipped" "this udevadm has no verify command"
fi

# ---- 3. the service is up ---------------------------------------------------

say "3. the service"
wait_for 20 "saw-bench to be active" is_active
stays_active 6
echo "MainPID $(prop MainPID), NRestarts $(prop NRestarts), Result $(prop Result)"
journal 20
row "service" "pass" "active and no restart over 6 s"
{ sudo systemd-analyze security saw-bench --no-pager 2>&1 || true; } >"$WORK/security.txt"
tail -n 4 "$WORK/security.txt"
score=$(sed -n 's/.*Overall exposure level for saw-bench.service: \([0-9.]*\) .*/\1/p' "$WORK/security.txt")
[ -n "$score" ] || die "systemd-analyze security printed no overall exposure level"
awk -v s="$score" 'BEGIN { exit !(s + 0 <= 2.0) }' || die "systemd-analyze security exposure $score is above 2.0 (it was 1.5 on the first run)"
row "unit hardening score" "pass" "systemd-analyze security overall exposure $score (limit 2.0)"
PID=$(prop MainPID)
[ "$PID" -gt 0 ] || die "no main process"

# the process, as the kernel sees it
status_of() { sudo grep -E "^$1:" "/proc/$PID/status" | awk '{print $2}'; }
svc_uid=$(id -u "$SERVICE_USER")
[ "$(status_of Uid)" = "$svc_uid" ] || die "main process runs as uid $(status_of Uid), expected $svc_uid ($SERVICE_USER)"
for f in CapEff CapPrm CapBnd CapAmb; do
    v=$(sudo grep -E "^$f:" "/proc/$PID/status" | awk '{print $2}')
    [ "$v" = 0000000000000000 ] || die "$f is $v, expected no capabilities"
done
[ "$(status_of NoNewPrivs)" = 1 ] || die "NoNewPrivs is not 1"
[ "$(status_of Seccomp)" = 2 ] || die "no seccomp filter (Seccomp: $(status_of Seccomp))"
row "sandbox: process" "pass" "uid $SERVICE_USER, CapEff/CapPrm/CapBnd/CapAmb 0, NoNewPrivs 1, seccomp filter"

# nothing writable outside the state directory, inside the unit's own mount
# namespace: as the service user (the user's rights), and as root (so the
# sandbox alone is what refuses).
in_unit() { sudo nsenter -t "$PID" -m -- "$@"; }
in_unit_as_service() { in_unit setpriv --reuid="$(id -u "$SERVICE_USER")" --regid="$(id -g "$SERVICE_USER")" --clear-groups "$@"; }
in_unit_as_service touch "$STATE/ci-probe" || die "the service user cannot write its own state directory"
in_unit_as_service rm -f "$STATE/ci-probe"
for p in /etc/sawbones/ci-probe /etc/ci-probe /usr/local/bin/ci-probe /var/lib/ci-probe /opt/ci-probe "$FAKE/ci-probe" /boot/ci-probe; do
    if in_unit_as_service touch "$p" 2>/dev/null; then die "the service user could write $p"; fi
    out=$(in_unit touch "$p" 2>&1) && die "root inside the unit could write $p"
    case "$out" in *"Read-only file system"* | *"No such file or directory"*) ;; *) die "writing $p as root in the unit failed for an unexpected reason: $out" ;; esac
done
if in_unit ls /home >/dev/null 2>&1 && [ -n "$(in_unit ls -A /home 2>/dev/null)" ]; then die "/home is visible inside the unit"; fi
row "sandbox: writes" "pass" "no write to any of 7 probed paths outside $STATE (/etc, /etc/sawbones, /usr/local/bin, /var/lib, /opt, the fake tree, /boot), as the service user and as root, inside the unit's mount namespace; /home empty. /tmp is private and not probed"
if as_login touch /etc/ci-probe 2>/dev/null; then die "the login user could write /etc"; fi
if sudo -n -u "$SERVICE_USER" touch /etc/ci-probe 2>/dev/null; then die "the service user could write /etc outside the unit"; fi
row "service user" "pass" "no write to /etc outside the unit either"

# ---- --kit-only: install the three-doors kit and stop --------------------------

if [ "$KIT_ONLY" = 1 ]; then
    say "kit-only: the three-doors kit on the stand-in brain"
    KIT_DIR=$(mktemp -d /tmp/saw-boundary.XXXXXX)
    date +%s >"$KIT_DIR/since"
    aa_init "$KIT_DIR"
    # shellcheck disable=SC2034 # read by the sourced agent_access_checks.sh
    AA_UID=""
    aa_ensure_sshd
    aa_install_kit || die "the kit did not install (see the FAIL lines above)"
    CLEANED=1 # nothing is cleaned up: the caller still needs the installation
    if [ -n "${INSTALL_SUMMARY:-}" ]; then
        {
            echo "| Step | Result | Detail |"
            echo "| --- | --- | --- |"
            cat "$ROWS"
        } >"$INSTALL_SUMMARY"
    fi
    echo "agent_user=$SAW_AGENT_USER"
    echo "agent_key=$KIT_DIR/agent_key"
    echo "owner_key=$KIT_DIR/owner_key"
    echo "other_key=$KIT_DIR/other_key"
    echo "workdir=$KIT_DIR"
    echo "since=$(cat "$KIT_DIR/since")"
    echo "definitions=$ROOT/ci/agent-boundary.json"
    echo "commit=$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo "${GITHUB_SHA:-unknown}")"
    exit 0
fi

# ---- 4. an agent connects the way the runbook says ---------------------------

say "4. MCP session as the login user"
# crates/sawbones-mvp-host/README.md: claude mcp add ... -- ssh brain saw-bench
# --config /etc/sawbones/saw-bench.toml. The ssh hop is not made here; the
# command it runs is, as a user that is not the service user and not in the
# sawbones group (the README gives the login user no group).
sudo useradd --system --no-create-home --shell /usr/sbin/nologin --user-group "$LOGIN_USER"
as_login test -r "$CONFIG" || die "the login user cannot read $CONFIG"
python3 -I "$HELPER" session sudo -n -u "$LOGIN_USER" "$BIN_PATH" --config "$CONFIG" | tee "$WORK/session.md"
row "MCP session" "pass" "run outside the unit (a second process, not under its sandbox, as the README tells an agent): initialize, tools/list and all 8 tools answered; replies pass the smoke checkers (live)"
is_active || die "the service stopped during the MCP session"

# ---- 5. the outbox ----------------------------------------------------------

say "5. the export outbox"
sleep 8 # more than the heartbeat (2 s in the fake configuration)
sudo ls -ld "$STATE" "$STATE/outbox"
sudo ls -l "$STATE" "$STATE/outbox"
sudo python3 -I "$HELPER" outbox "$STATE" "$SERVICE_USER" | tee "$WORK/ob1"
P_count=$(sed -n 's/^count=//p' "$WORK/ob1")
P_last=$(sed -n 's/^last=//p' "$WORK/ob1")
P_node=$(sed -n 's/^node_sha=//p' "$WORK/ob1")
[ "$(sed -n 's/^first=//p' "$WORK/ob1")" = 0 ] || die "the first sequence number is not 0"
row "outbox" "pass" "$P_count saw-obs/1 entries, seq 0..$P_last, owner $SERVICE_USER, state dir 0700, files 0600"

# ---- 6. restart and crash ---------------------------------------------------

say "6a. systemctl restart"
python3 -I "$HELPER" set-value "$FAKE" climate 26.0 # a change the filter must pass
sudo systemctl restart saw-bench
wait_for 20 "saw-bench to be active after restart" is_active
sleep 8
sudo python3 -I "$HELPER" outbox "$STATE" "$SERVICE_USER" --node-sha "$P_node" --after-last "$P_last" --after-count "$P_count" --expect climate/temp=26 | tee "$WORK/ob2"
Q_count=$(sed -n 's/^count=//p' "$WORK/ob2")
Q_last=$(sed -n 's/^last=//p' "$WORK/ob2")
journal 15
row "restart" "pass" "back active; the changed climate/temp (26) is in the outbox; same node id; seq continues $P_last -> $Q_last with no gap or duplicate ($P_count -> $Q_count entries)"

say "6b. crash (SIGKILL), Restart=on-failure"
before_pid=$(prop MainPID)
sudo systemctl kill --signal=SIGKILL saw-bench
wait_for 30 "systemd to restart saw-bench after SIGKILL" bash -c "[ \"\$(sudo systemctl show -p NRestarts --value saw-bench)\" -ge 1 ] && [ \"\$(sudo systemctl is-active saw-bench)\" = active ]"
[ "$(prop MainPID)" != "$before_pid" ] || die "the main process did not change after SIGKILL"
sleep 8
sudo python3 -I "$HELPER" outbox "$STATE" "$SERVICE_USER" --node-sha "$P_node" --after-last "$Q_last" --after-count "$Q_count" | tee "$WORK/ob3"
journal 15
row "crash" "pass" "restarted by systemd (NRestarts $(prop NRestarts)); outbox continued $Q_last -> $(sed -n 's/^last=//p' "$WORK/ob3"), torn tail bytes at last read: $(sed -n 's/^torn=//p' "$WORK/ob3")"

# ---- 7. negative checks -----------------------------------------------------

# fails_to_start NAME EXPECTED_JOURNAL_TEXT: the unit was started (or restarted)
# with something broken. The process must exit 1 with the text on stderr and
# systemd must schedule a restart (Restart=on-failure, RestartSec=5s).
fails_to_start() {
    local name=$1 want=$2 mark
    mark=$(date '+%Y-%m-%d %H:%M:%S')
    sudo systemctl reset-failed saw-bench 2>/dev/null || true
    sudo systemctl restart saw-bench
    sleep 8
    local log
    log=$(sudo journalctl -u saw-bench --since "$mark" --no-pager -o cat 2>&1 || true)
    printf '%s\n' "$log" | tail -n 8
    grep -qF -- "$want" <<<"$log" || die "$name: the journal lacks \"$want\""
    [ "$(prop ExecMainStatus)" = 1 ] || die "$name: ExecMainStatus is $(prop ExecMainStatus), expected 1"
    [ "$(prop NRestarts)" -ge 1 ] || die "$name: systemd did not retry (NRestarts $(prop NRestarts))"
    row "negative: $name" "pass" "exit 1 with \"$want\"; systemd retries (NRestarts $(prop NRestarts)); it never stays up"
}

say "7a. configuration missing"
sudo mv "$CONFIG" "$CONFIG.away"
fails_to_start "configuration missing" "cannot read the configuration file"
say "7b. configuration unreadable"
sudo mv "$CONFIG.away" "$CONFIG"
sudo chmod 0000 "$CONFIG"
fails_to_start "configuration unreadable" "cannot read the configuration file: permission denied"
say "7c. configuration invalid"
sudo chmod 0644 "$CONFIG"
sudo cp "$CONFIG" "$WORK/good.toml"
printf 'this is [not toml\n' | sudo tee "$CONFIG" >/dev/null
fails_to_start "configuration invalid" "the configuration is not valid TOML"
sudo cp "$WORK/good.toml" "$CONFIG"
sudo chmod 0644 "$CONFIG"

say "7d. the binary is missing: the unit is skipped, quietly"
sudo systemctl stop saw-bench
sudo systemctl reset-failed saw-bench 2>/dev/null || true
sudo mv "$BIN_PATH" "$BIN_PATH.away"
mark=$(date '+%Y-%m-%d %H:%M:%S')
sudo systemctl start saw-bench || true
sleep 1
log=$(sudo journalctl -u saw-bench --since "$mark" --no-pager -o cat 2>&1 || true)
printf '%s\n' "$log" | tail -n 4
grep -qF "ConditionPathExists=$BIN_PATH" <<<"$log" || die "no 'unmet condition' line in the journal for the missing binary"
[ "$(sudo systemctl is-active saw-bench)" != active ] || die "the unit is active without its binary"
sudo mv "$BIN_PATH.away" "$BIN_PATH"
row "negative: binary missing" "pass" "unit skipped (ConditionPathExists), not active, no failure"

say "7e. recovery after the negative checks"
sudo systemctl reset-failed saw-bench 2>/dev/null || true
sudo systemctl restart saw-bench
wait_for 20 "saw-bench to be active again" is_active
stays_active 5
sleep 5
sudo python3 -I "$HELPER" outbox "$STATE" "$SERVICE_USER" --node-sha "$P_node" --after-last "$P_last" | tee "$WORK/ob4"
row "recovery" "pass" "service healthy again with its original configuration; outbox intact, same node id"

# ---- 8. the three doors (#328) ----------------------------------------------

say "8. the three doors: limited login, device filter, side doors, root window, tripwire"
# Functions in ci/agent_access_checks.sh; each check prints one ok/FAIL line and a row.
# A failed check is counted and the whole step fails at the end, so one run shows them all.
aa_all "$WORK/access" || die "the access-kit checks failed (see the FAIL lines above)"
row "access kit" "pass" "$AA_CHECKS checks, none failed. The runner is not the brain: its kernel, systemd, sudo, sshd and polkit are Ubuntu's; no real reboot; no real bench hardware"

say "done"
