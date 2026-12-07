//! `unbound-installer-ui`：基于 Unbound-UI 的 Win11 Fluent 图形安装向导库。
//!
//! 本 crate 将无头向导状态机（[`WizardViewModel`]）与图形应用壳（[`InstallerApp`]）解耦，
//! 支持 Mica 背景材质、Win11 圆角无最大化标题栏、深浅色与强调色跟随系统、
//! 原生目录选择以及跨线程实时进度推送，并可在 Linux 与 Windows 上直接执行无头交互测试。

pub mod app;
pub mod view_model;

pub use crate::app::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, DefaultDirResolverFn, EVT_DRAIN_QUEUE,
    GuiLaunchConfig, InstallWorkerFn, InstallerApp, InstallerState, LaunchAppFn, WorkerCompletion,
    WorkerDoneFn, keys, parse_hex_accent, run_installer_gui,
};
pub use crate::view_model::{WizardPage, WizardViewModel, format_bytes};
