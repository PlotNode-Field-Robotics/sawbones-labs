#!/usr/bin/env python3
"""Build the bench brain's binaries and sum them (bench MVP).

Usage: ci/bench_mvp_bins.py LIST_FILE OUT_DIR

Reads the package names in LIST_FILE (see ci/bench-mvp-bins.txt), asks
`cargo metadata` which of them are in the workspace and what binaries each
has, builds those with `cargo build --release --locked`, copies the binaries
to OUT_DIR, writes OUT_DIR/SHA256SUMS and prints a markdown summary table.
A listed package that is not in the workspace, or has no binary target, is an
error: the job fails (the summary still prints a row saying why), so a rename
or removal cannot leave a green job that built nothing. Exits 1 as well if no
binary was built, a build fails, or the list names a package twice or with odd
characters.
"""
import hashlib
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

NAME = re.compile(r"^[A-Za-z0-9_-]{1,64}$")


class ListError(Exception):
    """The list file is malformed."""


def read_list(text):
    """Package names in order: comments and blank lines dropped, no repeats."""
    names = []
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        if not NAME.match(line):
            raise ListError(f"line {number}: not a package name")
        if line in names:
            raise ListError(f"line {number}: {line} is listed twice")
        names.append(line)
    return names


def plan(names, metadata):
    """Split the listed names into (build, skipped).

    build is a list of (package, [binary names]) for listed workspace
    packages that have at least one binary target; skipped is a list of
    (package, reason) for the rest.
    """
    members = set(metadata.get("workspace_members", []))
    packages = {
        p["name"]: p
        for p in metadata.get("packages", [])
        if not members or p.get("id") in members
    }
    build, skipped = [], []
    for name in names:
        package = packages.get(name)
        if package is None:
            skipped.append((name, "not in the workspace yet"))
            continue
        bins = sorted(
            t["name"] for t in package.get("targets", []) if "bin" in t.get("kind", [])
        )
        if not bins:
            skipped.append((name, "has no binary target"))
            continue
        build.append((name, bins))
    return build, skipped


def problems(build, skipped):
    """Reasons the run must fail: any listed package skipped, or nothing to build."""
    out = [f"{package}: {reason}" for package, reason in skipped]
    if not build:
        out.append("no binary to build: the list names no package with a binary target")
    return out


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 16), b""):
            h.update(block)
    return h.hexdigest()


def summary(rows, skipped):
    """Markdown: one row per binary built, then one per package skipped."""
    out = ["## Bench brain binaries (aarch64)", ""]
    out.append("| Package | Binary | Bytes | SHA-256 |")
    out.append("| --- | --- | ---: | --- |")
    for package, binary, size, digest in rows:
        out.append(f"| `{package}` | `{binary}` | {size} | `{digest}` |")
    for package, reason in skipped:
        out.append(f"| `{package}` | skipped: {reason} | | |")
    if not rows and not skipped:
        out.append("| (none listed) | | | |")
    return "\n".join(out) + "\n"


def main(argv):
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    try:
        names = read_list(Path(argv[1]).read_text())
    except ListError as e:
        print(f"bench_mvp_bins: {e}", file=sys.stderr)
        return 1
    out_dir = Path(argv[2])
    out_dir.mkdir(parents=True, exist_ok=True)
    metadata = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
            check=True,
            capture_output=True,
        ).stdout
    )
    build, skipped = plan(names, metadata)
    failures = problems(build, skipped)
    if failures:
        sys.stdout.write(summary([], skipped))
        for failure in failures:
            print(f"bench_mvp_bins: {failure}", file=sys.stderr)
        return 1
    release = Path(metadata["target_directory"]) / "release"
    rows, sums = [], []
    for package, bins in build:
        subprocess.run(
            ["cargo", "build", "--release", "--locked", "-p", package, "--bins"], check=True
        )
        for binary in bins:
            dest = out_dir / binary
            shutil.copy2(release / binary, dest)
            digest = sha256(dest)
            rows.append((package, binary, dest.stat().st_size, digest))
            sums.append(f"{digest}  {binary}")
    if not rows:
        print("bench_mvp_bins: no binary was built", file=sys.stderr)
        return 1
    (out_dir / "SHA256SUMS").write_text("".join(s + "\n" for s in sums))
    sys.stdout.write(summary(rows, skipped))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
