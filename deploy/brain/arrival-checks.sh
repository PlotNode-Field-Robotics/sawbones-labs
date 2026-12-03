#!/usr/bin/env bash
# arrival-checks.sh: run ON the bench brain. Prints one markdown table row per
# arrival check, with a result of: pass, fail, not present, or needs a human.
#
# Read-only. Needs no root. It reads /sys, /proc and config.txt, and runs
# `iw` and `i2cdetect` only to read. It sends nothing to any instrument: it never
# opens a serial port, never talks to the meter, the KM003C or the solar tap.
# It does NOT run `ethtool --cable-test`, because that drops the Ethernet link
# (and with it the SSH session); it prints the command for a person instead.
#
# Usage:  ./arrival-checks.sh            (paste the table into the runbook)
# Optional: SAWBONES_SYS=/path/to/fake/sys SAWBONES_CONFIG=/path/config.txt
#           SAWBONES_KERNEL=6.12.47 for testing against a fake tree.

set -euo pipefail

SYS=${SAWBONES_SYS:-/sys}
KERNEL=${SAWBONES_KERNEL:-$(uname -r)}
if [ -n "${SAWBONES_CONFIG:-}" ]; then
    CONFIG=$SAWBONES_CONFIG
elif [ -r /boot/firmware/config.txt ]; then
    CONFIG=/boot/firmware/config.txt
else
    CONFIG=/boot/config.txt
fi

