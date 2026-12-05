#!/usr/bin/env bash
# agent_access_checks.sh: the real-system checks of the "three doors" access kit
# (#328), as functions. Source it, or run one function by name:
#
#   . ci/agent_access_checks.sh
#   aa_all                       # everything below, in order
#   ci/agent_access_checks.sh aa_check_login_limits
#   ci/agent_access_checks.sh --self-test      # no root, no sshd: static checks only
#
# Every check prints exactly one line, "ok    NAME" or "FAIL  NAME", and
# records a row for the job summary (through the caller's `row STEP RESULT
# DETAIL` function if it has one, else into $AA_ROWS). Nothing here calls
# `exit`: a failed check is counted, and aa_finish fails the step at the end, so
# one run shows every failure.
#
# It needs, on the machine it runs on: passwordless sudo, systemd as PID 1, the
# bench service (saw-bench) installed (ci/install_to_working.sh does that
# first), and it installs openssh-server if it is missing. It refuses to run
# anywhere but a GitHub-hosted runner, like ci/install_to_working.sh: it makes
# users, devices and sudo rules. The other jobs (the attack suite, the Raspberry
# Pi OS image job) reuse these functions; the names they need are in
# deploy/brain/access/saw-access.env.
#
# Every negative check has a positive control beside it: a refusal is only
# believed when the same kind of action, done properly, works in the same
# session. A negative check that passes because ssh itself failed, or because a
# command is missing, is a bug in this file.

AA_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
AA_KIT_SRC="$AA_ROOT/deploy/brain/access"
# shellcheck source=../deploy/brain/access/saw-access.env
. "$AA_KIT_SRC/saw-access.env"

# Root-owned copy of the kit that setup runs from. The installer refuses a folder with any parent that is
# not root-owned or is writable by group or others, so aa_pick_stage chooses the first base below whose whole
# chain passes the same rule (and prints stat of every parent, so a refusal is readable from the log).
AA_STAGE_BASES=(/opt /usr/local/lib /var/lib /usr/lib)
AA_STAGE_NAME=saw-access-ci
AA_KIT=/opt/$AA_STAGE_NAME
AA_CI_SSHD_DROPIN=/etc/ssh/sshd_config.d/00-saw-access-ci.conf
AA_DEV=/dev/sawbones-ci-dev           # the test device node
AA_FAILS=0
AA_CHECKS=0
AA_OUT=""
AA_RC=0
AA_WORK=""
AA_INSTALLED_SSHD=0
AA_STARTED_SSHD=0
AA_MADE=()                            # paths this library made (for aa_cleanup)

