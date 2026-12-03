#!/bin/bash
# pi_os_egress.sh: can the guest reach out? (R361-4, R361-13, R361-14)
#
# Run INSIDE the Raspberry Pi OS guest by ci/pi_os_vm.sh (#359), copied in with
# `copy-in`. Usage: bash pi_os_egress.sh [RUNNER_LISTENER_PORT [GATEWAY]]
#
# The guest must be able to talk to the harness and to nothing else: not the
# runner's own services (QEMU's user-mode gateway, the nspawn veth's host side)
# and not the internet. For each target the script makes a TCP connection
# attempt from bash (/dev/tcp) and prints one line, "NAME HOST:PORT RESULT":
#   RESULT REACHABLE         the connection succeeded
#   RESULT answered ELAPSEDms  refused quickly: something answered (not a
#                            connection, but not a silent drop either)
#   RESULT blocked           no answer within the time limit (dropped)
# Targets (NAME):
#   control             127.0.0.1:22, the guest's own sshd. It MUST be REACHABLE:
#                       it proves this script can see a success at all, so a
#                       script that never ran, or one that can only say
#                       "blocked", cannot pass.
#   gateway-listener    the default gateway on RUNNER_LISTENER_PORT, where the
#                       harness has a listener on the runner. If the lockdown is
#                       missing this is REACHABLE; "nothing was listening" cannot
#                       explain a pass.
#   gateway-ssh         the default gateway on port 22 (the runner's sshd)
#   public              1.1.1.1:443
# The last line is always `DONE`, so output that stops early is detectable.
# Known limits (R361-15): "answered" versus "blocked" is decided by elapsed time
# (under 1.5 s), so a slow refusal on a loaded guest reads as blocked, and a
# connection slower than 6 s reads as blocked; the kernel retransmits SYNs; IPv6
# is not probed.
# Environment (for the harness self-test): PIOS_EGRESS_TARGETS="name=host:port ...".

lport=${1:-}
# The runner may name the gateway (QEMU's user network is always 10.0.2.2, and a
# guest under `restrict=on` may have no default route to read it from).
gw=${2:-}
case "$gw" in *[!0-9.]*) gw="" ;; esac
targets=${PIOS_EGRESS_TARGETS:-}
if [ -z "$targets" ]; then
    targets="control=127.0.0.1:22"
    [ -n "$gw" ] || gw=$(ip route 2>/dev/null | awk '/^default/ { print $3; exit }')
    if [ -n "$gw" ]; then
        case "$lport" in
        '' | *[!0-9]*) ;;
        *) targets="$targets gateway-listener=$gw:$lport" ;;
        esac
        targets="$targets gateway-ssh=$gw:22"
    fi
    targets="$targets public=1.1.1.1:443"
fi
for nt in $targets; do
    name=${nt%%=*}
    t=${nt#*=}
    host=${t%:*}
    port=${t##*:}
    start=$(date +%s%N)
    if timeout 6 bash -c ": </dev/tcp/\$1/\$2" _ "$host" "$port" 2>/dev/null; then
        echo "$name $t REACHABLE"
    else
        elapsed=$((($(date +%s%N) - start) / 1000000))
        if [ "$elapsed" -lt 1500 ]; then
            echo "$name $t answered ${elapsed}ms"
        else
            echo "$name $t blocked"
        fi
    fi
done
echo DONE
exit 0
