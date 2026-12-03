#!/usr/bin/env bash
# test_deploy_brain.sh: tests for the bench brain kit in deploy/brain/.
#
# Runs locally and in .github/workflows/bench-mvp.yml. Needs bash, shellcheck,
# awk and sha256sum. Touches nothing outside a temporary folder: every run of
# prepare-sd.sh is against a fake boot partition, and every run of
# arrival-checks.sh is against a fake /sys through SAWBONES_SYS,
# SAWBONES_CONFIG and SAWBONES_KERNEL. Works as root and as a normal user.
#
# Usage: ci/test_deploy_brain.sh [REPO_ROOT]
# Prints one line per check, then a markdown summary table on stdout's last
# lines. Exits 1 if any check failed.

set -euo pipefail

ROOT=$(cd "${1:-$(dirname "$0")/..}" && pwd -P)
KIT="$ROOT/deploy/brain"
PREPARE="$KIT/prepare-sd.sh"
ARRIVAL="$KIT/arrival-checks.sh"

WORK=$(mktemp -d "${TMPDIR:-/tmp}/sawbones-deploy-test.XXXXXX")
trap 'rm -rf "$WORK"' EXIT

PASSED=0
FAILED=0
declare -a SECTIONS=()
declare -A SECTION_PASS=()
declare -A SECTION_FAIL=()
SECTION=''

section() {
    SECTION=$1
    SECTIONS+=("$1")
    SECTION_PASS[$1]=0
    SECTION_FAIL[$1]=0
    printf '\n== %s\n' "$1"
}

ok() {
    PASSED=$((PASSED + 1))
    SECTION_PASS[$SECTION]=$((SECTION_PASS[$SECTION] + 1))
    printf 'ok    %s\n' "$1"
}

bad() {
    FAILED=$((FAILED + 1))
    SECTION_FAIL[$SECTION]=$((SECTION_FAIL[$SECTION] + 1))
    printf 'FAIL  %s\n' "$1"
}

check() {
    # check NAME COMMAND...: pass if the command succeeds.
    local name=$1
    shift
    if "$@"; then ok "$name"; else bad "$name"; fi
}

# quiet COMMAND...: run a command with its standard output dropped.
quiet() {
    "$@" >/dev/null
}

# Small predicates for check.
wired_only() { ! grep -qi wifis "$1" && grep -q 'dhcp4: true' "$1"; }
no_temp_files() { ! compgen -G "$1/.sawbones.*" >/dev/null; }
lacks_line() { ! grep -qxF "$1" "$2"; }
known_results() {
    ! awk -F' [|] ' 'NR > 2 { print $3 }' <<<"$1" | grep -qvxE 'pass|fail|not present|needs a human'
}

# tree_sum DIR: one hash over every path, mode and content under DIR.
tree_sum() {
    (cd "$1" && find . -print0 | LC_ALL=C sort -z | while IFS= read -r -d '' p; do
        if [ -L "$p" ]; then
            printf 'L %s %s\n' "$p" "$(readlink "$p")"
        elif [ -f "$p" ]; then
            printf 'F %s %s\n' "$p" "$(sha256sum <"$p" | cut -d' ' -f1)"
        else
            printf 'D %s\n' "$p"
        fi
    done) | sha256sum | cut -d' ' -f1
}

# ---- static checks -----------------------------------------------------------