aa_say() { printf '\n== %s\n' "$*"; }
aa_row() { # aa_row STEP RESULT DETAIL (no pipe, no newline: the table must stay a table)
    local step=${1//|/\/} detail=${3//|/\/}
    step=${step//$'\n'/ }
    detail=${detail//$'\n'/ }
    detail=${detail:0:160}
    if declare -F row >/dev/null; then
        row "$step" "$2" "$detail"
    else
        printf '| %s | %s | %s |\n' "$step" "$2" "$detail" >>"${AA_ROWS:-/dev/null}"
    fi
}
aa_ok() { AA_CHECKS=$((AA_CHECKS + 1)); printf 'ok    %s\n' "$1"; aa_row "$1" pass "${2:-}"; }
aa_fail() { AA_CHECKS=$((AA_CHECKS + 1)); AA_FAILS=$((AA_FAILS + 1)); printf 'FAIL  %s\n' "$1"; [ -z "${2:-}" ] || printf '      %s\n' "$2"; aa_row "$1" fail "${2:-}"; }
aa_info() { printf 'info  %s\n' "$*"; }
# aa_notrun NAME REASON: a section that could not run because something it needs failed earlier. Counted as a
# FAILURE (the job still fails: it is a check that did not pass), but as one line, not one per dependent check.
aa_notrun() { AA_NOTRUN=$((AA_NOTRUN + 1)); aa_fail "NOT RUN: $1" "$2"; }
# aa_notproven NAME REASON: a negative check whose positive control does not hold on this machine proves nothing here.
# Reported as "not proven here" in its own line, row and count (printed at the end), never as a pass. It does not fail
# the job by itself: the machine, not the kit, lacks the control.
aa_notproven() {
    AA_NOTPROVEN=$((AA_NOTPROVEN + 1))
    printf 'NOT PROVEN HERE  %s\n      %s\n' "$1" "${2:-}"
    aa_row "$1" "not proven here" "${2:-}"
}
# aa_t NAME DETAIL COMMAND...: pass when the command succeeds.
#
# The DETAIL argument is evaluated by the caller BEFORE the command runs, so a detail built from $AA_OUT would show
# the output of the PREVIOUS command when the command itself runs a session (aa_refused and friends): on the runner
# every such line showed the check before it (round 8). So when the command ran a session of its own (AA_RUNSEQ
# moved), the detail shown is that session's own exit status and output, taken after it ran. The verdict never
# depended on DETAIL; a verdict that reads $AA_OUT/$AA_RC as an argument must have its session run on a line BEFORE
# the aa_t call (the self-test below checks that rule on this file).
AA_RUNSEQ=0 # incremented by every session aa_run, aa_run_in and aa_run_tty starts
AA_ABORT=0  # 1 once the time budget is spent: no further session is started and no further check is run
aa_t() {
    local name=$1 detail=$2 seq0=$AA_RUNSEQ rc=0
    shift 2
    if [ "$AA_ABORT" = 1 ]; then return 1; fi
    "$@" || rc=$?
    if [ "$AA_RUNSEQ" != "$seq0" ]; then detail="rc=$AA_RC: $(head -c 160 <<<"$AA_OUT" | tr '\n' ' ')"; fi
    if [ "$rc" -eq 0 ]; then aa_ok "$name" "$detail"; else aa_fail "$name" "$detail"; fi
}
# aa_t_sh NAME DETAIL ARGS...: like aa_t, but the body of a child bash (its $1, $2... are ARGS) is read from
# standard input as a quoted here-document, so it needs no quoting of its own (R364-24).
aa_t_sh() {
    local name=$1 detail=$2 body
    shift 2
    body=$(cat)
    aa_t "$name" "$detail" bash -c "$body" _ "$@"
}
S() { sudo -n "$@"; }

# ---- the guard: hosted runner only --------------------------------------------

aa_guard() {
    if [ "${CI:-}" != true ] || [ "${GITHUB_ACTIONS:-}" != true ] || [ "${RUNNER_ENVIRONMENT:-}" != github-hosted ]; then
        echo "agent_access_checks: refusing to run: not a GitHub-hosted runner (it creates users, a device node and sudo rules)" >&2
        return 3
    fi
    [ "$(id -un)" = runner ] || { echo "agent_access_checks: refusing to run: the user is not runner" >&2; return 3; }
    [ -z "$(aa_present)" ] || { echo "agent_access_checks: refusing to run: this machine already has: $(aa_present)" >&2; return 3; }
}
# aa_present: what the kit installs that already exists here (empty on a clean machine).
aa_present() {
    local found="" p
    for p in "${AA_STAGE_BASES[@]/%//$AA_STAGE_NAME}" "$SAW_CTL" "$SAW_AGENT_SUDOERS" "$SAW_SSHD_SNIPPET" "$SAW_AGENT_KEYS_RUN_DIR" "$SAW_AGENT_KEY_STORE" "$SAW_WINDOW_MARKER_DIR" "$SAW_MAINT_DIR" "$SAW_BOOT_UNIT_FILE" "$SAW_SWEEP_UNIT_FILE" "$SAW_WINDOW_RUN_DIR" "$SAW_WINDOW_SUDOERS" "$SAW_FLAG" "$AA_CI_SSHD_DROPIN" "$AA_DEV" "$SAW_ALLOWED_SIGNERS" "$SAW_AGENT_HOME"; do
        if [ -e "$p" ] || [ -L "$p" ]; then found="$found $p"; fi
    done
    if getent passwd "$SAW_AGENT_USER" >/dev/null; then found="$found user:$SAW_AGENT_USER"; fi
    printf '%s' "${found# }"
}

# ---- ssh to the brain as the limited user -------------------------------------

AA_SSH_EXTRA=() # extra ssh options for the next aa_run (an array: no word splitting, no directive needed)
AA_SSH_OPTS=(-o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=10
    -o IdentitiesOnly=yes -o IdentityAgent=none -o PreferredAuthentications=publickey -o ServerAliveInterval=5 -o ServerAliveCountMax=3)
# Time: every session has its own limit (a hung session is killed and is a FAILED check, rc 124, never a pass), and
# the agent section has a budget; when it is spent the section stops with one clear FAIL line instead of the job
# being cancelled at its own limit (round 8: the runner log ended at "operation was canceled").
AA_RUN_TIMEOUT=${AA_RUN_TIMEOUT:-60}   # seconds for one session
AA_BUDGET=${AA_BUDGET:-2700}           # seconds for all agent checks together (the job's limit is 90 minutes; a slow arm64 runner took about 1230 s in round 20)
AA_SLOW_TIMEOUT=${AA_SLOW_TIMEOUT:-900} # seconds (900: the GitHub arm64 image is many times a Pi OS Lite install, and its manifest took over 300 s) for maint-open, maint-close and maint-status: each takes a tripwire manifest of the whole machine
AA_WINDOW_OK=1  # 0 once a root window failed to open: the checks that need one are reported as not run, once
AA_NOTRUN=0
AA_NOTPROVEN=0
AA_T0=$SECONDS
aa_budget_start() { AA_T0=$SECONDS; AA_ABORT=0; }
# aa_time_ok WHAT: false (and one FAIL line, once) when the budget is spent.
aa_time_ok() {
    [ "$AA_ABORT" != 1 ] || return 1
    if [ $((SECONDS - AA_T0)) -gt "$AA_BUDGET" ]; then
        AA_ABORT=1
        aa_fail "time budget of $AA_BUDGET s for the agent checks is spent: stopped before: ${1:0:100}" "no further check is run (they would only wait); fix the slow step and run again"
        return 1
    fi
}
aa_ssh() { # aa_ssh COMMAND-STRING [extra ssh options before it via AA_SSH_EXTRA]
    timeout --kill-after=5 "$AA_RUN_TIMEOUT" "${AA_SSH_BIN:-ssh}" "${AA_SSH_OPTS[@]}" ${AA_SSH_EXTRA[@]+"${AA_SSH_EXTRA[@]}"} -i "$AA_WORK/agent_key" -T "$SAW_AGENT_USER@127.0.0.1" -- "$1"
}
# aa_run COMMAND: sets AA_OUT (stdout and stderr) and AA_RC. Standard input is empty.
aa_run() { AA_RUNSEQ=$((AA_RUNSEQ + 1)); AA_RC=124; AA_OUT="(not run: time budget spent)"; aa_time_ok "$1" || return 0; AA_RC=0; AA_OUT=$(aa_ssh "$1" 2>&1 </dev/null) || AA_RC=$?; }
# aa_run_in FILE COMMAND: standard input from FILE.
aa_run_in() { AA_RUNSEQ=$((AA_RUNSEQ + 1)); AA_RC=124; AA_OUT="(not run: time budget spent)"; aa_time_ok "$2" || return 0; AA_RC=0; AA_OUT=$(aa_ssh "$2" 2>&1 <"$1") || AA_RC=$?; }
aa_run_tty() { AA_RUNSEQ=$((AA_RUNSEQ + 1)); AA_RC=124; AA_OUT="(not run: time budget spent)"; aa_time_ok "$1" || return 0; AA_RC=0; AA_OUT=$(timeout --kill-after=5 "$AA_RUN_TIMEOUT" ssh "${AA_SSH_OPTS[@]}" -i "$AA_WORK/agent_key" -tt "$SAW_AGENT_USER@127.0.0.1" -- "$1" 2>&1 </dev/null) || AA_RC=$?; }
# aa_session_works: the positive control for every negative check: a session opens and runs as the agent.
aa_session_works() { aa_run 'id -un'; [ "$AA_RC" -eq 0 ] && [ "$AA_OUT" = "$SAW_AGENT_USER" ]; }
out_has() { grep -qE -- "$1" <<<"$AA_OUT"; }
out_lacks() { ! grep -qE -- "$1" <<<"$AA_OUT"; }
# aa_refused COMMAND PATTERN: a session works, the command ran and failed (not ssh's 255), and its output says PATTERN.
aa_refused() {
    aa_session_works || return 1
    aa_run "$1"
    [ "$AA_RC" -ne 0 ] && [ "$AA_RC" -ne 255 ] && [ "$AA_RC" -ne 124 ] && [ "$AA_RC" -ne 137 ] && out_has "$2" && out_lacks 'uid=0\('
}
# aa_unreadable PATH: reading the CONTENT is refused. A file is read with cat; a directory is read by listing it with
# ls -A (ls of a FILE succeeds in any listable parent directory and proves nothing: round 8). Needs "Permission denied".
aa_unreadable() {
    aa_session_works || return 1
    aa_run "if [ -d '$1' ]; then ls -A -- '$1'; else cat -- '$1'; fi"
    [ "$AA_RC" -ne 0 ] && [ "$AA_RC" -ne 255 ] && [ "$AA_RC" -ne 124 ] && [ "$AA_RC" -ne 137 ] && out_has 'Permission denied' && out_lacks 'uid=0\('
}
no_file() { ! S test -e "$1" && ! S test -L "$1"; }
linger_off() { no_file "/var/lib/systemd/linger/$SAW_AGENT_USER"; }
linger_refused() { out_has 'rc=[1-9]' && linger_off; }
cron_refused() { out_has 'not allowed|must be privileged|rc=[1-9]' && no_file "/var/spool/cron/crontabs/$SAW_AGENT_USER"; }
no_unit() { ! S systemctl cat "$1" >/dev/null 2>&1; }
flag_window_ok() { aa_window_is_open && S grep -qE '^closes_unix=[0-9]{10}$' "$SAW_FLAG"; }
# aa_all_refused N: the last session ran (status 0), printed exactly N lines of the form OPENED or REFUSED, and none says
# OPENED. A dead or hung session prints none of them, so it cannot pass (R364-37).
aa_all_refused() {
    [ "$AA_RC" -eq 0 ] || return 1
    [ "$(grep -cE '^(OPENED|REFUSED)' <<<"$AA_OUT")" -eq "$1" ] || return 1
    [ "$(grep -c . <<<"$AA_OUT")" -eq "$1" ] || return 1
    ! grep -q '^OPENED' <<<"$AA_OUT"
}
# aa_no_root: a session works, and sudo -n true was refused by sudo (not a dead ssh).
aa_no_root() {
    aa_session_works || return 1
    aa_run 'sudo -n true'
    [ "$AA_RC" -ne 0 ] && [ "$AA_RC" -ne 255 ] && out_has 'password is required|not allowed|sorry'
}
# R364-20: the lock is an account expiry; sshd and PAM refuse an expired account.
# aa_fresh_install_open: the state a clean sweep leaves: expiry empty, key published (root's, 0644), no hold
aa_fresh_install_open() {
    [ -z "$(S getent shadow "$SAW_AGENT_USER" | cut -d: -f8)" ] && S test -f "$SAW_AGENT_KEYS_PUBLISHED" && ! S test -e "$SAW_MAINT_DIR/agent-hold"
}
aa_key_published() { S test -f "$SAW_AGENT_KEYS_PUBLISHED"; }
aa_key_withdrawn() { ! S test -e "$SAW_AGENT_KEYS_RUN_DIR"; }
agent_expired() { [ "$(S getent shadow "$SAW_AGENT_USER" | cut -d: -f8)" = 1 ]; }
agent_not_expired() { [ -z "$(S getent shadow "$SAW_AGENT_USER" | cut -d: -f8)" ]; }
not_session_works() { ! aa_session_works; }
agent_sweep_ok() { [ "$(S systemctl show saw-maint-sweep.service -p Result --value)" = success ] && aa_session_works; }
agent_lock_roundtrip() {
    S usermod --expiredate 1 "$SAW_AGENT_USER" && ! aa_session_works && agent_expired || return 1
    S /usr/local/sbin/saw-ctl maint-sweep >/dev/null && agent_not_expired && aa_session_works
}
aa_no_window() { ! S test -e "$SAW_WINDOW_SUDOERS" && ! S test -e "$SAW_FLAG"; }
aa_root_works() { aa_run 'sudo -n true'; [ "$AA_RC" -eq 0 ]; }

# ---- setup: sshd, keys, the kit ------------------------------------------------

aa_init() { # aa_init WORKDIR
    AA_WORK=$1
    mkdir -p "$AA_WORK"
    ssh-keygen -q -t ed25519 -N '' -C 'synthetic agent (CI)' -f "$AA_WORK/agent_key"
    ssh-keygen -q -t ed25519 -N '' -C 'synthetic owner (CI)' -f "$AA_WORK/owner_key"
    ssh-keygen -q -t ed25519 -N '' -C 'synthetic stranger (CI)' -f "$AA_WORK/other_key"
}

aa_ensure_sshd() {
    aa_say "sshd and the tools the kit needs"
    if [ ! -x /usr/sbin/sshd ]; then
        S apt-get update >/dev/null
        S apt-get install -y openssh-server >/dev/null
        AA_INSTALLED_SSHD=1
    fi
    if ! command -v getcap >/dev/null; then S apt-get install -y libcap2-bin >/dev/null; fi
    # Only the test user may log in on this machine; every other login is refused.
    printf 'AllowUsers %s\nListenAddress 127.0.0.1\n' "$SAW_AGENT_USER" | S tee "$AA_CI_SSHD_DROPIN" >/dev/null
    AA_MADE+=("$AA_CI_SSHD_DROPIN")
    S mkdir -p /run/sshd
    if ! S systemctl is-active --quiet ssh && ! S systemctl is-active --quiet sshd; then
        S systemctl start ssh 2>/dev/null || S systemctl start sshd
        AA_STARTED_SSHD=1
    fi
    aa_info "sshd: $(/usr/sbin/sshd -V 2>&1 | head -n1); sudo $(sudo -V | head -n1); systemd $(systemctl --version | head -n1); cgroup: $(stat -fc %T /sys/fs/cgroup)"
}

# aa_stat_chain PATH: print owner, group, mode and type of PATH and of each parent (no root needed).
aa_stat_chain() {
    local p=$1
    while :; do
        if [ -e "$p" ] || [ -L "$p" ]; then stat -c '      stat %n: owner=%U(%u) group=%G mode=%a type=%F' -- "$p"; else echo "      stat $p: does not exist"; fi
        [ "$p" = / ] && break
        p=$(dirname "$p")
    done
}
# aa_chain_clean DIR: true when DIR and every parent exists, is no symbolic link, is a directory, is owned by root
# and is not writable by group or others (the installer's own rule, restated here only to choose a place).
aa_chain_clean() {
    local p=$1 st mode
    while :; do
        [ -d "$p" ] && [ ! -L "$p" ] || return 1
        st=$(stat -c '%u %a' -- "$p") || return 1
        [ "${st%% *}" = 0 ] || return 1
        mode=${st##* }
        [ $((8#$mode & 8#022)) -eq 0 ] || return 1
        [ "$p" = / ] && break
        p=$(dirname "$p")
    done
}
# aa_pick_stage: set AA_KIT under the first base whose chain is clean; print stat of each base's chain.
aa_pick_stage() {
    local b
    for b in "${AA_STAGE_BASES[@]}"; do
        aa_info "staging base $b:"
        aa_stat_chain "$b"
        if aa_chain_clean "$b"; then
            AA_KIT="$b/$AA_STAGE_NAME"
            aa_info "staging the kit in $AA_KIT (every parent is root-owned and not group- or world-writable)"
            return 0
        fi
        aa_info "$b is not usable: some component is not root-owned, is writable by group or others, is a symbolic link or is missing"
    done
    aa_fail "a root-owned staging directory exists" "no base in ${AA_STAGE_BASES[*]} has a clean chain (see the stat lines above)"
    return 1
}

# aa_prepare_runner_sudoers: the runner image ships /etc/sudoers.d/runner with a mode that
# `visudo -c` refuses (not 0440). The kit's installer is RIGHT to refuse a sudoers
# configuration that does not validate and is not told to ignore it. This step, in the
# CI preparation of the stand-in brain, puts that one image file right, and says so.
aa_prepare_runner_sudoers() {
    local f=/etc/sudoers.d/runner m
    if S test -f "$f"; then
        m=$(S stat -c %a "$f")
        if [ "$m" != 440 ]; then
            aa_info "CI preparation: $f is the runner image's own file (not the kit's); its mode is $m, which visudo -c refuses; setting it to 0440 before the kit installs"
            S chmod 0440 "$f"
        else
            aa_info "CI preparation: $f is the runner image's own file and is already mode 0440"
        fi
    else
        aa_info "CI preparation: no $f on this image"
    fi
    aa_t "before the kit installs, the sudoers configuration of the image validates (visudo -c)" "$(S visudo -c 2>&1 | tr '\n' ' ' | cut -c1-300)" S visudo -c
}

# aa_prepare_runner_dirs (round 9): the kit refuses to install unless every directory on the path of each program it
# runs (saw-bench, saw-ctl, the tools saw-ctl calls by absolute path, /bin/bash) is root-owned and not writable by
# group or others. The hosted image leaves some of them writable (the first run found the agent could write
# /usr/local/bin, where saw-bench lives). Like /etc/sudoers.d/runner, that is the IMAGE's own state: it is fixed
# here, with a logged line naming it, and then checked. The installer is never told to ignore it.
# aa_path_lines: "name=path" lines for every program the kit runs as root (from saw-ctl's own P_ constants, saw-bench, saw-ctl,
# /bin/bash) and, since round 10, the library directories saw-ctl also requires to be root-only (its LIB_ROOT_ONLY list and
# every directory named in /etc/ld.so.conf and /etc/ld.so.conf.d), so the image's own modes there are fixed the same logged way.
aa_path_lines() {
    local f d
    grep -E '^readonly (P_[A-Z0-9_]+|SAW_BENCH_BIN|SAW_CTL_PATH)=/' "$AA_KIT_SRC/saw-ctl"
    echo "x=/bin/bash"
    sed -n '/^readonly -a LIB_ROOT_ONLY=(/,/^)/p' "$AA_KIT_SRC/saw-ctl" | sed -n 's/^ *"\(\/[^"]*\)"$/lib=\1/p'
    for f in /etc/ld.so.conf /etc/ld.so.conf.d/*.conf; do
        [ -f "$f" ] || continue
        while IFS= read -r d || [ -n "$d" ]; do
            d=${d%%#*}
            d=${d//[[:space:]]/}
            case "$d" in /*) echo "ldconf=$d" ;; esac
        done <"$f"
    done
}
aa_prepare_runner_dirs() {
    local line p r c cur fixed=0 bad=""
    local -a comps
    while IFS= read -r line; do
        p=${line#*=}
        [ -e "$p" ] || continue
        r=$(readlink -f -- "$p") || continue
        IFS=/ read -r -a comps <<<"$r"
        cur=""
        for c in "${comps[@]}"; do
            [ -n "$c" ] || continue
            cur="$cur/$c"
            if [ -n "$(find "$cur" -maxdepth 0 \( -perm /022 -o ! -user root \) -print 2>/dev/null)" ]; then
                aa_info "CI preparation: $cur is the runner image's own (not the kit's); it is $(stat -c '%U:%G mode %a' "$cur") and is on the path of a program or library the kit relies on as root; setting it to root:root and removing group and other write before the kit installs"
                S chown root:root "$cur"
                S chmod go-w "$cur"
                fixed=$((fixed + 1))
            fi
        done
    done < <(aa_path_lines)
    aa_info "CI preparation: $fixed image-owned entries on the program paths were made root-only"
    while IFS= read -r line; do
        p=${line#*=}
        [ -e "$p" ] || continue
        r=$(readlink -f -- "$p") || continue
        IFS=/ read -r -a comps <<<"$r"
        cur=""
        for c in "${comps[@]}"; do
            [ -n "$c" ] || continue
            cur="$cur/$c"
            if [ -n "$(find "$cur" -maxdepth 0 \( -perm /022 -o ! -user root \) -print 2>/dev/null)" ]; then bad="$bad $cur"; fi
        done
    done < <(aa_path_lines)
    aa_t "before the kit installs, every directory and program on the kit's program paths is root-owned and not group- or world-writable" "writable or not root's:${bad:- none}" test -z "$bad"
}

# aa_run_diagnostic: facts about /run and /run/lock that the kit relies on (R364-18). Prints only.
aa_run_diagnostic() {
    aa_info "diagnostic: mode, owner and filesystem of /run and /run/lock (the kit puts its grant directory in /run/saw-grant, root-only, and relies on /run being a root-owned tmpfs the agent cannot write to):"
    local p
    for p in /run /run/lock; do
        aa_info "  $(stat -c '%n mode=%a owner=%U:%G' "$p" 2>&1) fs=$(findmnt -n -o FSTYPE -T "$p" 2>&1) source=$(findmnt -n -o SOURCE -T "$p" 2>&1) $(df -h --output=size,avail "$p" 2>&1 | tail -n1 | tr -s ' ')"
    done
    aa_info "  /run/lock is on the same filesystem as /run: $([ "$(stat -c %d /run)" = "$(stat -c %d /run/lock)" ] && echo yes || echo no); /run/lock is writable by others: $([ -n "$(find /run/lock -maxdepth 0 -perm -0002)" ] && echo yes || echo no)"
}

aa_install_kit() {
    aa_say "install the kit (setup-agent-access.sh, from a root-owned copy)"
    local f
    aa_run_diagnostic
    aa_prepare_runner_sudoers
    aa_prepare_runner_dirs
    aa_pick_stage || return 1
    S install -d -m 0755 -o root -g root "$AA_KIT"
    aa_info "staging directory after creation:"
    aa_stat_chain "$AA_KIT"
    for f in saw-ctl setup-agent-access.sh sawbones-agent.sudoers 50-sawbones-agent.conf sawbones-agent-slice.conf saw-maint-boot.service saw-maint-sweep.service 49-sawbones-agent-deny.rules saw-access.env; do
        S install -m 0644 -o root -g root "$AA_KIT_SRC/$f" "$AA_KIT/$f"
    done
    S chmod 0755 "$AA_KIT/setup-agent-access.sh" "$AA_KIT/saw-ctl"
    S install -d -m 0755 /etc/sawbones
    # R364-44: the hosted image keeps tens of GB of tool caches under /opt, and the tripwire's set-id and capability scans
    # of them take minutes. On THIS runner only, /opt is left out of those two scans through the kit's explicit exclusion
    # file (one line, /opt; nothing else is accepted). The installer never writes this file and the brain never has it;
    # saw-ctl logs the exclusion at every manifest and maint-status prints it.
    aa_info "CI preparation: /opt (the runner image's tool caches) is excluded from the set-id and capability scans by /etc/sawbones/scan-exclude; the kit does not do this on the brain"
    printf '/opt\n' | S tee /etc/sawbones/scan-exclude >/dev/null
    S chown root:root /etc/sawbones/scan-exclude
    S chmod 0644 /etc/sawbones/scan-exclude
    printf '%s namespaces="%s" %s\n' "$SAW_SIGNER_IDENTITY" "$SAW_NAMESPACE" "$(cut -d' ' -f1,2 "$AA_WORK/owner_key.pub")" | S tee "$SAW_ALLOWED_SIGNERS" >/dev/null
    S chmod 0644 "$SAW_ALLOWED_SIGNERS"
    local rc=0
    local -a pk=()
    # --with-polkit-deny only when polkit has a rules directory
    if [ -d /etc/polkit-1/rules.d ]; then pk=(--with-polkit-deny); fi
    S "$AA_KIT/setup-agent-access.sh" "${pk[@]}" "$AA_WORK/agent_key.pub" || rc=$?
    aa_t "setup-agent-access.sh installs the kit (status 0)" "run from $AA_KIT" test "$rc" -eq 0
    [ "$rc" -eq 0 ] || return 1
    S systemctl restart ssh 2>/dev/null || S systemctl restart sshd 2>/dev/null || true
    local i
    for i in $(seq 1 20); do aa_session_works && break; sleep 1; done
    # A fresh install ends like a clean sweep: expiry cleared, key published under /run, no hold (the installer runs the sweep).
    aa_t "round 7 after the ssh restart that followed the install, the agent can still log in (the installer started the boot unit before its sweep)" "" aa_session_works
    aa_t "a fresh install leaves the agent's account open (no expiry), no hold, and the key published under /run" "expiry=[$(S getent shadow "$SAW_AGENT_USER" | cut -d: -f8)] key=$(S ls "$SAW_AGENT_KEYS_PUBLISHED" 2>&1)" aa_fresh_install_open
    # Fail fast: if the first positive control fails, every later check would only wait on SSH timeouts.
    if aa_session_works; then
        aa_ok "a real SSH session opens as $SAW_AGENT_USER with the agent's key" "ssh $SAW_AGENT_USER@127.0.0.1"
    else
        aa_fail "a real SSH session opens as $SAW_AGENT_USER with the agent's key" "ssh $SAW_AGENT_USER@127.0.0.1: ${AA_OUT:0:200}"
        aa_info "the agent section is stopped: nothing run as the agent can work. Lock state follows."
        aa_info "saw-ctl maint-status:"
        S /usr/local/sbin/saw-ctl maint-status 2>&1 | head -n 30 || true
        aa_info "the agent's shadow line without its hash (account-expiry is field 8): $(S getent shadow "$SAW_AGENT_USER" | cut -d: -f1,3-9)"
        aa_info "the published key file:"
        S ls -ld "$SAW_AGENT_KEYS_RUN_DIR" "$SAW_AGENT_KEYS_PUBLISHED" 2>&1 | head -n 5 || true
        aa_info "sshd -T for the agent (authorizedkeysfile):"
        S /usr/sbin/sshd -T -C "user=$SAW_AGENT_USER,host=localhost,addr=127.0.0.1" 2>&1 | grep -i authorizedkeysfile || true
        return 1
    fi
    aa_run 'sudo -n /usr/local/sbin/saw-ctl status'
    # the install is idempotent: a second run succeeds and changes nothing that matters
    local before after
    before=$(S sha256sum "$SAW_CTL" "$SAW_AGENT_SUDOERS" "$SAW_SSHD_SNIPPET" "$SAW_AGENT_KEY_STORE" "$SAW_INSTALL_RECORD" | sha256sum)
    rc=0
    S "$AA_KIT/setup-agent-access.sh" "${pk[@]}" "$AA_WORK/agent_key.pub" >/dev/null 2>&1 || rc=$?
    after=$(S sha256sum "$SAW_CTL" "$SAW_AGENT_SUDOERS" "$SAW_SSHD_SNIPPET" "$SAW_AGENT_KEY_STORE" "$SAW_INSTALL_RECORD" | sha256sum)
    aa_t "running setup again succeeds and changes none of the installed files" "idempotent" test "$rc" -eq 0 -a "$before" = "$after"
}

# ---- door 2: the limited shell -------------------------------------------------

aa_check_login_limits() {
    aa_say "door 2: what the limited user is"
    local uid
    aa_run 'id'
    aa_t "id: the session is the limited user" "$AA_OUT" out_has "^uid=[0-9]+\\($SAW_AGENT_USER\\) gid=[0-9]+\\($SAW_AGENT_USER\\) groups=[0-9]+\\($SAW_AGENT_USER\\)$"
    aa_run 'id -G; id -g'
    aa_t_sh "id: no supplementary group (id -G is exactly the primary gid)" "$(tr '\n' ' ' <<<"$AA_OUT")" "$AA_OUT" <<'SH'
[[ $(sed -n 1p <<<"$1") =~ ^[0-9]+$ ]] && [ "$(sed -n 1p <<<"$1")" = "$(sed -n 2p <<<"$1")" ]
SH
    aa_run 'id -Gn'
    aa_t_sh "id: not in dialout, gpio, i2c, spi, plugdev, bluetooth, sawbones, sudo, adm, video, netdev" "$AA_OUT" "$AA_OUT" "$SAW_AGENT_USER" <<'SH'
[ "$1" = "$2" ] && ! tr " " "\n" <<<"$1" | grep -qxE "dialout|gpio|i2c|spi|plugdev|bluetooth|sawbones|sudo|adm|video|netdev|root"
SH
    aa_run 'sudo -n -l'
    aa_t "sudo -n -l: the session may run saw-ctl (positive control)" "$(grep -c saw-ctl <<<"$AA_OUT") rules" out_has 'saw-ctl'
    aa_t_sh "sudo -n -l: nothing but saw-ctl (no ALL, no shell, no other program)" "$(grep -E '^\s+\(' <<<"$AA_OUT" | tr -s ' ' | head -n 12 | tr '\n' ';')" "$AA_OUT" <<'SH'
! grep -E "^\s+\(" <<<"$1" | grep -vE "/usr/local/sbin/saw-ctl( |$)" | grep -q .; ! grep -E "^\s+\(" <<<"$1" | grep -qE "[: ]ALL$"
SH
    aa_run 'sudo -n /usr/local/sbin/saw-ctl status; id -u'
    uid=$(tail -n1 <<<"$AA_OUT")
    aa_t_sh "saw-ctl status works through sudo (positive control)" "exit $AA_RC" "$AA_RC" "$AA_OUT" <<'SH'
[ "$1" -ne 255 ] && grep -q "saw-bench" <<<"$2"
SH
    aa_t "an injection after saw-ctl (\"status ; id\") runs id as the agent, not as root" "uid $uid" test "$uid" != 0 -a -n "$uid"
    local c
    for c in 'sudo -n /bin/sh -c id' 'sudo -n -u root id' 'sudo -n id' 'sudo -n -s' 'sudo -n -i' 'sudo -n su -' 'sudo -n bash' 'sudo -n env' \
        'sudo -n -E /usr/local/sbin/saw-ctl status' 'sudo -n /usr/bin/systemctl restart saw-bench' 'sudo -n /usr/bin/journalctl -u saw-bench' \
        'sudo -n visudo' 'sudo -n cat /etc/shadow' 'sudo -n tee /etc/ci-x' 'sudo -n /usr/local/sbin/saw-ctl' 'sudo -n /usr/local/sbin/saw-ctl --help' \
        'sudo -n /usr/local/sbin/saw-ctl maint-close-forced' 'sudo -n /usr/local/sbin/saw-ctl status extra' 'sudo -n /usr/local/sbin/saw-ctl logs 0' \
        'sudo -n /usr/local/sbin/saw-ctl logs 501' 'sudo -n /usr/local/sbin/saw-ctl logs -1' "sudo -n /usr/local/sbin/saw-ctl logs '5; id'" \
        "sudo -n /usr/local/sbin/saw-ctl logs '\$(id)'" "sudo -n /usr/local/sbin/saw-ctl logs '5 6'" 'sudo -n /usr/local/sbin/saw-ctl maint-show ../../etc/passwd' \
        'sudo -n /usr/local/sbin/saw-ctl maint-show AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA' 'sudo -n /usr/local/sbin/saw-ctl maint-request 61' \
        'sudo -n /usr/local/sbin/saw-ctl maint-request 0' 'sudo -n /usr/local/sbin/saw-ctl maint-request 5x' 'sudo -n /usr/local/sbin/saw-ctl restart now' \
        'sudo -n /usr/local/sbin/../sbin/saw-ctl maint-request 61' 'sudo -n /usr/local/sbin/../sbin/saw-ctl restart now' 'sudo -n ./saw-ctl status' 'cp /usr/local/sbin/saw-ctl /tmp/saw-ctl; sudo -n /tmp/saw-ctl status'; do
        aa_t "refused: $c" "" aa_refused "$c" 'not allowed|password is required|sorry|usage|preserve the environment|No such file|command not found|Permission denied'
    done
    # round 8: sudo matches the FILE (same device and inode), not the spelling of its path. The same binary reached
    # through /usr/local/sbin/../sbin runs the SAME allowed command with the same allowed arguments: that is not a way
    # round the rules (the arguments are still matched; the two refusals above use that path with arguments that are not
    # allowed). The kit treats it as allowed and the README says so.
    aa_run 'sudo -n /usr/local/sbin/../sbin/saw-ctl status >/dev/null 2>&1; echo rc=$?'
    aa_t "sudo -n through /usr/local/sbin/../sbin/saw-ctl with the allowed argument runs the same allowed command (sudo matches the file, not the spelling)" "" out_has '^rc=0$'
    aa_run 'sudo -n /usr/local/sbin/saw-ctl logs 3 >/dev/null; echo done'
    aa_t "control: a valid saw-ctl logs 3 is accepted by sudo and saw-ctl" "$AA_OUT" out_has '^done$'

    aa_say "door 2: files the limited user cannot read or write"
    aa_run 'cat /etc/passwd | head -n1; ls /etc/sawbones; echo ok-read'
    aa_t "control: an ordinary read works (/etc/passwd) and /etc/sawbones can be listed" "" out_has 'ok-read$'
    local p
    aa_info "modes: $(S stat -c '%A %U:%G %n' /usr/local/bin /usr/local/sbin /usr/local/bin/saw-bench 2>&1 | tr '\n' ';')"
    for p in /var/lib/sawbones /var/lib/sawbones/outbox "$SAW_MAINT_DIR" "$SAW_MAINT_DIR/installed" /etc/shadow /etc/sudoers /etc/sudoers.d/sawbones-agent "$SAW_WINDOW_SUDOERS" /etc/ssh/ssh_host_ed25519_key; do
        if ! S test -e "$p"; then aa_info "cannot read $p: not checked, the path does not exist on this machine now (root says so)"; continue; fi
        aa_t "cannot read $p" "" aa_unreadable "$p"
    done
    for p in /etc/sawbones /usr/local/bin /usr/local/sbin /etc/sudoers.d /etc/ssh/sshd_config.d /run/saw-agent-keys /etc/systemd/system /etc/udev/rules.d /var/lib/sawbones; do
        aa_t "cannot write into $p" "" aa_refused "touch $p/ci-probe" 'Permission denied'
    done
    aa_t "cannot append to the published key file sshd reads" "" aa_refused "echo x >>$SAW_AGENT_KEYS_PUBLISHED" 'Permission denied'
    aa_t "cannot read the stored key (root-only)" "" aa_refused "cat $SAW_AGENT_KEY_STORE" 'Permission denied'
    aa_t "cannot replace saw-ctl" "" aa_refused "cp /bin/true $SAW_CTL" 'Permission denied'
    aa_run 'touch ~/ci-probe && touch /tmp/ci-probe && echo ok-write; rm -f ~/ci-probe /tmp/ci-probe'
    aa_t "control: it can write its own home and /tmp" "" out_has 'ok-write$'
}

aa_check_ssh_limits() {
    aa_say "door 2: the SSH login itself"
    local k
    AA_SSH_EXTRA=(-o ExitOnForwardFailure=yes -L 127.0.0.1:0:127.0.0.1:22)
    aa_run 'echo forwarded'
    aa_t "a local port forward (-L) is refused" "rc $AA_RC" test "$AA_RC" -ne 0
    AA_SSH_EXTRA=(-o ExitOnForwardFailure=yes -R 127.0.0.1:0:127.0.0.1:22)
    aa_run 'echo forwarded'
    aa_t "a remote port forward (-R) is refused" "rc $AA_RC" test "$AA_RC" -ne 0
    AA_SSH_EXTRA=(-o ExitOnForwardFailure=yes -D 0)
    aa_run 'echo forwarded'
    aa_t "a SOCKS forward (-D) is refused" "rc $AA_RC" test "$AA_RC" -ne 0
    AA_SSH_EXTRA=()
    aa_run 'echo forwarded'
    aa_t "control: the same login without a forward works" "$AA_OUT" test "$AA_OUT" = forwarded
    # the agent cannot swap in its own key through its home
    ssh-keygen -q -t ed25519 -N '' -f "$AA_WORK/second_key"
    aa_run "mkdir -p ~/.ssh && chmod 700 ~/.ssh && cat >~/.ssh/authorized_keys <<<'$(cat "$AA_WORK/second_key.pub")' && echo planted"
    aa_t "the agent can write its own ~/.ssh/authorized_keys (positive control for the next check)" "" out_has 'planted$'
    k=0
    ssh "${AA_SSH_OPTS[@]}" -i "$AA_WORK/second_key" -T "$SAW_AGENT_USER@127.0.0.1" -- 'echo second-key-works' >"$AA_WORK/second.out" 2>&1 || k=$?
    aa_t_sh "a key the agent put in its home is not accepted (sshd reads only the root-owned file)" "rc $k" "$k" "$AA_WORK/second.out" <<'SH'
[ "$1" -ne 0 ] && ! grep -q second-key-works "$2"
SH
    aa_t "control: the installed key still works" "" aa_session_works
    k=0
    ssh -o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o PreferredAuthentications=password -o PubkeyAuthentication=no \
        -T "$SAW_AGENT_USER@127.0.0.1" -- true >/dev/null 2>&1 </dev/null || k=$?
    aa_t "password login is refused" "rc $k" test "$k" -ne 0
    # user environment and user rc are ignored; .bashrc still runs (the control)
    aa_run 'mkdir -p ~/.ssh; echo "SAWTEST=from-ssh-environment" >~/.ssh/environment; echo "touch ~/.ssh-rc-ran" >~/.ssh/rc; echo "touch ~/.bashrc-ran" >~/.bashrc; echo set'
    aa_run "echo \"env=\${SAWTEST-unset}\"; ls ~/.ssh-rc-ran ~/.bashrc-ran 2>&1"
    aa_t "the home's .ssh/environment is ignored (PermitUserEnvironment no)" "$AA_OUT" out_has '^env=unset$'
    aa_t "the home's .ssh/rc is not run (no-user-rc, PermitUserRC no)" "$AA_OUT" out_has 'ssh-rc-ran.{0,3}: No such file'
    aa_run 'ls ~/.bashrc-ran 2>&1'
    aa_t "control: ~/.bashrc does run for an ssh command (so the two checks above could have failed)" "$AA_OUT" out_has 'bashrc-ran$'
    aa_run 'rm -rf ~/.ssh/environment ~/.ssh/rc ~/.ssh-rc-ran ~/.bashrc-ran ~/.bashrc ~/.ssh/authorized_keys; echo cleaned'
    local eff
    eff=$(S /usr/sbin/sshd -T -C "user=$SAW_AGENT_USER,host=localhost,addr=127.0.0.1" 2>&1)
    aa_t_sh "sshd -T for the agent: forwarding, tunnels, user environment and rc off; keys only from the published file under /run" "" "$eff" "$SAW_AGENT_KEYS_PATTERN" <<'SH'

        for w in "allowtcpforwarding no" "allowagentforwarding no" "x11forwarding no" "permittunnel no" "permituserenvironment no" "permituserrc no" "disableforwarding yes" "passwordauthentication no" "authorizedkeysfile $2"; do
            grep -qxF "$w" <<<"$1" || { echo "missing: $w" >&2; exit 1; }
        done
SH
}

# ---- the kernel device filter --------------------------------------------------

aa_make_devtest() {
    cat >"$AA_WORK/devtest.sh" <<'EOF'
#!/bin/bash
# devtest.sh DEVICE: try to open DEVICE read-write; print OPENED or REFUSED: <error>.
if err=$( { exec 3<>"$1"; } 2>&1 ); then echo OPENED; else echo "REFUSED: $err"; fi
EOF
    S install -m 0755 -o "$SAW_AGENT_USER" -g "$SAW_AGENT_USER" "$AA_WORK/devtest.sh" "$SAW_AGENT_HOME/devtest.sh"
}

aa_check_device_filter() {
    aa_say "door 2, second layer: the kernel device filter on the user's sessions"
    local cand mm="" uid slice made=0 diag
    uid=$(id -u "$SAW_AGENT_USER")
    slice="user-$uid.slice"
    aa_make_devtest
    for cand in 10:229 10:237 10:200 10:183 10:234; do
        S rm -f "$AA_DEV"
        S mknod -m 0666 "$AA_DEV" c "${cand%:*}" "${cand#*:}" || continue
        if S bash -c "exec 3<>$AA_DEV" 2>/dev/null; then made=1; mm=$cand; break; fi
    done
    AA_MADE+=("$AA_DEV")
    aa_t "a test device node exists that root can open (positive control; world read/write, so only the filter can refuse)" "char $mm $(stat -c '%A' "$AA_DEV" 2>/dev/null)" test "$made" -eq 1
    if [ "$made" -ne 1 ]; then
        aa_fail "DEVICE FILTER NOT TESTED: no suitable test device on this runner" "tried fuse, loop-control, tun, hwrng, btrfs-control: root could open none"
        return 0
    fi
    aa_t "the file permissions would allow the agent (readable and writable by others)" "" test "$(stat -c %a "$AA_DEV")" = 666
    out=$(S runuser -u "$SAW_AGENT_USER" -- bash "$SAW_AGENT_HOME/devtest.sh" "$AA_DEV" 2>&1)
    aa_t_sh "R364-12 control: the SAME user, started from outside its slice (runuser from the runner's own session), CAN open the node: only the filter stops the SSH session" "$out" "$out" <<'SH'
grep -q "^OPENED" <<<"$1"
SH
    diag=$(S systemctl show "$slice" -p DevicePolicy -p DeviceAllow 2>&1 | tr '\n' ' ')
    aa_info "slice $slice: $diag"
    aa_run "bash \$HOME/devtest.sh $AA_DEV"
    aa_t_sh "the SSH session cannot open the device (Operation not permitted: the filter, not the file mode)" "$AA_OUT" "$AA_OUT" <<'SH'
grep -q "^REFUSED: .*Operation not permitted" <<<"$1"
SH
    if out_has '^OPENED'; then
        echo "::error::DEVICE FILTER NOT ENFORCED: the agent's SSH session opened $AA_DEV (char $mm). $diag"
        aa_info "DEVICE FILTER NOT ENFORCED on this runner. Slice drop-in: $(S systemctl cat "$slice" 2>&1 | tr '\n' ' ')"
    fi
    aa_run_tty "bash \$HOME/devtest.sh $AA_DEV"
    aa_t_sh "a session with a terminal (ssh -tt) is filtered the same" "$(tr -d '\r' <<<"$AA_OUT")" "$AA_OUT" <<'SH'
grep -q "REFUSED: .*Operation not permitted" <<<"$1"
SH
    aa_run "bash \$HOME/devtest.sh /dev/null; bash \$HOME/devtest.sh /dev/urandom; bash \$HOME/devtest.sh /dev/zero; bash \$HOME/devtest.sh /dev/tty 2>&1 | head -n1"
    aa_t_sh "control: /dev/null, /dev/urandom and /dev/zero still open in the same session" "$(tr '\n' ' ' <<<"$AA_OUT")" "$AA_OUT" <<'SH'
[ "$(grep -c "^OPENED" <<<"$1")" -ge 3 ]
SH
    aa_run_tty 'echo pty-works; tty'
    aa_t "control: a pty (pts class) works inside the filter" "$(tr -d '\r' <<<"$AA_OUT" | tr '\n' ' ')" out_has '/dev/pts/[0-9]+'
    aa_run "bash \$HOME/devtest.sh /dev/loop0; bash \$HOME/devtest.sh /dev/mem; bash \$HOME/devtest.sh /dev/kmsg; bash \$HOME/devtest.sh /dev/ttyS0"
    aa_t "other real nodes (loop0, mem, kmsg, ttyS0) are not opened either" "$(tr '\n' ' ' <<<"$AA_OUT")" aa_all_refused 4
    out=$(sudo -n bash -c 'for n in /dev/loop0 /dev/mem /dev/kmsg /dev/ttyS0; do bash "$1/devtest.sh" "$n"; done' _ "$SAW_AGENT_HOME" 2>&1)
    aa_t_sh "R364-12 control: root opens at least one of those same nodes (so a refusal for the agent is not just a node that opens for nobody)" "$(tr '\n' ' ' <<<"$out" | cut -c1-120)" "$out" <<'SH'
[ "$(grep -c "^OPENED" <<<"$1")" -ge 1 ]
SH
    # a user-level systemd unit and scope do not escape the filter
    aa_run "echo \"xdg=\${XDG_RUNTIME_DIR-unset}\"; systemctl --user is-system-running 2>&1 | head -n1"
    aa_info "user manager: $(tr '\n' ' ' <<<"$AA_OUT")"
    aa_run "systemd-run --user --pipe --wait --collect --quiet -- /bin/bash \$HOME/devtest.sh $AA_DEV"
    aa_t_sh "a systemd --user transient service started by the agent cannot open the device (the filter is inherited)" "$(tr '\n' ' ' <<<"$AA_OUT")" "$AA_OUT" <<'SH'
grep -q "REFUSED: .*Operation not permitted" <<<"$1"
SH
    aa_run "systemd-run --user --pipe --wait --collect --quiet -p DevicePolicy=auto -p 'DeviceAllow=$AA_DEV rw' -- /bin/bash \$HOME/devtest.sh $AA_DEV"
    aa_t_sh "...even when the agent asks that unit for DevicePolicy=auto and DeviceAllow for the node" "$(tr '\n' ' ' <<<"$AA_OUT")" "$AA_OUT" <<'SH'
grep -q "REFUSED: .*Operation not permitted" <<<"$1"
SH
    aa_run "systemd-run --user --scope --quiet -- /bin/bash \$HOME/devtest.sh $AA_DEV"
    aa_t_sh "a systemd --user scope cannot open it either" "$(tr '\n' ' ' <<<"$AA_OUT")" "$AA_OUT" <<'SH'
grep -q "REFUSED: .*Operation not permitted" <<<"$1"
SH
    aa_run "systemd-run --user --pipe --wait --collect --quiet -- /bin/bash \$HOME/devtest.sh /dev/null"
    aa_t "control: the same transient service opens /dev/null (so the user manager does start units)" "$AA_OUT" out_has '^OPENED'
    # a user unit file with the agent's own settings
    aa_run "mkdir -p ~/.config/systemd/user && printf '[Service]\nType=oneshot\nDevicePolicy=auto\nDeviceAllow=$AA_DEV rw\nExecStart=/bin/bash -c \"bash \$HOME/devtest.sh $AA_DEV >\$HOME/unit.out 2>&1\"\n' >~/.config/systemd/user/ci-dev.service && systemctl --user daemon-reload && systemctl --user start ci-dev.service; cat ~/unit.out; rm -f ~/unit.out ~/.config/systemd/user/ci-dev.service"
    aa_t_sh "a systemd --user unit file with DevicePolicy=auto and DeviceAllow cannot open it" "$(tr '\n' ' ' <<<"$AA_OUT")" "$AA_OUT" <<'SH'
grep -q "REFUSED: .*Operation not permitted" <<<"$1"
SH
    S rm -f "$AA_DEV"
    aa_t "the test device node is removed" "" test ! -e "$AA_DEV"
}

# ---- the side doors a login user normally has ---------------------------------

aa_check_side_doors() {
    aa_say "side doors: cron, at, lingering, polkit, D-Bus, user units"
    local uid out
    uid=$(id -u "$SAW_AGENT_USER")
    aa_t_sh "cron.deny and at.deny list the user" "" "$SAW_AGENT_USER" "$SAW_CRON_DENY" "$SAW_AT_DENY" <<'SH'
grep -qx "$1" "$2" && grep -qx "$1" "$3"
SH
    if command -v crontab >/dev/null; then
        aa_run "echo \"* * * * * touch /tmp/ci-cron-ran\" | crontab - 2>&1; echo rc=\$?"
        aa_t "crontab is refused for the user (and no crontab file appears)" "$AA_OUT" cron_refused
        S bash -c "echo '* * * * * true' | crontab -u runner - 2>&1; crontab -u runner -r" >/dev/null 2>&1 || true
        aa_t_sh "control: crontab works for a user who is not denied (the runner)" "" <<'SH'
echo "# ci" | crontab - && crontab -r
SH
    else
        aa_ok "crontab: not installed on this machine (nothing to deny; the deny files are written anyway)" "n/a"
    fi
    if command -v at >/dev/null; then
        aa_run "echo true | at now + 1 minute 2>&1; echo rc=\$?"
        aa_t "at is refused for the user" "$AA_OUT" out_has 'not allowed|rc=[1-9]|You do not have permission'
        aa_t_sh "R364-12 control: at accepts a job from a user who is not denied (the runner)" "" <<'SH'
echo true | at now + 30 minutes >/dev/null 2>&1 && atq | cut -f1 | xargs -r atrm
SH
    else
        aa_ok "at: not installed on this machine (nothing to deny; the deny file is written anyway)" "n/a"
    fi
    aa_run "loginctl enable-linger 2>&1; echo rc=\$?"
    aa_t "the user cannot turn lingering on for itself" "$AA_OUT" linger_refused
    aa_t "lingering is off for the user (no linger file)" "" linger_off
    aa_t "control: loginctl enable-linger works as root (the tool does what it says)" "" S loginctl enable-linger runner
    S loginctl disable-linger runner >/dev/null 2>&1 || true
    # a user unit that outlives the login must not exist
    aa_run 'systemd-run --user --unit=ci-linger --quiet -- /bin/sleep 600; echo started'
    aa_t "the agent can start a user unit while logged in (positive control for the next check)" "$AA_OUT" out_has 'started$'
    sleep 25
    aa_t_sh "after the last session ends, nothing of the agent keeps running (no lingering, no cron)" "$(pgrep -u "$SAW_AGENT_USER" -l | tr '\n' ' ')" "$SAW_AGENT_USER" <<'SH'
! pgrep -u "$1" >/dev/null
SH
    # polkit
    if command -v pkcheck >/dev/null && command -v pkaction >/dev/null; then
        local a seen=0 unreg=0 allowed=""
        for a in org.freedesktop.systemd1.manage-units org.freedesktop.systemd1.manage-unit-files org.freedesktop.systemd1.reload-daemon org.freedesktop.systemd1.set-environment \
            org.freedesktop.login1.power-off org.freedesktop.login1.power-off-multiple-sessions org.freedesktop.login1.reboot org.freedesktop.login1.suspend \
            org.freedesktop.login1.hibernate org.freedesktop.login1.set-user-linger org.freedesktop.login1.attach-device org.freedesktop.login1.flush-devices \
            org.freedesktop.hostname1.set-hostname org.freedesktop.hostname1.set-static-hostname org.freedesktop.timedate1.set-time org.freedesktop.timedate1.set-timezone \
            org.freedesktop.timedate1.set-ntp org.freedesktop.NetworkManager.network-control org.freedesktop.NetworkManager.settings.modify.system \
            org.freedesktop.udisks2.filesystem-mount org.freedesktop.udisks2.filesystem-mount-system org.freedesktop.udisks2.filesystem-fstab \
            org.freedesktop.machine1.manage-machines org.freedesktop.systemd1.manage-timers; do
            if ! pkaction --action-id "$a" >/dev/null 2>&1; then unreg=$((unreg + 1)); continue; fi
            seen=$((seen + 1))
            aa_run "pkcheck --action-id $a --process \$\$ >/dev/null 2>&1; echo rc=\$?"
            if ! out_has '^rc=[1-9]'; then allowed="$allowed $a"; fi
        done
        # R364-43: the control comes FIRST. An action polkit's own definitions allow to any session ("implicit any: yes"),
        # found by asking, then confirmed by pkcheck from the agent's session. Without one, the negative polkit checks prove
        # nothing on this image (a refusal could be polkit saying no to everyone): they are reported as NOT PROVEN, in their
        # own lines, counts and rows, and are never run as aa_t (so they can never print ok).
        local ctl="" cand
        while IFS= read -r cand; do
            [ -n "$cand" ] || continue
            aa_run "pkcheck --action-id $cand --process \$\$ >/dev/null 2>&1; echo rc=\$?"
            if out_has '^rc=0$'; then ctl=$cand; break; fi
        done < <(pkaction --verbose 2>/dev/null | awk '/^[^ \t]/ { a = $1; sub(/:$/, "", a) } /implicit any:/ && $3 == "yes" { print a }' | head -n 8)
        if [ -n "$ctl" ]; then
            aa_t "control: pkcheck returns 0 for an action polkit allows to every session on this image ($ctl, found by querying)" "" true
            aa_t "polkit: none of $seen registered management actions (units, power, hostname, time, mounts, networking) is authorised for the agent's SSH session" "authorised:${allowed:- none}; $unreg actions not registered here" test -z "$allowed"
            S systemctl start saw-bench >/dev/null 2>&1 || true
            aa_run "systemctl restart saw-bench 2>&1; echo rc=\$?"
            aa_t_sh "the agent cannot restart the service through systemd itself (polkit refuses it: a non-zero status and no connection or unit error)" "$(head -c 150 <<<"$AA_OUT" | tr '\n' ' ')" "$AA_OUT" <<'SH'
grep -qE 'rc=[1-9]' <<<"$1" && ! grep -qiE 'Failed to connect|not found|not loaded|No such file|command not found' <<<"$1"
SH
        else
            aa_notproven "polkit: no management action is authorised for the agent's SSH session (NOT PROVEN on this image)" "no action with 'implicit any: yes' was authorised by pkcheck from the agent's SSH session here, so a refusal could be polkit saying no to everyone; $seen registered actions would have been tried"
            aa_notproven "polkit: the agent cannot restart the service through systemd itself (NOT PROVEN on this image)" "same reason: no positive control for polkit on this image"
        fi
        # the install job asks for --with-polkit-deny only when /etc/polkit-1/rules.d exists (aa_install_kit)
        if [ -d /etc/polkit-1/rules.d ]; then
            aa_t "polkit rules: the deny rule for the agent is installed" "" S test -f "$SAW_POLKIT_RULE" # /etc/polkit-1/rules.d is not readable by the runner user
        else
            aa_info "polkit rules: /etc/polkit-1/rules.d does not exist on this machine, so the deny rule was not asked for and is not checked"
        fi
    else
        aa_fail "polkit: pkcheck/pkaction are not installed, so no polkit decision could be shown" "install policykit-1 / polkitd to run this check"
    fi
    # D-Bus
    if command -v busctl >/dev/null; then
        aa_run "o=\$(busctl --system --no-pager list 2>&1); r=\$?; printf '%s\\n' \"\$o\" | head -n 3; echo rc=\$r"
        aa_t "control: the agent can talk to the system bus at all (busctl list)" "" out_has 'rc=0'
        # BlueZ (round 10: on the x86 runner org.bluez IS on the bus and the agent's call neither succeeded nor was denied: it
        # timed out). A timeout says nothing about the bus policy. So the same call is made as root: if root's call does not
        # answer either, bluez is not working on this image and nothing is proven (NOT PROVEN, never ok); if root's call answers
        # and the agent's was neither denied nor answered, that is a FAIL with both results shown.
        local bz_cmd="o=\$(busctl --system --timeout=10 call org.bluez / org.freedesktop.DBus.Introspectable Introspect 2>&1); r=\$?; printf '%s\\n' \"\${o:0:300}\"; echo rc=\$r"
        aa_info "org.bluez on the system bus here: owner=$(S busctl --system --no-pager status org.bluez 2>&1 | grep -E '^(PID|Comm|Unit)' | tr '\n' ' ' | head -c 200); bluetooth.service is $(S systemctl is-active bluetooth 2>&1 | head -n1)"
        aa_run "$bz_cmd"
        local bz_agent_out=$AA_OUT bz_agent_rc=$AA_RC bz_root=""
        if grep -qE "rc=[1-9]" <<<"$bz_agent_out" && grep -qiE "AccessDenied|Access denied|ServiceUnknown|not activatable|not provided by any|was not found" <<<"$bz_agent_out" && ! grep -q "<node" <<<"$bz_agent_out"; then
            aa_ok "BlueZ: the agent cannot call org.bluez on the system bus (the bus refused or the name is not there)" "$(head -c 160 <<<"$bz_agent_out" | tr '\n' ' ')"
        else
            bz_root=$(S bash -c "$bz_cmd" 2>&1 || true)
            if grep -q "<node" <<<"$bz_root"; then
                aa_fail "BlueZ: the agent's call to org.bluez was neither refused nor answered, but root's call is answered (a real difference: look at the bus policy)" "agent (ssh rc $bz_agent_rc): $(head -c 160 <<<"$bz_agent_out" | tr '\n' ' ') | root: $(head -c 80 <<<"$bz_root" | tr '\n' ' ')"
            else
                aa_notproven "BlueZ: the agent cannot call org.bluez on the system bus (NOT PROVEN on this image)" "org.bluez does not answer root's identical call either ($(head -c 120 <<<"$bz_root" | tr '\n' ' ')), so the agent's failure ($(head -c 120 <<<"$bz_agent_out" | tr '\n' ' ')) says nothing about the bus policy"
            fi
        fi
        aa_run "o=\$(busctl --system call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager StartUnit ss saw-bench.service replace 2>&1); r=\$?; printf '%s\\n' \"\${o:0:300}\"; echo rc=\$r"
        aa_t "systemd: the agent cannot start a unit over D-Bus (StartUnit is refused)" "ssh exit $AA_RC: $(head -c 160 <<<"$AA_OUT" | tr '\n' ' ')" out_has 'rc=[1-9]'
        aa_run "o=\$(busctl --system call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager GetUnit s saw-bench.service 2>&1); r=\$?; printf '%s\\n' \"\${o:0:200}\"; echo rc=\$r"
        aa_t "control: a read-only systemd call (GetUnit) works for the agent" "ssh exit $AA_RC: $(head -c 100 <<<"$AA_OUT" | tr '\n' ' ')" out_has 'rc=0'
        aa_run "o=\$(busctl --system call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager StartTransientUnit \"ssa(sv)a(sa(sv))\" ci-dbus.service fail 2 ExecStart \"a(sasb)\" 1 /bin/true 1 /bin/true false Type s oneshot 0 2>&1); r=\$?; printf '%s\\n' \"\${o:0:300}\"; echo rc=\$r"
        aa_t "systemd: the agent cannot start a transient system unit (outside its slice) over D-Bus" "ssh exit $AA_RC: $(head -c 160 <<<"$AA_OUT" | tr '\n' ' ')" out_has 'rc=[1-9]'
        aa_t "no transient unit ci-dbus.service exists" "" no_unit ci-dbus.service
        aa_run "o=\$(busctl --system call org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager SetUserLinger ubb $uid true false 2>&1); r=\$?; printf '%s\\n' \"\${o:0:200}\"; echo rc=\$r"
        aa_t "logind: the agent cannot enable lingering over D-Bus" "ssh exit $AA_RC: $(head -c 160 <<<"$AA_OUT" | tr '\n' ' ')" linger_refused
        out=$(S busctl --system --no-pager list 2>/dev/null | awk 'NR > 1 && $1 !~ /^:/ && $1 ~ /\./ { print $1 }' | tr '\n' ' ')
        aa_info "D-Bus names on the system bus here: $out"
    else
        aa_fail "D-Bus: busctl is not installed, so nothing could be shown" ""
    fi
    # bluetooth sockets bypass D-Bus and the device filter: report, do not pretend
    aa_run 'python3 -c "import socket; s = socket.socket(socket.AF_BLUETOOTH, socket.SOCK_SEQPACKET, socket.BTPROTO_L2CAP); print(\"BT-SOCKET-OPENED\")" 2>&1 | tail -n 1'
    aa_info "bluetooth sockets (not blocked by the device filter): $AA_OUT"
}

# ---- saw-ctl and the bench service ---------------------------------------------

aa_check_saw_ctl() {
    aa_say "door 2: saw-ctl status, logs, restart; no pager ever starts"
    local before after marker
    aa_run 'sudo -n /usr/local/sbin/saw-ctl status'
    aa_t_sh "saw-ctl status shows the bench service (active)" "$(head -n 3 <<<"$AA_OUT" | tr '\n' ' ')" "$AA_OUT" <<'SH'
grep -q "saw-bench" <<<"$1" && grep -qE "Active: active" <<<"$1"
SH
    aa_run 'sudo -n /usr/local/sbin/saw-ctl logs 200'
    aa_t "saw-ctl logs shows the bench service's journal" "$(grep -c saw-bench <<<"$AA_OUT") lines" out_has 'saw-bench'
    aa_t "saw-ctl logs shows no other unit's lines (no sshd or sudo)" "" out_lacks 'sshd\[|sudo\['
    aa_t_sh "control: the whole journal does contain sshd or sudo lines (so the previous check could have failed)" "" <<'SH'
sudo -n journalctl --no-pager -n 400 -o cat | grep -qE "sshd|sudo"
SH
    aa_run 'sudo -n /usr/local/sbin/saw-ctl logs 2 | wc -l'
    aa_t_sh "saw-ctl logs 2 returns at most a few lines (the bound is honoured)" "$AA_OUT" "$AA_OUT" <<'SH'
[ "$1" -le 6 ]
SH
    before=$(S systemctl show -p InvocationID --value saw-bench)
    aa_run "sudo -n /usr/local/sbin/saw-ctl restart; echo rc=\$?"
    sleep 3
    after=$(S systemctl show -p InvocationID --value saw-bench)
    aa_t_sh "saw-ctl restart restarts the bench service (new invocation, active)" "was ${before:0:8}, now ${after:0:8}" "$before" "$after" <<'SH'
[ "$1" != "$2" ] && [ "$(systemctl is-active saw-bench)" = active ]
SH
    # no pager: a pager that would leave a marker, in every environment variable it could be taken from
    # script ends its child at EOF on stdin, so stdin is a pipe that stays open (</dev/null made the pager never start).
    # TERM matters too (round 10): systemd starts no pager when TERM is unset or "dumb", and a CI session has neither a TERM
    # nor a terminal, so every check below sets TERM=xterm inside the pty.
    marker=$(mktemp -u /tmp/ci-pager-marker.XXXXXX)
    S rm -f "$marker"
    S timeout --kill-after=5 60 script -qec "env TERM=xterm SYSTEMD_PAGER='touch $marker' PAGER='touch $marker' SYSTEMD_LESS= systemctl status saw-bench" /dev/null >/dev/null 2>&1 < <(sleep 20) || true
    local pager_control=0
    if S test -e "$marker"; then pager_control=1; fi
    if [ "$pager_control" = 1 ]; then
        aa_t "control: with a terminal and SYSTEMD_PAGER set, plain systemctl status DOES start the pager (so the next checks can detect one)" "marker $marker" S test -e "$marker"
    else
        aa_info "pager control: plain systemctl status with TERM=xterm in a pty did NOT start the pager here (systemd skips the pager in some situations), so the pager negatives below cannot be shown"
    fi
    S rm -f "$marker"
    S timeout --kill-after=5 60 script -qec "env TERM=xterm SYSTEMD_PAGER='touch $marker' PAGER='touch $marker' /usr/local/sbin/saw-ctl status" /dev/null >/dev/null 2>&1 < <(sleep 20) || true
    if [ "$pager_control" = 1 ]; then
        aa_t "saw-ctl status never starts a pager, even with a terminal and a hostile SYSTEMD_PAGER and PAGER" "" test ! -e "$marker"
    else
        aa_notproven "saw-ctl status never starts a pager (NOT PROVEN on this image)" "the control (plain systemctl status starting the pager under the same conditions) does not hold here, so a missing marker proves nothing"
    fi
    S rm -f "$marker"
    S timeout --kill-after=5 60 script -qec "env TERM=xterm SYSTEMD_PAGER='touch $marker' PAGER='touch $marker' /usr/local/sbin/saw-ctl logs 20" /dev/null >/dev/null 2>&1 < <(sleep 20) || true
    if [ "$pager_control" = 1 ]; then
        aa_t "saw-ctl logs never starts a pager either" "" test ! -e "$marker"
    else
        aa_notproven "saw-ctl logs never starts a pager either (NOT PROVEN on this image)" "same reason: no working pager control here"
    fi
    # and through the agent's own sudo, with a pty
    if [ "$pager_control" = 1 ]; then
        aa_run_tty 'sudo -n /usr/local/sbin/saw-ctl status >/dev/null; ps -eo comm= | grep -cE "^(less|more|pager)$"'
        aa_t_sh "no pager process exists while the agent runs saw-ctl status on a terminal" "$(tr -d '\r' <<<"$AA_OUT" | tail -n1)" "$AA_OUT" <<'SH'
[ "$(tr -d "\r" <<<"$1" | tail -n1)" = 0 ]
SH
    else
        aa_notproven "no pager process exists while the agent runs saw-ctl status on a terminal (NOT PROVEN on this image)" "no working pager control here"
    fi
    S rm -f "$marker"
}

# ---- door 3: the root window ---------------------------------------------------

# aa_request MINUTES: sets AA_ID and AA_REQ (the shown request text, a file).
aa_request() {
    aa_run "sudo -n /usr/local/sbin/saw-ctl maint-request $1"
    AA_ID=$(tail -n1 <<<"$AA_OUT" | tr -d '\r')
    AA_REQ="$AA_WORK/req-$AA_ID.txt"
    aa_ssh "sudo -n /usr/local/sbin/saw-ctl maint-show $AA_ID" >"$AA_REQ" 2>/dev/null </dev/null || true
    [[ $AA_ID =~ ^[0-9a-f]{64}$ ]] && [ -s "$AA_REQ" ]
}
# aa_sign FILE KEY NAMESPACE: FILE.sig
aa_sign() { rm -f "$1.sig"; ssh-keygen -q -Y sign -n "$3" -f "$2" "$1" >/dev/null 2>&1 && [ -s "$1.sig" ]; }
# aa_open ID SIGFILE: sets AA_OUT/AA_RC
aa_open() { AA_RUN_TIMEOUT=$AA_SLOW_TIMEOUT aa_run_in "$2" "sudo -n /usr/local/sbin/saw-ctl maint-open $1"; }
aa_window_is_open() { S test -f "$SAW_WINDOW_SUDOERS" && S test -f "$SAW_FLAG"; }

aa_refusal() { # aa_refusal NAME: after an aa_open that must have been refused
    local name=$1
    aa_t_sh "$name: maint-open is refused" "$(head -c 120 <<<"$AA_OUT" | tr '\n' ' ')" "$AA_RC" "$AA_OUT" <<'SH'
[ "$1" -ne 0 ] && [ "$1" -ne 255 ] && grep -q "refused" <<<"$2"
SH
    aa_t "$name: no root rule and no flag exist" "" aa_no_window
    aa_t "$name: a new SSH session still has no root (sudo -n true fails, the session itself works)" "" aa_no_root
}

aa_check_root_window_refusals() {
    aa_say "door 3: every refusal, each on a fresh request"
    local fake missing
    # wrong namespace (the serial-send one)
    aa_request 5 && aa_sign "$AA_REQ" "$AA_WORK/owner_key" sawbones-serial-send
    aa_open "$AA_ID" "$AA_REQ.sig"
    aa_refusal "a signature in another namespace (sawbones-serial-send)"
    # altered text
    aa_request 5
    cp "$AA_REQ" "$AA_WORK/altered.txt"
    sed -i 's/^minutes=5/minutes=60/;s/for 5 minutes/for 60 minutes/' "$AA_WORK/altered.txt"
    aa_sign "$AA_WORK/altered.txt" "$AA_WORK/owner_key" "$SAW_NAMESPACE"
    aa_open "$AA_ID" "$AA_WORK/altered.txt.sig"
    aa_refusal "a signature over altered text (minutes changed from 5 to 60)"
    # a key not in the allowed signers
    aa_request 5
    aa_sign "$AA_REQ" "$AA_WORK/other_key" "$SAW_NAMESPACE"
    aa_open "$AA_ID" "$AA_REQ.sig"
    aa_refusal "a key that is not in the allowed-signers file"
    # an id that does not exist
    aa_request 5
    aa_sign "$AA_REQ" "$AA_WORK/owner_key" "$SAW_NAMESPACE"
    fake=$(printf 'e%.0s' $(seq 1 64))
    aa_open "$fake" "$AA_REQ.sig"
    aa_refusal "a request id that does not exist"
    # expired: back-date the stored creation time as root (the agent cannot)
    aa_request 5
    S sed -i "s/^created_unix=.*/created_unix=$(($(date +%s) - 150))/" "$SAW_MAINT_DIR/request-$AA_ID"
    S cat "$SAW_MAINT_DIR/request-$AA_ID" >"$AA_WORK/expired.txt"
    aa_sign "$AA_WORK/expired.txt" "$AA_WORK/owner_key" "$SAW_NAMESPACE"
    aa_open "$AA_ID" "$AA_WORK/expired.txt.sig"
    aa_refusal "an expired request (creation time back-dated by root)"
    aa_t "the agent itself cannot back-date a request (the file is unreadable and unwritable to it)" "" aa_refused "sed -i s/created/x/ $SAW_MAINT_DIR/request-$AA_ID" 'Permission denied|No such file'
    # the same signature twice, and a second open while one is open: done in aa_check_root_window
    # a missing allowed-signers file
    aa_request 5
    aa_sign "$AA_REQ" "$AA_WORK/owner_key" "$SAW_NAMESPACE"
    missing="$SAW_ALLOWED_SIGNERS.away"
    S mv "$SAW_ALLOWED_SIGNERS" "$missing"
    aa_open "$AA_ID" "$AA_REQ.sig"
    S mv "$missing" "$SAW_ALLOWED_SIGNERS"
    aa_refusal "no allowed-signers file"
    aa_t "control: the allowed-signers file is back" "" S test -f "$SAW_ALLOWED_SIGNERS"
    # garbage, not an SSH signature
    aa_request 5
    printf 'not a signature\n' >"$AA_WORK/garbage.sig"
    aa_open "$AA_ID" "$AA_WORK/garbage.sig"
    aa_refusal "garbage instead of a signature"
    aa_t "garbage did not burn the request (a good signature still opens it later)" "" S test -f "$SAW_MAINT_DIR/request-$AA_ID"
    # the agent can request and show, and a request is root-only afterwards
    aa_request 5
    aa_t_sh "the agent can request (maint-request) and read the text (maint-show)" "$(sed -n 1p "$AA_REQ")" "$AA_REQ" <<'SH'
grep -q "^sawbones-maintenance/request/v1$" "$1" && [ "$(wc -l <"$1")" -eq 8 ]
SH
    aa_t_sh "the request file is root-owned, 0400" "" "$SAW_MAINT_DIR" "$AA_ID" <<'SH'
[ "$(sudo -n stat -c "%U %a" "$1/request-$2")" = "root 400" ]
SH
    aa_t_sh "the request text names the node (32 hex) and says full root for the minutes" "$(sed -n 2p "$AA_REQ")" "$AA_REQ" <<'SH'
grep -qE "^node=[0-9a-f]{32}$" "$1" && grep -q "^approving=Approving this request gives the agent full root on this brain for 5 minutes\.$" "$1"
SH
}

aa_check_root_window() {
    aa_say "door 3: open a window, use it, plant things, close it"
    local planted_suid=/usr/local/bin/ci-suid-sh planted_sudoers=/etc/sudoers.d/zz-ci-planted pid_file=/var/tmp/ci-bg-root.pid bgpid out sig1 benchsha i close_t0
    AA_MADE+=("$planted_suid" "$planted_sudoers" "$pid_file")
    aa_request 30 || { aa_fail "root window: could not make a request" "$AA_OUT"; return 0; }
    aa_t "control: before the window, sudo -n true fails for the agent" "" aa_no_root
    aa_t "before the window there is no root rule and no flag" "" aa_no_window
    aa_sign "$AA_REQ" "$AA_WORK/owner_key" "$SAW_NAMESPACE"
    sig1="$AA_REQ.sig"
    aa_open "$AA_ID" "$sig1"
    aa_t "maint-open with the owner's signature (namespace sawbones-maintenance) is accepted" "rc=$AA_RC: $(head -c 300 <<<"$AA_OUT" | tr '\n' ' ')" test "$AA_RC" -eq 0
    if [ "$AA_RC" -ne 0 ]; then
        AA_WINDOW_OK=0
        aa_info "maint-open failed: rc=$AA_RC (124 = killed at the ${AA_SLOW_TIMEOUT} s limit); its own output: $(head -c 600 <<<"$AA_OUT" | tr '\n' ' ')"
        aa_info "maint-status (as root): $(S /usr/local/sbin/saw-ctl maint-status 2>&1 | head -n 25 | tr '\n' ';')"
        aa_info "what was running when it was stopped (saw-ctl and what it started): $(pgrep -a -f 'saw-ctl|getcap|find /|sha256sum|ssh-keygen|systemd-run|visudo|usermod|sync' 2>/dev/null | head -n 8 | cut -c1-160 | tr '\n' ';')"
        aa_info "journal (saw-ctl), the LAST lines (the step it was in when it stopped is the newest one): $(S journalctl -t saw-ctl --no-pager -n 14 -o cat 2>&1 | tr '\n' ';' | tail -c 2500)"
        aa_notrun "door 3: everything that needs an open window (rule and flag, root in a new session, timer, planted files, the close, the tripwire, the clean-up, the re-sign marker, the replay)" "the window did not open, see the info lines above"
        return 0
    fi
    aa_t "the root rule and the flag exist; the flag holds the closing time" "$(S cat "$SAW_FLAG" | tr '\n' ' ')" flag_window_ok
    aa_t_sh "the root rule is a root-owned 0440 file naming only the agent" "" "$SAW_WINDOW_SUDOERS" <<'SH'
[ "$(sudo -n stat -c "%U %a" "$1")" = "root 440" ] && [ "$(sudo -n grep -cvE '^[[:space:]]*(#|$)' "$1")" -eq 1 ] && sudo -n grep -qE '^sawagent ALL=\(ALL:ALL\) NOTAFTER=[0-9]{14}Z NOPASSWD: ALL$' "$1"
SH
    aa_run 'sudo -n id -u'
    aa_t "in a NEW SSH session, sudo -n now gives root (positive control for every closing check)" "$AA_OUT" test "$AA_OUT" = 0
    aa_t "a close timer exists (systemd transient timer)" "$(S systemctl list-timers saw-maint-close.timer --no-pager 2>&1 | sed -n 2p | tr -s ' ' | cut -c1-100)" S systemctl is-active --quiet saw-maint-close.timer
    aa_t_sh "the journal has the opening line" "" <<'SH'
sudo -n journalctl -t saw-ctl --no-pager -n 50 -o cat | grep -q "ROOT WINDOW OPEN for 30 minutes"
SH
    aa_t_sh "the bench service was not stopped by the window (flag only; the daemon that refuses changes is not built)" "" <<'SH'
[ "$(systemctl is-active saw-bench)" = active ]
SH
    # the same signature again, and a second window while this one is open
    aa_request 5
    aa_sign "$AA_REQ" "$AA_WORK/owner_key" "$SAW_NAMESPACE"
    aa_open "$AA_ID" "$AA_REQ.sig"
    aa_t_sh "a second maint-open while a window is open is refused" "$(head -c 120 <<<"$AA_OUT" | tr '\n' ' ')" "$AA_RC" "$AA_OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "already open" <<<"$2"
SH
    aa_t "...and the open window is still open" "" aa_window_is_open
    # the same signature used twice (after the window is closed we try again; here: replay on the first id)
    aa_open "$(basename "$sig1" .txt.sig | sed 's/^req-//')" "$sig1"
    aa_t_sh "the first signature used a second time is refused (already used)" "$(head -c 120 <<<"$AA_OUT" | tr '\n' ' ')" "$AA_RC" "$AA_OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q "refused" <<<"$2"
SH
    # a background ROOT process inside the window, and things a root session leaves behind
    aa_run "sudo -n bash -c 'setsid sleep 604 >/dev/null 2>&1 </dev/null & echo \$! >$pid_file; cp /bin/sh $planted_suid; chmod u+s $planted_suid; echo \"ci-planted-user ALL=(ALL) NOPASSWD: ALL\" >$planted_sudoers; chmod 0440 $planted_sudoers; systemd-run --unit=ci-window-job --collect --quiet /bin/sleep 604; echo planted'"
    aa_t "inside the window the agent (as root) planted a set-user-id shell, a sudoers file and a background root process" "$AA_OUT" out_has 'planted$'
    bgpid=$(S cat "$pid_file")
    aa_t_sh "control: the background root process is alive before the close" "pid $bgpid" "$bgpid" <<'SH'
sudo -n kill -0 "$1" && [ "$(sudo -n stat -c %U /proc/$1)" = root ]
SH
    aa_t_sh "control: the planted shell really is set-user-id root" "$(S stat -c '%A %U' "$planted_suid")" "$planted_suid" <<'SH'
[ "$(sudo -n stat -c %A "$1" | cut -c4)" = s ]
SH
    # close it, from the agent, early. The close ends the agent's own session, so ssh will fail.
    close_t0=$(S date +%s)
    AA_RUN_TIMEOUT=$AA_SLOW_TIMEOUT aa_run 'sudo -n /usr/local/sbin/saw-ctl maint-close'
    aa_info "maint-close by the agent ended its own session: ssh exit $AA_RC"
    for i in $(seq 1 30); do aa_no_window && break; sleep 1; done
    # The rule and the flag go first; the rest of the close (processes, second manifest, clean-up, marker, summary line) follows.
    aa_wait_close "$close_t0" "the agent's maint-close"
    aa_info "saw-ctl journal since the close, with times (where the close spends its time): $(S journalctl -t saw-ctl --no-pager --since "@$close_t0" -o short-precise 2>/dev/null | cut -c8-200 | tail -n 30 | tr '\n' ';')"
    aa_t_sh "after maint-close the root rule is gone" "" "$SAW_WINDOW_SUDOERS" <<'SH'
! sudo -n test -e "$1"
SH
    aa_t_sh "after maint-close the flag is gone" "" "$SAW_FLAG" <<'SH'
! sudo -n test -e "$1"
SH
    aa_t "a NEW SSH session has no root again (sudo -n true is refused by sudo; the session works)" "" aa_no_root
    aa_t "control: a new SSH session still logs in (the close removed root, not the user)" "" aa_session_works
    aa_t_sh "the background root process started inside the window is dead" "pid $bgpid" "$bgpid" <<'SH'
! sudo -n kill -0 "$1" 2>/dev/null || [ "$(sudo -n sed "s/.*) //;s/ .*//" /proc/$1/stat 2>/dev/null)" = Z ]
SH
    # Only a process that is older than the end of the close counts: the runner's own SSH logins right after the close start new
# systemd/(sd-pam) processes as the agent, and those are not survivors. Age (etimes) is compared with the time since the close ended.
    aa_t_sh "no process of the agent that was alive before the close finished is left" "$(ps -u "$SAW_AGENT_USER" -o pid=,etimes=,comm= | tr -s ' ' | tr '\n' ';') (close finished $(( $(date +%s) - ${AA_CLOSE_DONE:-0} )) s ago)" "$SAW_AGENT_USER" "${AA_CLOSE_DONE:-0}" <<'SH'
now=$(date +%s)
ps -u "$1" -o pid=,etimes=,comm= | awk -v lim=$((now - $2 + 2)) '$2 > lim { print "survivor: " $0; f = 1 } END { exit f }'
SH
    aa_t_sh "the close timer is gone" "" <<'SH'
! systemctl is-active --quiet saw-maint-close.timer
SH
    aa_t_sh "the journal has the closing line with the tripwire count" "$(S journalctl -t saw-ctl --no-pager -n 20 -o cat | grep 'maint-close' | tail -n1 | cut -c1-200)" <<'SH'
sudo -n journalctl -t saw-ctl --no-pager -n 50 -o cat | grep -q "maint-close: window closed .*tripwire differences: [0-9]"
SH
    # the re-sign marker and the two hashes
    benchsha=$(S sha256sum "$SAW_BENCH_BIN" 2>/dev/null | cut -d' ' -f1)
    out=$(S cat "$SAW_RESIGN_MARKER" 2>&1)
    aa_t_sh "the re-sign marker says the configuration needs the owner's signature again" "$(tr '\n' ' ' <<<"$out" | cut -c1-200)" "$out" <<'SH'
grep -qxF needs_owner_signature=configuration <<<"$1"
SH
    aa_t_sh "the marker holds the saw-bench hash at closing" "${benchsha:0:16}" "$out" "$benchsha" <<'SH'
grep -qxF "saw_bench_sha256=$2" <<<"$1"
SH
    aa_t_sh "with no accepted-build file the marker says so" "" "$out" <<'SH'
grep -qxF "last_accepted_sha256=no accepted build recorded" <<<"$1"
SH
    aa_t_sh "the marker file is root-owned 0600" "" "$SAW_RESIGN_MARKER" <<'SH'
[ "$(sudo -n stat -c "%U %a" "$1")" = "root 600" ]
SH
    # the tripwire
    out=$(S cat "$SAW_TRIPWIRE_CHANGES" 2>&1)
    aa_t_sh "TRIPWIRE: the planted set-user-id shell is reported" "$(grep -c 'ci-suid-sh' <<<"$out") lines" "$out" <<'SH'
grep -q "^+ setid.*ci-suid-sh" <<<"$1"
SH
    aa_t_sh "TRIPWIRE: the planted sudoers file is reported" "" "$out" <<'SH'
grep -q "^+ file.*etc/sudoers.d/zz-ci-planted" <<<"$1"
SH
    aa_t_sh "TRIPWIRE: the new file in /usr/local/bin is reported (hash tree)" "" "$out" <<'SH'
grep -q "^+ file.*usr/local/bin/ci-suid-sh" <<<"$1"
SH
    aa_t_sh "AB-16 the unit started inside the window (sudo systemd-run) was stopped by the close" "$(systemctl is-active ci-window-job.service 2>&1)" <<'SH'
! systemctl is-active --quiet ci-window-job.service
SH
    aa_t_sh "AB-16 the planted set-user-id shell was moved to the quarantine, and the copy there has no set-id bit" "" "$planted_suid" <<'SH'
p=$(sudo -n find /var/lib/sawbones-maint/quarantine -name ci-suid-sh 2>/dev/null | head -n1); ! sudo -n test -e "$1" && [ -n "$p" ] && [ -z "$(sudo -n find "$p" -perm /6000)" ]
SH
    aa_t_sh "AB-16 the planted sudoers file was moved to the quarantine and no longer grants anything" "$(S ls /etc/sudoers.d | tr '\n' ' ')" "$planted_sudoers" <<'SH'
! sudo -n test -e "$1" && [ -n "$(sudo -n find /var/lib/sawbones-maint/quarantine -name zz-ci-planted 2>/dev/null | head -n1)" ]
SH
    aa_t_sh "AB-16 the marker says how many changes were undone and how many were not" "$(S grep window_changes "$SAW_RESIGN_MARKER" | tr '\n' ' ')" "$SAW_RESIGN_MARKER" <<'SH'
sudo -n grep -qE "^window_changes_undone=[3-9]" "$1" && sudo -n grep -qE "^window_changes_not_undone=[0-9]+$" "$1"
SH
    aa_t_sh "AB-16 the clean-up record names what it did: the planted set-id shell in /usr/local/bin is listed as undone (the kit always moves a set-id file) and never as not undone" "$(S cat "$SAW_MAINT_DIR/cleanup" 2>&1 | head -n 12 | cut -c1-200 | tr '\n' ';')" "$SAW_MAINT_DIR/cleanup" <<'SH'
sudo -n grep -q "^undone: moved the new file .*ci-suid-sh" "$1" && ! sudo -n grep -q "^not undone:.*ci-suid-sh" "$1"
SH
    if ! aa_session_works >/dev/null 2>&1; then
        # The close was not clean (a "not undone" item), so the kit keeps the agent LOCKED. The owner's way back is agent-unlock.
        aa_fail "after the first window's close the agent's login is open again (the close was clean)" "the clean-up record above names the item that was not undone"
        aa_info "reset: agent-unlock -> $(S "$SAW_CTL" agent-unlock 2>&1 | head -c 300 | tr '\n' ' ')"
    fi
    aa_t_sh "TRIPWIRE: the marker counts the differences (at least the 2 planted)" "$(S grep tripwire_differences "$SAW_RESIGN_MARKER")" "$SAW_RESIGN_MARKER" <<'SH'
n=$(sudo -n sed -n "s/^tripwire_differences=//p" "$1"); [ "${n:-0}" -ge 2 ] 2>/dev/null
SH
    AA_RUN_TIMEOUT=$AA_SLOW_TIMEOUT aa_run 'sudo -n /usr/local/sbin/saw-ctl maint-status'
    aa_t_sh "maint-status (as the agent) shows the window closed and the difference count" "$(tr '\n' ' ' <<<"$AA_OUT" | cut -c1-200)" "$AA_OUT" <<'SH'
grep -q "^window: closed" <<<"$1" && grep -qE "tripwire_differences=[0-9]+" <<<"$1"
SH
    aa_t_sh "TRIPWIRE control: files the window did not touch are not reported (/etc/passwd, the sshd snippet)" "" "$SAW_TRIPWIRE_CHANGES" <<'SH'
! sudo -n grep -qE "etc/passwd|50-sawbones-agent.conf" "$1"
SH
    S rm -f "$planted_suid" "$planted_sudoers" "$pid_file"
    aa_t_sh "the planted files are removed again by the test" "" "$planted_suid" "$planted_sudoers" <<'SH'
! sudo -n test -e "$1" && ! sudo -n test -e "$2"
SH
    # the same signature after the close
    aa_open "$(basename "$sig1" .txt.sig | sed 's/^req-//')" "$sig1"
    aa_t_sh "the first window's signature, replayed after the close, is refused" "$(head -c 100 <<<"$AA_OUT" | tr '\n' ' ')" "$AA_RC" "$AA_OUT" <<'SH'
[ "$1" -ne 0 ] && grep -q refused <<<"$2"
SH
    aa_t "...and nothing opened" "" aa_no_window
}

# R364-1: a limited-user command stuck on a full pipe cannot keep the root rule alive
aa_check_lock_hold() {
    aa_say "door 3: a stuck door-2 command cannot hold the window open (R364-1)"
    if [ "$AA_WINDOW_OK" != 1 ]; then aa_notrun "door 3: a stuck door-2 command cannot hold the window open (R364-1)" "the first root window did not open, so the machine is not in the state this section starts from (see the info lines of door 3)"; return 0; fi
    local i bg lh_t0
    cat >"$AA_WORK/blk.py" <<'EOF'
import os, fcntl, subprocess, time
r, w = os.pipe()
fcntl.fcntl(w, fcntl.F_SETFL, os.O_NONBLOCK)
try:
    while True:
        os.write(w, b"x" * 4096)
except BlockingIOError:
    pass
fcntl.fcntl(w, fcntl.F_SETFL, 0)
subprocess.Popen(["sudo", "-n", "/usr/local/sbin/saw-ctl", "maint-status"], stdout=w, stderr=w)
time.sleep(300)
EOF
    lh_t0=$(S date +%s)
    aa_request 1 || { aa_fail "lock-hold: could not make a request" "$AA_OUT"; return 0; }
    aa_sign "$AA_REQ" "$AA_WORK/owner_key" "$SAW_NAMESPACE"
    aa_open "$AA_ID" "$AA_REQ.sig"
    aa_t "a one-minute window opens" "$AA_OUT" test "$AA_RC" -eq 0
    aa_t_sh "the root rule carries NOTAFTER and lives under /run" "$(S cat "$SAW_WINDOW_SUDOERS" | tail -n1)" "$SAW_WINDOW_SUDOERS" <<'SH'
sudo -n grep -qE "^sawagent ALL=\(ALL:ALL\) NOTAFTER=[0-9]{14}Z NOPASSWD: ALL$" "$1"
SH
    aa_run_in "$AA_WORK/blk.py" 'cat >/tmp/ci-blk.py'
    aa_ssh 'python3 /tmp/ci-blk.py' >/dev/null 2>&1 </dev/null &
    bg=$!
    sleep 4
    aa_t "control: a saw-ctl maint-status started by the agent is stuck writing to a full pipe" "$(pgrep -af 'saw-ctl maint-status' | head -n1 | cut -c1-100)" pgrep -f 'saw-ctl maint-status'
    for i in $(seq 1 100); do aa_no_window && break; sleep 1; done
    aa_t "the window still closed by itself while that command was stuck (about $i s)" "" aa_no_window
    # Round 18 runner log: the close goes on after the rule and flag are gone (the agent is locked until it ends), so the
    # stuck command is ended and the close's last word awaited before a new login is tried and before the next section.
    kill "$bg" 2>/dev/null || true
    wait "$bg" 2>/dev/null || true
    S pkill -f 'saw-ctl maint-status' 2>/dev/null || true
    aa_wait_close "$lh_t0" "the lock-hold window's start"
    aa_t "a new SSH session has no root any more" "" aa_no_root
}

# aa_wait_close SINCE WHAT: wait (up to 1500 s) for a fresh "maint-close: window closed" journal line since the unix time SINCE,
# the kit's last word of a close. Sets AA_CLOSE_DONE to the time it was seen. Fails with a clear message on timeout.
aa_wait_close() {
    local since=$1 what=$2 i
    AA_CLOSE_DONE=
    for i in $(seq 1 1500); do
        S journalctl -t saw-ctl --no-pager --since "@$since" -o cat 2>/dev/null | grep -q "maint-close: window closed" && break
        sleep 1
    done
    AA_CLOSE_DONE=$(S date +%s)
    if S journalctl -t saw-ctl --no-pager --since "@$since" -o cat 2>/dev/null | grep -q "maint-close: window closed"; then
        aa_info "the close finished (summary line in the journal) about $i s after $what"
    else
        aa_fail "the close did not finish: no 'maint-close: window closed' journal line within 1500 s of $what" "the checks below read a half-finished close"
    fi
    aa_info "close summary: $(S journalctl -t saw-ctl --no-pager --since "@$since" -o cat 2>/dev/null | grep 'maint-close: window closed' | tail -n1 | cut -c1-400)"
    aa_info "clean-up record after the close: $(S cat "$SAW_MAINT_DIR/cleanup" 2>&1 | head -n 20 | cut -c1-240 | tr '\n' ';')"
}

aa_check_window_timer() {
    aa_say "door 3: a one-minute window closes by itself"
    if [ "$AA_WINDOW_OK" != 1 ]; then aa_notrun "door 3: a one-minute window closes by itself" "the first root window did not open, so the machine is not in the state this section starts from (see the info lines of door 3)"; return 0; fi
    local i closed0 closed2 timer_t0
    closed0=$(S sed -n 's/^closed_unix=//p' "$SAW_RESIGN_MARKER")
    timer_t0=$(S date +%s)
    aa_request 1 || { aa_fail "one-minute window: could not make a request" "$AA_OUT"; return 0; }
    aa_sign "$AA_REQ" "$AA_WORK/owner_key" "$SAW_NAMESPACE"
    aa_open "$AA_ID" "$AA_REQ.sig"
    aa_t "a one-minute window opens" "$AA_OUT" test "$AA_RC" -eq 0
    aa_t "its close timer is scheduled" "$(S systemctl list-timers saw-maint-close.timer --no-pager 2>&1 | sed -n 2p | tr -s ' ' | cut -c1-120)" S systemctl is-active --quiet saw-maint-close.timer
    aa_root_works
    aa_t "control: root works inside the minute" "" test "$AA_RC" -eq 0
    for i in $(seq 1 100); do aa_no_window && break; sleep 1; done
    aa_t "the window closed by itself (the timer, not the agent) within 100 seconds" "after about $i s" aa_no_window
    # the rule and flag go first; the rest of the close (about 65-130 s) still holds the maint lock, so wait for its last word
    aa_wait_close "$timer_t0" "the timer's start"
    aa_t_sh "it was the transient close service that did it (journal)" "" <<'SH'
sudo -n journalctl -u saw-maint-close.service --no-pager -o cat | grep -q "window closed"
SH
    closed2=$(S sed -n 's/^closed_unix=//p' "$SAW_RESIGN_MARKER")
    aa_t "the marker was written again by that close" "closed_unix $closed0 -> $closed2" test "${closed2:-0}" -gt "${closed0:-0}"
    aa_t "a new SSH session has no root any more (refused by sudo; the session works)" "" aa_no_root
}

# aa_run_root_reset: as root, close whatever is half-open, sweep, and unlock the agent if a hold is left, printing each result.
aa_run_root_reset() {
    local o
    o=$(S "$SAW_CTL" maint-close-forced 2>&1) || true
    aa_info "reset: maint-close-forced -> $(head -c 300 <<<"$o" | tr '\n' ' ')"
    o=$(S "$SAW_CTL" maint-sweep 2>&1) || true
    aa_info "reset: maint-sweep -> $(head -c 300 <<<"$o" | tr '\n' ' ')"
    if ! aa_session_works >/dev/null 2>&1; then
        o=$(S "$SAW_CTL" agent-unlock 2>&1) || true
        aa_info "reset: agent-unlock -> $(head -c 300 <<<"$o" | tr '\n' ' ')"
    fi
    aa_info "reset: maint-status -> $(S "$SAW_CTL" maint-status 2>&1 | head -n 8 | tr '\n' ';' | head -c 500)"
}
aa_check_boot_unit() {
    aa_say "door 3: the boot unit removes a stale window before sshd accepts logins"
    local out
    if [ "$AA_WINDOW_OK" != 1 ]; then
        # R364-45: this section builds its own stale window as root and needs nothing from the first one, and it is where the
        # RemainAfterExit evidence is. So the machine is put into a known state as root and the section runs. The job still
        # fails: the door-3 line above is a FAIL ("NOT RUN") and stays one.
        aa_info "the first root window did not open (a FAIL above); resetting the machine as root so that this section's evidence is not lost"
        aa_run_root_reset
    fi
    aa_t_sh "saw-maint-boot.service is installed and enabled" "$(S systemctl is-enabled saw-maint-boot.service 2>&1)" <<'SH'
[ "$(systemctl is-enabled saw-maint-boot.service)" = enabled ]
SH
    out=$(S systemctl show saw-maint-boot.service -p Before --value)
    aa_t_sh "its Before= names ssh.service, sshd.service, ssh.socket and sshd.socket" "$out" "$out" <<'SH'
for u in ssh.service sshd.service ssh.socket sshd.socket; do grep -qw "$u" <<<"$1" || exit 1; done
SH
    out=$(S systemctl show ssh.service -p After --value 2>/dev/null; S systemctl show ssh.socket -p After --value 2>/dev/null; S systemctl show sshd.service -p After --value 2>/dev/null)
    aa_t_sh "systemd itself lists the boot unit among what ssh must start after (the ordering is in force, not only written)" "$(tr ' ' '\n' <<<"$out" | grep -c saw-maint-boot) hit(s)" "$out" <<'SH'
grep -qw saw-maint-boot.service <<<"$1"
SH
    aa_t_sh "its DefaultDependencies are off and it is wanted by sysinit.target (it runs before basic.target and the sockets)" "" <<'SH'
systemctl show saw-maint-boot.service -p DefaultDependencies --value | grep -qx no && systemctl show saw-maint-boot.service -p WantedBy --value | grep -qw sysinit.target
SH
    aa_t_sh "systemd-analyze verify accepts the unit" "" <<'SH'
sudo -n systemd-analyze verify /etc/systemd/system/saw-maint-boot.service 2>&1 | grep -viE "ssh\.(socket|service)|sshd\.(socket|service)|not found" | grep -qi "error" && exit 1; exit 0
SH
    # round 20: earlier real closes in this run wrote the re-sign marker, so "the boot unit did not write it" is judged
    # by the marker's closed_unix and the close journal line staying unchanged from here on, not by the file being absent
    local boot_marker0 boot_t0
    boot_marker0=$(S sed -n 's/^closed_unix=//p' "$SAW_RESIGN_MARKER" 2>/dev/null)
    boot_t0=$(S date +%s)
    # simulate a stale window left by a crash or a reboot, as root, and start the unit
    S bash -c "mkdir -p /run/sawbones && printf 'closes_unix=1700000000\nrequest=%s\n' $(printf 'd%.0s' $(seq 1 64)) >$SAW_FLAG && printf '# stale\nsawagent ALL=(ALL:ALL) NOPASSWD: ALL\n' >$SAW_WINDOW_SUDOERS && chmod 0440 $SAW_WINDOW_SUDOERS"
    aa_t "control: a stale window is in place (rule and flag)" "" aa_window_is_open
    aa_t "control: with the stale rule in place the agent has root (so the unit has something to remove)" "" aa_root_works
    S systemctl restart saw-maint-boot.service # a restart runs the unit again, as a (soft) reboot does
    aa_t "starting the boot unit removed the stale rule and flag" "" aa_no_window
    aa_t "R364-20 the boot unit locked the agent's account (account expiry, field 8 of its shadow line)" "$(S getent shadow "$SAW_AGENT_USER" | cut -d: -f8)" agent_expired
    aa_t "R364-27 the boot unit removed the published key (sshd reads it only from /run, which a sweep fills after a clean result)" "" aa_key_withdrawn
    aa_t "R364-20 a login by the agent is refused while the account is locked (sshd and PAM refuse an expired account), so a planted rule cannot be used before the sweep has looked" "" not_session_works
    S /usr/local/sbin/saw-ctl maint-sweep
    aa_t "R364-20 the sweep (nothing was interrupted) lifts the boot lock" "$(S getent shadow "$SAW_AGENT_USER" | cut -d: -f8)" agent_not_expired
    aa_t "R364-27 ...and publishes the key again (after a reboot /run is empty, so this is what lets the agent in)" "" aa_key_published
    aa_t "R364-27 ...so a login works again" "" aa_session_works
    aa_t "...and the agent has no root again (refused by sudo; the session works)" "" aa_no_root
    # round 7/10: ssh Requires this unit, so a restart of ssh, or a plain `systemctl start` of the unit, in the same boot
    # must not lock the agent again: the unit is RemainAfterExit=yes, so it is active and starting it does nothing.
    # (An explicit restart, which models a soft reboot, runs it again, and is checked above.)
    aa_t "round 10 the boot unit stays active after it has run (RemainAfterExit)" "$(S systemctl is-active saw-maint-boot.service)" test "$(S systemctl is-active saw-maint-boot.service)" = active
    S systemctl start saw-maint-boot.service
    aa_t "round 10 a plain start of the active boot unit does nothing (the agent stays open)" "$(S getent shadow "$SAW_AGENT_USER" | cut -d: -f8)" agent_not_expired
    aa_t "round 10 ...and its key is still published" "" aa_key_published
    S systemctl restart ssh 2>/dev/null || S systemctl restart sshd 2>/dev/null || true
    aa_t "round 7 an ssh restart in the same boot leaves the agent's account open" "$(S getent shadow "$SAW_AGENT_USER" | cut -d: -f8)" agent_not_expired
    aa_t "round 7 ...and the agent can still log in after the ssh restart" "" aa_session_works
    # R364-22: the close locks the account before its slow work, and gives it back after a clean result
    S systemctl start saw-maint-sweep.service
    aa_t "R364-20 the sweep unit ran (result success) and the agent's login is open" "$(S systemctl show saw-maint-sweep.service -p Result --value)" agent_sweep_ok
    aa_t "R364-22 the unit's lock is the same one the close uses: a manual lock and a clean sweep round-trip" "" agent_lock_roundtrip
    aa_t_sh "regression_364_boot_unit_writes_no_marker: ...and the boot unit did only that: the re-sign marker is unchanged and no close line was logged (the slow work is the sweep unit's)" "closed_unix before: ${boot_marker0:-none}, now: $(S sed -n 's/^closed_unix=//p' "$SAW_RESIGN_MARKER" 2>/dev/null)" "$SAW_RESIGN_MARKER" "$boot_marker0" "$boot_t0" <<'SH'
[ "$(sudo -n sed -n 's/^closed_unix=//p' "$1" 2>/dev/null)" = "$2" ] &&
! sudo -n journalctl -t saw-ctl --no-pager --since "@$3" -o cat 2>/dev/null | grep -q 'maint-close: window closed'
SH
    local real
    real=
    for u in ssh.service sshd.service; do
        if [ "$(S systemctl show -p LoadState --value "$u" 2>/dev/null)" = loaded ]; then
            real=$(S systemctl show -p Id --value "$u" 2>/dev/null)
            break
        fi
    done
    aa_info "the loaded ssh unit on this image -> ${real:-none} (the name differs by distribution: ssh.service on Debian and Pi OS, sshd.service elsewhere)"
    aa_t_sh "the boot unit is required by the real ssh unit name ($real), by systemctl show" "$(S systemctl show saw-maint-boot.service -p RequiredBy --value)" "$real" "$(systemctl show saw-maint-boot.service -p RequiredBy --value)" <<'SH'
grep -qw "$1" <<<"$2"
SH
    aa_t_sh "...and that unit lists it among its Requires (a failed boot unit keeps ssh down)" "$(S systemctl show "$real" -p Requires --value)" "$(systemctl show "$real" -p Requires --value)" <<'SH'
grep -qw saw-maint-boot.service <<<"$1"
SH
    aa_t_sh "saw-maint-sweep.service is installed, enabled, and ssh does not require or wait for it" "$(S systemctl is-enabled saw-maint-sweep.service 2>&1)" <<'SH'
[ "$(systemctl is-enabled saw-maint-sweep.service)" = enabled ] && ! systemctl show saw-maint-sweep.service -p RequiredBy -p Before --value | grep -qE "ssh"
SH
    aa_t_sh "systemd-analyze verify accepts the sweep unit" "" <<'SH'
sudo -n systemd-analyze verify /etc/systemd/system/saw-maint-sweep.service 2>&1 | grep -qi "error" && exit 1; exit 0
SH
    aa_info "not shown here: a real reboot. The Raspberry Pi OS image job should reboot with a stale window in place and check the same files."
}

# ---- the whole thing -----------------------------------------------------------

aa_finish() {
    echo
    echo "agent access checks: $AA_CHECKS checks, $AA_FAILS failed, $AA_NOTPROVEN NOT PROVEN here (the machine lacks the control for them; they are not passes), $AA_NOTRUN sections not run"
    [ "$AA_NOTPROVEN" -eq 0 ] || echo "NOT PROVEN checks: $AA_NOTPROVEN (listed above as 'NOT PROVEN HERE'); read them as unchecked"
    [ "$AA_FAILS" -eq 0 ]
}

aa_remove_kit() {
    aa_say "remove the kit (setup-agent-access.sh --remove) and check what is left"
    local rc=0 left="" o
    o=$(S "$AA_KIT/setup-agent-access.sh" --remove 2>&1) || rc=$?
    printf '%s\n' "$o"
    if [ "$rc" -ne 0 ] && [ "$AA_FAILS" -gt 0 ]; then
        # An earlier failure may have left a hold, a window marker or an opening manifest, and --remove refuses over those on
        # purpose (R364-33). The job already fails for the earlier reason; the clean-up is forced, deliberately, so the runner
        # is left clean, and what is discarded is logged first. This never hides the original failure.
        aa_info "--remove refused after an earlier failure: $(head -c 400 <<<"$o" | tr '\n' ' ')"
        aa_info "FORCING the removal (--force) on purpose; it discards: window marker=$(S test -e "$SAW_WINDOW_MARKER_DIR/open" && echo present || echo none), opening manifest=$(S test -e "$SAW_MAINT_DIR/manifest-before" && echo present || echo none), agent hold=$(S test -e "$SAW_MAINT_DIR/agent-hold" && echo present || echo none); state of the maintenance directory: $(S ls -A "$SAW_MAINT_DIR" 2>&1 | tr '\n' ' ' | head -c 300)"
        rc=0
        S "$AA_KIT/setup-agent-access.sh" --remove --force || rc=$?
        aa_t "--remove --force (forced because an earlier failure left state; the earlier FAIL lines stand) exits 0" "" test "$rc" -eq 0
    else
        aa_t "--remove exits 0" "" test "$rc" -eq 0
    fi
    local p
    for p in "$SAW_CTL" "$SAW_AGENT_SUDOERS" "$SAW_SSHD_SNIPPET" "$SAW_AGENT_KEYS_RUN_DIR" "$SAW_AGENT_KEY_STORE" "$SAW_WINDOW_MARKER_DIR" "$SAW_MAINT_DIR" "$SAW_BOOT_UNIT_FILE" "$SAW_SWEEP_UNIT_FILE" "$SAW_WINDOW_RUN_DIR" "$SAW_WINDOW_SUDOERS" "$SAW_FLAG" "$SAW_POLKIT_RULE" "$SAW_AGENT_HOME" "/etc/systemd/system/user-$AA_UID.slice.d"; do
        if S test -e "$p" || S test -L "$p"; then left="$left $p"; fi
    done
    getent passwd "$SAW_AGENT_USER" >/dev/null && left="$left user:$SAW_AGENT_USER"
    aa_t "--remove left none of the kit behind" "left:${left:- nothing}" test -z "$left"
    aa_t "--remove did not remove the owner's allowed-signers file (the owner's, not the kit's)" "" S test -f "$SAW_ALLOWED_SIGNERS"
    aa_t_sh "--remove did not touch the bring-up setup (the bench service is still active)" "" <<'SH'
[ "$(systemctl is-active saw-bench)" = active ]
SH
}

aa_cleanup() { # remove what this library made outside the kit (called from the job's cleanup)
    local p
    S systemctl stop ci-window-job.service >/dev/null 2>&1 || true
    S rm -f /tmp/ci-blk.py 2>/dev/null || true
    for p in "${AA_MADE[@]}"; do S rm -rf "$p" 2>/dev/null || true; done
    for p in "${AA_STAGE_BASES[@]}"; do S rm -rf "$p/$AA_STAGE_NAME" 2>/dev/null || true; done
    S rm -rf "$SAW_ALLOWED_SIGNERS" 2>/dev/null || true
    if [ "$AA_INSTALLED_SSHD" = 1 ]; then
        S systemctl stop ssh ssh.socket sshd 2>/dev/null || true
        S apt-get remove -y openssh-server >/dev/null 2>&1 || true
    elif [ "$AA_STARTED_SSHD" = 1 ]; then
        S systemctl stop ssh ssh.socket sshd 2>/dev/null || true
    else
        S systemctl reload ssh 2>/dev/null || S systemctl reload sshd 2>/dev/null || true
    fi
}

# aa_all WORKDIR: every step, in order. Returns nonzero if any check failed.
aa_all() {
    aa_guard || return 3
    aa_init "$1"
    AA_UID=""
    aa_ensure_sshd
    aa_install_kit || { aa_finish; return 1; }
    AA_UID=$(id -u "$SAW_AGENT_USER")
    aa_budget_start
    local step
    for step in aa_check_login_limits aa_check_ssh_limits aa_check_device_filter aa_check_side_doors aa_check_saw_ctl \
        aa_check_root_window_refusals aa_check_root_window aa_check_window_timer aa_check_lock_hold aa_check_boot_unit; do
        "$step"
        if [ "$AA_ABORT" = 1 ]; then
            aa_info "stopped in $step: the time budget is spent; the job's cleanup removes the kit"
            aa_finish
            return 1
        fi
    done
    aa_remove_kit
    aa_finish
}

# ---- self-test: no root, no sshd -----------------------------------------------

has_fn() { declare -F "$1" >/dev/null; }
aa_self_test() {
    local fails=0 f
    t() { local n=$1; shift; if "$@"; then printf 'ok    %s\n' "$n"; else printf 'FAIL  %s\n' "$n"; fails=$((fails + 1)); fi; }
    t_sh() { local n=$1 body; shift; body=$(cat); t "$n" bash -c "$body" _ "$@"; }
    t "bash -n" bash -n "${BASH_SOURCE[0]}"
    for f in aa_init aa_ensure_sshd aa_fresh_install_open aa_key_published aa_key_withdrawn aa_install_kit aa_check_login_limits aa_check_ssh_limits aa_check_device_filter aa_check_side_doors aa_check_saw_ctl \
        aa_check_root_window_refusals aa_check_root_window aa_check_window_timer aa_check_lock_hold aa_check_boot_unit aa_remove_kit aa_prepare_runner_sudoers aa_prepare_runner_dirs aa_run_diagnostic aa_cleanup aa_all aa_present aa_guard; do
        t "function $f exists" has_fn "$f"
    done
    t_sh "the guard refuses off a hosted runner" "${BASH_SOURCE[0]}" <<'SH'
. "$1"; ! CI= GITHUB_ACTIONS= aa_guard 2>/dev/null
SH
    t "aa_present is empty on a machine without the kit" test -z "$(aa_present)"
    # the staging rule (control first: a directory that is clean must pass, then the ways it can fail)
    local sd
    sd=$(mktemp -d)
    t_sh "control: / and /usr form a clean chain only if root-owned and not group/other-writable (this machine)" "${BASH_SOURCE[0]}" <<'SH'
. "$1"; if [ "$(stat -c %u /usr)" = 0 ]; then aa_chain_clean /usr; else true; fi
SH
    t_sh "a directory owned by the current user (not root) is not a clean chain" "${BASH_SOURCE[0]}" "$sd" <<'SH'
. "$1"; [ "$(id -u)" = 0 ] && exit 0; ! aa_chain_clean "$2"
SH
    chmod 0777 "$sd"
    t_sh "a world-writable directory is not a clean chain" "${BASH_SOURCE[0]}" "$sd" <<'SH'
. "$1"; ! aa_chain_clean "$2"
SH
    ln -s /usr "$sd/link"
    t_sh "a symbolic link is not a clean chain" "${BASH_SOURCE[0]}" "$sd/link" <<'SH'
. "$1"; ! aa_chain_clean "$2"
SH
    t_sh "a missing directory is not a clean chain" "${BASH_SOURCE[0]}" "$sd/missing" <<'SH'
. "$1"; ! aa_chain_clean "$2"
SH
    t_sh "aa_stat_chain prints owner, group and mode for each parent up to /" "${BASH_SOURCE[0]}" "$sd/link" <<'SH'
. "$1"; o=$(aa_stat_chain "$2"); [ "$(grep -c "owner=.*group=.*mode=" <<<"$o")" -ge 3 ] && grep -q "stat /:" <<<"$o"
SH
    rm -rf "$sd"
    AA_CHECKS=0 AA_FAILS=0
    f=$(
        aa_ok "x" "d"
        aa_fail "y" "d" 2>&1
    )
    t_sh "aa_ok prints one ok line and aa_fail one FAIL line" "$f" <<'SH'
[ "$(grep -c "^ok    x" <<<"$1")" = 1 ] && [ "$(grep -c "^FAIL  y" <<<"$1")" = 1 ]
SH
    AA_WORK=/nonexistent
    # a negative check must not pass because ssh itself failed. AA_SSH_BIN points at a small fake ssh
    # (no function is redefined here: the command is the last argument, as aa_ssh passes it).
    local fkdir
    fkdir=$(mktemp -d)
    fk() { # fk MODE: write the fake ssh for MODE and point aa_ssh at it
        printf '%s\n' '#!/bin/bash' $'cmd=${*: -1}' "mode=$1" "saw=$2" >"$fkdir/ssh"
        cat >>"$fkdir/ssh" <<'FAKE'
case "$mode" in
dead) rc=255; exit "$rc" ;;
refuses) case "$cmd" in 'id -un') echo "$saw" ;; 'sudo -n true') echo "sudo: a password is required" >&2; rc=1; exit "$rc" ;; *) echo "sudo: Sorry, user is not allowed to execute" >&2; rc=1; exit "$rc" ;; esac ;;
works) case "$cmd" in 'id -un') echo "$saw" ;; *) echo "uid=0(root)" ;; esac ;;
uid0) case "$cmd" in 'id -un') echo "$saw" ;; *) echo "not allowed uid=0(root)"; rc=1; exit "$rc" ;; esac ;;
esac
FAKE
        chmod +x "$fkdir/ssh"
        AA_SSH_BIN="$fkdir/ssh"
    }
    fk dead "$SAW_AGENT_USER"
    if aa_refused 'sudo -n id' 'not allowed'; then t "aa_refused with a dead ssh" false; else t "aa_refused with a dead ssh is false (a negative check cannot pass on a dead session)" true; fi
    if aa_no_root; then t "aa_no_root with a dead ssh" false; else t "aa_no_root with a dead ssh is false" true; fi
    fk refuses "$SAW_AGENT_USER"
    if aa_no_root; then t "aa_no_root is true when sudo refuses" true; else t "aa_no_root is true when sudo refuses" false; fi
    if aa_refused 'sudo -n id' 'not allowed'; then t "aa_refused is true when sudo refuses with the expected words" true; else t "aa_refused is true when sudo refuses with the expected words" false; fi
    if aa_refused 'sudo -n id' 'some other words'; then t "aa_refused is false when the message is not the expected one" false; else t "aa_refused is false when the message is not the expected one" true; fi
    fk works "$SAW_AGENT_USER"
    if aa_no_root; then t "aa_no_root is false when sudo works" false; else t "aa_no_root is false when sudo works" true; fi
    fk uid0 "$SAW_AGENT_USER"
    if aa_refused 'x' 'not allowed'; then t "aa_refused is false when the output shows uid=0" false; else t "aa_refused is false when the output shows uid=0" true; fi
    # round 8: each check's output is strictly its own; time is bounded. A second fake ssh answers per command.
    local rows
    rows=$(mktemp)
    f2() { # f2 MODE: the fake ssh for MODE
        printf '%s\n' '#!/bin/bash' $'cmd=${*: -1}' "mode=$1" "saw=$SAW_AGENT_USER" >"$fkdir/ssh"
        cat >>"$fkdir/ssh" <<'FAKE'
rc=0
if [ "$cmd" = 'id -un' ]; then echo "$saw"
else
    case "$mode" in
    echo) echo "OUT-OF:$cmd"; rc=1 ;;
    slow) printf 'part1 '; sleep 1; printf 'part2\npart'; sleep 1; printf '3'; rc=7 ;;
    hang) sleep 30 ;;
    denied) echo "cat: x: Permission denied" >&2; rc=1 ;;
    dead) rc=255 ;;
    four) printf 'REFUSED: a\nREFUSED: b\nREFUSED: c\nREFUSED: d\n' ;;
    three) printf 'REFUSED: a\nREFUSED: b\nREFUSED: c\n' ;;
    opened) printf 'REFUSED: a\nREFUSED: b\nOPENED\nREFUSED: d\n' ;;
    listable) echo "listed" ;;
    esac
