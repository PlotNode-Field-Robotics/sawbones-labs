#!/usr/bin/env bash
# arrival-checks.sh: run ON the bench brain. Prints one markdown table row per
# arrival check, with a result of: pass, fail, not present, or needs a human.
#
# Read-only. Needs no root. It reads /sys, /proc and config.txt, and runs
# `iw` and `i2cdetect` only to read: `iw phy ... info` is a query, and
# `i2cdetect -r` uses the SMBus READ-byte probe (its default for most addresses
# is a quick WRITE probe, which this script avoids on purpose). It sends nothing
# to any instrument: it never opens a serial port, never talks to the meter, the
# KM003C, the Pinecil or the solar tap, and starts no scan.
# It does NOT run `ethtool --cable-test`, because that drops the Ethernet link
# (and with it the SSH session); it prints the command for a person instead.
#
# Every row starts with a stable KEY. The tick-list in docs/bench-mvp-bringup.md
# uses the same keys, so a result is matched by key, never by row number.
# Keep the keys in step with that table when you add or rename a row.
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
    # row KEY CHECK RESULT DETAIL. Pipes in the detail would break the table.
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

printf '| Key | Check | Result | Detail |\n'
printf '| --- | --- | --- | --- |\n'

# 1. Kernel release against 6.13 (in-kernel rtw88 driver for the ALFA's RTL8812AU).
k_major=${KERNEL%%.*}
k_rest=${KERNEL#*.}
k_minor=${k_rest%%[!0-9]*}
if [[ "$k_major" =~ ^[0-9]+$ ]] && [[ "$k_minor" =~ ^[0-9]+$ ]]; then
    if [ "$k_major" -gt 6 ] || { [ "$k_major" -eq 6 ] && [ "$k_minor" -ge 13 ]; }; then
        row KERNEL "Kernel 6.13 or later (ALFA in-kernel driver)" pass "uname -r: $KERNEL"
    else
        row KERNEL "Kernel 6.13 or later (ALFA in-kernel driver)" "needs a human" "uname -r: $KERNEL; the ALFA needs the DKMS driver or a newer kernel"
    fi
else
    row KERNEL "Kernel 6.13 or later (ALFA in-kernel driver)" "needs a human" "could not parse: $KERNEL"
fi

# 2. config.txt lines.
if [ ! -r "$CONFIG" ]; then
    row CONFIG_LINES "config.txt lines present" fail "cannot read $CONFIG"
else
    missing=''
    for l in dtparam=i2c_arm=on dtparam=i2c_vc=on \
        dtoverlay=i2c-rtc,pcf85063a,i2c_csi_dsi \
        dtoverlay=i2c-fan,emc2301,i2c_csi_dsi,midtemp=45000,maxtemp=65000; do
        config_has "$l" || missing="$missing $l"
    done
    if config_has "otg_mode=1"; then usb=otg_mode=1; elif config_has "dtoverlay=dwc2,dr_mode=host"; then usb=dwc2; else usb=none; fi
    if [ -z "$missing" ] && [ "$usb" != none ]; then
        row CONFIG_LINES "config.txt lines present" pass "USB host via $usb"
    elif [ -z "$missing" ]; then
        row CONFIG_LINES "config.txt lines present" fail "no USB host line (otg_mode=1 or dwc2)"
    else
        row CONFIG_LINES "config.txt lines present" fail "missing:$missing"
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
    row USB_HOST "USB host: devices enumerate" pass "$n_usb USB device(s) beyond the root hub"
else
    row USB_HOST "USB host: devices enumerate" fail "no USB devices; try Plan B (--usb-dwc2) in the runbook"
fi

# 4. RTC.
rtc_name=$(read_first "$SYS/class/rtc/rtc0/name")
if [ -z "$rtc_name" ]; then
    row RTC "RTC PCF85063A present" "not present" "no /sys/class/rtc/rtc0"
elif [[ "$rtc_name" == *pcf85063* ]]; then
    row RTC "RTC PCF85063A present" pass "rtc0: $rtc_name, $(read_first "$SYS/class/rtc/rtc0/date") $(read_first "$SYS/class/rtc/rtc0/time") UTC; keeping time with power off needs the CR1220 (a human checks)"
else
    row RTC "RTC PCF85063A present" fail "rtc0 is $rtc_name"
fi

# I2C_FAN and I2C_RTC. I2C bus 10: fan controller at 0x2f, RTC at 0x51.
# First the kernel's own view (no bus traffic). Only if a driver is not bound,
# and i2cdetect exists and the bus is readable, probe that one address with a
# read probe (-r), never the default write probe.
i2c_check() {
    local id=$1 addr=$2 label=$3 node="$SYS/bus/i2c/devices/10-00$2"
    if [ -e "$node/driver" ]; then
        local drv
        drv=$(cd "$node/driver" && pwd -P)
        row "$id" "$label on i2c-10 at 0x$addr" pass "driver ${drv##*/} bound"
    elif command -v i2cdetect >/dev/null 2>&1 && [ -r /dev/i2c-10 ] && [ -w /dev/i2c-10 ] && [ -z "${SAWBONES_SYS:-}" ]; then
        # -r: SMBus read-byte probe. Without it, i2cdetect uses a quick WRITE
        # at most addresses (0x2f included), which is not "read only".
        # Source: i2cdetect(8), options -q and -r.
        if i2cdetect -y -r 10 "0x$addr" "0x$addr" 2>/dev/null | grep -Eq "(^| )($addr|UU)( |$)"; then
            row "$id" "$label on i2c-10 at 0x$addr" fail "chip answers but no driver: check the overlay line"
        else
            row "$id" "$label on i2c-10 at 0x$addr" "not present" "no answer at 0x$addr"
        fi
    else
        row "$id" "$label on i2c-10 at 0x$addr" "not present" "no driver bound; i2cdetect not run (missing, or no access to /dev/i2c-10)"
    fi
}
i2c_check I2C_FAN 2f "Fan controller EMC2301"
i2c_check I2C_RTC 51 "RTC PCF85063A"

# FAN_RPM. The brain crate accepts these hwmon names for the fan controller
# (crates/sawbones-brain, FAN_HWMON_NAMES): keep the two lists identical.
fan=''
fan_name=''
for n in emc2305 emc2301 emc2302 emc2303; do
    if fan=$(hwmon_dir "$n"); then fan_name=$n; break; fi
done
if [ -n "$fan_name" ]; then
    rpm=$(read_first "$fan/fan1_input")
    if [[ "$rpm" =~ ^[0-9]+$ ]] && [ "$rpm" -gt 0 ]; then
        row FAN_RPM "Fan turning" pass "hwmon $fan_name, fan1_input: $rpm RPM"
    else
        row FAN_RPM "Fan turning" fail "hwmon $fan_name, fan1_input: ${rpm:-unreadable}; power off and check the fan plug"
    fi
else
    row FAN_RPM "Fan turning" "not present" "no hwmon named emc2305, emc2301, emc2302 or emc2303"
fi

# 8. CPU temperature (for the record).
t=$(read_first "$SYS/class/thermal/thermal_zone0/temp")
if [[ "$t" =~ ^[0-9]+$ ]]; then
    tc=$((t / 1000))
    if [ "$tc" -lt 70 ]; then
        row CPU_TEMP "CPU temperature under 70 C" pass "$tc C"
    else
        row CPU_TEMP "CPU temperature under 70 C" fail "$tc C: check the heatsink and fan"
    fi
else
    row CPU_TEMP "CPU temperature under 70 C" "not present" "no thermal_zone0"
fi

# 9. KM003C as powerz.
if pz=$(hwmon_dir powerz); then
    v=$(read_first "$pz/in0_input")
    i=$(read_first "$pz/curr1_input")
    row KM003C "KM003C under hwmon as powerz" pass "${pz##*/}: VBUS in0_input=${v:-?} mV, IBUS curr1_input=${i:-?} mA; cross-check with the meter (a human)"
elif usb_ids_present 5fc9 0063; then
    row KM003C "KM003C under hwmon as powerz" fail "USB 5fc9:0063 seen but no powerz hwmon; is the powerz module loaded?"
else
    row KM003C "KM003C under hwmon as powerz" "not present" "no USB 5fc9:0063"
fi

# 10. CH340 tty (the meter's data port; ESP32 boards may also be CH340).
ch=$(tty_with_vendor 1a86)
if [ -n "$ch" ]; then
    row CH340_TTY "CH340 serial port (meter)" pass "WCH tty: $ch; which one is the meter is a human check"
else
    row CH340_TTY "CH340 serial port (meter)" "not present" "no ttyUSB/ttyACM from vendor 1a86"
fi

# 11. Solar tap adapter.
ft=$(tty_with_vendor 0403)
if [ -n "$ft" ]; then
    row SOLAR_ADAPTER "Waveshare isolated RS adapter" pass "FTDI tty: $ft"
else
    row SOLAR_ADAPTER "Waveshare isolated RS adapter" "not present" "no FTDI tty (if it is the CH343G version it shows as CH340_TTY)"
fi

# 12. /dev/sawbones names from the udev rules.
if [ -d /dev/sawbones ] && [ -z "${SAWBONES_SYS:-}" ]; then
    names=''
    for n in /dev/sawbones/*; do [ -e "$n" ] && names="$names${n##*/} "; done
    row UDEV_NAMES "udev names under /dev/sawbones" pass "${names:-empty}"
