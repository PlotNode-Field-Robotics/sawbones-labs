//! # sawbones-pinecil: PROVISIONAL
//!
//! Read-only telemetry from a Pinecil V2 soldering iron (IronOS 2.21 or
//! later, which exposes live data over Bluetooth Low Energy), for the
//! Sawbones bench MVP. While the owner makes a practice joint, the agent
//! watches tip temperature, setpoint and power; the meter then checks the
//! joint.
//!
//! **Status.** Written from the IronOS source and documentation. **Nothing
//! here has been run against a real iron.** Hardware arrives 8 to 12
//! December 2026; every statement about the device's real behaviour is
//! "to verify" until then. The assumptions about the bulk payload are in the
//! notes of the `bulk` module source and in the hand-off report.
//!
//! ## What is here
//!
//! - [`Uuid128`] and the Pinecil V2 UUIDs ([`CHAR_BULK_LIVE_DATA`] and
//!   friends).
//! - [`parse_bulk`]: pure, panic-free decoder of the 56-byte bulk payload
//!   into [`BulkData`], with scaled accessors that return exact decimal text
//!   (integer arithmetic: 201 in a tenths field is `20.1`).
//! - [`GattSource`]: the one-method seam a Bluetooth backend implements, and
//!   [`ScriptedGatt`], its test double.
//! - [`BusctlGatt`]: the real backend. It talks to BlueZ by running
//!   `busctl` (no new crates), with a typed [`BluetoothAddress`] and
//!   [`AdapterName`], a private fixed-argument runner ([`ProcessRunner`],
//!   [`ScriptedRunner`] for tests) and [`list_known_pinecils`] to find the
//!   iron among BlueZ's known devices.
//! - [`Pinecil`]: an [`Instrument`](sawbones_instrument::Instrument) of kind
//!   `IronTelemetry`. `identify` reads build, serial and factory id; `poll`
//!   reads the bulk characteristic and returns eight observations
//!   (`<id>/tip`, `setpoint`, `handle`, `input`, `heater`,
//!   `tip_resistance`, `power_level`, `mode`; see the README for quantities
//!   and units). The first `poll`, and the first after any link error,
//!   identifies the iron before it serves readings.
//! - [`JointWatch`]: a pure detector that finds a joint as a power surge with
//!   a tip-temperature dip, and reports start, duration, lowest tip
//!   temperature and recovery time.
//!
//! ## What is not here
//!
//! - **No scanning, pairing or notifications.** The backend reads, and
//!   connects an already-known device; see the `busctl` module notes.
//! - **No writes.** There is no way to change a setting or the setpoint.
//!   (The iron has a read-only Bluetooth mode; setting it by hand makes the
//!   iron refuse writes too. To verify that reads still work in that mode;
//!   `Bluetooth.md` says they do.)
//! - **No trust tiers.** Observations carry none; the host decides. A lone
//!   iron stays unverified. Its tip temperature has no second instrument to
//!   agree with unless the K-type thermocouple on the meter is used, and the
//!   tip's own thermocouple is not an independent reference for itself.
//!
//! ## Backend options
//!
//! The reader needs `GattSource::read`: connect to the iron (advertises as
//! `Pinecil-XXXXXXX` and carries service `9eae1000-...`; scan for the
//! service, not the name) and read a characteristic with long-read support.
//! The bench computer is a CM4 with onboard Bluetooth running Linux, so
//! BlueZ is the stack. Options:
//!
//! | Option | Build cost | Notes |
//! |---|---|---|
//! | `bluer` (the BlueZ project's Rust bindings) | Pulls in the `dbus` crate over `libdbus-sys`, which has a `build.rs` and wants the C `libdbus` headers, plus macro and async crates not in `Cargo.lock`. Trips `deny.toml` and `ci/build-code-allowlist.txt`. | Most complete; async; heaviest. |
//! | `btleplug` | Cross-platform; its Linux backend sits on BlueZ over D-Bus, with `build.rs` crates and proc macros (`async-trait`) in the tree. Same supply-chain cost. | More than needed for one read-only device. |
//! | `zbus` (pure-Rust D-Bus) driving BlueZ directly | No C library, but `zbus_macros` is a proc macro and the tree is large. | Cleaner than libdbus; still new proc-macro and allow-list entries. |
//! | Shell out to `busctl` (systemd) calling `org.bluez.GattCharacteristic1.ReadValue`, with `bluetoothctl connect` for the link | Zero new crates: `std::process::Command` and a small parser for `busctl --json=short` output. | A process per read (a few milliseconds; fine for 2 to 5 Hz). Needs the characteristic's object path, found once with `GetManagedObjects`. The parser reads untrusted bytes, so it follows the same rules as everything else here. |
//! | ESP32 as a BLE-to-serial bridge | None on the host; a serial `Link` reader instead. | A small firmware project of its own (NimBLE central, a line protocol), but the owner has ESP32 boards on hand, and it keeps Bluetooth radio flakiness off the bench computer. |
//!
//! The crate dependency facts above are from memory of the crates'
//! manifests, not checked against the lockfile: run `cargo tree` and read
//! `deny.toml` before picking one.
//!
//! **Recommendation: shell out to `busctl` first.** It adds no dependency,
//! so it passes supply-chain checks with no protected-file change; it lives
//! entirely behind [`GattSource`], so a better backend can replace it later
//! without touching the decoder; and it is quick to try on arrival day. If
//! it proves slow or flaky (BlueZ connection handling is the usual trouble),
//! the ESP32 bridge is the fallback, because it moves the radio problem off
//! the bench computer. `bluer` is the choice only if the maintainers accept
//! the build-script cost. To verify on arrival: that BlueZ returns the full
//! 56 bytes in one `ReadValue` (a long read), and whether an `offset` option
//! is needed. (BlueZ's source reads with `bt_gatt_client_read_long_value`, so
//! none should be; the backend sends an empty options dictionary.)
//!
//! The owner chose the `busctl` route; it is now built as [`BusctlGatt`].
//!
//! ## What the host needs
//!
//! - **Bluetooth on the bench computer:** `bluetoothd` running, the adapter
//!   powered (`bluetoothctl power on`), `busctl` at `/usr/bin/busctl`
//!   ([`ProcessRunner::debian`]; otherwise [`ProcessRunner::new`]).
//! - **The iron known to BlueZ.** BlueZ lists a device only after its adapter
//!   saw it advertise. Run a scan by hand once (`bluetoothctl scan on`, then
//!   off), then call [`list_known_pinecils`] to find the address. Nothing in
//!   this crate starts a scan. Whether the iron needs pairing is to verify
//!   (IronOS documents none for reads).
//! - **The address is private.** Keep it in host configuration outside the
//!   repository. Pass it to [`BluetoothAddress::parse`] and give it only to
//!   [`BusctlGatt`]. `Pinecil::new` takes an operator's label for the iron
//!   (for example `pinecil-bench`) as its endpoint, which ends up in
//!   provenance `broker`; it refuses anything that looks like an address.
//! - **Permission to use the system bus.** The bench service user needs to
//!   be allowed to call `org.bluez` (on Debian, membership of the
//!   `bluetooth` group; to verify). A denied call shows as `Io`.
//! - **Wiring:** `Pinecil::new(id, "pinecil-bench", BusctlGatt::new(ProcessRunner::debian(),
//!   adapter, address), clock)`, then `identify()` once and `poll()` at 2 to
//!   5 Hz. Each call costs one `busctl` process (plus one `GetManagedObjects`
//!   after any failure that drops the path cache).
//! - **Export envelope.** Observations leave this crate without trust tiers;
//!   the host applies tiers and writes the approved export envelope.
//!
//! ## Trust and untrusted text
//!
//! The iron is a device on a radio link. Its build string is kept as
//! [`WorldText`](sawbones_reading::WorldText) and never put in an error
//! message; payloads that fail to decode are carried as hex text. The
//! decoder looks at bytes, never at text.
//!
//! Everything `busctl` prints (device names, error messages, JSON) is outside
//! text. It is parsed as bytes first, matched only against fixed fragments,
//! and kept as [`WorldText`](sawbones_reading::WorldText). Object paths that
//! BlueZ supplies must match `serviceNNNN/charNNNN` exactly before they are
//! used as a command argument, and they are passed as one argv entry with no
//! shell.

