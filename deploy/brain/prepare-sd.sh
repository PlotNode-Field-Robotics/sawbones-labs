#!/usr/bin/env bash
# prepare-sd.sh: set up a freshly flashed Raspberry Pi OS microSD card for the
# S.A.W. bench brain (CM4 on a Waveshare CM4-IO-BASE-B). Run it on the Mac or a
# Linux box with the card's boot partition mounted.
#
# Usage:
#   prepare-sd.sh [--user NAME] [--usb-dwc2] [--dry-run] BOOT_DIR HOSTNAME PUBKEY_FILE
#
#   BOOT_DIR     the mounted boot partition (on a Mac usually /Volumes/bootfs)
#   HOSTNAME     the name the brain will use, for example saw-brain
#   PUBKEY_FILE  an SSH PUBLIC key file (ends in .pub). Never a private key.
#   --user NAME  the first user's name (default: saw)
#   --usb-dwc2   Plan B for USB: turn on dtoverlay=dwc2,dr_mode=host and put a #
#                in front of the stock otg_mode=1 line (see config.txt.fragment)
#   --dry-run    print what would be written; change nothing
#
# What it does, all inside BOOT_DIR and nowhere else:
#   1. Checks BOOT_DIR looks like a Raspberry Pi boot partition with a CM4
#      device tree, and that the image uses cloud-init (Raspberry Pi OS
#      released 24 November 2025 or later).
#   2. Writes cloud-init user-data: hostname, one user who logs in with the
#      given SSH key only (no password), SSH server on.
#      Source: https://www.raspberrypi.com/news/cloud-init-on-raspberry-pi-os/
#   3. Writes cloud-init network-config: wired Ethernet (eth0) with DHCP. First
#      boot is over Ethernet. No Wi-Fi is set up and no Wi-Fi password is taken.
#   4. Appends config.txt.fragment to config.txt between marker lines. Running
#      the script again replaces that block instead of adding a second copy.
#   The first time it changes user-data, network-config or config.txt it keeps
#   the original beside it as <name>.sawbones-orig (written through a temporary
#   file; it refuses to run if a backup name is a symbolic link).
#
# Older images without cloud-init used an empty "ssh" file and a userconf.txt
# with a password hash (https://www.raspberrypi.com/documentation/computers/getting-started.html).
# That path cannot install an SSH key without touching the root file system, so
# this script refuses such images: flash a current Raspberry Pi OS Lite (64-bit).
#
# Written for bash 3.2 (macOS) and later. No sed -i, no GNU-only flags.

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd -P)
FRAGMENT="$SCRIPT_DIR/config.txt.fragment"
BEGIN_MARK='# >>> sawbones bench brain >>>'
END_MARK='# <<< sawbones bench brain <<<'

USER_NAME=saw
USB_DWC2=0
DRY_RUN=0

die() {
    printf 'prepare-sd: %s\n' "$1" >&2
    exit 1
}

usage() {
    sed -n '5,15p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --user)
            [ $# -ge 2 ] || die "--user needs a name"
            USER_NAME=$2
            shift 2
            ;;
        --usb-dwc2) USB_DWC2=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        -h | --help) usage ;;
        --) shift; break ;;
        -*) die "unknown option: $1" ;;
        *) break ;;
    esac
done

[ $# -eq 3 ] || usage
BOOT_ARG=$1
HOST_NAME=$2
KEY_FILE=$3

# ---- check the arguments -----------------------------------------------------

# Hostname: one DNS label, letters, digits and hyphens, 1 to 63 characters.
printf '%s' "$HOST_NAME" | grep -Eq '^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$' \
    || die "hostname must be letters, digits and hyphens (1-63), not starting or ending with a hyphen"

# Username rules from the Raspberry Pi documentation: starts with a letter,
# lowercase letters, digits, underscores and hyphens, at most 31 characters.
printf '%s' "$USER_NAME" | grep -Eq '^[a-z][a-z0-9_-]{0,30}$' \
    || die "user name must start with a lowercase letter and use only a-z, 0-9, _ and - (max 31)"
case "$USER_NAME" in
    root | daemon | bin | sys | sync | games | man | lp | mail | news | uucp | proxy | www-data | backup | nobody | sawbones)
        die "user name '$USER_NAME' is reserved" ;;
esac

[ -f "$KEY_FILE" ] || die "public key file not found"
[ -r "$KEY_FILE" ] || die "public key file not readable"
if grep -q 'PRIVATE KEY' "$KEY_FILE"; then
    die "that is a PRIVATE key. Give the .pub file instead, and keep the private key secret"
