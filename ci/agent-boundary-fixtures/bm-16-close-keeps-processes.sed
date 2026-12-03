# BM-16: maint-close no longer ends the login's processes. One line changes.
s/^    uid_left=\$(end_agent_processes)$/    uid_left=""/
