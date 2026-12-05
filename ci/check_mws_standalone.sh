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

# 1. No workspace inheritance.
for c in "${crates[@]}"; do
  if grep -nE '(\.workspace[[:space:]]*=[[:space:]]*true|^[[:space:]]*workspace[[:space:]]*=[[:space:]]*true)' "$c/Cargo.toml"; then
    echo "::error file=${c}Cargo.toml::inherits a workspace field; mws crates must build outside this workspace (#538)"
    status=1
  fi
done

# 2. No sawbones-* crate and no path outside crates/mws-* in the dependency graph.
cargo metadata --format-version 1 --locked > "${RUNNER_TEMP:-/tmp}/mws-metadata.json"
python3 -I - "${RUNNER_TEMP:-/tmp}/mws-metadata.json" "$root" <<'PY' || status=1
import json, os, sys
meta = json.load(open(sys.argv[1]))
root = sys.argv[2]
pkgs = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
starts = [i for i, p in pkgs.items() if p["name"].startswith("mws-")]
seen, stack, bad = set(), list(starts), []
while stack:
    i = stack.pop()
    if i in seen:
        continue
    seen.add(i)
    p = pkgs[i]
    if p["name"].startswith("sawbones-"):
        bad.append(f"depends on {p['name']}")
    if p.get("source") is None:
        d = os.path.relpath(os.path.dirname(p["manifest_path"]), root)
        if not d.startswith("crates/mws-"):
            bad.append(f"depends on the local path {d} ({p['name']})")
    stack.extend(dep["pkg"] for dep in nodes[i]["deps"])
for b in sorted(set(bad)):
    print(f"::error::an mws-* crate {b} (#538)")
print(f"checked {len(seen)} crates reachable from {sorted(pkgs[i]['name'] for i in starts)}")
sys.exit(1 if bad else 0)
PY

# 3. Build and test the crates alone.
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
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
(cd "$tmp" && CARGO_TARGET_DIR="$tmp/target" cargo test --workspace) || status=1

if [ "$status" -eq 0 ]; then
  echo "mws crates build and test on their own, with no S.A.W. dependencies (#538)"
fi
exit "$status"