row() {
    # row ID CHECK RESULT DETAIL. Pipes in the detail would break the table.
    local detail=${4//|/\/}
    printf '| %s | %s | %s | %s |\n' "$1" "$2" "$3" "$detail"
}

# read_first FILE: first line of a sysfs file, or empty.
read_first() {
    local line=''
    if [ -r "$1" ]; then IFS= read -r line <"$1" || true; fi
    printf '%s' "$line"
}

# hwmon_dir NAME: the first /sys/class/hwmon/hwmonN whose name is NAME.
hwmon_dir() {
    local d
    for d in "$SYS"/class/hwmon/hwmon*; do
        [ -e "$d/name" ] || continue
        if [ "$(read_first "$d/name")" = "$1" ]; then
            printf '%s' "$d"
            return 0
        fi
    done
    return 1
}

# usb_ids_present VID PID: true if any USB device has these IDs.
usb_ids_present() {
    local d
    for d in "$SYS"/bus/usb/devices/*; do
        [ -r "$d/idVendor" ] || continue
        if [ "$(read_first "$d/idVendor")" = "$1" ] && [ "$(read_first "$d/idProduct")" = "$2" ]; then
            return 0
        fi
    done
    return 1
}

# tty_with_vendor VID: names of ttyUSB/ttyACM devices whose USB device has VID.
tty_with_vendor() {
    local t dev out=''
    for t in "$SYS"/class/tty/ttyUSB* "$SYS"/class/tty/ttyACM*; do
        [ -e "$t/device" ] || continue
        dev=$(cd "$t/device" 2>/dev/null && pwd -P) || continue
        while [ -n "$dev" ] && [ "$dev" != "/" ]; do
            if [ -r "$dev/idVendor" ]; then
                if [ "$(read_first "$dev/idVendor")" = "$1" ]; then out="$out ${t##*/}"; fi
                break
            fi
            dev=${dev%/*}
        done
    done
    printf '%s' "${out# }"
}

# config_has LINE: true if config.txt has LINE, not commented out.
config_has() {
    [ -r "$CONFIG" ] && grep -qxF "$1" "$CONFIG"
}

printf '| # | Check | Result | Detail |\n'
printf '| --- | --- | --- | --- |\n'

# 1. Kernel release against 6.13 (in-kernel rtw88 driver for the ALFA's RTL8812AU).
k_major=${KERNEL%%.*}
k_rest=${KERNEL#*.}
k_minor=${k_rest%%[!0-9]*}
if [[ "$k_major" =~ ^[0-9]+$ ]] && [[ "$k_minor" =~ ^[0-9]+$ ]]; then
    if [ "$k_major" -gt 6 ] || { [ "$k_major" -eq 6 ] && [ "$k_minor" -ge 13 ]; }; then
        row 1 "Kernel 6.13 or later (ALFA in-kernel driver)" pass "uname -r: $KERNEL"
    else
        row 1 "Kernel 6.13 or later (ALFA in-kernel driver)" "needs a human" "uname -r: $KERNEL; the ALFA needs the DKMS driver or a newer kernel"
    fi
else
    row 1 "Kernel 6.13 or later (ALFA in-kernel driver)" "needs a human" "could not parse: $KERNEL"
fi

# 2. config.txt lines.
if [ ! -r "$CONFIG" ]; then
    row 2 "config.txt lines present" fail "cannot read $CONFIG"
else
    missing=''
    for l in dtparam=i2c_arm=on dtparam=i2c_vc=on \
        dtoverlay=i2c-rtc,pcf85063a,i2c_csi_dsi \
        dtoverlay=i2c-fan,emc2301,i2c_csi_dsi,midtemp=45000,maxtemp=65000; do
        config_has "$l" || missing="$missing $l"
    done
    if config_has "otg_mode=1"; then usb=otg_mode=1; elif config_has "dtoverlay=dwc2,dr_mode=host"; then usb=dwc2; else usb=none; fi
    if [ -z "$missing" ] && [ "$usb" != none ]; then
        row 2 "config.txt lines present" pass "USB host via $usb"
    elif [ -z "$missing" ]; then
        row 2 "config.txt lines present" fail "no USB host line (otg_mode=1 or dwc2)"
    else
        row 2 "config.txt lines present" fail "missing:$missing"
    fi
fi

# 3. USB host works: any device beyond the root hubs.
n_usb=0
for d in "$SYS"/bus/usb/devices/*; do
    [ -r "$d/idVendor" ] || continue
    case "${d##*/}" in usb*) continue ;; esac # root hubs are usb1, usb2, ...
    n_usb=$((n_usb + 1))
done
if [ "$n_usb" -gt 0 ]; then
    row 3 "USB host: devices enumerate" pass "$n_usb USB device(s) beyond the root hub"
else
    row 3 "USB host: devices enumerate" fail "no USB devices; try Plan B (--usb-dwc2) in the runbook"
fi

# 4. RTC.
rtc_name=$(read_first "$SYS/class/rtc/rtc0/name")
if [ -z "$rtc_name" ]; then
    row 4 "RTC PCF85063A present" "not present" "no /sys/class/rtc/rtc0"
elif [[ "$rtc_name" == *pcf85063* ]]; then
    row 4 "RTC PCF85063A present" pass "rtc0: $rtc_name, $(read_first "$SYS/class/rtc/rtc0/date") $(read_first "$SYS/class/rtc/rtc0/time") UTC; keeping time with power off needs the CR1220 (a human checks)"
else
    row 4 "RTC PCF85063A present" fail "rtc0 is $rtc_name"
fi

# 5 and 6. I2C bus 10: fan controller at 0x2f, RTC at 0x51.
# First the kernel's own view (no bus traffic). Only if a driver is not bound,
# and i2cdetect exists and the bus is readable, probe that one address.
i2c_check() {
    local id=$1 addr=$2 label=$3 node="$SYS/bus/i2c/devices/10-00$2"
    if [ -e "$node/driver" ]; then
        local drv
        drv=$(cd "$node/driver" && pwd -P)
        row "$id" "$label on i2c-10 at 0x$addr" pass "driver ${drv##*/} bound"
    elif command -v i2cdetect >/dev/null 2>&1 && [ -r /dev/i2c-10 ] && [ -w /dev/i2c-10 ] && [ -z "${SAWBONES_SYS:-}" ]; then
        if i2cdetect -y 10 "0x$addr" "0x$addr" 2>/dev/null | grep -Eq "(^| )($addr|UU)( |$)"; then
            row "$id" "$label on i2c-10 at 0x$addr" fail "chip answers but no driver: check the overlay line"
        else
            row "$id" "$label on i2c-10 at 0x$addr" "not present" "no answer at 0x$addr"
        fi
    else
        row "$id" "$label on i2c-10 at 0x$addr" "not present" "no driver bound; i2cdetect not run (missing, or no access to /dev/i2c-10)"
    fi
}
i2c_check 5 2f "Fan controller EMC2301"
i2c_check 6 51 "RTC PCF85063A"

# 7. Fan RPM (emc2305 driver covers the EMC2301).
if fan=$(hwmon_dir emc2305); then
    rpm=$(read_first "$fan/fan1_input")
    if [[ "$rpm" =~ ^[0-9]+$ ]] && [ "$rpm" -gt 0 ]; then
        row 7 "Fan turning" pass "fan1_input: $rpm RPM"
    else
        row 7 "Fan turning" fail "fan1_input: ${rpm:-unreadable}; power off and check the fan plug"
    fi
else
    row 7 "Fan turning" "not present" "no hwmon named emc2305"
fi

# 8. CPU temperature (for the record).
t=$(read_first "$SYS/class/thermal/thermal_zone0/temp")
if [[ "$t" =~ ^[0-9]+$ ]]; then
    tc=$((t / 1000))
    if [ "$tc" -lt 70 ]; then
        row 8 "CPU temperature under 70 C" pass "$tc C"
    else
        row 8 "CPU temperature under 70 C" fail "$tc C: check the heatsink and fan"
    fi
else
    row 8 "CPU temperature under 70 C" "not present" "no thermal_zone0"
fi

# 9. KM003C as powerz.
if pz=$(hwmon_dir powerz); then
    v=$(read_first "$pz/in0_input")
    i=$(read_first "$pz/curr1_input")
    row 9 "KM003C under hwmon as powerz" pass "${pz##*/}: VBUS in0_input=${v:-?} mV, IBUS curr1_input=${i:-?} mA; cross-check with the meter (a human)"
elif usb_ids_present 5fc9 0063; then
    row 9 "KM003C under hwmon as powerz" fail "USB 5fc9:0063 seen but no powerz hwmon; is the powerz module loaded?"
else
    row 9 "KM003C under hwmon as powerz" "not present" "no USB 5fc9:0063"
fi

# 10. CH340 tty (the meter's data port; ESP32 boards may also be CH340).
ch=$(tty_with_vendor 1a86)
if [ -n "$ch" ]; then
    row 10 "CH340 serial port (meter)" pass "WCH tty: $ch; which one is the meter is a human check"
else
    row 10 "CH340 serial port (meter)" "not present" "no ttyUSB/ttyACM from vendor 1a86"
fi

# 11. Solar tap adapter.
ft=$(tty_with_vendor 0403)
if [ -n "$ft" ]; then
    row 11 "Waveshare isolated RS adapter" pass "FTDI tty: $ft"
else
    row 11 "Waveshare isolated RS adapter" "not present" "no FTDI tty (if it is the CH343G version it shows in row 10)"
fi

# 12. /dev/sawbones names from the udev rules.
if [ -d /dev/sawbones ] && [ -z "${SAWBONES_SYS:-}" ]; then
    names=''
    for n in /dev/sawbones/*; do [ -e "$n" ] && names="$names${n##*/} "; done
    row 12 "udev names under /dev/sawbones" pass "${names:-empty}"
