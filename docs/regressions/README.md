# Regression ledger, one file per issue

Each issue gets its own file here, `<issue>.md`, holding one or more table rows in the same format as the older table in [`../REGRESSIONS.md`](../REGRESSIONS.md):

```
| #<issue> | What went wrong | The check that now prevents it |
```

Rows used to go at the end of `docs/REGRESSIONS.md`. Pull requests merged in parallel all appended to the same lines there, so each merge put the others into a merge conflict and restarted their CI (#492). `docs/REGRESSIONS.md` keeps every row written before then and takes no new ones.

For a bug that a pull request closes, the `regression-guard` workflow (`ci/regression_guard.py`) requires a row starting `| #<issue> |` in `docs/regressions/<issue>.md`. These files are a protected path, so a pull request that adds one needs the `guards-change` label.

To list every row: `cat docs/REGRESSIONS.md docs/regressions/[0-9]*.md`.
