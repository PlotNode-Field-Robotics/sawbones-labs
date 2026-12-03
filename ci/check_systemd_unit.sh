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

# verify UNIT: the complaint text of `systemd-analyze verify` for a system
# unit, empty when there is none. --system is explicit so the scope never
# depends on who runs the check or on the session it runs in. verify exits
# non-zero for the missing binary too, so callers judge by the text.
verify() {
    systemd-analyze --system verify "$1" 2>&1 || true
}

# context: what the check ran as and against, for a CI log.
context() {
    printf 'context: uid %s, %s, unit scope: system\n' "$(id -u)" "$(systemd-analyze --version | head -n 1)" >&2
}

check_unit() {
    local unit=$1 out other
    out=$(verify "$unit")
    other=$(grep -vE "$ALLOWED" <<<"$out" | grep -v '^$' || true)
    if [ -n "$other" ]; then
        printf 'systemd-analyze verify %s reported:\n%s\n' "$unit" "$other" >&2
        context
        return 1
    fi
    if [ -n "$out" ]; then
        printf 'allowed: %s\n' "$out"
    fi
    printf 'ok: %s\n' "$unit"
}

self_test() {
    local dir unit out failed=0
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
    return "$failed"
}

case "${1:-}" in
    --self-test) self_test ;;
    '') echo "usage: $0 UNIT_FILE | --self-test" >&2; exit 2 ;;
    *) check_unit "$1" ;;
esac
