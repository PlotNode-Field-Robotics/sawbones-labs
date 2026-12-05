//! The OWON meter driver, built into a binary of this package for the
//! tests (`tests/owon_meter.rs`). The code is the production driver's
//! (`saw_driver_owon_xdm::cli_main`), not a copy.

fn main() -> std::process::ExitCode {
    saw_driver_owon_xdm::cli_main()
}