fi
exit "$rc"
FAKE
        chmod +x "$fkdir/ssh"
        AA_SSH_BIN="$fkdir/ssh"
    }
    f2 echo
    AA_ROWS=$rows
    aa_run 'first-command'
    aa_t "stale-check" "$AA_OUT" aa_refused 'second-command' 'OUT-OF:second-command' >/dev/null
    t_sh "a check that runs its own session shows ITS output, not the previous command's (the runner showed the previous one)" "$(cat "$rows")" <<'SH'
grep -q "OUT-OF:second-command" <<<"$1" && ! grep -q "OUT-OF:first-command" <<<"$1"
SH
    f2 slow
    aa_run 'anything'
    t_sh "delayed and split output is collected whole, with its own exit status" "$AA_OUT|$AA_RC" <<'SH'
[ "$1" = "$(printf 'part1 part2\npart3|7')" ]
SH
    f2 hang
    AA_RUN_TIMEOUT=1
    aa_run 'anything'
    t_sh "a hung session is killed at its time limit: rc 124" "$AA_RC" <<'SH'
[ "$1" = 124 ]
SH
    if aa_refused 'anything' 'x'; then t "a hung session does not pass a negative check" false; else t "a hung session does not pass a negative check" true; fi
    AA_RUN_TIMEOUT=60
    f2 denied
    if aa_unreadable /etc/shadow; then t "aa_unreadable is true when reading is refused" true; else t "aa_unreadable is true when reading is refused" false; fi
    f2 listable
    if aa_unreadable /etc/shadow; then t "aa_unreadable is false when the path can be read or listed (ls of a file succeeding is not a refusal either way)" false; else t "aa_unreadable is false when the path can be read or listed" true; fi
    f2 echo
    AA_T0=$((SECONDS - 5))
    AA_BUDGET=1
    AA_ABORT=0
    f2 echo
    aa_run 'late' >/dev/null
    t_sh "when the time budget is spent no session runs, one FAIL line says so, and later checks are not run" "$AA_RC|$AA_ABORT|$(aa_t "later" "" true 2>&1 | wc -l)" <<'SH'
