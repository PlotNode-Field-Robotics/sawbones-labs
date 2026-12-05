# Changelog: mws-mcp

The API is **provisional**. Breaking changes are listed here, and announced in an issue, before they merge. Releases are tagged `mws-vX.Y.Z` in this repository.

## Unreleased

- Added `PrincipalSource` and the self-asserted default reading `_meta["io.mws/principal"]` (#538).
- Created the crate, with no S.A.W. dependencies, checked in CI by `ci/check_mws_standalone.sh` (#538).
