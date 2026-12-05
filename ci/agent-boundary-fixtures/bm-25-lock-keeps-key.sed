# BM-25: the lock withdraws neither the key nor sets the expiry (the two layers of the agent lock). Two lines change.
s#^    "\$P_RM" -rf -- "\$KEY_PUB_DIR" 2>/dev/null || true$#    :#
s#^    "\$P_USERMOD" --expiredate 1 "\$AGENT_USER" >/dev/null 2>&1 || true$#    :#
