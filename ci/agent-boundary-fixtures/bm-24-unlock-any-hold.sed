# BM-24: unlock-open no longer compares the hold the request names with the hold on record. One line changes.
/^    if \[ "\$hh" != "\$U_HOLD" \]; then jlog "unlock-open: refused (the request names another hold)/ s/.*/    :/
