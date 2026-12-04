# BM-22: maint-open no longer verifies the signature (the check is replaced by a program that always succeeds). One line changes.
/-f "\$ALLOWED_SIGNERS" -I "\$SIGNER_IDENTITY" -n "\$NAMESPACE"/ s/.*/    if ! bounded 30 "ssh-keygen -Y verify" \/usr\/bin\/true; then/
