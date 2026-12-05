# BM-14: logs runs journalctl straight on the terminal with the pager variables left alone. Two lines change.
s/^    "\$P_JOURNALCTL" --no-pager -u "\$SERVICE_UNIT" -n "\$1" -o short-iso 2>&1 | "\$P_HEAD" -c 262144 || rc=\$?$/    exec "$P_JOURNALCTL" -u "$SERVICE_UNIT" -n "$1" -o short-iso/
/^export SYSTEMD_PAGER=/d
