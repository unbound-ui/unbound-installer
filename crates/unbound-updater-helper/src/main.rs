#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::process::ExitCode;

use unbound_updater_core::ExternalUpdaterOptions;
use unbound_updater_core::external_updater::run_cli;

fn main() -> ExitCode {
    run_cli(ExternalUpdaterOptions::new(
        "unbound-updater-helper",
        env!("CARGO_PKG_VERSION"),
    ))
}
