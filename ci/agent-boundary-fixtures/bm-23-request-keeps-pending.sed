# BM-23: a new window request no longer retires the pending one (no replaced marker, old request file kept). Two lines change.
s/^        write_atomic "\$(replaced_path "\$oldid")" 0600 "\$id"$/        :/
s/^    "\$P_FIND" "\$MAINT_DIR" -maxdepth 1 -type f \\( -name 'request-\*' -o -name 'used-\*' \\) -delete$/    :/