else
    row 12 "udev names under /dev/sawbones" "not present" "rules not installed or no device plugged in"
fi

# 13. Ethernet cable test.
if [ -d "$SYS/class/net/eth0" ]; then
    spd=$(read_first "$SYS/class/net/eth0/speed" 2>/dev/null || true)
    row 13 "ethtool --cable-test supported" "needs a human" "eth0 link ${spd:-?} Mb/s. Over Wi-Fi or a local console only (it drops the link): sudo ethtool --cable-test eth0"
else
    row 13 "ethtool --cable-test supported" "not present" "no eth0"
fi

# 14. ALFA AWUS036AC and monitor mode.
alfa_phy=''
for p in "$SYS"/class/ieee80211/phy*; do
    [ -e "$p/device/driver" ] || continue
    drv=$(cd "$p/device/driver" && pwd -P)
    case "${drv##*/}" in *8812a*) alfa_phy=${p##*/} ;; esac
done
if [ -n "$alfa_phy" ]; then
    if command -v iw >/dev/null 2>&1 && [ -z "${SAWBONES_SYS:-}" ]; then
        if iw phy "$alfa_phy" info 2>/dev/null | awk '/Supported interface modes/{f=1;next} f&&/^\t\t\*/{print;next} f{exit}' | grep -q '\* monitor'; then
            row 14 "ALFA monitor mode" pass "$alfa_phy lists monitor mode (a capture still needs a human check)"
        else
            row 14 "ALFA monitor mode" fail "$alfa_phy does not list monitor mode"
        fi
    else
        row 14 "ALFA monitor mode" "needs a human" "$alfa_phy found; iw not installed: sudo apt install iw"
    fi
elif usb_ids_present 0bda 8812; then
    row 14 "ALFA monitor mode" fail "USB 0bda:8812 seen but no wireless driver bound (see row 1)"
else
    row 14 "ALFA monitor mode" "not present" "ALFA not plugged in"
fi

# 15 onward: checks only a person can do.
row 15 "Meter answers *IDN? through the isolator" "needs a human" "first meter step in the runbook (sends a query; not done by this script)"
row 16 "Meter data ground vs COM terminal" "needs a human" "ohms from the USB-B shell to COM, isolator out, meter on battery"
row 17 "S2Pi fan plug and voltage fit the 5 V header" "needs a human" "before power-on"
row 18 "PD trigger output: screw terminals or pads" "needs a human" "look at the board"
row 19 "Pinecil IronOS 2.21 or later" "needs a human" "on the Pinecil's menu"
row 20 "Resistor kit has 5.1 kOhm" "needs a human" "measure one on the meter"
row 21 "Every new reference cable carries data" "needs a human" "cable steps in the runbook"
row 22 "CR1220 fitted, clock kept over a power-off" "needs a human" "coin cell not yet bought"