#![forbid(unsafe_code)]

mod address;
mod bulk;
mod busctl;
mod discover;
mod gatt;
mod joint;
mod pinecil;
mod runner;
mod uuid;

pub use address::{AdapterName, AddressError, BluetoothAddress};
pub use bulk::{parse_bulk, x10_text, BulkData, DecodeError, OperatingMode, PowerSource, BULK_LEN};
pub use busctl::{BusctlConfig, BusctlGatt, MAX_VALUE_BYTES};
pub use discover::{
    list_known_devices, list_known_pinecils, KnownDevice, MAX_LISTED_DEVICES, PINECIL_NAME_PREFIX,
};
pub use gatt::{GattSource, ScriptedGatt};
pub use joint::{
    JointOutcome, JointReport, JointSample, JointThresholds, JointWatch, ThresholdError, WatchError,
};
pub use pinecil::{
    Pinecil, BUILD_MAX_BYTES, CHANNELS as POLL_CHANNELS, DEFAULT_RECEIVE_UNCERTAINTY_NS,
    MODEL_LABEL,
};
pub use runner::{
    BusCommand, BusMethod, CommandRunner, Exit, PathNotAbsolute, ProcessRunner, RunError,
    RunLimits, RunOutput, ScriptedRunner,
};
pub use uuid::{
    Uuid128, UuidParseError, CHAR_BUILD, CHAR_BULK_LIVE_DATA, CHAR_DEVICE_ID, CHAR_DEVICE_SERIAL,
    SERVICE_BULK, SERVICE_LIVE, SERVICE_SETTINGS,
};
