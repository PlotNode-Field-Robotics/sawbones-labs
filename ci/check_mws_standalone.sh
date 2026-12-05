#!/usr/bin/env bash
# regression_538_mws_builds_without_sawbones (#538)
#
# The shared MCP write-safety crates (crates/mws-*) must build on their own,
# so that FlynnOS can take them as a git dependency without S.A.W.'s hardware
# stack. This check fails if:
#   1. any mws-* manifest inherits a workspace field (`.workspace = true` or
#      `[lints] workspace = true`), which would tie it to this repository's
#      root manifest;
#   2. any mws-* crate depends, directly or through another crate, on a
#      `sawbones-*` crate or on a path outside crates/mws-*;
#   3. the crates, copied alone into an empty workspace, fail to build or
#      test.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

shopt -s nullglob
crates=(crates/mws-*/)
if [ "${#crates[@]}" -eq 0 ]; then
  echo "::error::no crates/mws-* crates found (#538)"
  exit 1
fi

status=0

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# 1. No workspace inheritance, in any form (`x.workspace = true`,
#    `x = { workspace = true }`, `[lints] workspace = true`).
python3 -I - "${crates[@]}" <<'PY2' || status=1
import sys, tomllib
bad = False
def walk(v, path, f):
    global bad
    if isinstance(v, dict):
        for k, x in v.items():
            if k == "workspace" and x is True:
                print(f"::error file={f}::{'.'.join(path) or '(root)'} inherits a workspace field; "
                      "mws crates must build outside this workspace (#538)")
                bad = True
            walk(x, path + [k], f)
    elif isinstance(v, list):
        for x in v:
            walk(x, path, f)
for c in sys.argv[1:]:
    f = c.rstrip("/") + "/Cargo.toml"
    walk(tomllib.load(open(f, "rb")), [], f)
sys.exit(1 if bad else 0)
PY2

# 2. No sawbones crate, no sawbones-labs git source and no path outside
#    crates/mws-* in the dependency graph, with every feature on so that
#    optional dependencies are walked too.
cargo metadata --format-version 1 --locked --all-features > "$work/metadata.json"
python3 -I - "$work/metadata.json" "$root" "${crates[@]}" <<'PY2' || status=1
import json, os, sys
meta = json.load(open(sys.argv[1]))
root = os.path.realpath(sys.argv[2])
dirs = {os.path.realpath(os.path.join(root, c)) for c in sys.argv[3:]}
pkgs = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
pdir = lambda p: os.path.realpath(os.path.dirname(p["manifest_path"]))
starts = [i for i, p in pkgs.items() if pdir(p) in dirs]
if len(starts) != len(dirs):
    print(f"::error::found {len(starts)} packages for {len(dirs)} crates/mws-* directories (#538)")
    sys.exit(1)
seen, stack, bad = set(), list(starts), []
while stack:
    i = stack.pop()
    if i in seen:
        continue
    seen.add(i)
    p = pkgs[i]
    src = (p.get("source") or "") + " " + (p.get("repository") or "")
    if p["name"].startswith("sawbones") or ("sawbones-labs" in src.lower() and p.get("source")):
        bad.append(f"depends on {p['name']} ({src.strip() or 'local'})")
    if p.get("source") is None and pdir(p) not in dirs:
        bad.append(f"depends on the local path {os.path.relpath(pdir(p), root)} ({p['name']})")
    stack.extend(dep["pkg"] for dep in nodes[i]["deps"])
for b in sorted(set(bad)):
    print(f"::error::an mws-* crate {b} (#538)")
print(f"checked {len(seen)} crates reachable from {sorted(pkgs[i]['name'] for i in starts)}")
sys.exit(1 if bad else 0)
PY2

# 3. Build and test the crates alone.
tmp="$work/alone"
mkdir -p "$tmp/crates"
members=""
for c in "${crates[@]}"; do
  name="$(basename "$c")"
  cp -R "$c" "$tmp/crates/$name"
  rm -rf "$tmp/crates/$name/target"
  members="$members\"crates/$name\", "
done
cp rust-toolchain.toml "$tmp/"
# Start from this repository's lock file so versions match; cargo drops the
# entries the copied crates do not use.
cp Cargo.lock "$tmp/"
printf '[workspace]\nresolver = "2"\nmembers = [%s]\n' "$members" > "$tmp/Cargo.toml"
(cd "$tmp" && CARGO_TARGET_DIR="$tmp/target" cargo test --workspace --all-features) || status=1

if [ "$status" -eq 0 ]; then
  echo "mws crates build and test on their own, with no S.A.W. dependencies (#538)"
fi
exit "$status"