else
    row UDEV_NAMES "udev names under /dev/sawbones" "not present" "rules not installed or no device plugged in"
fi

# 13. Ethernet cable test.
if [ -d "$SYS/class/net/eth0" ]; then
    spd=$(read_first "$SYS/class/net/eth0/speed" 2>/dev/null || true)
    row CABLE_TEST "ethtool --cable-test supported" "needs a human" "eth0 link ${spd:-?} Mb/s. Over Wi-Fi or a local console only (it drops the link): sudo ethtool --cable-test eth0"
else
    row CABLE_TEST "ethtool --cable-test supported" "not present" "no eth0"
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
            row ALFA_MONITOR "ALFA monitor mode" pass "$alfa_phy lists monitor mode (a capture still needs a human check)"
        else
            row ALFA_MONITOR "ALFA monitor mode" fail "$alfa_phy does not list monitor mode"
        fi
    else
        row ALFA_MONITOR "ALFA monitor mode" "needs a human" "$alfa_phy found; iw not installed: sudo apt install iw"
    fi
elif usb_ids_present 0bda 8812; then
    row ALFA_MONITOR "ALFA monitor mode" fail "USB 0bda:8812 seen but no wireless driver bound (see KERNEL)"
else
    row ALFA_MONITOR "ALFA monitor mode" "not present" "ALFA not plugged in"
