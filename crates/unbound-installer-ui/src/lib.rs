pub mod app;
mod editorial_theme;
pub mod extension;
pub mod i18n;
pub mod view_model;
pub mod visual_scene;

pub use unbound_app::crash;
pub use unbound_app::splash::SplashConfig;

pub use crate::app::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, DefaultDirResolverFn, EVT_DRAIN_QUEUE,
    GuiLaunchConfig, InstallWorkerFn, InstallerApp, InstallerState, LaunchAppFn,
    UninstallSizeScannerFn, WorkerCompletion, WorkerDoneFn, keys, parse_hex_accent,
    run_installer_gui,
};
pub use crate::extension::{CustomPageSpec, WizardExtension};
pub use crate::i18n::{Locale, UiStrings};
pub use crate::view_model::{UninstallScanState, WizardPage, WizardViewModel, format_bytes};
pub use crate::visual_scene::{build_visual_scene_app, parse_visual_scene, run_visual_scene_gui};
