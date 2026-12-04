# BM-16: maint-close no longer ends the login's processes (inside do_close only; the sweep and the forced close still do). One line changes.
/^    jlog "maint-close: step end processes of \$AGENT_USER"$/,/^    end_agent_processes$/ s/^    end_agent_processes$/    :/