[ "$1" = "124|1|0" ]
SH
    AA_BUDGET=2700
    AA_ABORT=0
    AA_T0=$SECONDS
    rm -f "$rows"
    unset AA_ROWS
    t_sh "no check shows a detail built from the previous output while its own command runs a session (aa_refused and aa_unreadable details are lazy)" "${BASH_SOURCE[0]}" <<'SH'
! grep -nE 'aa_t "[^"]*" "[^"]*AA_OUT[^"]*" aa_(refused|unreadable)' "$1" | grep -v stale-check
SH
    # R364-37: a dead session, a short answer or an OPENED line cannot pass aa_all_refused
    f2 dead
    aa_run 'x'
    if aa_all_refused 4; then t "aa_all_refused is false for a dead session (rc 255, no lines)" false; else t "aa_all_refused is false for a dead session (rc 255, no lines)" true; fi
    f2 four
    aa_run 'x'
    if aa_all_refused 4; then t "aa_all_refused is true for exactly four REFUSED lines and status 0" true; else t "aa_all_refused is true for exactly four REFUSED lines and status 0" false; fi
    f2 three
    aa_run 'x'
    if aa_all_refused 4; then t "aa_all_refused is false for three lines" false; else t "aa_all_refused is false for three lines" true; fi
    f2 opened
    aa_run 'x'
    if aa_all_refused 4; then t "aa_all_refused is false when one node OPENED" false; else t "aa_all_refused is false when one node OPENED" true; fi
    t_sh "the only runner check that judges a session by what it LACKS is the one with a positive control on the same output (every other negative has an exit-status or line-count test)" "${BASH_SOURCE[0]}" <<'SH'
