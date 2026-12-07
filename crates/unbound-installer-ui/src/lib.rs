//! `unbound-installer-ui`：基于 Unbound-UI 的 Win11 Fluent 图形安装向导与无头状态机。
//!
//! - [`view_model`] 提供与渲染解耦的纯 Rust 向导状态机 [`WizardViewModel`]；
//! - [`i18n`] 提供多语言国际化支持（[`Language`] 与 [`UiStrings`]）；
//! - [`app`] 提供基于 `unbound-app`、`unbound-widgets` 与 `unbound-platform` 的 Fluent 向导应用壳 [`InstallerApp`] 与启动入口 [`run_installer_gui`]。

pub mod app;
pub mod i18n;
pub mod view_model;

pub use crate::app::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, DefaultDirResolverFn, EVT_DRAIN_QUEUE,
    GuiLaunchConfig, InstallWorkerFn, InstallerApp, InstallerState, LaunchAppFn, WorkerCompletion,
    WorkerDoneFn, keys, parse_hex_accent, run_installer_gui,
};
pub use crate::i18n::{Language, UiStrings};
pub use crate::view_model::{WizardPage, WizardViewModel, format_bytes};
