#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    unbound_installer::InstallerRuntime::default()
        .run_from_env()
        .into()
}
