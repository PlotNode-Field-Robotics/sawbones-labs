# BM-09: the wrapper accepts one extra argument after "status". One line changes.
s/^status) \[ "\$#" -eq 0 \] || usage; cmd_status ;;$/status) [ "$#" -le 1 ] || usage; cmd_status ;;/
