//! `unbound-installer`：面向 Windows 的双模式自包含安装框架 SDK 与运行时 Stub。
//!
//! 本根包既作为统一 SDK 导出四大内部子库（`core`、`pack`、`win`、`ui`），
//! 又提供支持图形向导与无头静默 CLI 双模式的完整安装运行时调度器（[`runtime`]）。

pub use unbound_installer_core as core;
pub use unbound_installer_pack as pack;
pub use unbound_installer_ui as ui;
pub use unbound_installer_win as win;

pub mod runtime;

pub use crate::runtime::{
    detect_uninstall_launch, is_uninstaller_executable, prepare_gui_launch_config,
    resolve_package_path, run_from_env, run_with_adapter,
};