fi
# Exactly one non-empty line.
KEY_LINES=$(grep -c '[^[:space:]]' "$KEY_FILE" || true)
[ "$KEY_LINES" = "1" ] || die "public key file must hold exactly one key line"
KEY_LINE=$(grep '[^[:space:]]' "$KEY_FILE" | tr -d '\r')
# Keep only the key type and the base64 body. The comment (often user@host) is
# dropped so nothing odd ends up in the YAML.
KEY_TYPE=$(printf '%s\n' "$KEY_LINE" | awk '{print $1}')
KEY_BODY=$(printf '%s\n' "$KEY_LINE" | awk '{print $2}')
case "$KEY_TYPE" in
    ssh-ed25519 | ssh-rsa | ecdsa-sha2-nistp256 | ecdsa-sha2-nistp384 | ecdsa-sha2-nistp521 | \
        sk-ssh-ed25519@openssh.com | sk-ecdsa-sha2-nistp256@openssh.com) ;;
    *) die "unrecognised public key type (expected ssh-ed25519 or similar)" ;;
esac
printf '%s' "$KEY_BODY" | grep -Eq '^[A-Za-z0-9+/]{40,}={0,3}$' \
    || die "public key body does not look like base64"

# ---- check the boot partition ------------------------------------------------

[ -d "$BOOT_ARG" ] || die "boot partition path is not a directory"
BOOT=$(cd "$BOOT_ARG" && pwd -P)
[ "$BOOT" != "/" ] || die "refusing to use / as the boot partition"

for f in config.txt cmdline.txt start4.elf bcm2711-rpi-cm4.dtb; do
    [ -f "$BOOT/$f" ] || die "$f missing: this does not look like a Raspberry Pi boot partition for a CM4"
done
[ -d "$BOOT/overlays" ] || die "overlays/ missing: this does not look like a Raspberry Pi boot partition"
for o in i2c-rtc.dtbo i2c-fan.dtbo dwc2.dtbo; do
    [ -f "$BOOT/overlays/$o" ] || die "overlays/$o missing: image too old or incomplete"
done
[ -f "$BOOT/meta-data" ] \
    || die "no cloud-init meta-data on the card: flash Raspberry Pi OS Lite (64-bit) released 24 November 2025 or later"
[ -r "$FRAGMENT" ] || die "config.txt.fragment not found next to this script"

# Every file we write must be a plain file (or absent) directly in $BOOT.
for f in config.txt user-data network-config; do
    if [ -L "$BOOT/$f" ]; then die "$f is a symbolic link; refusing"; fi
    if [ -e "$BOOT/$f" ] && [ ! -f "$BOOT/$f" ]; then die "$f is not a plain file; refusing"; fi
done

# The backup of each original is <name>.sawbones-orig. It must be absent or a
# plain file. A symbolic link there (a dangling one reads as "absent" to
# `[ -e ]`) could send the copy outside the card on a file system that has
# links, so refuse before anything is written. #323.
for f in config.txt user-data network-config; do
    if [ -L "$BOOT/$f.sawbones-orig" ]; then die "$f.sawbones-orig is a symbolic link; refusing"; fi
    if [ -e "$BOOT/$f.sawbones-orig" ] && [ ! -f "$BOOT/$f.sawbones-orig" ]; then
        die "$f.sawbones-orig is not a plain file; refusing"
    fi
done

# ---- build the new contents in memory ----------------------------------------

USER_DATA=$(cat <<EOF
#cloud-config
# Written by sawbones-labs deploy/brain/prepare-sd.sh.
# Format: https://www.raspberrypi.com/news/cloud-init-on-raspberry-pi-os/
hostname: $HOST_NAME
manage_etc_hosts: true

users:
  - name: $USER_NAME
    groups: users,adm,dialout,plugdev,netdev,video,gpio,i2c,spi,sudo
    shell: /bin/bash
    # No password at all: log in with the SSH key only.
    lock_passwd: true
    ssh_authorized_keys:
      - $KEY_TYPE $KEY_BODY
    # With no password, sudo cannot ask for one.
    sudo: ALL=(ALL) NOPASSWD:ALL

# Raspberry Pi OS option: turn the SSH server on at first boot.
enable_ssh: true
# Keys only, no password logins over SSH.
ssh_pwauth: false
EOF
)

