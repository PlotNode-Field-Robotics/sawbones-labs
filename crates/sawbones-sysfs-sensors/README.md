# sawbones-sysfs-sensors

Read-only readers for the sensors on the bench computer's 40-pin header: the Sensirion SHT45, DS18B20 probes, a DHT22, and a Kionix KXTJ3-1057 accelerometer. Each uses a stock Linux driver and reads its attribute files under `/sys` through `sawbones_instrument::sysfs`. There is no I2C, GPIO or 1-Wire code in this crate, and it never writes to a sysfs file.

**Status: provisional, and not yet run against real hardware.** The parts arrive 8 to 12 December 2026. Each fact below is marked:

- **Verified from source**: read in kernel source, kernel documentation or a datasheet. The URL is in the table or in the module documentation in `src/`.
- **To verify**: from memory, from the usual practice, or about a particular breakout board. These become arrival-day checks.

The sensors are 3.3 V parts on a 3.3 V header. Never connect any of them to the 5 V pins.

## What each reader reports

| Reader | Quantities (`source_id` is `<id>/<quantity>`) | Units | Value text |
|---|---|---|---|
| `Sht45` | `temp`, `humidity_relative` | `°C`, `%` | millidegrees and milli-percent as three decimals, for example `23.456` |
| `Ds18b20` | `temp` | `°C` | the same, one reader per `28-*` directory |
| `Dht22` | `temp`, `humidity_relative` | `°C`, `%` | the same |
| `KionixAccel` | `accel_x`, `accel_y`, `accel_z` | `m/s^2` | count times scale, exact (see below) |

Every observation has `Transport::Sysfs` provenance (directory, attribute, bytes as read), no trust tier, and `HostReceive` timestamp quality with a stated bound. The bounds (2 s for the SHT45 and DHT22, 1 s for the DS18B20 and accelerometer) are operator choices, set with `with_uncertainty_ns`.

### Accelerometer units: exact metres per second squared

Each axis is `raw * in_accel_scale` in `m/s^2`, computed with integers on decimal text (`1000 * 0.019163 = 19.163000`). Chosen over "raw counts plus scale" because the product is exact, one value with one unit is what the readings schema and `corroborate` expect, it stays right when the range changes (the scale is read on every poll), and the provenance keeps the raw count and the scale text anyway. The scale is the driver's rounded table value, so exact arithmetic does not make the result more accurate than the sensor. The IIO ABI states the unit after scaling is m/s^2 (verified from source: `Documentation/ABI/testing/sysfs-bus-iio`).

### What is not a reading

