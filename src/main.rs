//! `unbound-installer` 双模式自包含安装运行时 Stub 入口。

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    unbound_installer::run_from_env().into()
}
