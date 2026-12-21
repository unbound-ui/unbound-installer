//! `unbound-installer-ui`：基于 Unbound-UI 的曜石极光剧场（Obsidian Split）图形安装向导与无头状态机。
//!
//! - [`view_model`] 提供与渲染解耦的纯 Rust 向导状态机 [`WizardViewModel`]；
//! - [`i18n`] 提供多语言国际化支持（[`Language`] 与 [`UiStrings`]）；
//! - [`extension`] 提供 L2 向导页面覆写与自定义步骤扩展接缝（[`WizardExtension`] 与 [`CustomPageSpec`]）；
//! - [`aurora_stage`] 提供左侧深曜石双色极光品牌舞台与极简章节导轨；
//! - [`app`] 提供基于 `unbound-app`、`unbound-widgets` 与 `unbound-platform` 的向导应用壳 [`InstallerApp`] 与启动入口 [`run_installer_gui`]。

pub mod app;
mod aurora_stage;
pub mod extension;
pub mod i18n;
pub mod view_model;
pub mod visual_scene;

pub use unbound_app::splash::SplashConfig;

pub use crate::app::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, DefaultDirResolverFn, EVT_DRAIN_QUEUE,
    GuiLaunchConfig, InstallWorkerFn, InstallerApp, InstallerState, LaunchAppFn,
    UninstallSizeScannerFn, WorkerCompletion, WorkerDoneFn, keys, parse_hex_accent,
    run_installer_gui,
};
pub use crate::extension::{CustomPageSpec, WizardExtension};
pub use crate::i18n::{Language, UiStrings};
pub use crate::view_model::{UninstallScanState, WizardPage, WizardViewModel, format_bytes};
pub use crate::visual_scene::{build_visual_scene_app, parse_visual_scene, run_visual_scene_gui};
