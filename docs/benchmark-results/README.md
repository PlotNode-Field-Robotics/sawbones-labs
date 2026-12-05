# Benchmark results

Results of the T.R.I.A.G.E. benchmark ([`docs/triage-benchmark-plan.md`](../triage-benchmark-plan.md)) are written **per phase**, one file `phase-<X>.md` (for example `phase-A.md`), from the hand-started model run (`.github/workflows/benchmark-models.yml`, once per phase, on `main`). The workflow commits nothing: whoever starts it copies the run's `summary.md` artifact into the phase file in a pull request, and keeps the raw logs as the run's CI artifact. Scores are written by `bench/triage/score.py`, never by hand.

Each results file names (plan section 5):

- the commit of every arm (for phase A, the commit of arm 3; arms 1, 2 and 4 are listed as not yet run);
- the version of the plan (its path and the commit it was run under);
- the model ids, with the small model labelled report-only;
- the client version (Claude Agent SDK and the Claude Code it runs), and whether the taint hook was installed;
- every run, not only medians, with the four token fields (uncached input, cache read, cache write, output);
- every `invalid` run with its reason;
- the tasks not yet run.

Losses against the plain arm follow plan section 5 (an issue per loss with the frontier model; small-model results are report-only).