fi

# ---- Reader "to verify" lists that a script can check (conventions rule 10) ---
# Each of these only reads /sys or tests that a file exists.

# RPI_VOLT: the under-voltage flag. On the shipped kernel only this hwmon node
# is expected (sawbones-brain, throttle module); the rest of get_throttled is not.
if rv=$(hwmon_dir rpi_volt); then
    al=$(read_first "$rv/in0_lcrit_alarm")
    row RPI_VOLT "Under-voltage flag: hwmon rpi_volt in0_lcrit_alarm" pass "${rv##*/}: in0_lcrit_alarm=${al:-unreadable} (1 means under-voltage seen)"
else
    row RPI_VOLT "Under-voltage flag: hwmon rpi_volt in0_lcrit_alarm" "not present" "no hwmon named rpi_volt: the brain reader has no under-voltage flag"
fi

# THROTTLE_FILE: the older get_throttled file (unverified on 6.12).
if [ -e "$SYS/devices/platform/soc/soc:firmware/get_throttled" ]; then
    row THROTTLE_FILE "get_throttled file under the firmware device" pass "present (unexpected on 6.12: record its contents)"
else
    row THROTTLE_FILE "get_throttled file under the firmware device" "not present" "not expected on 6.12 (to verify): only the under-voltage flag is expected to be readable"
fi

# SHT4X: the SHT45 under hwmon.
if sh=$(hwmon_dir sht4x); then
    row SHT4X "SHT45 under hwmon as sht4x" pass "${sh##*/}"
else
    row SHT4X "SHT45 under hwmon as sht4x" "not present" "no hwmon named sht4x (overlay line in config.txt, sensor wired, address 0x44)"
fi

# W1_PROBES: DS18B20 probes on the 1-Wire bus.
n_w1=0
for d in "$SYS"/bus/w1/devices/28-*; do
    [ -e "$d" ] && n_w1=$((n_w1 + 1))
done
if [ "$n_w1" -gt 0 ]; then
    row W1_PROBES "DS18B20 probes on the 1-Wire bus" pass "$n_w1 probe(s) under bus/w1/devices"
else
    row W1_PROBES "DS18B20 probes on the 1-Wire bus" "not present" "no 28-* device (w1-gpio overlay is off by default; needs the 4.7 kOhm pull-up)"
fi

# DHT22 and ACCEL: IIO devices, by driver name.
dht=''
acc=''
for d in "$SYS"/bus/iio/devices/iio:device*; do
    [ -e "$d/name" ] || continue
    nm=$(read_first "$d/name")
    case "$nm" in
        dht11*) dht="$dht ${d##*/}" ;;
        kxcjk1013 | kxtj21009) acc="$acc ${d##*/}" ;;
    esac
done
if [ -n "$dht" ]; then
    row DHT22 "DHT22 under IIO as dht11" pass "${dht# }"
else
    row DHT22 "DHT22 under IIO as dht11" "not present" "no IIO device named dht11* (overlay is off by default)"
fi
if [ -n "$acc" ]; then
    row KXTJ3_BOUND "KXTJ3 accelerometer bound under IIO" pass "${acc# }; whether its readings are right (about 9.8 m/s^2 on one axis, flat) is a human check"