NETWORK_CONFIG=$(cat <<'EOF'
# Written by sawbones-labs deploy/brain/prepare-sd.sh.
# First boot is over wired Ethernet with DHCP. Wi-Fi is set up later, by hand,
# on the brain itself, so no Wi-Fi password is ever written to this card by us.
# Format: Netplan version 2, https://www.raspberrypi.com/news/cloud-init-on-raspberry-pi-os/
network:
  version: 2
  renderer: NetworkManager
  ethernets:
    eth0:
      dhcp4: true
      optional: true
EOF
)

# The fragment, with the DWC2 line turned on for Plan B.
if [ "$USB_DWC2" = 1 ]; then
    FRAG_TEXT=$(awk '{ if ($0 == "#dtoverlay=dwc2,dr_mode=host") print "dtoverlay=dwc2,dr_mode=host"; else print }' "$FRAGMENT")
else
    FRAG_TEXT=$(cat "$FRAGMENT")
fi
printf '%s\n' "$FRAG_TEXT" | head -n 1 | grep -qxF "$BEGIN_MARK" || die "fragment does not start with the begin marker"
printf '%s\n' "$FRAG_TEXT" | tail -n 1 | grep -qxF "$END_MARK" || die "fragment does not end with the end marker"

# config.txt without any earlier copy of our block, then the block.
BEGINS=$(grep -cxF "$BEGIN_MARK" "$BOOT/config.txt" || true)
ENDS=$(grep -cxF "$END_MARK" "$BOOT/config.txt" || true)
[ "$BEGINS" = "$ENDS" ] || die "config.txt has an unmatched sawbones marker; fix it by hand"
CONFIG_TEXT=$(awk -v b="$BEGIN_MARK" -v e="$END_MARK" '
    $0 == b { skip = 1; next }
    $0 == e { skip = 0; next }
    !skip { print }
' "$BOOT/config.txt" | tr -d '\r')
OTG_OFF='#otg_mode=1  # off: sawbones --usb-dwc2'
if [ "$USB_DWC2" = 1 ]; then
    CONFIG_TEXT=$(printf '%s\n' "$CONFIG_TEXT" | awk -v off="$OTG_OFF" '{ if ($0 == "otg_mode=1") print off; else print }')
else
    # Undo an earlier --usb-dwc2 run, so USB is never left with neither controller.
    CONFIG_TEXT=$(printf '%s\n' "$CONFIG_TEXT" | awk -v off="$OTG_OFF" '{ if ($0 == off) print "otg_mode=1"; else print }')
fi
# Drop trailing blank lines so repeated runs give identical files.
CONFIG_TEXT=$(printf '%s\n' "$CONFIG_TEXT" | awk 'NF { for (i = 0; i < blank; i++) print ""; blank = 0; print; next } { blank++ }')
CONFIG_TEXT=$(printf '%s\n\n%s' "$CONFIG_TEXT" "$FRAG_TEXT")

# ---- write -------------------------------------------------------------------

# write_file NAME CONTENT: replace $BOOT/NAME atomically, keeping the first
# original as NAME.sawbones-orig. Never writes outside $BOOT.
write_file() {
    name=$1
    content=$2
    target="$BOOT/$name"
    if [ -f "$target" ] && [ "$(cat "$target")" = "$content" ]; then
        printf 'unchanged  %s\n' "$name"
        return 0
    fi
    if [ "$DRY_RUN" = 1 ]; then
        printf '=== would write %s ===\n%s\n' "$name" "$content"
        return 0
    fi
    if [ -f "$target" ] && [ ! -e "$target.sawbones-orig" ]; then
        # Re-check at the point of use, then copy to a temporary file and move
        # it into place, so a link is never followed and a half-copied backup
        # never carries the final name.
        if [ -L "$target.sawbones-orig" ]; then die "$name.sawbones-orig is a symbolic link; refusing"; fi
        btmp=$(mktemp "$BOOT/.sawbones.XXXXXX")
        cp -p "$target" "$btmp"
        mv -f "$btmp" "$target.sawbones-orig"
    fi
    tmp=$(mktemp "$BOOT/.sawbones.XXXXXX")
    printf '%s\n' "$content" >"$tmp"
    mv -f "$tmp" "$target"
    printf 'wrote      %s\n' "$name"
}

write_file user-data "$USER_DATA"
write_file network-config "$NETWORK_CONFIG"
write_file config.txt "$CONFIG_TEXT"

if [ "$DRY_RUN" = 0 ]; then
    sync
fi
cat <<EOF

Done. Next:
  1. Eject the card, put it in the CM4 carrier, plug in Ethernet.
  2. Fan connected? Then power on. First boot takes a few minutes.
  3. From the Mac: ssh $USER_NAME@$HOST_NAME.local
EOF
