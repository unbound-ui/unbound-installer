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
