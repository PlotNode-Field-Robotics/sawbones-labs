#!/usr/bin/env bash
# run_root_daemon_tests.sh: runs the daemon tests that need root, as root,
# and fails if any of them is skipped, missing or not passed.
#
# The daemon tests in crates/sawbones-mvp-host/tests/daemon.rs that start
# front ends as two different users, or check the socket's group, skip
# themselves when the process is not root (they print "SKIPPED"). GitHub's
# runner user is not root, so the ordinary jobs skip them. This script builds
# the tests as the runner user (so the cache and the target directory stay the
# runner's), copies the test binary and `saw-bench` into a root-owned
# directory the test's unprivileged users can reach, and runs exactly the
# named tests there under sudo.
#
# In CI nothing is compiled here: the build job's nextest archive is unpacked
# and its `daemon` test binary and the built `saw-bench` are used (`--extracted`).
#
# Usage: ci/run_root_daemon_tests.sh            (as the runner user, from the repository root; builds)
#        ci/run_root_daemon_tests.sh --extracted DIR --saw-bench PATH
#                                               (DIR is an unpacked `cargo nextest archive`, PATH a built saw-bench; no build)
#        ci/run_root_daemon_tests.sh --self-test (proves the judge both ways)

set -euo pipefail

# The tests that have a root-only part. Each is run by its exact name.
TESTS=(
  an_unmapped_user_is_refused_with_the_fixed_line_before_any_tool_and_before_its_input_is_read
  a_taint_on_one_principal_leaves_the_other_principals_latch_alone
  review_369_17_the_bench_wide_total_holds_across_principals_and_each_keeps_its_place
  the_socket_has_the_configured_owner_group_and_mode_and_nobody_else_can_use_it
)

# judge LOGFILE: succeeds only if no test skipped itself, every listed test
# started, and the harness counts exactly that many passed, none failed or
# ignored (the filter is `--exact`, so a name that matches no test is not
# counted).
judge() {
  local log="$1" want="${#TESTS[@]}" t
  if grep -q 'SKIPPED' "$log"; then
    echo "::error::a root-only test skipped itself"
    return 1
  fi
  if ! grep -Eq "^test result: ok\. ${want} passed; 0 failed; 0 ignored;" "$log"; then
    echo "::error::expected exactly ${want} passed tests, 0 failed, 0 ignored"
    return 1
  fi
  for t in "${TESTS[@]}"; do
    if ! grep -Eq "^test ${t} \.\.\. " "$log"; then
      echo "::error::${t} did not run"
      return 1
    fi
  done
  return 0
}

# canned_log KIND: a canned test log, KIND = good | skipped | short | failed.
canned_log() {
  local kind="$1" t n=0
  for t in "${TESTS[@]}"; do
    n=$((n + 1))
    if [ "$kind" = skipped ] && [ "$n" = 2 ]; then
      echo "SKIPPED ${t}: needs root"
    fi
    if [ "$kind" = short ] && [ "$n" = 3 ]; then
      continue
    fi
    echo "test ${t} ... ok"
  done
  case "$kind" in
    short) echo "test result: ok. $((${#TESTS[@]} - 1)) passed; 0 failed; 0 ignored; 0 measured; 40 filtered out" ;;
    failed) echo "test result: FAILED. $((${#TESTS[@]} - 1)) passed; 1 failed; 0 ignored; 0 measured; 40 filtered out" ;;
    *) echo "test result: ok. ${#TESTS[@]} passed; 0 failed; 0 ignored; 0 measured; 40 filtered out" ;;
  esac
}

if [ "${1:-}" = "--self-test" ]; then
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  canned_log good > "$tmp/good"
  judge "$tmp/good" > /dev/null || { echo "self-test: a good log was refused"; exit 1; }
  for bad in skipped short failed; do
    canned_log "$bad" > "$tmp/$bad"
    if judge "$tmp/$bad" > /dev/null; then
      echo "self-test: a '$bad' log was accepted"
      exit 1
    fi
  done
  echo "self-test ok: a good log passes; skipped, short and failed logs fail"
  exit 0
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

extracted=""
prebuilt_saw=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --extracted) extracted="${2:?--extracted needs a directory}"; shift 2 ;;
    --saw-bench) prebuilt_saw="${2:?--saw-bench needs a path}"; shift 2 ;;
    *) echo "::error::unknown argument $1"; exit 2 ;;
  esac
done

if [ -n "$extracted" ]; then
  # 1. Prebuilt: find the one `daemon` test binary in the unpacked archive
  # (cargo names it deps/daemon-<16 hex digits>) and use the given saw-bench.
  mapfile -t found < <(find "$extracted" -type f -perm -u+x -regextype posix-extended -regex '.*/deps/daemon-[0-9a-f]{16}')
  if [ "${#found[@]}" != 1 ]; then
    echo "::error::expected one daemon test binary in the archive, found ${#found[@]}"
    exit 1
  fi
  test_bin="${found[0]}"
  saw_bin="$prebuilt_saw"
  if [ -z "$saw_bin" ] || [ ! -x "$saw_bin" ]; then
    echo "::error::--saw-bench '$saw_bin' is not an executable file"
    exit 1
  fi
else
  # 1. Build as the runner user, naming the files cargo made.
  cargo test --locked -p sawbones-mvp-host --test daemon --no-run --message-format=json > "$work/build.json"
  test_bin="$(jq -r 'select(.reason == "compiler-artifact" and .target.name == "daemon" and (.target.kind | index("test")) and .executable != null) | .executable' "$work/build.json" | tail -n 1)"
  saw_bin="$(jq -r 'select(.reason == "compiler-artifact" and .target.name == "saw-bench" and (.target.kind | index("bin")) and .executable != null) | .executable' "$work/build.json" | tail -n 1)"
  if [ -z "$test_bin" ] || [ -z "$saw_bin" ]; then
    echo "::error::could not find the test binary ('$test_bin') or saw-bench ('$saw_bin') in cargo's output"
    exit 1
  fi
fi

# 2. A root-owned place, reachable by every user, for the two binaries and the
# tests' scratch directories (a root daemon refuses directories that the
# runner user owns). Not /opt: on the hosted runner /opt is mode 777, and the
# daemon rightly refuses any directory with a group- or world-writable parent.
root_dir=/usr/local/lib/saw-root-daemon-tests
sudo rm -rf "$root_dir"
for d in /usr/local/lib /usr/local /usr; do
  if [ "$(stat -c '%u %a' "$d")" != "0 755" ]; then
    echo "::error::$d is not root-owned mode 755 on this runner; the daemon would refuse the tests' directory"
    exit 1
  fi
done
sudo install -d -m 0755 -o root -g root "$root_dir" "$root_dir/scratch"
sudo install -m 0755 -o root -g root "$test_bin" "$root_dir/daemon-tests"
sudo install -m 0755 -o root -g root "$saw_bin" "$root_dir/saw-bench"

# 3. Run exactly the named tests as root, one at a time so a skip line sits by
# its test.
echo "running as root: ${TESTS[*]}"
status=0
sudo env SAW_BENCH_BIN="$root_dir/saw-bench" SAW_DAEMON_TEST_DIR="$root_dir/scratch" \
  "$root_dir/daemon-tests" --exact "${TESTS[@]}" --nocapture --test-threads=1 2>&1 \
  | tee "$work/run.log" || status=$?
sudo rm -rf "$root_dir"
if [ "$status" -ne 0 ]; then
  echo "::error::the root-only daemon tests failed (status $status)"
  exit 1
fi
judge "$work/run.log"
echo "root-only daemon tests: ${#TESTS[@]} ran as uid 0 and passed, none skipped"