| Case | Result |
|---|---|
| DS18B20 `85000` (the power-up value) | `Rejected`. A probe truly at exactly 85.000 is dropped too. |
| DS18B20 `w1_slave` line ending `NO`, or CRC that does not match the nine bytes | `Malformed` |
| DS18B20 empty `temperature` file (the kernel's way to say the conversion failed) | `Malformed` |
| Any value outside the sensor's range (see `src/`) | `Malformed` |
| `EIO` or `ETIMEDOUT` from a DHT22 read (expected now and then) | `Io`, counted as a link error |
| A wrong driver `name`, or a name that changes between `identify` calls | `Malformed` or `IdentityChanged` (latched: the reader stops serving) |

One poll is one health event. If some channels read and some fail, the readings are returned and the first failure is counted.

## SHT45 (I2C, driver `sht4x`, hwmon)

| Item | Value | Status |
|---|---|---|
| Bus and pins | I2C1: SDA is GPIO2 (pin 3), SCL is GPIO3 (pin 5), 3V3 pin 1 (or 17), GND pin 9 (or 6) | pins verified from <https://pinout.xyz/>; that these are the Mini Base Board (B)'s header pins: to verify |
| Pull-ups | Needed on SDA and SCL. Raspberry Pi boards fit fixed pull-ups on GPIO2 and 3, and many breakouts add more | to verify on the Mini Base Board (B) and the breakout (measure SDA to 3V3 with the meter, power off) |
| Enable the bus | `dtparam=i2c_arm=on` in `config.txt` | verified from the Raspberry Pi overlays README (`i2c_arm`) |
| Bind the driver | `dtoverlay=i2c-sensor,sht4x` (address 0x44 by default, 0x45 with `addr=0x45`) | verified from the same README |
| Or bind at run time | `echo sht4x 0x44 > /sys/bus/i2c/devices/i2c-1/new_device` | mechanism verified from `Documentation/i2c/instantiating-devices.rst`; the bus number: to verify |
| Address | 0x44 | verified from <https://docs.kernel.org/hwmon/sht4x.html>; the address of the breakout in hand: to verify |
| hwmon name | `sht4x` (the temperature-only SHT4x variant shows as `sts4x` and is refused) | verified from `drivers/hwmon/sht4x.c` |
| Attributes | `temp1_input` in millidegrees, `humidity1_input` in milli-percent | verified from the kernel doc above |
| Supply | 3.3 V | the breakout's regulator and level shifting: to verify |

The reader never touches `heater_enable`, `heater_power`, `heater_time` or `update_interval`.

## DS18B20 probes (1-Wire, driver `w1_therm`)

| Item | Value | Status |
|---|---|---|
| Bus and pins | DQ on GPIO4 (pin 7), VDD to 3V3 pin 1 (or 17), GND pin 9 | pins verified from <https://pinout.xyz/>; header pins on the Mini Base Board (B): to verify |
| Pull-up | 4.7 kohm from DQ to 3.3 V, one for the whole bus. The overlay's `pullup` parameter is "now enabled by default (ignored)", so the pin is not driven high by a resistor of ours | the 4.7 kohm value: to verify against the datasheet; the overlay text verified from the overlays README |
| Bind the driver | `dtoverlay=w1-gpio` (default `gpiopin=4`). `w1-gpio-pullup` only if a GPIO drives an external pull-up. On a Pi 5 the overlays are `w1-gpio-pi5` and `w1-gpio-pullup-pi5` | verified from the overlays README; whether the CM4 uses the plain overlay: to verify |
| Modules | `w1_gpio` and `w1_therm` load on demand | to verify |
| Devices | `/sys/bus/w1/devices/28-<12 hex digits>/` (the family code and serial), one per probe | name form: to verify on the device; family code 0x28 verified from `drivers/w1/slaves/w1_therm.c` |
| Attributes | `temperature` (millidegrees, may be empty during a conversion) and `w1_slave` (two lines, `crc=.. YES` or `NO`, then `t=`) | verified from `Documentation/w1/slaves/w1_therm.rst`; the exact separator in the `w1_slave` first line: to verify |
| Power | External (three-wire). Parasite power is not wired here | `ext_power` reads 1 for external power (verified from the same doc) |

The 1-Wire id is the serial. The GX20MH01 and counterfeits share family 0x28, so the reader records the model only as `w1-family-28`. `Ds18b20Source` picks `temperature`, `w1_slave` or automatic (the first, then the second if missing). The reader never writes `resolution`, `conv_time` or the EEPROM.

## DHT22 / AM2302 (one wire of its own, driver `dht11`, IIO)

| Item | Value | Status |
|---|---|---|
| Bus and pins | DATA on GPIO17 (pin 11), VCC to 3V3 pin 17, GND pin 14. GPIO17 avoids the default pin 4 that `w1-gpio` uses | pins verified from <https://pinout.xyz/>; header pins on the Mini Base Board (B): to verify |
| Pull-up | A pull-up from DATA to 3.3 V of a few kilohms. Most three-pin modules fit one | to verify against the datasheet and the module in hand |
| Bind the driver | `dtoverlay=dht11,gpiopin=17` (the overlay also covers the DHT22; default `gpiopin` is 4) | verified from the overlays README |
| IIO name | The platform device name. The reader requires it to start with `dht11` | to verify on the device |
| Attributes | `in_temp_input` in millidegrees, `in_humidityrelative_input` in milli-percent | units verified from the IIO ABI document; the exact file names on the device: to verify |
| Failures | `-EIO` (lost edge, checksum), `-ETIMEDOUT` (too few edges), `-EAGAIN` (timer resolution). The driver caches a good read for 2 seconds | verified from `drivers/iio/humidity/dht11.c` |
| Supply | 3.3 V | the 3.3 V range of the part: to verify against the datasheet |

The driver times pulses with GPIO interrupts, so a read now and then fails. That is a counted link error (`link_errors`) and the next poll tries again.

## KXTJ3-1057 accelerometer (I2C, IIO `kxcjk-1013`)

| Item | Value | Status |
|---|---|---|
| Bus and pins | I2C1 as for the SHT45, on the same two wires | pins verified from <https://pinout.xyz/> |
| Address | 0x0E with the ADDR pin to GND, 0x0F with ADDR to IO_VDD. It does not clash with the SHT45 at 0x44 | verified from the KXTJ3-1057 datasheet (<https://cdn.sparkfun.com/assets/c/e/a/5/c/KXTJ3-1057.pdf>); how the breakout straps ADDR: to verify |
| Supply | VDD 1.71 to 3.6 V, absolute maximum 3.63 V. 3.3 V only, never 5 V | verified from the datasheet; the breakout may add a regulator or level shifter: to verify |
| Driver | `kxcjk-1013` has ids `kxcjk1013`, `kxtj21009`, `kxcj91008`, `kxtf9`, `kx023-1025`. **There is no KXTJ3 id.** | verified from `drivers/iio/accel/kxcjk-1013.c` |
| Bind at run time | `echo kxtj21009 0x0e > /sys/bus/i2c/devices/i2c-1/new_device`, or the same with `kxcjk1013`. The `i2c-sensor` overlay has no Kionix entry | the mechanism is verified; **whether the KXTJ3 works under either id is unverified** (the registers WHO_AM_I at 0x0F and output from 0x06 match, but the WHO_AM_I value is 0x35 against the KXTJ2's expected 0x09, and the driver only logs it) |
| Attributes | `in_accel_x_raw`, `in_accel_y_raw`, `in_accel_z_raw` (signed, 12 bit in a 16-bit word) and a shared `in_accel_scale` | verified from the driver source and the IIO ABI document |
| Scale table | `0.009582`, `0.019163`, `0.038326` for 2 g, 4 g and 8 g; 4 g after reset | verified from the driver source; that a KXTJ3 uses the same range bits: to verify |
| IIO name | The matched I2C id, so `kxcjk1013` or `kxtj21009`. The reader accepts those two | verified from the driver source |

Arrival-day sanity check for the accelerometer: at rest, flat, one axis should read about 9.8 m/s^2 (at the 2 g range, a count near 1024 times 0.009582).

## Discovery

`discover_ds18b20(dir)` lists `28-*` directories (exactly `28-` and twelve lowercase hex digits; `w1_bus_master1` and other names are skipped). `discover_sht4x(dir)` lists hwmon directories named `sht4x`. `discover_dht22(dir)` and `discover_accelerometers(dir)` list `iio:device*` directories by name. The hwmon and IIO numbers change between boots, so find by name, not by number. Pass `W1_DEVICES_DIR`, `HWMON_CLASS_DIR` or `IIO_DEVICES_DIR` on the real machine and a temporary directory in tests.

## Tests

Tests build fake sysfs trees in the system temporary directory (synthetic values only). They cover normal and negative values, the DS18B20 `85000` and `crc=.. NO` cases, missing and unreadable attributes (a directory where a file is expected gives the same read error as a dead device), junk, non-UTF-8 and control characters, several probes, boundary values for every range check, and the accelerometer scale multiplication at the 12-bit and 16-bit extremes for each driver scale.
