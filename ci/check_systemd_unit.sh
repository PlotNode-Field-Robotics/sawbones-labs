#!/usr/bin/env bash
# check_systemd_unit.sh: `systemd-analyze verify` on a unit file, allowing
# only the complaint that its ExecStart binary is missing. The bench host's
# saw-bench.service is a template until the binary is installed on the brain,
# so that one line is expected; any other line (an unknown key, a bad value,
# a typo in a section name) fails.
#
# Usage: ci/check_systemd_unit.sh UNIT_FILE
#        ci/check_systemd_unit.sh --self-test   (proves the filter both ways)

set -euo pipefail

# The one allowed complaint, for any binary under /usr/local/bin.
ALLOWED='^[^ ]+\.service: Command /usr/local/bin/[A-Za-z0-9_.-]+ is not executable: No such file or directory$'

# FOREIGN: a complaint about some other unit file installed on this machine.
# `systemd-analyze verify` loads the units ours depends on and reports their
# faults too (systemd 259 on GitHub's runners complains about its own
# xfs_scrub units). Those lines name a file under a system unit directory
# with a line number. Our unit is never under one of those directories, so a
# line of this shape is never about it. Nothing else is dropped.
FOREIGN='^/(usr/lib|lib|etc|run)/systemd/[^ :]+:[0-9]+: '

# own_complaints [REALPATH]: the lines on stdin that are not about another
# machine unit. The dropped lines go to stderr, marked, so a log shows what was
# set aside. A line that starts with REALPATH and a colon is about the unit
# being checked and is always kept, even if that file sits under a system unit
# directory (the script on the brain, run on the installed unit). A last line
# with no trailing newline is read like any other.
own_complaints() {
    local line own mine
    while IFS= read -r line || [[ -n $line ]]; do
        mine=0
        # Every argument is a spelling of the checked unit's path: resolved,
        # and as given (a path through a linked directory such as /lib).
        for own in "$@"; do
            if [[ -n $own && $line == "$own":* ]]; then mine=1; fi
        done
        if [[ $mine -eq 1 ]]; then
            printf '%s\n' "$line"
        elif [[ $line =~ $FOREIGN ]]; then
            printf 'set aside (another unit on this machine): %s\n' "$line" >&2
        else
            printf '%s\n' "$line"
        fi
    done
}

# context: what the check ran as and against, for a CI log.
context() {
    printf 'context: uid %s, %s, unit scope: system\n' "$(id -u)" "$(systemd-analyze --version | head -n 1)" >&2
}

# judge STATUS RAW REALPATH: decide from the exit status and the complaint text
# of `systemd-analyze verify`. The rule, in full:
#   1. Complaints about other machine units are set aside (own_complaints).
#   2. Every remaining line must be the one allowed missing-binary line,
#      otherwise fail.
#   3. Exit status 0: pass (as before).
#   4. Non-zero exit: pass only when it is explained, that is, exactly one
#      allowed line remains (verify exits non-zero for a missing binary). A
#      non-zero exit with no line about our unit fails, even when another
#      unit's complaint was set aside: on a CI runner one always is, so that
#      could never count as an explanation. Two allowed lines fail too.
judge() {
    local status=$1 raw=$2 real=$3 given=${4:-} kept other total kept_n set_aside
    kept=$(own_complaints "$real" "$given" <<<"$raw" | grep -v '^$' || true)
    total=$(grep -vc '^$' <<<"$raw" || true)
    kept_n=$(grep -vc '^$' <<<"$kept" || true)
    set_aside=$((total - kept_n))
    other=$(grep -vE "$ALLOWED" <<<"$kept" | grep -v '^$' || true)
    if [ -n "$other" ]; then
        printf 'systemd-analyze verify reported:\n%s\n' "$other" >&2
        return 1
    fi
    if [ "$status" -ne 0 ] && [ "$kept_n" -ne 1 ]; then
        printf 'systemd-analyze verify exited %s and nothing explains it (kept lines: %s, set aside: %s)\n' \
            "$status" "$kept_n" "$set_aside" >&2
        return 1
    fi
    if [ -n "$kept" ]; then
        printf 'allowed: %s\n' "$kept"
    fi
}