else
    row KXTJ3_BOUND "KXTJ3 accelerometer bound under IIO" "not present" "not bound; the stock driver has no KXTJ3 id and its identity register may not match (to verify)"
fi

# BT_ADAPTER: Bluetooth adapter known to the kernel (the Pinecil path).
if [ -e "$SYS/class/bluetooth/hci0" ]; then
    row BT_ADAPTER "Bluetooth adapter hci0" pass "present; the iron must still be made known to BlueZ (see PINECIL_KNOWN)"
else
    row BT_ADAPTER "Bluetooth adapter hci0" "not present" "no hci0 under class/bluetooth"
fi

# TOOL_*: the absolute paths the host's readers are built with.
# sawbones-netcheck allows /usr/sbin/ethtool, /usr/bin/iperf3, /usr/sbin/iw;
# sawbones-pinecil runs /usr/bin/busctl. A different path means the reader needs
# a different configuration, so record it.
tool_row() {
    local key=$1 path=$2
    if [ -x "$path" ]; then
        row "$key" "$path is installed" pass "executable"
    else
        row "$key" "$path is installed" "not present" "not at that path (command -v: $(command -v "${path##*/}" 2>/dev/null || echo none))"
    fi
}
tool_row TOOL_ETHTOOL /usr/sbin/ethtool
tool_row TOOL_IPERF3 /usr/bin/iperf3
tool_row TOOL_IW /usr/sbin/iw
tool_row TOOL_BUSCTL /usr/bin/busctl

# ---- Checks only a person can do ---------------------------------------------
row METER_IDN "Meter answers *IDN? through the isolator" "needs a human" "first meter step in the runbook (sends a query; not done by this script)"
row METER_GROUND "Meter data ground vs COM terminal" "needs a human" "ohms from the USB-B shell to COM, isolator out, meter on battery"
row S2PI_FAN_FIT "S2Pi fan plug and voltage fit the 5 V header" "needs a human" "before power-on"
row PD_TRIGGER_OUT "PD trigger output: screw terminals or pads" "needs a human" "look at the board"
row PINECIL_IRONOS "Pinecil IronOS 2.21 or later" "needs a human" "on the Pinecil's menu"
row RESISTOR_5K1 "Resistor kit has 5.1 kOhm" "needs a human" "measure one on the meter"
row REF_CABLES "Every new reference cable carries data" "needs a human" "cable steps in the runbook"
row CR1220 "CR1220 fitted, clock kept over a power-off" "needs a human" "coin cell not yet bought"
row CABLE_TEST_PI5 "ethtool --cable-test on the Pi 5" "needs a human" "run on the Pi 5 over Wi-Fi or a local console; it drops the link"
row METER_MODE_CHANGE "Meter changes function on command (OK or nOK), and the reader sees the change" "needs a human" "the least certain part of the meter protocol; a person confirms on the meter display"
row METER_CHARGE_NOISE "Meter charging port connected while measuring: extra noise" "needs a human" "compare readings with and without it"
row KM003C_VS_METER "KM003C VBUS agrees with the meter" "needs a human" "ten pairs over a minute, then the difference"
row KM003C_PD_DATA "KM003C PD and e-marker data reachable over its data port" "needs a human" "the kernel driver does not expose them"
row PINECIL_KNOWN "Pinecil known to BlueZ, then readable through busctl" "needs a human" "manual scan, pairing by the owner if needed, then one read; the script starts no scan"
row PINECIL_LONG_READ "Pinecil bulk read returns all 56 bytes in one ReadValue" "needs a human" "no offset option should be needed"
row BUS_GROUP "Service user may call org.bluez on the system bus (group needed)" "needs a human" "Debian: the bluetooth group, to verify"
row ESP32_RESET "Opening an ESP32 port resets the board" "needs a human" "DTR and RTS rise on open; watch the board"
row SERIAL_8N1 "Each serial adapter accepts 8N1 at the rates used" "needs a human" "read-back of the rate within 2 percent"
row SERIAL_HANGUP "Unplugging an adapter mid-read gives a hang-up error" "needs a human" "not a silent stream of timeouts"
row ESP32_CHIPS "Which USB chip each ESP32 board uses" "needs a human" "lsusb"
row LD2410_LINE "LD2410C line settings (256000 8N1, 3.3 V) and frame rate" "needs a human" "vendor claim about 10 frames a second"
row SENSOR_WIRING "Sensor header pins, pull-ups and breakout addresses" "needs a human" "SHT45 0x44, DS18B20 4.7 kOhm, DHT22 pull-up, KXTJ3 address strap"
row SOLAR_PORTS "Solar port pins, ground check, receive only" "needs a human" "last step of the runbook; the inverter and battery ports are listen-only, always"
