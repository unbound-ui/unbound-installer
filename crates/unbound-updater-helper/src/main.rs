//! 通用外部更新器执行体（`unbound-updater-helper`）。
//!
//! 极薄入口：直接委托 `unbound_updater_core::external_updater::run_cli` 执行等待宿主退出、
//! 原子文件替换、失败回滚、可选 `--skip-installer-version-sync` 安装回执同步与重启宿主。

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