check_unit() {
    local unit=$1 raw real status=0
    local given
    real=$(realpath "$unit")
    given=$(realpath -s "$unit")
    raw=$(systemd-analyze --system verify "$unit" 2>&1) || status=$?
    if ! judge "$status" "$raw" "$real" "$given"; then
        printf 'unit: %s\n' "$unit" >&2
        context
        return 1
    fi
    printf 'ok: %s\n' "$unit"
}

self_test() {
    local dir unit out got failed=0
    dir=$(mktemp -d "${TMPDIR:-/tmp}/sawbones-unit-test.XXXXXX")
    trap 'rm -rf "$dir"' RETURN
    unit="$(cd "$(dirname "$0")/.." && pwd -P)/deploy/brain/saw-bench.service"

    # 1. A unit with an unknown key must fail.
    awk '{ print } /^UMask=/ { print "NoSuchKey=1" }' "$unit" >"$dir/saw-bench.service"
    if check_unit "$dir/saw-bench.service" >/dev/null 2>&1; then
        echo "self-test FAILED: an unknown key passed" >&2
        failed=1
    else
        echo "self-test ok: an unknown key fails"
    fi
    # 2. The same unit with an existing binary must pass with no output.
    sed 's#^ExecStart=/usr/local/bin/saw-bench #ExecStart=/bin/true #' "$unit" >"$dir/saw-bench.service"
    # Here the exit status counts as well as the text: with the binary present
    # there is nothing to excuse, so a silent non-zero exit is a failure too.
    local status=0
    out=$(systemd-analyze --system verify "$dir/saw-bench.service" 2>&1) || status=$?
    out=$(own_complaints <<<"$out" | grep -v '^$' || true)
    if [ -n "$out" ] || [ "$status" -ne 0 ]; then
        echo "self-test FAILED: the unit has complaints beyond the missing binary (exit status $status):" >&2
        printf '%s\n' "${out:-(no output)}" >&2
        context
        failed=1
    else
        echo "self-test ok: with a binary present the unit verifies clean"
    fi
    # 3. A missing binary somewhere other than /usr/local/bin must fail.
    sed 's#^ExecStart=/usr/local/bin/saw-bench #ExecStart=/opt/elsewhere/saw-bench #' "$unit" >"$dir/saw-bench.service"
    if check_unit "$dir/saw-bench.service" >/dev/null 2>&1; then
        echo "self-test FAILED: a missing binary outside /usr/local/bin passed" >&2
        failed=1
    else
        echo "self-test ok: a missing binary elsewhere fails"
    fi
    # 4. The filter sets aside only complaints about other machine units. A
    #    complaint about our unit by path, by name, or with no prefix stays.
    local kept
    kept=$(own_complaints 2>/dev/null <<EOT
/usr/lib/systemd/system/other.service:26: Support for option X= has been removed and it is ignored
$dir/saw-bench.service:12: Unknown key 'NoSuchKey' in section [Service], ignoring.
saw-bench.service: Command /opt/elsewhere/saw-bench is not executable: No such file or directory
Failed to load something with no prefix
/usr/lib/systemd/system/other.service is mentioned mid-line without a line number
EOT
)
    if [ "$(wc -l <<<"$kept")" -eq 4 ] && ! grep -q '^/usr/lib/systemd/system/other.service:26:' <<<"$kept"; then
        echo "self-test ok: only complaints about other machine units are set aside"
    else
        echo "self-test FAILED: the filter kept or dropped the wrong lines:" >&2
        printf '%s\n' "$kept" >&2
        failed=1
    fi
    # 5. A line that starts with the checked unit's real path is always kept,
    #    even under a system unit directory; other units there are set aside.
    local real=/etc/systemd/system/saw-bench.service
    kept=$(own_complaints "$real" 2>/dev/null <<EOT
$real:63: Unknown key name 'NoSuchKey' in section 'Service', ignoring.
/etc/systemd/system/other.service:9: Unknown key name 'X' in section 'Service', ignoring.
EOT
)
    if [ "$(wc -l <<<"$kept")" -eq 1 ] && grep -qF "$real:63:" <<<"$kept"; then
        echo "self-test ok: the unit's own real path is never set aside"
    else
        echo "self-test FAILED: own-path complaint dropped or foreign one kept:" >&2
        printf '%s\n' "$kept" >&2
        failed=1
    fi
    if judge 1 "$real:63: Unknown key name 'NoSuchKey' in section 'Service', ignoring." "$real" >/dev/null 2>&1; then
        echo "self-test FAILED: a complaint about the installed unit passed" >&2
        failed=1
    else
        echo "self-test ok: a complaint about the installed unit fails"
    fi
    # 6. A last line with no trailing newline is kept.
    kept=$(printf 'first\nlast with no newline' | own_complaints 2>/dev/null)
    if [ "$kept" = $'first\nlast with no newline' ]; then
        echo "self-test ok: a last line without a newline is read"
    else
        echo "self-test FAILED: the last line was dropped: $kept" >&2
        failed=1
    fi
    if judge 0 "$(printf 'x.service: Failed with no newline')" "$dir/none" >/dev/null 2>&1; then
        echo "self-test FAILED: a final unexplained line passed" >&2
        failed=1
    else
        echo "self-test ok: a final unexplained line fails"
    fi
    # 6b. A unit reached through a linked directory: systemd may print the
    #     path as given (/lib/...) while the resolved one is /usr/lib/....
    #     Both spellings are the unit's own and are never set aside.
    got=$(own_complaints /usr/lib/systemd/system/saw-bench.service /lib/systemd/system/saw-bench.service 2>/dev/null \
        <<<"/lib/systemd/system/saw-bench.service:12: Unknown key 'NoSuchKey' in section [Service], ignoring.")
    if [ -n "$got" ]; then
        echo "self-test ok: the unit's path as given through a link is never set aside"
    else
        echo "self-test FAILED: a complaint under the unit's as-given path was set aside" >&2
        failed=1
    fi
    # 7. The exit status counts. judge STATUS RAW REAL, expected pass or fail.
    local missing='saw-bench.service: Command /usr/local/bin/saw-bench is not executable: No such file or directory'
    local foreign='/usr/lib/systemd/system/other.service:26: Support for option X= has been removed and it is ignored'
    local name want status_in raw_in
    while IFS='|' read -r name want status_in raw_in; do
        raw_in=${raw_in//\\n/$'\n'}
        raw_in=${raw_in//MISSING/$missing}
        raw_in=${raw_in//FOREIGN/$foreign}
        got=fail
        if judge "$status_in" "$raw_in" "$dir/real.service" >/dev/null 2>&1; then got=pass; fi
        if [ "$got" = "$want" ]; then
            echo "self-test ok: $name"
        else
            echo "self-test FAILED: $name (got $got, wanted $want)" >&2
            failed=1
        fi
    done <<'EOT'
exit 1 with the missing-binary line passes|pass|1|MISSING
exit 1 with no text fails|fail|1|
exit 0 with no text passes|pass|0|
exit 1 with only another unit's complaint fails|fail|1|FOREIGN
exit 0 with only another unit's complaint passes|pass|0|FOREIGN
exit 1 with the missing-binary line and a foreign one passes|pass|1|FOREIGN\nMISSING
exit 1 with two missing-binary lines fails|fail|1|MISSING\nMISSING
exit 1 with the missing-binary line and another complaint fails|fail|1|MISSING\nsaw-bench.service: Unknown key
exit 0 with an unrelated complaint fails|fail|0|saw-bench.service: Unknown key
EOT
    return "$failed"
}

case "${1:-}" in
    --self-test) self_test ;;
    '') echo "usage: $0 UNIT_FILE | --self-test" >&2; exit 2 ;;
    *) check_unit "$1" ;;
esac
