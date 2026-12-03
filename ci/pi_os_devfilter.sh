#!/bin/sh
# pi_os_devfilter.sh: does this machine enforce systemd's DevicePolicy=closed?
#
# Run as root INSIDE the Raspberry Pi OS guest by ci/pi_os_vm.sh (#359); it is
# copied in with `copy-in`. The access kit relies on a unit that cannot open
# device nodes it was not given (a limited shell that can touch no hardware),
# and a container may not enforce that the way a real host or VM does.
#
# The test: make a character device node that file permissions allow (mode
# 0666), c 1:11 (/dev/kmsg's number): it exists in every Linux kernel, it is
# not on the list DevicePolicy=closed always allows (null, zero, full, random,
# urandom, tty, ptmx), and opening it read-only does nothing (we never read it).
#   1. positive control: open it outside any unit; it must succeed;
#   2. a transient unit with DevicePolicy=closed tries to open it: refusal means
#      the filter works;
#   3. a second unit, same, with DeviceAllow for the node: must open it, which
#      shows the refusal in 2 came from the filter and not from something else.
# Then the node is removed. It writes nothing to any port and touches no
# hardware.
#
# Prints exactly one line and exits 0:
#   enforced
#   not-enforced
#   could-not-test: REASON
# Environment (for the harness self-test): PIOS_DEVTEST_NODE, the node's path.

set -u
NODE=${PIOS_DEVTEST_NODE:-/dev/pios-devtest-kmsg}
# shellcheck disable=SC2317 # called by the trap
# Inline, not a function: the runner's shellcheck flags a function that is
# only reached through a trap as never invoked (SC2329).
trap 'rm -f "$NODE"' EXIT
rm -f "$NODE"

out=$(mknod -m 0666 "$NODE" c 1 11 2>&1) || {
    echo "could-not-test: mknod refused: $out"
    exit 0
}
if [ ! -e "$NODE" ] && [ ! -L "$NODE" ]; then
    echo "could-not-test: the node was not created"
    exit 0
fi

# A node that cannot be opened outside any unit proves nothing.
if ! err=$( (exec 3<"$NODE") 2>&1); then
    echo "could-not-test: positive control refused (outside any unit): $err"
    exit 0
fi

# shellcheck disable=SC2016 # the inner shell expands $1
PROBE='if (exec 3<"$1") 2>/dev/null; then echo OPENED; else echo REFUSED; fi'
run_in_unit() { # run_in_unit [extra systemd-run arguments]: prints OPENED, REFUSED or the error
    systemd-run --quiet --wait --collect --pipe -p DevicePolicy=closed -p "DeviceAllow=/dev/null rw" "$@" \
        /bin/sh -c "$PROBE" sh "$NODE" 2>&1 | tail -n 1
}

denied=$(run_in_unit)
case "$denied" in
OPENED)
    echo "not-enforced"
    exit 0
    ;;
REFUSED) ;;
*)
    echo "could-not-test: systemd-run failed: $denied"
    exit 0
    ;;
esac
allowed=$(run_in_unit -p "DeviceAllow=$NODE r")
if [ "$allowed" = OPENED ]; then
    echo "enforced"
else
    echo "could-not-test: refused even with DeviceAllow for the node ($allowed)"
fi
exit 0