section "shell syntax and shellcheck"
while IFS= read -r -d '' script; do
    rel=${script#"$ROOT"/}
    check "bash -n $rel" bash -n "$script"
    check "shellcheck $rel" shellcheck "$script"
done < <(find "$ROOT/deploy" -name '*.sh' -type f -print0 | LC_ALL=C sort -z)
for script in ci/test_deploy_brain.sh ci/check_systemd_unit.sh; do
    check "shellcheck $script" shellcheck "$ROOT/$script"
done

# ---- prepare-sd.sh -----------------------------------------------------------

# A synthetic public key: valid shape, not anyone's key.
KEY="$WORK/test_key.pub"
printf 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBenchTestKeyOnlyBenchTestKeyOnlyBenchTest synthetic@test\n' >"$KEY"

# fake_boot DIR: the files prepare-sd.sh looks for on a fresh card, with a
# stock-looking config.txt (otg_mode=1 under [cm4]).
fake_boot() {
    mkdir -p "$1/overlays"
    for f in cmdline.txt start4.elf bcm2711-rpi-cm4.dtb meta-data overlays/i2c-rtc.dtbo overlays/i2c-fan.dtbo overlays/dwc2.dtbo; do
        printf 'synthetic\n' >"$1/$f"
    done
    printf '# Synthetic stock config\ndtparam=audio=on\n\n[cm4]\notg_mode=1\n\n[all]\n' >"$1/config.txt"
}

BOOT="$WORK/boot"
fake_boot "$BOOT"
ORIG_CONFIG=$(cat "$BOOT/config.txt")

section "prepare-sd.sh: first run, second run, dry run"
before=$(tree_sum "$BOOT")
check "dry run exits 0" quiet "$PREPARE" --dry-run "$BOOT" saw-brain "$KEY"
check "dry run changes nothing" test "$(tree_sum "$BOOT")" = "$before"

out=$("$PREPARE" "$BOOT" saw-brain "$KEY")
check "first run writes user-data" grep -qx 'wrote      user-data' <<<"$out"
check "first run writes config.txt" grep -qx 'wrote      config.txt' <<<"$out"
check "user-data holds the hostname" grep -qx 'hostname: saw-brain' "$BOOT/user-data"
check "user-data holds the key without its comment" grep -qx '      - ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBenchTestKeyOnlyBenchTestKeyOnlyBenchTest' "$BOOT/user-data"
check "user-data never sets a password" grep -qx '    lock_passwd: true' "$BOOT/user-data"
check "network-config is wired DHCP only" wired_only "$BOOT/network-config"
check "the original config.txt is kept" test "$(cat "$BOOT/config.txt.sawbones-orig")" = "$ORIG_CONFIG"
check "config.txt has the block once" test "$(grep -cxF '# >>> sawbones bench brain >>>' "$BOOT/config.txt")" = 1
check "config.txt keeps the stock otg_mode=1" grep -qx 'otg_mode=1' "$BOOT/config.txt"
check "the dwc2 line stays off" grep -qx '#dtoverlay=dwc2,dr_mode=host' "$BOOT/config.txt"
check "no temporary file left" no_temp_files "$BOOT"
AFTER_FIRST=$(tree_sum "$BOOT")
CONFIG_FIRST=$(cat "$BOOT/config.txt")

out=$("$PREPARE" "$BOOT" saw-brain "$KEY")
check "second run reports every file unchanged" test "$(grep -c '^unchanged ' <<<"$out")" = 3
check "second run changes nothing" test "$(tree_sum "$BOOT")" = "$AFTER_FIRST"

section "prepare-sd.sh: --usb-dwc2 on and off"
"$PREPARE" --usb-dwc2 "$BOOT" saw-brain "$KEY" >/dev/null
check "dwc2 on: the overlay line is on" grep -qx 'dtoverlay=dwc2,dr_mode=host' "$BOOT/config.txt"
check "dwc2 on: otg_mode=1 is commented out" grep -qx '#otg_mode=1  # off: sawbones --usb-dwc2' "$BOOT/config.txt"
check "dwc2 on: no live otg_mode=1" lacks_line otg_mode=1 "$BOOT/config.txt"
check "dwc2 on: still one block" test "$(grep -cxF '# >>> sawbones bench brain >>>' "$BOOT/config.txt")" = 1
DWC2_SUM=$(tree_sum "$BOOT")
"$PREPARE" --usb-dwc2 "$BOOT" saw-brain "$KEY" >/dev/null
check "dwc2 on twice changes nothing" test "$(tree_sum "$BOOT")" = "$DWC2_SUM"
"$PREPARE" "$BOOT" saw-brain "$KEY" >/dev/null
check "dwc2 off restores config.txt exactly" test "$(cat "$BOOT/config.txt")" = "$CONFIG_FIRST"
check "dwc2 off restores the whole card" test "$(tree_sum "$BOOT")" = "$AFTER_FIRST"
check "the first original is never overwritten" test "$(cat "$BOOT/config.txt.sawbones-orig")" = "$ORIG_CONFIG"

section "prepare-sd.sh: refusals"
# refuse NAME EXPECTED_MESSAGE ARGS...: the script must exit non-zero, print
# the expected message on stderr, and leave the card exactly as it was.
refuse() {
    local name=$1 want=$2 card=$3
    shift 3
    local sum err status=0
    sum=$(tree_sum "$card")
    err=$("$PREPARE" "$@" 2>&1 >/dev/null) || status=$?
    if [ "$status" -eq 0 ]; then
        bad "refuses $name (exit 0)"
    elif ! grep -qF -- "$want" <<<"$err"; then
        bad "refuses $name (message was: ${err:0:120})"
    elif [ "$(tree_sum "$card")" != "$sum" ]; then
        bad "refuses $name (but changed the card)"
    else
        ok "refuses $name"
    fi
}

CARD="$WORK/card"
fresh_card() {
    rm -rf "$CARD"
    fake_boot "$CARD"
}
fresh_card

refuse "a hostname starting with a hyphen" "hostname must be" "$CARD" "$CARD" -saw "$KEY"
refuse "a hostname with a dot" "hostname must be" "$CARD" "$CARD" saw.brain "$KEY"
refuse "a 64-character hostname" "hostname must be" "$CARD" "$CARD" "$(printf 'a%.0s' {1..64})" "$KEY"
refuse "an upper-case user name" "user name must start" "$CARD" --user Saw "$CARD" saw-brain "$KEY"
refuse "the reserved user root" "is reserved" "$CARD" --user root "$CARD" saw-brain "$KEY"
refuse "the service user sawbones" "is reserved" "$CARD" --user sawbones "$CARD" saw-brain "$KEY"
refuse "--user with no name" "--user needs a name" "$CARD" --user
refuse "an unknown option" "unknown option" "$CARD" --wifi "$CARD" saw-brain "$KEY"
refuse "a missing key file" "public key file not found" "$CARD" "$CARD" saw-brain "$WORK/none.pub"

printf -- '-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n' >"$WORK/private"
refuse "a private key" "PRIVATE key" "$CARD" "$CARD" saw-brain "$WORK/private"
cat "$KEY" "$KEY" >"$WORK/two.pub"
refuse "two key lines" "exactly one key line" "$CARD" "$CARD" saw-brain "$WORK/two.pub"
: >"$WORK/empty.pub"
refuse "an empty key file" "exactly one key line" "$CARD" "$CARD" saw-brain "$WORK/empty.pub"
printf 'ssh-dss AAAAB3NzaC1kc3MAAACBAP1234567890abcdefghijklmnopqrstuvwxyz synthetic\n' >"$WORK/dss.pub"
refuse "an unknown key type" "unrecognised public key type" "$CARD" "$CARD" saw-brain "$WORK/dss.pub"
printf 'ssh-ed25519 not!base64 synthetic\n' >"$WORK/junk.pub"
refuse "a key body that is not base64" "does not look like base64" "$CARD" "$CARD" saw-brain "$WORK/junk.pub"

refuse "a boot path that is not a folder" "not a directory" "$CARD" "$WORK/test_key.pub" saw-brain "$KEY"
refuse "/ as the boot partition" "refusing to use /" "$CARD" / saw-brain "$KEY"
for f in config.txt cmdline.txt start4.elf bcm2711-rpi-cm4.dtb; do
    fresh_card
    rm "$CARD/$f"
    refuse "a card without $f" "$f missing" "$CARD" "$CARD" saw-brain "$KEY"
done
fresh_card
rm -r "$CARD/overlays"
refuse "a card without overlays/" "overlays/ missing" "$CARD" "$CARD" saw-brain "$KEY"
for o in i2c-rtc.dtbo i2c-fan.dtbo dwc2.dtbo; do
    fresh_card
    rm "$CARD/overlays/$o"
    refuse "a card without overlays/$o" "overlays/$o missing" "$CARD" "$CARD" saw-brain "$KEY"
done
fresh_card
rm "$CARD/meta-data"
refuse "an image without cloud-init" "no cloud-init meta-data" "$CARD" "$CARD" saw-brain "$KEY"
fresh_card
printf 'outside\n' >"$WORK/outside.txt"
ln -s "$WORK/outside.txt" "$CARD/user-data"
refuse "user-data as a symbolic link" "user-data is a symbolic link" "$CARD" "$CARD" saw-brain "$KEY"
check "the link target is untouched" test "$(cat "$WORK/outside.txt")" = outside
fresh_card
mkdir "$CARD/network-config"
refuse "network-config as a folder" "network-config is not a plain file" "$CARD" "$CARD" saw-brain "$KEY"
fresh_card
printf '# >>> sawbones bench brain >>>\ndtparam=i2c_arm=on\n' >>"$CARD/config.txt"
refuse "an unmatched marker in config.txt" "unmatched sawbones marker" "$CARD" "$CARD" saw-brain "$KEY"
fresh_card
status=0
"$PREPARE" "$CARD" saw-brain >/dev/null 2>&1 || status=$?
check "two arguments print the usage and exit 2" test "$status" = 2

# ---- arrival-checks.sh -------------------------------------------------------

# fake_sys DIR: a populated /sys for the bench brain. Synthetic values only.
fake_sys() {
    local s=$1
    mkdir -p "$s/class/hwmon/hwmon0" "$s/class/hwmon/hwmon1" "$s/class/rtc/rtc0" \
        "$s/class/thermal/thermal_zone0" "$s/class/net/eth0" "$s/class/tty" "$s/class/ieee80211/phy0" \
        "$s/bus/usb/devices/usb1" "$s/bus/usb/devices/1-1" "$s/bus/usb/devices/1-2/1-2:1.0" \
        "$s/bus/usb/devices/1-3" "$s/bus/i2c/devices/10-002f" "$s/bus/i2c/devices/10-0051" \
        "$s/bus/i2c/drivers/emc2305" "$s/bus/usb/drivers/rtw88_8812au" "$s/devices/phy0"
    printf 'emc2305\n' >"$s/class/hwmon/hwmon0/name"
    printf '1200\n' >"$s/class/hwmon/hwmon0/fan1_input"
    printf 'powerz\n' >"$s/class/hwmon/hwmon1/name"
    printf '5012\n' >"$s/class/hwmon/hwmon1/in0_input"
    printf '250\n' >"$s/class/hwmon/hwmon1/curr1_input"
    printf 'rtc-pcf85063 10-0051\n' >"$s/class/rtc/rtc0/name"
    printf '2026-12-08\n' >"$s/class/rtc/rtc0/date"
    printf '12:00:00\n' >"$s/class/rtc/rtc0/time"
    printf '45000\n' >"$s/class/thermal/thermal_zone0/temp"
    printf '1000\n' >"$s/class/net/eth0/speed"
    printf '1d6b\n' >"$s/bus/usb/devices/usb1/idVendor"
    printf '0002\n' >"$s/bus/usb/devices/usb1/idProduct"
    printf '5fc9\n' >"$s/bus/usb/devices/1-1/idVendor"
    printf '0063\n' >"$s/bus/usb/devices/1-1/idProduct"
    printf '1a86\n' >"$s/bus/usb/devices/1-2/idVendor"
    printf '7523\n' >"$s/bus/usb/devices/1-2/idProduct"
    printf '0bda\n' >"$s/bus/usb/devices/1-3/idVendor"
    printf '8812\n' >"$s/bus/usb/devices/1-3/idProduct"
    mkdir -p "$s/class/tty/ttyUSB0"
    ln -s ../../../bus/usb/devices/1-2/1-2:1.0 "$s/class/tty/ttyUSB0/device"
    ln -s ../../drivers/emc2305 "$s/bus/i2c/devices/10-002f/driver"
    ln -s ../../../devices/phy0 "$s/class/ieee80211/phy0/device"
    ln -s ../../bus/usb/drivers/rtw88_8812au "$s/devices/phy0/driver"
}

SYS="$WORK/sys"
fake_sys "$SYS"
CONFIG="$BOOT/config.txt" # the file prepare-sd.sh wrote above

# arrival [VAR=VALUE...]: run the checks against the fake tree.
arrival() {
    env SAWBONES_SYS="$SYS" SAWBONES_CONFIG="$CONFIG" SAWBONES_KERNEL=6.13.2 "$@" "$ARRIVAL"
}

# row_result OUTPUT ID: the result column of row ID.
row_result() {
    awk -F' [|] ' -v id="$2" '$1 == "| " id { print $3 }' <<<"$1"
}

expect_row() {
    # expect_row LABEL OUTPUT ID RESULT
    local got
    got=$(row_result "$2" "$3")
    if [ "$got" = "$4" ]; then ok "$1: row $3 is $4"; else bad "$1: row $3 is '$got', expected '$4'"; fi
}

section "arrival-checks.sh against a fake /sys"
out=$(arrival)
check "full tree: exits 0" true
check "full tree: header and 22 rows" test "$(wc -l <<<"$out")" = 24
check "full tree: every result is one of the four" known_results "$out"
for want in "1 pass" "2 pass" "3 pass" "4 pass" "5 pass" "6 not present" "7 pass" "8 pass" "9 pass" \
    "10 pass" "11 not present" "12 not present" "13 needs a human" "14 needs a human" "22 needs a human"; do
    expect_row "full tree" "$out" "${want%% *}" "${want#* }"
done
check "full tree: row 2 names the stock USB line" grep -qF 'USB host via otg_mode=1' <<<"$out"
check "full tree: row 3 counts three devices beyond the root hub" grep -qF '3 USB device(s) beyond the root hub' <<<"$out"
check "full tree: row 10 names the CH340 tty" grep -qF 'WCH tty: ttyUSB0' <<<"$out"

out=$(arrival SAWBONES_KERNEL=6.12.47)
expect_row "kernel 6.12" "$out" 1 "needs a human"
out=$(arrival SAWBONES_KERNEL=7.0.0)
expect_row "kernel 7.0" "$out" 1 "pass"
out=$(arrival SAWBONES_KERNEL=custom)
expect_row "a kernel version it cannot parse" "$out" 1 "needs a human"
out=$(arrival SAWBONES_CONFIG="$WORK/none.txt")
expect_row "missing config.txt" "$out" 2 "fail"
grep -vx 'otg_mode=1' "$CONFIG" >"$WORK/no-usb.txt"
out=$(arrival SAWBONES_CONFIG="$WORK/no-usb.txt")
expect_row "config.txt without a USB host line" "$out" 2 "fail"
grep -vx 'dtparam=i2c_vc=on' "$CONFIG" >"$WORK/no-i2c-vc.txt"
out=$(arrival SAWBONES_CONFIG="$WORK/no-i2c-vc.txt")
expect_row "config.txt without i2c_vc" "$out" 2 "fail"
check "config.txt without i2c_vc: names the line" grep -qF 'missing: dtparam=i2c_vc=on' <<<"$out"

section "arrival-checks.sh: faults and an empty tree"
printf '0\n' >"$SYS/class/hwmon/hwmon0/fan1_input"
printf '75000\n' >"$SYS/class/thermal/thermal_zone0/temp"
printf 'rtc-other\n' >"$SYS/class/rtc/rtc0/name"
rm -r "$SYS/class/hwmon/hwmon1"
out=$(arrival)
expect_row "faults" "$out" 4 "fail"
expect_row "faults" "$out" 7 "fail"
expect_row "faults" "$out" 8 "fail"
expect_row "faults (KM003C on USB, no hwmon)" "$out" 9 "fail"
rm -r "$SYS/class/ieee80211/phy0"
out=$(arrival)
expect_row "ALFA on USB, no driver" "$out" 14 "fail"

EMPTY="$WORK/empty-sys"
mkdir -p "$EMPTY"
out=$(env SAWBONES_SYS="$EMPTY" SAWBONES_CONFIG="$CONFIG" SAWBONES_KERNEL=6.13.0 "$ARRIVAL")
check "empty tree: exits 0 with 22 rows" test "$(wc -l <<<"$out")" = 24
for want in "3 fail" "4 not present" "5 not present" "7 not present" "8 not present" "9 not present" \
    "10 not present" "11 not present" "13 not present" "14 not present"; do
    expect_row "empty tree" "$out" "${want%% *}" "${want#* }"
done

# ---- summary -----------------------------------------------------------------

printf '\n| Section | Passed | Failed |\n| --- | ---: | ---: |\n'
for s in "${SECTIONS[@]}"; do
    printf '| %s | %s | %s |\n' "$s" "${SECTION_PASS[$s]}" "${SECTION_FAIL[$s]}"
done
printf '| **Total** | **%s** | **%s** |\n' "$PASSED" "$FAILED"
[ "$FAILED" -eq 0 ]
