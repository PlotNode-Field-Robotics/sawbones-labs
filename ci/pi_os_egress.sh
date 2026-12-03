#!/bin/bash
# pi_os_egress.sh: can the guest reach out? (R361-4)
#
# Run INSIDE the Raspberry Pi OS guest by ci/pi_os_vm.sh (#359), copied in with
# `copy-in`. The guest must be able to talk to the harness and to nothing else:
# not the runner's own services (QEMU's user-mode gateway, the nspawn veth's
# host side) and not the internet. For each target it makes one TCP connection
# attempt from bash (/dev/tcp) and prints one line:
#   TARGET REACHABLE         the connection succeeded: the lockdown failed
#   TARGET answered ELAPSEDms  refused quickly: something answered (not a
#                            connection, but not a silent drop either)
#   TARGET blocked           no answer within the time limit (dropped)
# Targets: the default gateway on port 22 (the runner, in both network modes)
# and 1.1.1.1 on 443. It sends one SYN each and no data.
# Environment (for the harness self-test): PIOS_EGRESS_TARGETS="host:port ...".

targets=${PIOS_EGRESS_TARGETS:-}
if [ -z "$targets" ]; then
    gw=$(ip route 2>/dev/null | awk '/^default/ { print $3; exit }')
    [ -z "$gw" ] || targets="$gw:22"
    targets="$targets 1.1.1.1:443"
fi
for t in $targets; do
    host=${t%:*}
    port=${t##*:}
    start=$(date +%s%N)
    if timeout 6 bash -c ": </dev/tcp/\$1/\$2" _ "$host" "$port" 2>/dev/null; then
        echo "$t REACHABLE"
    else
        elapsed=$((($(date +%s%N) - start) / 1000000))
        if [ "$elapsed" -lt 1500 ]; then
            echo "$t answered ${elapsed}ms"
        else
            echo "$t blocked"
        fi
    fi
done
exit 0
