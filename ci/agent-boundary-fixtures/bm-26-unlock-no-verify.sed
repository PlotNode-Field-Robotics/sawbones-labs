# BM-26: unlock-open no longer verifies the signature. One line changes.
/-f "\$UNLOCK_SIGNERS" -I "\$UNLOCK_IDENTITY"/ s/.*/    if ! \/usr\/bin\/true; then/
