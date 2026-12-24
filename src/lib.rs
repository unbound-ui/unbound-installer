//! `unbound-installer`：跨平台双模式自包含安装框架统一 SDK 与运行时 Stub。
//!
//! 本根包既作为统一 SDK 导出内部子库（`core`、`pack`、`win` 及可选的 `ui`），
//! 又通过 [`InstallerRuntime`] 与 [`InstallerRuntimeBuilder`] 提供支持
//! 零代码默认轨（L1）、向导/事务扩展（L2）与完全自定义 GUI（L3）的完整安装运行时调度器。

pub use unbound_installer_core as core;
pub use unbound_installer_pack as pack;
#[cfg(feature = "gui")]
pub use unbound_installer_ui as ui;
pub use unbound_installer_win as win;

pub mod runtime;

pub use crate::runtime::{
    GuiRunnerFn, InstallerRuntime, InstallerRuntimeBuilder, RuntimeLaunchContext,
    detect_uninstall_launch, is_uninstaller_executable, resolve_package_path, run_from_env,
    run_with_adapter,
};
#[cfg(feature = "gui")]
pub use crate::runtime::{
    install_installer_crash_runtime, prepare_gui_launch_config, resolve_installer_crash_dir,
    select_installer_crash_preset,
};