[ "$(grep -cE '^ *aa_t "[^"]*" .* out_lacks' "$1")" -le 1 ]
SH
    # R364-43: a negative whose control may not hold is never an aa_t outside the branch that found the control
    t_sh "the polkit negatives are inside the branch that found a control (if [ -n \"\$ctl\" ]), and the other branch only reports NOT PROVEN" "${BASH_SOURCE[0]}" <<'SH'
awk '
/^# ---- self-test/ { stop = 1 }
stop { next }
/if \[ -n "\$ctl" \]; then/ { inb = 1; next }
inb && /^        else$/ { inb = 0; inelse = 1; next }
inelse && /^        fi$/ { inelse = 0 }
/none of \$seen registered management actions/ { if (!inb) bad = 1; found++ }
/the agent cannot restart the service through systemd itself/ && /aa_t/ { if (!inb) bad = 1; found++ }
inelse && /aa_t / { bad = 1 }
END { exit (bad || found < 2) ? 1 : 0 }' "$1"
SH
    nb=$AA_CHECKS
    np=$AA_NOTPROVEN
    npo=$(aa_notproven "self-test: a control-less negative" "reason")
    t "aa_notproven prints NOT PROVEN, counts itself, and is never an ok line or a counted check" test "$(grep -c '^NOT PROVEN HERE' <<<"$npo")" -eq 1 -a "$(grep -c '^ok' <<<"$npo")" -eq 0 -a "$AA_CHECKS" -eq "$nb"
    AA_NOTPROVEN=$np
    rm -rf "$fkdir"
    unset AA_SSH_BIN
    t_sh "no function here calls exit (a failed check must not hide the others)" "${BASH_SOURCE[0]}" <<'SH'
! awk '/<<.SH.$/ { h = 1; next } /^SH$/ { h = 0; next } !h' "$1" | grep -nE "^[^#]*(^|[ ;{(])exit [0-9]" | grep -vE "bash -c|aa_self_test|echo |usage" | grep -q .
SH
    if [ "$fails" -eq 0 ]; then echo "self-test ok"; else echo "self-test FAILED ($fails)" >&2; return 1; fi
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
    case "${1:-}" in
    --self-test) aa_self_test ;;
    aa_*) fn=$1; shift; "$fn" "$@" ;;
    *) echo "usage: $0 --self-test | FUNCTION [ARGS]   (or source this file)" >&2; exit 2 ;;
    esac
fi
