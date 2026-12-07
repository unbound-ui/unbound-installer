//! `unbound-installer` 双模式自包含安装运行时 Stub 入口。

use std::process::ExitCode;

fn main() -> ExitCode {
    unbound_installer::run_from_env().into()
}
