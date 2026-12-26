use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use unbound_abi::{Align, Dim, Edges, Justify, NodeFlags, RawNodeDesc};
use unbound_app::console_capture::{ConsoleCaptureConfig, install_console_capture};
use unbound_app::icon::AppIcon;
use unbound_app::notice_host::NoticeHostConfig;
use unbound_app::splash::{SplashConfig, SplashController, StartupHandle};
use unbound_app::window_runner::WindowedRunner;
use unbound_app::{
    AlertDialogAction, AlertDialogCheckbox, AlertDialogSeverity, AppContext, AppEvent,
    AppEventSender, AppKey, Application, ConfirmTone, DevToolsPolicy, DirtyFlags, EventOutcome,
    HostCapabilities, HostProfile, ScrollViewConfig, StandardAlertDialog, TimerToken,
    TitleBarSlots, ViewBuilder, WindowCommand,
};
use unbound_asset::AssetId;
use unbound_icons::FluentIcon;
use unbound_math::{Color, Rect, Vec2};
use unbound_platform::backend::PlatformWindow;
use unbound_platform::dialogs::{FileDialogConfig, pick_folder_async, save_file_async};
use unbound_platform::{
    WindowBackdropMaterial, WindowConfig, WindowCornerPreference, WindowPosition,
    system_prefers_dark_mode,
};
use unbound_theme::ThemeKind;
use unbound_widgets::{
    AlertDesc, BadgeDesc, ButtonDesc, ButtonSize, ButtonVariant, CheckBoxWithDescriptionDesc,
    CheckBoxWithDescriptionTone, CheckState, CheckboxDesc, ContextClose, ContextMenuState,
    ControlState, DedupPolicy, MenuDesc, MenuItem, NoticeEntry, NoticeManager, NoticeSeverity,
    PathPickerDesc, ProgressDesc, RichTextLineDesc, Severity, TerminalViewDesc, TextCtx,
    TitleBarBackdropMode, TitleBarDesc, UiWidget, WidgetInputEvent, WidgetOutput, WidgetReduceCtx,
    WidgetReduceOutcome, WindowCaptionLabels, WizardStep, WizardStepStatus, WizardStepsDesc,
    WizardStepsOverflow, append_subdir_if_missing,
};

use unbound_installer_core::{
    CancellationToken, ExistingInstallState, ExitCode, FnProgressSink, InstallAction,
    InstallOutcome, InstallProgress, InstallRequest, InstallScope, InstallerError,
    InstallerManifest, PathValidationCode, ProgressSink, Result, StorageCategory, SystemAdapter,
    ThemePreference, UninstallSizeBreakdown,
};

use crate::editorial_theme::{
    EditorialSurfaceColors, build_editorial_palettes, build_editorial_style_defaults,
    danger_cta_patch, editorial_surface_colors, primary_cta_patch,
};
use crate::extension::WizardExtension;
use crate::i18n::{Locale, UiStrings, detect_system_locale};
use crate::view_model::{UninstallScanState, WizardPage, WizardViewModel, format_bytes};

pub const DEFAULT_WINDOW_WIDTH: u32 = 860;

pub const DEFAULT_WINDOW_HEIGHT: u32 = 550;

pub(crate) const MIN_WINDOW_WIDTH: u32 = 660;

pub(crate) const MIN_WINDOW_HEIGHT: u32 = 450;

const OVERLAY_TITLE_BAR_HEIGHT: f32 = 36.0;

const MAINTENANCE_ACTION_BTN_MIN_WIDTH: f32 = 90.0;

pub const EVT_DRAIN_QUEUE: u64 = 1;

const PROGRESS_REDRAW_INTERVAL: Duration = Duration::from_millis(33);

const TREE_EXPAND_BTN_WIDTH: f32 = 34.0;

const TREE_EXPAND_BTN_HEIGHT: f32 = ButtonSize::Sm.height();

const MAX_COMPONENT_TREE_DEPTH: usize = 16;

pub mod keys {
    pub const HEADER: u64 = 100;
    pub const BODY: u64 = 110;
    pub const CONTENT_CARD: u64 = 111;
    pub const FOOTER: u64 = 120;
    pub const AURORA_STAGE: u64 = 130;
    pub const AURORA_RAIL: u64 = 131;

    pub const TITLE_APP_ICON: u64 = 150;
    pub const BTN_LANGUAGE: u64 = 151;
    pub const MENU_LANGUAGE: u64 = 152;
    pub const WELCOME_APP_ICON: u64 = 153;

    pub const BTN_BACK: u64 = 200;
    pub const BTN_NEXT: u64 = 201;
    pub const BTN_CANCEL: u64 = 202;
    pub const BTN_BROWSE: u64 = 400_002;
    pub const BTN_RETRY: u64 = 204;
    pub const BTN_FINISH: u64 = 205;
    pub const BTN_CLOSE_AND_RETRY: u64 = 206;

    pub const CHECK_LICENSE: u64 = 300;
    pub const CHECK_START_MENU_SHORTCUTS: u64 = 301;
    pub const CHECK_PATH: u64 = 302;
    pub const CHECK_LAUNCH: u64 = 303;
    pub const CHECK_REMOVE_CACHE: u64 = 304;
    pub const CHECK_REMOVE_DATA: u64 = 305;
    pub const CHECK_DESKTOP_SHORTCUTS: u64 = 306;

    pub const TREE_TOGGLE_EXPAND: u64 = 310;
    pub const TREE_CHECK_ALL: u64 = 311;

    pub const PATH_PICKER_INSTALL_DIR: u64 = 400;
    pub const INPUT_INSTALL_DIR: u64 = 400_001;
    pub const SCROLL_LICENSE: u64 = 401;
    pub const SCROLL_OPTIONS: u64 = 402;
    pub const SCROLL_LOGS: u64 = 403;
    pub const PROGRESS_BAR: u64 = 404;

    pub const SCOPE_USER: u64 = 500;
    pub const SCOPE_MACHINE: u64 = 501;

    pub const MAINT_UPGRADE: u64 = 600;
    pub const MAINT_REPAIR: u64 = 601;
    pub const MAINT_MODIFY: u64 = 602;
    pub const MAINT_UNINSTALL: u64 = 603;

    pub const COMPONENT_BASE: u64 = 1_000;
    pub const LOG_LINE_BASE: u64 = 2_000;
    pub const COMPONENT_EXPAND_BASE: u64 = 10_000;
    pub const COMPONENT_ROW_BASE: u64 = 11_000;
    pub const COMPONENT_SPACER_BASE: u64 = 12_000;
    pub const COMPONENT_SUBTREE_BASE: u64 = 13_000;

    pub const WIZARD_STEPS: u64 = 140;
    pub const FLOW_BADGE: u64 = 141;
    pub const DRAWER_TOGGLE: u64 = 142;
    pub const DRAWER_BODY: u64 = 143;

    pub const BTN_RESET_DEFAULTS: u64 = 207;
    pub const BTN_COPY_LICENSE: u64 = 208;
    pub const BTN_EXPORT_LICENSE: u64 = 209;
    pub const BTN_LOGS_COPY: u64 = 210;
    pub const BTN_LOGS_EXPORT: u64 = 211;
    pub const BTN_LOGS_FILTER_ALL: u64 = 212;
    pub const BTN_LOGS_FILTER_WARN: u64 = 213;
    pub const BTN_UNINSTALL_RESCAN: u64 = 214;
    pub const BTN_SCOPE_KEEP_CUSTOM: u64 = 215;
    pub const BTN_SCOPE_USE_DEFAULT: u64 = 216;
    pub const BTN_PREFLIGHT_RECHECK: u64 = 217;
    pub const BTN_PREFLIGHT_SWITCH_USER: u64 = 218;
    pub const BTN_PREFLIGHT_USE_DEFAULT: u64 = 219;
    pub const BTN_PREFLIGHT_CLOSE_PROCS: u64 = 220;

    pub const CHECK_DOWNGRADE_CONFIRM: u64 = 307;
    pub const CHECK_UNINSTALL_APP_LOCKED: u64 = 308;

    pub const DIALOG_WIPE_DATA: u64 = 700;
    pub const DIALOG_WIPE_DATA_CHECK: u64 = 701;
    pub const DIALOG_WIPE_DATA_CANCEL: u64 = 702;
    pub const DIALOG_WIPE_DATA_CONFIRM: u64 = 703;

    pub const DIALOG_CANCEL: u64 = 710;
    pub const DIALOG_CANCEL_KEEP: u64 = 711;
    pub const DIALOG_CANCEL_ABORT: u64 = 712;

    pub const NOTICE_HOST: u64 = 800;
}

#[derive(Debug, Clone)]
pub enum WorkerCompletion {
    Succeeded(Box<InstallOutcome>),
    Failed {
        message: String,
        rolled_back: bool,
        exit_code: ExitCode,
        running_processes: Vec<String>,
    },
}

pub type WorkerDoneFn = Box<dyn FnOnce(WorkerCompletion) + Send + 'static>;

pub type InstallWorkerFn = Arc<
    dyn Fn(InstallRequest, Arc<dyn ProgressSink>, CancellationToken, WorkerDoneFn) + Send + Sync,
>;

pub type DefaultDirResolverFn = Arc<dyn Fn(InstallScope) -> PathBuf + Send + Sync>;

pub type LaunchAppFn = Arc<dyn Fn(&InstallOutcome) + Send + Sync>;

pub type UninstallSizeScannerFn =
    Arc<dyn Fn(&Path) -> Result<UninstallSizeBreakdown> + Send + Sync>;

pub struct GuiLaunchConfig {
    pub manifest: InstallerManifest,
    pub existing_state: ExistingInstallState,
    pub default_dir: PathBuf,
    pub worker: InstallWorkerFn,
    pub default_dir_resolver: Option<DefaultDirResolverFn>,
    pub on_launch_app: Option<LaunchAppFn>,
    pub initial_action: Option<InstallAction>,
    pub uninstall_breakdown: Option<UninstallSizeBreakdown>,
    pub uninstall_size_scanner: Option<UninstallSizeScannerFn>,
    pub extension: Option<Arc<dyn WizardExtension>>,
    pub splash: Option<SplashConfig>,
    pub system: Option<Arc<dyn SystemAdapter>>,
}

#[derive(Debug, Clone)]
enum WorkerMessage {
    Progress(InstallProgress),
    Completed(WorkerCompletion),
    FolderPicked(PathBuf),
    UninstallBreakdownReady(Option<UninstallSizeBreakdown>),
    ExportFinished { success: bool, is_logs: bool },
}

fn enqueue_worker_message(
    queue: &Mutex<VecDeque<WorkerMessage>>,
    wake_pending: &AtomicBool,
    sender: Option<&AppEventSender>,
    msg: WorkerMessage,
) {
    {
        let mut guard = queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push_back(msg);
    }
    if let Some(tx) = sender
        && !wake_pending.swap(true, Ordering::AcqRel)
    {
        let _ = tx.send_custom(EVT_DRAIN_QUEUE, "");
    }
}

pub struct InstallerState {
    vm: WizardViewModel,
    current_theme: ThemeKind,
    language: Locale,
    lang_menu: ContextMenuState,
    app_icon_png: Option<Vec<u8>>,
    cancel_token: Option<CancellationToken>,
    worker_running: bool,
    dir_input_cache: String,
    shared_exit_code: Arc<Mutex<ExitCode>>,
    last_progress_paint_at: Option<Instant>,
    pending_progress_paint_timer: Option<TimerToken>,
}

impl InstallerState {
    #[must_use]
    pub const fn view_model(&self) -> &WizardViewModel {
        &self.vm
    }

    #[must_use]
    pub const fn current_theme(&self) -> ThemeKind {
        self.current_theme
    }

    #[must_use]
    pub const fn language(&self) -> Locale {
        self.language
    }

    pub fn set_language(&mut self, language: Locale) {
        self.language = language;
        unbound_widgets::set_global_locale(language);
    }

    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        *self
            .shared_exit_code
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_exit_code(&self, code: ExitCode) {
        let mut guard = self
            .shared_exit_code
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = code;
    }
}

impl Drop for InstallerState {
    fn drop(&mut self) {
        if self.worker_running
            && let Some(token) = &self.cancel_token
        {
            token.cancel();
        }
    }
}

#[derive(Clone)]
pub struct InstallerApp {
    initial_vm: WizardViewModel,
    initial_language: Locale,
    worker: InstallWorkerFn,
    default_dir_resolver: Option<DefaultDirResolverFn>,
    on_launch_app: Option<LaunchAppFn>,
    uninstall_size_scanner: Option<UninstallSizeScannerFn>,
    extension: Option<Arc<dyn WizardExtension>>,
    cached_icon_asset: Option<AssetId>,
    predecoded_icon_png: Option<Option<Vec<u8>>>,
    queue: Arc<Mutex<VecDeque<WorkerMessage>>>,
    wake_pending: Arc<AtomicBool>,
    shared_exit_code: Arc<Mutex<ExitCode>>,
    notice_manager: NoticeManager,
    next_notice_id: u64,
}

impl InstallerApp {
    #[must_use]
    pub fn new(config: GuiLaunchConfig) -> (Self, Arc<Mutex<ExitCode>>) {
        Self::new_with_language(config, detect_system_locale())
    }

    #[must_use]
    fn new_with_language(
        config: GuiLaunchConfig,
        initial_language: Locale,
    ) -> (Self, Arc<Mutex<ExitCode>>) {
        let default_sys = if config.system.is_none() {
            Some(unbound_installer_win::default_system_adapter())
        } else {
            None
        };
        let sys: &dyn SystemAdapter = match (&config.system, &default_sys) {
            (Some(s), _) => s.as_ref(),
            (None, Some(s)) => s.as_ref(),
            (None, None) => unreachable!(),
        };
        let mut vm = WizardViewModel::new_with_system(
            config.manifest,
            config.existing_state,
            config.default_dir,
            sys,
        );
        if let Some(breakdown) = config.uninstall_breakdown {
            vm.set_uninstall_breakdown(breakdown);
        }
        if let Some(action) = config.initial_action {
            vm.apply_initial_action(action);
        }
        if let Some(ext) = &config.extension {
            vm.set_custom_pages(ext.custom_pages());
        }
        let shared_exit_code = Arc::new(Mutex::new(ExitCode::Cancelled));
        let app = Self {
            initial_vm: vm,
            initial_language,
            worker: config.worker,
            default_dir_resolver: config.default_dir_resolver,
            on_launch_app: config.on_launch_app,
            uninstall_size_scanner: config.uninstall_size_scanner,
            extension: config.extension,
            cached_icon_asset: None,
            predecoded_icon_png: None,
            queue: Arc::new(Mutex::new(VecDeque::new())),
            wake_pending: Arc::new(AtomicBool::new(false)),
            shared_exit_code: Arc::clone(&shared_exit_code),
            notice_manager: NoticeManager::new(),
            next_notice_id: 1,
        };
        (app, shared_exit_code)
    }

    #[must_use]
    pub(crate) fn from_view_model(
        vm: WizardViewModel,
        worker: InstallWorkerFn,
        initial_language: Locale,
    ) -> (Self, Arc<Mutex<ExitCode>>) {
        let shared_exit_code = Arc::new(Mutex::new(ExitCode::Success));
        let app = Self {
            initial_vm: vm,
            initial_language,
            worker,
            default_dir_resolver: None,
            on_launch_app: None,
            uninstall_size_scanner: None,
            extension: None,
            cached_icon_asset: None,
            predecoded_icon_png: None,
            queue: Arc::new(Mutex::new(VecDeque::new())),
            wake_pending: Arc::new(AtomicBool::new(false)),
            shared_exit_code: Arc::clone(&shared_exit_code),
            notice_manager: NoticeManager::new(),
            next_notice_id: 1,
        };
        (app, shared_exit_code)
    }

    fn push_compact_pill(&mut self, title: impl Into<String>, severity: NoticeSeverity) {
        let id = self.next_notice_id;
        self.next_notice_id = self.next_notice_id.saturating_add(1);
        let entry = NoticeEntry::compact_pill(id, title)
            .with_severity(severity)
            .with_dedup("installer-feedback", DedupPolicy::ReplaceInPlace);
        let _ = self.notice_manager.push(entry);
    }

    #[must_use]
    fn with_predecoded_icon_png(mut self, icon_png: Option<Vec<u8>>) -> Self {
        self.predecoded_icon_png = Some(icon_png);
        self
    }

    #[must_use]
    pub const fn cached_icon_asset(&self) -> Option<AssetId> {
        self.cached_icon_asset
    }

    #[must_use]
    pub const fn with_language(mut self, language: Locale) -> Self {
        self.initial_language = language;
        self
    }

    pub fn enqueue_progress(&self, event: InstallProgress) {
        let mut guard = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push_back(WorkerMessage::Progress(event));
    }

    pub fn enqueue_completion(&self, completion: WorkerCompletion) {
        let mut guard = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push_back(WorkerMessage::Completed(completion));
    }

    pub fn enqueue_uninstall_breakdown(&self, breakdown: Option<UninstallSizeBreakdown>) {
        let mut guard = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push_back(WorkerMessage::UninstallBreakdownReady(breakdown));
    }

    fn start_uninstall_scan(&self, state: &mut InstallerState, ctx: &AppContext) {
        if state.vm.uninstall_breakdown().is_some()
            || state.vm.uninstall_scan_state() != UninstallScanState::Idle
        {
            return;
        }
        let Some(scanner) = self.uninstall_size_scanner.clone() else {
            return;
        };
        state.vm.mark_uninstall_scan_started();
        let install_dir = state.vm.install_dir().to_path_buf();
        let queue = Arc::clone(&self.queue);
        let wake_pending = Arc::clone(&self.wake_pending);
        let sender = ctx.event_sender();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scanner(&install_dir).ok()
            }))
            .ok()
            .flatten();
            enqueue_worker_message(
                &queue,
                &wake_pending,
                sender.as_ref(),
                WorkerMessage::UninstallBreakdownReady(result),
            );
        });
    }

    fn apply_manifest_theme(manifest: &InstallerManifest, ctx: &mut AppContext) {
        match manifest.theme.mode {
            ThemePreference::System => {
                ctx.follow_system_theme = true;
                let dark = system_prefers_dark_mode().unwrap_or(false);
                ctx.theme = if dark {
                    ThemeKind::Dark
                } else {
                    ThemeKind::Light
                };
            }
            ThemePreference::Light => {
                ctx.follow_system_theme = false;
                ctx.theme = ThemeKind::Light;
            }
            ThemePreference::Dark => {
                ctx.follow_system_theme = false;
                ctx.theme = ThemeKind::Dark;
            }
        }

        ctx.set_custom_palettes(build_editorial_palettes(
            manifest.theme.accent_color.as_deref(),
        ));
        ctx.set_widget_style_defaults(build_editorial_style_defaults());
    }

    fn extract_manifest_icon_png(manifest: &InstallerManifest) -> Option<Vec<u8>> {
        manifest.theme.icon_png_bytes().ok().flatten()
    }

    fn start_worker(&self, state: &mut InstallerState, ctx: &mut AppContext) {
        if state.worker_running {
            return;
        }
        state.worker_running = true;
        let cancel_token = CancellationToken::new();
        state.cancel_token = Some(cancel_token.clone());

        let request = state.vm.build_install_request();
        let queue_progress = Arc::clone(&self.queue);
        let queue_done = Arc::clone(&self.queue);
        let queue_panic = Arc::clone(&self.queue);
        let wake_progress = Arc::clone(&self.wake_pending);
        let wake_done = Arc::clone(&self.wake_pending);
        let wake_panic = Arc::clone(&self.wake_pending);
        let sender_progress = ctx.event_sender();
        let sender_done = ctx.event_sender();
        let sender_panic = ctx.event_sender();
        let done_sent = Arc::new(AtomicBool::new(false));
        let done_sent_cb = Arc::clone(&done_sent);

        let progress_sink: Arc<dyn ProgressSink> = Arc::new(FnProgressSink::new(move |ev| {
            enqueue_worker_message(
                &queue_progress,
                &wake_progress,
                sender_progress.as_ref(),
                WorkerMessage::Progress(ev),
            );
        }));

        let on_done: WorkerDoneFn = Box::new(move |completion| {
            if !done_sent_cb.swap(true, Ordering::SeqCst) {
                enqueue_worker_message(
                    &queue_done,
                    &wake_done,
                    sender_done.as_ref(),
                    WorkerMessage::Completed(completion),
                );
            }
        });

        let worker = Arc::clone(&self.worker);
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                worker(request, progress_sink, cancel_token, on_done);
            }));
            if let Err(payload) = result
                && !done_sent.swap(true, Ordering::SeqCst)
            {
                let panic_msg = if let Some(msg) = payload.downcast_ref::<&str>() {
                    (*msg).to_owned()
                } else if let Some(msg) = payload.downcast_ref::<String>() {
                    msg.clone()
                } else {
                    "unexpected panic in installer worker thread".to_owned()
                };
                enqueue_worker_message(
                    &queue_panic,
                    &wake_panic,
                    sender_panic.as_ref(),
                    WorkerMessage::Completed(WorkerCompletion::Failed {
                        message: format!("Installer worker panicked: {panic_msg}"),
                        rolled_back: false,
                        exit_code: ExitCode::GeneralError,
                        running_processes: Vec::new(),
                    }),
                );
            }
        });
    }

    fn drain_queue(&mut self, state: &mut InstallerState, ctx: &mut AppContext) -> DirtyFlags {
        self.wake_pending.store(false, Ordering::Release);
        let mut messages = {
            let mut guard = self
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        if messages.is_empty() {
            return DirtyFlags::NONE;
        }

        let mut immediate_paint = false;
        let mut had_progress = false;
        let mut progress_batch: Vec<InstallProgress> = Vec::new();

        while let Some(msg) = messages.pop_front() {
            match msg {
                WorkerMessage::Progress(event) => {
                    had_progress = true;
                    progress_batch.push(event);
                    while matches!(messages.front(), Some(WorkerMessage::Progress(_))) {
                        if let Some(WorkerMessage::Progress(next_ev)) = messages.pop_front() {
                            progress_batch.push(next_ev);
                        }
                    }
                    if state.vm.apply_progress_batch(progress_batch.drain(..)) {
                        immediate_paint = true;
                    }
                }
                WorkerMessage::Completed(WorkerCompletion::Succeeded(outcome)) => {
                    immediate_paint = true;
                    state.worker_running = false;
                    state.cancel_token = None;
                    state.set_exit_code(ExitCode::Success);
                    state.vm.finish_success(*outcome);
                }
                WorkerMessage::Completed(WorkerCompletion::Failed {
                    message,
                    rolled_back,
                    exit_code,
                    running_processes,
                }) => {
                    immediate_paint = true;
                    state.worker_running = false;
                    state.cancel_token = None;
                    state.set_exit_code(exit_code);
                    state
                        .vm
                        .finish_error_with_processes(message, rolled_back, running_processes);
                }
                WorkerMessage::FolderPicked(path) => {
                    immediate_paint = true;
                    let app_folder = sanitize_app_folder_name(&state.vm.manifest().app.name);
                    let raw = path.display().to_string();
                    let completed = append_subdir_if_missing(&raw, &app_folder);
                    state.vm.set_install_dir(&completed);
                    state.dir_input_cache.clone_from(&completed);
                    ctx.set_path_picker_value(keys::PATH_PICKER_INSTALL_DIR, completed);
                }
                WorkerMessage::UninstallBreakdownReady(Some(breakdown)) => {
                    immediate_paint = true;
                    state.vm.set_uninstall_breakdown(breakdown);
                }
                WorkerMessage::UninstallBreakdownReady(None) => {
                    immediate_paint = true;
                    state.vm.mark_uninstall_scan_failed();
                }
                WorkerMessage::ExportFinished { success, is_logs } => {
                    immediate_paint = true;
                    let s = UiStrings::for_locale(state.language);
                    if success {
                        let msg = if is_logs {
                            s.toast_logs_exported
                        } else {
                            s.toast_license_exported
                        };
                        self.push_compact_pill(msg, NoticeSeverity::Success);
                    } else {
                        self.push_compact_pill(s.toast_export_failed, NoticeSeverity::Error);
                    }
                }
            }
        }

        let now = Instant::now();
        if immediate_paint {
            state.last_progress_paint_at = Some(now);
            state.pending_progress_paint_timer = None;
            return DirtyFlags::PAINT;
        }

        if had_progress {
            if let Some(last) = state.last_progress_paint_at {
                let elapsed = now.saturating_duration_since(last);
                if elapsed < PROGRESS_REDRAW_INTERVAL {
                    if state.pending_progress_paint_timer.is_none() {
                        let remaining = PROGRESS_REDRAW_INTERVAL.saturating_sub(elapsed);
                        let token = ctx.set_timeout(remaining, |token| AppEvent::Timer { token });
                        state.pending_progress_paint_timer = Some(token);
                    }
                    return DirtyFlags::NONE;
                }
            }
            state.last_progress_paint_at = Some(now);
            state.pending_progress_paint_timer = None;
            return DirtyFlags::PAINT;
        }

        DirtyFlags::NONE
    }

    fn resolve_scope_dir(&self, manifest: &InstallerManifest, scope: InstallScope) -> PathBuf {
        if let Some(resolver) = &self.default_dir_resolver {
            resolver(scope)
        } else {
            PathBuf::from(manifest.default_dir_for_scope(scope))
        }
    }

    fn localized_page_title(page: WizardPage, s: &UiStrings) -> &'static str {
        match page {
            WizardPage::Welcome => s.page_welcome,
            WizardPage::Maintenance => s.page_maintenance,
            WizardPage::License => s.page_license,
            WizardPage::Options => s.page_options,
            WizardPage::UninstallConfirm => s.page_uninstall_confirm,
            WizardPage::Installing => s.page_installing,
            WizardPage::Complete => s.page_complete,
            WizardPage::Error => s.page_error,
        }
    }

    fn view_welcome(
        state: &InstallerState,
        lang: Locale,
        s: &UiStrings,
        colors: EditorialSurfaceColors,
        ui: &mut ViewBuilder<'_>,
    ) {
        let vm = &state.vm;
        let app = &vm.manifest().app;
        let welcome_title = vm
            .manifest()
            .theme
            .welcome_title
            .clone()
            .filter(|_| lang == Locale::EnUs)
            .unwrap_or_else(|| s.welcome_title(&app.name));
        let custom_welcome_subtitle = vm
            .manifest()
            .theme
            .welcome_subtitle
            .clone()
            .filter(|_| lang == Locale::EnUs);
        let estimated_size = format_bytes(vm.estimated_size_bytes());
        let scope_label = match vm.scope() {
            InstallScope::PerUser => s.scope_current_user,
            InstallScope::PerMachine => s.scope_all_users,
        };

        let mut root = RawNodeDesc::container().column().gap(14.0);
        root.width = Dim::percent(100.0);
        root.min_width = Dim::px(0.0);

        ui.container(keys::CONTENT_CARD, root, |v| {
            let mut intro = RawNodeDesc::container().column().gap(6.0);
            intro.width = Dim::percent(100.0);
            intro.min_width = Dim::px(0.0);
            v.container(1108, intro, |titles| {
                editorial_text_wrapped(titles, 1101, &welcome_title, 20.0, 600, colors.ink_1);
                if let Some(subtitle) = custom_welcome_subtitle.as_deref() {
                    editorial_text_wrapped(titles, 1102, subtitle, 13.0, 400, colors.ink_2);
                }
                if let Some(description) = app.description.as_deref() {
                    editorial_text_wrapped(titles, 1103, description, 12.5, 400, colors.ink_3);
                }
            });

            let mut spec_table = RawNodeDesc::container().column().gap(0.0);
            spec_table.width = Dim::percent(100.0);
            spec_table.min_width = Dim::px(0.0);
            v.container(1109, spec_table, |tbl| {
                editorial_hairline(tbl, 1110, colors.hairline);
                editorial_spec_row(
                    tbl,
                    1111,
                    s.welcome_version_label,
                    &format!("v{}", app.version),
                    colors.ink_3,
                    colors.ink_1,
                    true,
                    colors.hairline,
                );
                editorial_spec_row(
                    tbl,
                    1115,
                    s.publisher_label,
                    &app.publisher,
                    colors.ink_3,
                    colors.ink_1,
                    false,
                    colors.hairline,
                );
                editorial_spec_row(
                    tbl,
                    1119,
                    s.estimated_space_label,
                    &estimated_size,
                    colors.ink_3,
                    colors.signal,
                    true,
                    colors.hairline,
                );
                editorial_spec_row(
                    tbl,
                    1123,
                    s.scope_heading,
                    scope_label,
                    colors.ink_3,
                    colors.ink_1,
                    false,
                    colors.hairline,
                );
            });

            match vm.existing_state() {
                ExistingInstallState::NotInstalled => {
                    editorial_text_wrapped(
                        v,
                        1104,
                        s.welcome_default_guide,
                        12.5,
                        400,
                        colors.ink_3,
                    );
                }
                ExistingInstallState::UpgradeAvailable {
                    current, target, ..
                } => {
                    let msg = s.fmt_upgrade_available_message(current, target);
                    editorial_notice(
                        v,
                        1105,
                        colors.signal,
                        colors.subtle_plane,
                        s.alert_upgrade_title,
                        &msg,
                        colors,
                    );
                }
                ExistingInstallState::SameVersion { version, .. } => {
                    let msg = s.fmt_same_version_message(version);
                    editorial_notice(
                        v,
                        1106,
                        colors.signal,
                        colors.subtle_plane,
                        s.alert_same_version_title,
                        &msg,
                        colors,
                    );
                }
                ExistingInstallState::DowngradeDetected {
                    current, target, ..
                } => {
                    let msg = s.fmt_downgrade_detected_message(current, target);
                    v.alert(
                        1107,
                        AlertDesc::new(Rect::ZERO, Severity::Warning, s.alert_downgrade_title)
                            .with_message(format!("{msg}\n{}", s.downgrade_blocked_hint)),
                    );
                    controlled_checkbox(
                        v,
                        keys::CHECK_DOWNGRADE_CONFIRM,
                        CheckboxDesc::new(
                            Rect::ZERO,
                            s.fmt_downgrade_confirm_checkbox(current, target),
                        )
                        .with_checked(vm.downgrade_confirmed()),
                    );
                }
            }
        });
    }

    fn view_maintenance(
        vm: &WizardViewModel,
        s: &UiStrings,
        colors: EditorialSurfaceColors,
        ui: &mut ViewBuilder<'_>,
    ) {
        let actions = vm.available_maintenance_actions();
        let version_compare_text = match vm.existing_state() {
            ExistingInstallState::UpgradeAvailable {
                current, target, ..
            }
            | ExistingInstallState::DowngradeDetected {
                current, target, ..
            } => Some(format!("v{current}  →  v{target}")),
            ExistingInstallState::SameVersion { version, .. } => Some(format!("v{version}")),
            ExistingInstallState::NotInstalled => None,
        };

        ui.scroll_view(1209, ScrollViewConfig::vertical(), |sv| {
            let mut list = RawNodeDesc::container()
                .column()
                .gap(0.0)
                .padding(Edges::ltrb(0.0, 0.0, 12.0, 8.0));
            list.width = Dim::percent(100.0);
            list.min_width = Dim::px(0.0);

            sv.container(keys::CONTENT_CARD, list, |col| {
                editorial_hairline(col, 1200, colors.hairline);
                if let Some(compare_text) = version_compare_text.as_deref() {
                    editorial_spec_row(
                        col,
                        1210,
                        s.maintenance_version_compare_label,
                        compare_text,
                        colors.ink_3,
                        colors.signal,
                        true,
                        colors.hairline,
                    );
                }

                let rows = [
                    (
                        InstallAction::Upgrade,
                        1201u64,
                        keys::MAINT_UPGRADE,
                        s.maint_upgrade_title,
                        s.maint_upgrade_desc,
                    ),
                    (
                        InstallAction::Repair,
                        1202u64,
                        keys::MAINT_REPAIR,
                        s.maint_repair_title,
                        s.maint_repair_desc,
                    ),
                    (
                        InstallAction::Modify,
                        1203u64,
                        keys::MAINT_MODIFY,
                        s.maint_modify_title,
                        s.maint_modify_desc,
                    ),
                    (
                        InstallAction::Uninstall,
                        1204u64,
                        keys::MAINT_UNINSTALL,
                        s.maint_uninstall_title,
                        s.maint_uninstall_desc,
                    ),
                ];

                for (action, row_key, btn_key, title, desc) in rows {
                    if !actions.contains(&action) {
                        continue;
                    }
                    let selected = vm.action() == action;
                    let mut row_desc = RawNodeDesc::container()
                        .row()
                        .align(Align::Center)
                        .justify(Justify::SpaceBetween)
                        .gap(16.0)
                        .padding(Edges::xy(0.0, 10.0));
                    row_desc.width = Dim::percent(100.0);
                    row_desc.min_width = Dim::px(0.0);

                    col.container(row_key, row_desc, |row| {
                        let mut text_col = RawNodeDesc::container().column().gap(2.0);
                        text_col.flex_grow = 1.0;
                        text_col.flex_shrink = 1.0;
                        text_col.min_width = Dim::px(0.0);
                        row.container(row_key + 20, text_col, |tc| {
                            editorial_text_wrapped(
                                tc,
                                row_key + 30,
                                title,
                                13.5,
                                600,
                                colors.ink_1,
                            );
                            editorial_text_wrapped(tc, row_key + 40, desc, 12.0, 400, colors.ink_2);
                        });

                        let btn_label = if selected {
                            s.btn_selected
                        } else {
                            s.btn_select
                        };
                        let mut btn_desc = ButtonDesc::new(Rect::ZERO, btn_label)
                            .with_variant(if selected {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Secondary
                            })
                            .with_size(ButtonSize::Sm);
                        if selected {
                            btn_desc = btn_desc.with_style_patch(primary_cta_patch());
                        }
                        let mut btn_layout = RawNodeDesc::container();
                        btn_layout.width = Dim::px(MAINTENANCE_ACTION_BTN_MIN_WIDTH);
                        btn_layout.min_width = Dim::px(MAINTENANCE_ACTION_BTN_MIN_WIDTH);
                        btn_layout.flex_shrink = 0.0;
                        row.add_with_layout(btn_key, btn_layout, btn_desc);
                    });
                    editorial_hairline(col, row_key + 60, colors.hairline);
                }
            });
        });
    }

    fn view_license(
        vm: &WizardViewModel,
        s: &UiStrings,
        colors: EditorialSurfaceColors,
        ui: &mut ViewBuilder<'_>,
    ) {
        let license_text = vm
            .manifest()
            .app
            .license_text
            .as_deref()
            .unwrap_or(s.license_empty_fallback);

        ui.col_grow(1300, 12.0, |v| {
            let mut top_row = RawNodeDesc::container()
                .row()
                .align(Align::Center)
                .justify(Justify::SpaceBetween)
                .gap(8.0);
            top_row.width = Dim::percent(100.0);
            top_row.min_width = Dim::px(0.0);
            v.container(1305, top_row, |hdr| {
                editorial_text_wrapped(hdr, 1301, s.license_instruction, 12.5, 400, colors.ink_2);
                hdr.row_center(1306, 6.0, |actions| {
                    actions.button(
                        keys::BTN_COPY_LICENSE,
                        ButtonDesc::new(Rect::ZERO, s.btn_copy_license)
                            .with_size(ButtonSize::Sm)
                            .with_variant(ButtonVariant::Subtle),
                    );
                    actions.button(
                        keys::BTN_EXPORT_LICENSE,
                        ButtonDesc::new(Rect::ZERO, s.btn_export_license)
                            .with_size(ButtonSize::Sm)
                            .with_variant(ButtonVariant::Subtle),
                    );
                });
            });

            let mut frame = RawNodeDesc::container()
                .column()
                .fill_rgba(colors.subtle_plane)
                .border_rgba(colors.hairline, 1.0)
                .radius(4.0)
                .padding(Edges::all(14.0))
                .flags(NodeFlags::CLIP);
            frame.width = Dim::percent(100.0);
            frame.flex_grow = 1.0;
            frame.flex_shrink = 1.0;
            frame.min_width = Dim::px(0.0);
            frame.min_height = Dim::px(120.0);

            v.container(1302, frame, |scroll_host| {
                scroll_host.scroll_view(keys::SCROLL_LICENSE, ScrollViewConfig::vertical(), |sv| {
                    editorial_text_wrapped(sv, 1304, license_text, 12.5, 400, colors.ink_1);
                });
            });

            controlled_checkbox(
                v,
                keys::CHECK_LICENSE,
                CheckboxDesc::new(Rect::ZERO, s.license_accept_checkbox)
                    .with_checked(vm.license_accepted()),
            );
        });
    }

    fn view_options(
        vm: &WizardViewModel,
        s: &UiStrings,
        colors: EditorialSurfaceColors,
        ui: &mut ViewBuilder<'_>,
    ) {
        let current_dir = vm.install_dir().display().to_string();
        let mut page_col = RawNodeDesc::container().column().gap(8.0);
        page_col.width = Dim::percent(100.0);
        page_col.flex_grow = 1.0;
        page_col.flex_shrink = 1.0;
        page_col.flex_basis = Dim::px(0.0);
        page_col.min_width = Dim::px(0.0);
        page_col.min_height = Dim::px(0.0);
        ui.container(1399, page_col, |outer| {
            outer.row_between(1398, |top_bar| {
                editorial_text(
                    top_bar,
                    1397,
                    s.page_options,
                    12.5,
                    600,
                    colors.ink_1,
                    false,
                );
                top_bar.button(
                    keys::BTN_RESET_DEFAULTS,
                    ButtonDesc::new(Rect::ZERO, s.btn_reset_defaults)
                        .with_size(ButtonSize::Sm)
                        .with_variant(ButtonVariant::Subtle),
                );
            });
            outer.scroll_view(keys::SCROLL_OPTIONS, ScrollViewConfig::vertical(), |sv| {
                let mut opts_root = RawNodeDesc::container()
                    .column()
                    .gap(12.0)
                    .padding(Edges::ltrb(0.0, 0.0, 12.0, 4.0));
                opts_root.width = Dim::percent(100.0);
                opts_root.min_width = Dim::px(0.0);
                sv.container(1400, opts_root, |v| {
                    let mut dest_sec = RawNodeDesc::container().column().gap(10.0);
                    dest_sec.width = Dim::percent(100.0);
                    dest_sec.min_width = Dim::px(0.0);
                    v.container(1401, dest_sec, |sec| {
                        if vm.can_change_scope() {
                            sec.row_between(1402, |row| {
                                editorial_text(
                                    row,
                                    1403,
                                    s.scope_heading,
                                    12.5,
                                    600,
                                    colors.ink_1,
                                    false,
                                );
                                row.row_center(1404, 6.0, |btns| {
                                    let is_user = vm.scope() == InstallScope::PerUser;
                                    let mut user_btn =
                                        ButtonDesc::new(Rect::ZERO, s.scope_current_user)
                                            .with_variant(if is_user {
                                                ButtonVariant::Primary
                                            } else {
                                                ButtonVariant::Secondary
                                            })
                                            .with_size(ButtonSize::Sm);
                                    if is_user {
                                        user_btn = user_btn.with_style_patch(primary_cta_patch());
                                    }
                                    btns.button(keys::SCOPE_USER, user_btn);

                                    let mut machine_btn =
                                        ButtonDesc::new(Rect::ZERO, s.scope_all_users)
                                            .with_variant(if !is_user {
                                                ButtonVariant::Primary
                                            } else {
                                                ButtonVariant::Secondary
                                            })
                                            .with_size(ButtonSize::Sm);
                                    if !is_user {
                                        machine_btn =
                                            machine_btn.with_style_patch(primary_cta_patch());
                                    }
                                    btns.button(keys::SCOPE_MACHINE, machine_btn);
                                });
                            });
                        }

                        editorial_text(
                            sec,
                            1405,
                            s.destination_heading,
                            12.5,
                            600,
                            colors.ink_1,
                            false,
                        );
                        let picker_desc = PathPickerDesc::directory(current_dir)
                            .with_placeholder(s.destination_placeholder)
                            .with_read_only(!vm.can_change_dir())
                            .with_auto_validate(true);
                        sec.path_picker(keys::PATH_PICKER_INSTALL_DIR, picker_desc);

                        if vm.pending_scope_conflict().is_some() {
                            let msg = s.fmt_scope_custom_dir_kept_message(
                                vm.install_dir().display().to_string(),
                            );
                            sec.alert(
                                1430,
                                AlertDesc::new(
                                    Rect::ZERO,
                                    Severity::Info,
                                    s.scope_custom_dir_kept_title,
                                )
                                .with_message(msg),
                            );
                            sec.row_center(1431, 8.0, |btns| {
                                btns.button(
                                    keys::BTN_SCOPE_KEEP_CUSTOM,
                                    ButtonDesc::new(Rect::ZERO, s.scope_keep_custom_dir)
                                        .with_size(ButtonSize::Sm)
                                        .with_variant(ButtonVariant::Secondary),
                                );
                                btns.button(
                                    keys::BTN_SCOPE_USE_DEFAULT,
                                    ButtonDesc::new(Rect::ZERO, s.scope_use_default_dir)
                                        .with_size(ButtonSize::Sm)
                                        .with_variant(ButtonVariant::Subtle),
                                );
                            });
                        }

                        if let Some(report) = vm.path_validation()
                            && !report.issues.is_empty()
                        {
                            let mut lines: Vec<String> = Vec::new();
                            let mut offer_switch_user = false;
                            let mut offer_default_dir = false;
                            let mut offer_close_procs = false;
                            for issue in &report.issues {
                                let label = match issue.code {
                                    PathValidationCode::InsufficientDiskSpace => {
                                        offer_default_dir = true;
                                        match (issue.required_bytes, issue.available_bytes) {
                                            (Some(req), Some(avail)) => s
                                                .fmt_preflight_space_detail(
                                                    format_bytes(req),
                                                    format_bytes(avail),
                                                ),
                                            _ => s.disabled_reason_no_space.to_owned(),
                                        }
                                    }
                                    PathValidationCode::ProcessRunning => {
                                        offer_close_procs = true;
                                        s.fmt_preflight_process_running(
                                            issue.conflicting_processes.join(", "),
                                        )
                                    }
                                    PathValidationCode::SystemProtected => {
                                        offer_default_dir = true;
                                        s.disabled_reason_system_protected.to_owned()
                                    }
                                    PathValidationCode::NotWritable => {
                                        offer_default_dir = true;
                                        s.disabled_reason_not_writable.to_owned()
                                    }
                                    PathValidationCode::ElevationRequired => {
                                        offer_switch_user = true;
                                        s.preflight_elevation_needed.to_owned()
                                    }
                                    _ => s.disabled_reason_invalid_dir.to_owned(),
                                };
                                lines.push(label);
                            }
                            let sev = if report.has_errors() {
                                Severity::Error
                            } else {
                                Severity::Warning
                            };
                            sec.alert(
                                1432,
                                AlertDesc::new(Rect::ZERO, sev, s.preflight_heading)
                                    .with_message(lines.join("\n")),
                            );
                            sec.row_center(1433, 6.0, |fixes| {
                                if offer_switch_user && vm.can_change_scope() {
                                    fixes.button(
                                        keys::BTN_PREFLIGHT_SWITCH_USER,
                                        ButtonDesc::new(
                                            Rect::ZERO,
                                            s.preflight_fix_switch_user_scope,
                                        )
                                        .with_size(ButtonSize::Sm)
                                        .with_variant(ButtonVariant::Secondary),
                                    );
                                }
                                if offer_default_dir && vm.can_change_dir() {
                                    fixes.button(
                                        keys::BTN_PREFLIGHT_USE_DEFAULT,
                                        ButtonDesc::new(
                                            Rect::ZERO,
                                            s.preflight_fix_use_default_dir,
                                        )
                                        .with_size(ButtonSize::Sm)
                                        .with_variant(ButtonVariant::Secondary),
                                    );
                                }
                                if offer_close_procs {
                                    fixes.button(
                                        keys::BTN_PREFLIGHT_CLOSE_PROCS,
                                        ButtonDesc::new(
                                            Rect::ZERO,
                                            s.preflight_fix_close_processes,
                                        )
                                        .with_size(ButtonSize::Sm)
                                        .with_variant(ButtonVariant::Secondary),
                                    );
                                }
                                fixes.button(
                                    keys::BTN_PREFLIGHT_RECHECK,
                                    ButtonDesc::new(Rect::ZERO, s.preflight_fix_recheck)
                                        .with_size(ButtonSize::Sm)
                                        .with_variant(ButtonVariant::Subtle),
                                );
                            });
                        }

                        let mut opts_col = RawNodeDesc::container()
                            .column()
                            .gap(8.0)
                            .padding(Edges::ltrb(0.0, 4.0, 0.0, 0.0));
                        opts_col.min_width = Dim::px(0.0);
                        sec.container(1408, opts_col, |opts| {
                            if vm.has_start_menu_shortcuts() {
                                controlled_checkbox(
                                    opts,
                                    keys::CHECK_START_MENU_SHORTCUTS,
                                    CheckboxDesc::new(
                                        Rect::ZERO,
                                        s.opt_create_start_menu_shortcuts,
                                    )
                                    .with_checked(vm.create_start_menu_shortcuts())
                                    .with_disabled(vm.is_start_menu_shortcut_locked()),
                                );
                            }
                            if vm.has_desktop_shortcuts() {
                                controlled_checkbox(
                                    opts,
                                    keys::CHECK_DESKTOP_SHORTCUTS,
                                    CheckboxDesc::new(Rect::ZERO, s.opt_create_desktop_shortcuts)
                                        .with_checked(vm.create_desktop_shortcuts())
                                        .with_disabled(vm.is_desktop_shortcut_locked()),
                                );
                            }
                            if vm.has_path_entries() {
                                controlled_checkbox(
                                    opts,
                                    keys::CHECK_PATH,
                                    CheckboxDesc::new(Rect::ZERO, s.opt_add_to_path)
                                        .with_checked(vm.add_to_path()),
                                );
                            }
                        });
                    });

                    editorial_hairline(v, 1409, colors.hairline);

                    let mut comp_sec = RawNodeDesc::container().column().gap(8.0);
                    comp_sec.width = Dim::percent(100.0);
                    comp_sec.min_width = Dim::px(0.0);
                    v.container(1410, comp_sec, |sec| {
                        sec.row_between(1411, |hdr| {
                            editorial_text(
                                hdr,
                                1412,
                                s.components_heading,
                                12.5,
                                600,
                                colors.ink_1,
                                false,
                            );
                            editorial_text(
                                hdr,
                                1413,
                                &format!(
                                    "{} {}",
                                    s.estimated_space_label,
                                    format_bytes(vm.estimated_size_bytes())
                                ),
                                11.5,
                                500,
                                colors.signal,
                                true,
                            );
                        });

                        let expanded = vm.is_components_tree_expanded();
                        let all_locked = vm.are_all_components_locked();
                        let root_state = if vm.are_all_components_selected() {
                            CheckState::Checked
                        } else if vm.are_any_components_selected() {
                            CheckState::Indeterminate
                        } else {
                            CheckState::Unchecked
                        };
                        let root_label = format!(
                            "{} ({})",
                            vm.manifest().app.name,
                            format_bytes(vm.estimated_size_bytes())
                        );
                        sec.row_center(1414, 6.0, |root_row| {
                            let expand_icon = if expanded {
                                FluentIcon::ChevronDown
                            } else {
                                FluentIcon::ChevronRight
                            };
                            root_row.button(
                                keys::TREE_TOGGLE_EXPAND,
                                ButtonDesc::icon_btn("")
                                    .with_shell_icon(expand_icon)
                                    .with_variant(ButtonVariant::Subtle)
                                    .with_size(ButtonSize::Sm),
                            );
                            controlled_checkbox(
                                root_row,
                                keys::TREE_CHECK_ALL,
                                CheckboxDesc::new(Rect::ZERO, root_label)
                                    .with_state(root_state)
                                    .with_disabled(all_locked),
                            );
                        });

                        if expanded {
                            let mut tree_children_desc = RawNodeDesc::container()
                                .column()
                                .gap(6.0)
                                .padding(Edges::ltrb(28.0, 2.0, 0.0, 0.0));
                            tree_children_desc.min_width = Dim::px(0.0);

                            sec.container(1415, tree_children_desc, |children| {
                                Self::render_component_tree_level(children, vm, s, colors, None, 0);
                            });
                        }
                    });
                });
            });
        });
    }

    fn render_component_tree_level(
        container: &mut ViewBuilder<'_>,
        vm: &WizardViewModel,
        s: &UiStrings,
        colors: EditorialSurfaceColors,
        parent_id: Option<&str>,
        depth: usize,
    ) {
        if depth >= MAX_COMPONENT_TREE_DEPTH {
            return;
        }
        let comps = &vm.manifest().components;
        for (idx, comp) in comps.iter().enumerate() {
            if comp.parent.as_deref() != parent_id {
                continue;
            }
            let has_children = vm.has_child_components(&comp.id);
            let node_expanded = vm.is_component_expanded(&comp.id);
            let key = keys::COMPONENT_BASE + idx as u64;
            let selected = vm.is_component_selected(&comp.id);
            let locked = vm.is_component_locked(&comp.id);
            let badge = if locked {
                s.component_required_badge
            } else {
                s.component_optional_badge
            };
            let label = format!("{} ({badge}, {})", comp.name, format_bytes(comp.size_bytes));

            container.row_center(keys::COMPONENT_ROW_BASE + idx as u64, 6.0, |row| {
                if has_children {
                    let expand_icon = if node_expanded {
                        FluentIcon::ChevronDown
                    } else {
                        FluentIcon::ChevronRight
                    };
                    row.button(
                        keys::COMPONENT_EXPAND_BASE + idx as u64,
                        ButtonDesc::icon_btn("")
                            .with_shell_icon(expand_icon)
                            .with_variant(ButtonVariant::Subtle)
                            .with_size(ButtonSize::Sm),
                    );
                } else {
                    let mut spacer = RawNodeDesc::container();
                    spacer.width = Dim::px(TREE_EXPAND_BTN_WIDTH);
                    spacer.height = Dim::px(TREE_EXPAND_BTN_HEIGHT);
                    spacer.flex_shrink = 0.0;
                    row.container(keys::COMPONENT_SPACER_BASE + idx as u64, spacer, |_| {});
                }
                controlled_checkbox(
                    row,
                    key,
                    CheckboxDesc::new(Rect::ZERO, label)
                        .with_checked(selected)
                        .with_disabled(locked),
                );
            });

            if comp
                .description
                .as_deref()
                .is_some_and(|d| !d.trim().is_empty())
                || !comp.depends_on.is_empty()
            {
                let mut note_parts: Vec<String> = Vec::new();
                if let Some(desc) = comp.description.as_deref()
                    && !desc.trim().is_empty()
                {
                    note_parts.push(desc.trim().to_owned());
                }
                if !comp.depends_on.is_empty() {
                    note_parts.push(s.fmt_component_depends_on(comp.depends_on.join(", ")));
                }
                let mut note_row = RawNodeDesc::container().column().padding(Edges::ltrb(
                    TREE_EXPAND_BTN_WIDTH + 28.0,
                    0.0,
                    0.0,
                    2.0,
                ));
                note_row.min_width = Dim::px(0.0);
                container.container(14_000 + idx as u64, note_row, |nr| {
                    editorial_text_wrapped(
                        nr,
                        15_000 + idx as u64,
                        &note_parts.join(" · "),
                        11.0,
                        400,
                        colors.ink_3,
                    );
                });
            }

            if has_children && node_expanded {
                let mut sub_desc = RawNodeDesc::container()
                    .column()
                    .gap(4.0)
                    .padding(Edges::ltrb(28.0, 2.0, 0.0, 2.0));
                sub_desc.min_width = Dim::px(0.0);
                container.container(
                    keys::COMPONENT_SUBTREE_BASE + idx as u64,
                    sub_desc,
                    |sub_list| {
                        Self::render_component_tree_level(
                            sub_list,
                            vm,
                            s,
                            colors,
                            Some(comp.id.as_str()),
                            depth + 1,
                        );
                    },
                );
            }
        }
    }

    fn view_uninstall_confirm(
        vm: &WizardViewModel,
        s: &UiStrings,
        colors: EditorialSurfaceColors,
        ui: &mut ViewBuilder<'_>,
    ) {
        let breakdown = vm.uninstall_breakdown();
        let fallback_size_label = if vm.uninstall_scan_state() == UninstallScanState::Scanning {
            s.uninstall_size_calculating
        } else {
            s.uninstall_size_unknown
        };
        let app_size_text = breakdown.map_or_else(
            || fallback_size_label.to_owned(),
            |b| format_bytes(b.app_bytes),
        );
        let cache_size_text = breakdown.map_or_else(
            || fallback_size_label.to_owned(),
            |b| format_bytes(b.cache_bytes),
        );
        let data_size_text = breakdown.map_or_else(
            || fallback_size_label.to_owned(),
            |b| format_bytes(b.data_bytes),
        );
        let total_reclaim_text = breakdown.map_or_else(
            || fallback_size_label.to_owned(),
            |b| format_bytes(b.total_selected_bytes(vm.remove_cache(), vm.remove_data())),
        );

        ui.scroll_view(1450, ScrollViewConfig::vertical(), |sv| {
            let mut root = RawNodeDesc::container()
                .column()
                .gap(2.0)
                .padding(Edges::ltrb(0.0, 0.0, 12.0, 4.0));
            root.width = Dim::percent(100.0);
            root.min_width = Dim::px(0.0);

            sv.container(keys::CONTENT_CARD, root, |col| {
                editorial_text_wrapped(
                    col,
                    1451,
                    s.uninstall_confirm_heading,
                    13.5,
                    600,
                    colors.ink_1,
                );
                editorial_text_wrapped(
                    col,
                    1452,
                    s.uninstall_confirm_warning,
                    11.5,
                    400,
                    colors.ink_2,
                );
                editorial_hairline(col, 1470, colors.hairline);

                if vm.uninstall_scan_state() == UninstallScanState::Failed {
                    let mut fail_row = RawNodeDesc::container()
                        .row()
                        .align(Align::Center)
                        .justify(Justify::SpaceBetween)
                        .gap(8.0);
                    fail_row.width = Dim::percent(100.0);
                    fail_row.min_width = Dim::px(0.0);
                    col.container(1475, fail_row, |fr| {
                        editorial_text_wrapped(
                            fr,
                            1476,
                            s.uninstall_scan_failed,
                            12.0,
                            500,
                            colors.warn,
                        );
                        fr.button(
                            keys::BTN_UNINSTALL_RESCAN,
                            ButtonDesc::new(Rect::ZERO, s.uninstall_scan_retry)
                                .with_size(ButtonSize::Sm)
                                .with_variant(ButtonVariant::Secondary),
                        );
                    });
                    editorial_hairline(col, 1477, colors.hairline);
                }

                col.row_between(1453, |row| {
                    checkbox_with_description_card(
                        row,
                        keys::CHECK_UNINSTALL_APP_LOCKED,
                        CheckBoxWithDescriptionDesc::new(
                            Rect::ZERO,
                            format!(
                                "{} ({})",
                                s.uninstall_app_files_title, s.component_required_badge
                            ),
                            s.uninstall_app_files_locked_note,
                        )
                        .with_checked(true)
                        .with_disabled(true),
                    );
                    editorial_text(row, 1455, &app_size_text, 12.5, 500, colors.ink_1, true);
                });

                col.row_between(1457, |row| {
                    controlled_checkbox(
                        row,
                        keys::CHECK_REMOVE_CACHE,
                        CheckboxDesc::new(Rect::ZERO, s.uninstall_cache_title)
                            .with_checked(vm.remove_cache()),
                    );
                    editorial_text(row, 1458, &cache_size_text, 12.5, 500, colors.ink_1, true);
                });
                editorial_text_wrapped(col, 1459, s.uninstall_cache_desc, 11.5, 400, colors.ink_3);

                col.row_between(1460, |row| {
                    checkbox_with_description_card(
                        row,
                        keys::CHECK_REMOVE_DATA,
                        CheckBoxWithDescriptionDesc::new(
                            Rect::ZERO,
                            s.uninstall_user_data_title,
                            s.uninstall_user_data_desc,
                        )
                        .with_checked(vm.remove_data())
                        .with_tone(if vm.remove_data() {
                            CheckBoxWithDescriptionTone::Danger
                        } else {
                            CheckBoxWithDescriptionTone::Default
                        }),
                    );
                    editorial_text(
                        row,
                        1461,
                        &data_size_text,
                        12.5,
                        500,
                        if vm.remove_data() {
                            colors.danger
                        } else {
                            colors.ink_1
                        },
                        true,
                    );
                });

                if vm.remove_data() {
                    col.alert(
                        1463,
                        AlertDesc::new(Rect::ZERO, Severity::Error, s.uninstall_user_data_title)
                            .with_message(s.uninstall_user_data_warning),
                    );
                }

                if let Some(b) = breakdown
                    && b.skipped_entries > 0
                {
                    let partial_msg = s.fmt_uninstall_size_partial_note(b.skipped_entries);
                    editorial_text_wrapped(col, 1467, &partial_msg, 11.5, 400, colors.ink_3);
                }

                if let Some(b) = breakdown {
                    editorial_hairline(col, 1478, colors.hairline);
                    editorial_text_wrapped(
                        col,
                        1479,
                        s.uninstall_storage_breakdown_title,
                        12.0,
                        600,
                        colors.ink_2,
                    );
                    for (row_idx, pair) in StorageCategory::ALL.chunks(2).enumerate() {
                        let row_key = 1480_u64 + (row_idx as u64) * 10;
                        let mut grid_row = RawNodeDesc::container()
                            .row()
                            .align(Align::Center)
                            .gap(16.0);
                        grid_row.width = Dim::percent(100.0);
                        grid_row.min_width = Dim::px(0.0);
                        col.container(row_key, grid_row, |gr| {
                            for (col_idx, cat) in pair.iter().enumerate() {
                                let bytes = b.category_bytes.get(cat).copied().unwrap_or(0);
                                let cell_base = row_key + 1 + (col_idx as u64) * 3;
                                let mut cell = RawNodeDesc::container()
                                    .row()
                                    .align(Align::Center)
                                    .justify(Justify::SpaceBetween)
                                    .gap(8.0);
                                cell.flex_grow = 1.0;
                                cell.flex_basis = Dim::px(0.0);
                                cell.min_width = Dim::px(0.0);
                                gr.container(cell_base, cell, |cat_row| {
                                    editorial_text(
                                        cat_row,
                                        cell_base + 1,
                                        s.storage_category_label(*cat),
                                        11.0,
                                        400,
                                        colors.ink_2,
                                        false,
                                    );
                                    editorial_text(
                                        cat_row,
                                        cell_base + 2,
                                        &format_bytes(bytes),
                                        11.0,
                                        500,
                                        colors.ink_1,
                                        true,
                                    );
                                });
                            }
                        });
                    }
                    let mut affected_paths: Vec<String> = Vec::new();
                    if !b.app_dir.as_os_str().is_empty() {
                        affected_paths.push(b.app_dir.display().to_string());
                    }
                    for p in &b.cache_dirs {
                        affected_paths.push(p.display().to_string());
                    }
                    for p in &b.data_dirs {
                        affected_paths.push(p.display().to_string());
                    }
                    if !affected_paths.is_empty() {
                        editorial_text_wrapped(
                            col,
                            1474,
                            &format!(
                                "{}: {}",
                                s.uninstall_storage_paths_label,
                                affected_paths.join(" · ")
                            ),
                            11.0,
                            400,
                            colors.ink_3,
                        );
                    }
                }

                editorial_hairline(col, 1473, colors.hairline);
                col.row_between(1464, |summary| {
                    editorial_text(
                        summary,
                        1465,
                        s.uninstall_total_reclaim_label,
                        12.5,
                        500,
                        colors.ink_2,
                        false,
                    );
                    editorial_text(
                        summary,
                        1466,
                        &total_reclaim_text,
                        13.5,
                        600,
                        colors.signal,
                        true,
                    );
                });
            });
        });
    }

    fn view_installing(
        vm: &WizardViewModel,
        s: &UiStrings,
        colors: EditorialSurfaceColors,
        ui: &mut ViewBuilder<'_>,
    ) {
        let fraction = f32::from(vm.progress_percent()) / 100.0;
        ui.col_grow(1500, 14.0, |v| {
            let mut progress_col = RawNodeDesc::container().column().gap(8.0);
            progress_col.width = Dim::percent(100.0);
            progress_col.min_width = Dim::px(0.0);
            v.container(1501, progress_col, |hdr_box| {
                hdr_box.row_between(1502, |hdr| {
                    let stage_text = vm
                        .current_stage()
                        .map_or_else(|| vm.stage_label(), |st| s.stage_label(st));
                    editorial_text(hdr, 1503, stage_text, 13.0, 500, colors.ink_1, false);
                    editorial_text(
                        hdr,
                        1504,
                        &format!("{}%", vm.progress_percent()),
                        13.0,
                        600,
                        colors.signal,
                        true,
                    );
                });
                hdr_box.progress(
                    keys::PROGRESS_BAR,
                    ProgressDesc::new(Rect::ZERO)
                        .value(fraction)
                        .with_label(vm.stage_label()),
                );

                if let Some(sub_pct) = vm.stage_percent() {
                    hdr_box.progress(
                        1508,
                        ProgressDesc::new(Rect::ZERO).value(f32::from(sub_pct) / 100.0),
                    );
                }

                let mut metrics: Vec<String> = Vec::new();
                if vm.total_bytes() > 0 {
                    metrics.push(s.fmt_progress_bytes_ratio(
                        format_bytes(vm.bytes_processed()),
                        format_bytes(vm.total_bytes()),
                    ));
                }
                if let Some(bps) = vm.bytes_per_second() {
                    metrics.push(s.fmt_progress_rate_label(format_bytes(bps)));
                }
                if let Some(eta) = vm.eta_seconds() {
                    metrics.push(s.progress_eta(eta));
                } else if vm.total_bytes() > 0 {
                    metrics.push(s.progress_eta_calculating.to_owned());
                }
                if vm.elapsed_ms() > 0 {
                    metrics.push(s.progress_elapsed(vm.elapsed_ms() / 1000));
                }
                if !metrics.is_empty() {
                    editorial_text(
                        hdr_box,
                        1509,
                        &metrics.join("  ·  "),
                        11.5,
                        400,
                        colors.ink_2,
                        true,
                    );
                }

                if vm.is_stalled() {
                    hdr_box.alert(
                        1510,
                        AlertDesc::new(Rect::ZERO, Severity::Info, s.progress_stall_hint),
                    );
                }
            });

            Self::view_single_log_panel(vm, s, colors, v);
        });
    }

    fn view_single_log_panel(
        vm: &WizardViewModel,
        s: &UiStrings,
        colors: EditorialSurfaceColors,
        ui: &mut ViewBuilder<'_>,
    ) {
        let mut toolbar = RawNodeDesc::container()
            .row()
            .align(Align::Center)
            .justify(Justify::SpaceBetween)
            .gap(8.0);
        toolbar.width = Dim::percent(100.0);
        toolbar.min_width = Dim::px(0.0);
        ui.container(1511, toolbar, |tb| {
            editorial_text(
                tb,
                1512,
                &s.fmt_logs_heading(vm.log_count()),
                12.0,
                500,
                colors.ink_2,
                false,
            );
            tb.row_center(1513, 6.0, |actions| {
                actions.button(
                    keys::BTN_LOGS_FILTER_ALL,
                    ButtonDesc::new(Rect::ZERO, s.logs_filter_all)
                        .with_size(ButtonSize::Sm)
                        .with_variant(if !vm.log_filter_warn_error() {
                            ButtonVariant::Secondary
                        } else {
                            ButtonVariant::Subtle
                        }),
                );
                actions.button(
                    keys::BTN_LOGS_FILTER_WARN,
                    ButtonDesc::new(Rect::ZERO, s.logs_filter_warn_error)
                        .with_size(ButtonSize::Sm)
                        .with_variant(if vm.log_filter_warn_error() {
                            ButtonVariant::Secondary
                        } else {
                            ButtonVariant::Subtle
                        }),
                );
                actions.button(
                    keys::BTN_LOGS_COPY,
                    ButtonDesc::new(Rect::ZERO, s.logs_copy_all)
                        .with_size(ButtonSize::Sm)
                        .with_variant(ButtonVariant::Subtle),
                );
                actions.button(
                    keys::BTN_LOGS_EXPORT,
                    ButtonDesc::new(Rect::ZERO, s.logs_export)
                        .with_size(ButtonSize::Sm)
                        .with_variant(ButtonVariant::Subtle),
                );
            });
        });

        let mut log_frame = RawNodeDesc::container()
            .column()
            .fill_rgba(colors.subtle_plane)
            .border_rgba(colors.hairline, 1.0)
            .radius(4.0)
            .flags(NodeFlags::CLIP);
        log_frame.width = Dim::percent(100.0);
        log_frame.flex_grow = 1.0;
        log_frame.flex_shrink = 1.0;
        log_frame.min_width = Dim::px(0.0);
        log_frame.min_height = Dim::px(150.0);

        ui.container(1505, log_frame, |log_host| {
            let terminal_desc = TerminalViewDesc::new(Rect::ZERO)
                .with_buffer(Arc::clone(vm.console_buffer()))
                .with_filter(vm.console_filter())
                .with_follow_tail(true)
                .with_placeholder(s.logs_empty);
            let mut terminal_layout = RawNodeDesc::container();
            terminal_layout.width = Dim::percent(100.0);
            terminal_layout.flex_grow = 1.0;
            terminal_layout.min_height = Dim::px(146.0);
            log_host.add_with_layout(keys::SCROLL_LOGS, terminal_layout, terminal_desc);
        });
    }

    fn view_complete(
        vm: &WizardViewModel,
        s: &UiStrings,
        colors: EditorialSurfaceColors,
        ui: &mut ViewBuilder<'_>,
    ) {
        let app_name = &vm.manifest().app.name;
        let summary = match vm.outcome() {
            Some(outcome) => {
                let dir_str = outcome.install_dir.display().to_string();
                match outcome.action {
                    InstallAction::Uninstall => s.fmt_complete_summary_uninstall(app_name),
                    InstallAction::Repair => s.fmt_complete_summary_repair(app_name, &dir_str),
                    InstallAction::Modify => s.fmt_complete_summary_modify(app_name, &dir_str),
                    InstallAction::Upgrade => s.fmt_complete_summary_upgrade(
                        app_name,
                        &dir_str,
                        &vm.manifest().app.version,
                    ),
                    InstallAction::Install => s.fmt_complete_summary_install(
                        app_name,
                        &dir_str,
                        &vm.manifest().app.version,
                    ),
                }
            }
            None => format!("{app_name} - {}", s.complete_alert_title),
        };

        ui.scroll_view(1600, ScrollViewConfig::vertical(), |sv| {
            let mut root = RawNodeDesc::container()
                .column()
                .gap(10.0)
                .padding(Edges::ltrb(0.0, 0.0, 12.0, 8.0));
            root.width = Dim::percent(100.0);
            root.min_width = Dim::px(0.0);

            sv.container(keys::CONTENT_CARD, root, |col| {
                editorial_notice(
                    col,
                    1601,
                    colors.ok,
                    colors.ok_soft,
                    s.complete_alert_title,
                    &summary,
                    colors,
                );

                if let Some(outcome) = vm.outcome()
                    && !outcome.warnings.is_empty()
                {
                    let localized: Vec<String> = outcome
                        .warnings
                        .iter()
                        .map(|w| {
                            let mapped = s.localize_engine_warning(w);
                            let raw = w.trim();
                            if mapped == s.warn_generic && !raw.is_empty() {
                                format!("{mapped}\n{raw}")
                            } else {
                                mapped
                            }
                        })
                        .collect();
                    let body = localized.join("\n");
                    col.alert(
                        1620,
                        AlertDesc::new(
                            Rect::ZERO,
                            Severity::Warning,
                            s.fmt_warnings_heading(localized.len()),
                        )
                        .with_message(body),
                    );
                }

                if let Some(outcome) = vm.outcome() {
                    let mut rows = RawNodeDesc::container().column().gap(0.0);
                    rows.width = Dim::percent(100.0);
                    rows.min_width = Dim::px(0.0);
                    col.container(1605, rows, |tbl| {
                        editorial_hairline(tbl, 1606, colors.hairline);
                        editorial_spec_row(
                            tbl,
                            1607,
                            s.destination_heading,
                            &outcome.install_dir.display().to_string(),
                            colors.ink_3,
                            colors.ink_1,
                            true,
                            colors.hairline,
                        );
                        editorial_spec_row(
                            tbl,
                            1611,
                            s.welcome_version_label,
                            &format!("v{}", vm.manifest().app.version),
                            colors.ink_3,
                            colors.ink_1,
                            true,
                            colors.hairline,
                        );
                    });
                }

                let can_launch = vm
                    .outcome()
                    .is_none_or(|outcome| outcome.action != InstallAction::Uninstall);
                if can_launch {
                    controlled_checkbox(
                        col,
                        keys::CHECK_LAUNCH,
                        CheckboxDesc::new(
                            Rect::ZERO,
                            format!("{} {app_name}", s.launch_app_prefix),
                        )
                        .with_checked(vm.launch_after_finish()),
                    );
                }
            });
        });
    }

    fn view_error(
        vm: &WizardViewModel,
        s: &UiStrings,
        colors: EditorialSurfaceColors,
        ui: &mut ViewBuilder<'_>,
    ) {
        let raw_detail = vm.error_message().unwrap_or(s.error_default_detail);
        let detail = s.localize_error_message(raw_detail);
        let rollback_note = if vm.rolled_back() {
            s.error_rolled_back_note
        } else {
            s.error_no_rollback_note
        };
        let running = vm.blocking_processes();

        let mut root = RawNodeDesc::container().column().gap(12.0);
        root.width = Dim::percent(100.0);
        root.flex_grow = 1.0;
        root.min_width = Dim::px(0.0);
        root.min_height = Dim::px(0.0);

        ui.container(keys::CONTENT_CARD, root, |col| {
            if !running.is_empty() {
                let proc_list = running.join(", ");
                let msg = format!("{} {proc_list}", s.error_running_process_hint);
                editorial_notice(
                    col,
                    1701,
                    colors.warn,
                    colors.subtle_plane,
                    s.error_running_process_title,
                    &msg,
                    colors,
                );
            } else {
                editorial_notice(
                    col,
                    1701,
                    colors.danger,
                    colors.danger_soft,
                    s.error_alert_title,
                    &detail,
                    colors,
                );
                editorial_text_wrapped(col, 1702, rollback_note, 12.5, 400, colors.ink_2);
            }

            Self::view_single_log_panel(vm, s, colors, col);
        });
    }

    fn view_footer(
        vm: &WizardViewModel,
        extension: Option<&dyn WizardExtension>,
        s: &UiStrings,
        colors: EditorialSurfaceColors,
        ui: &mut ViewBuilder<'_>,
    ) {
        let mut footer_wrap = RawNodeDesc::container().column().gap(14.0);
        footer_wrap.width = Dim::percent(100.0);
        footer_wrap.min_width = Dim::px(0.0);
        footer_wrap.flex_shrink = 0.0;

        ui.container(1800, footer_wrap, |fw| {
            editorial_hairline(fw, 1809, colors.hairline);

            if let Some(reason) = vm.disabled_reason(s) {
                editorial_text_wrapped(fw, 1808, &reason, 11.5, 500, colors.warn);
            }

            fw.row_between(keys::FOOTER, |row| {
                if vm.active_custom_page().is_some() {
                    row.button(
                        keys::BTN_CANCEL,
                        ButtonDesc::new(Rect::ZERO, s.btn_cancel)
                            .with_variant(ButtonVariant::Subtle),
                    );
                } else {
                    match vm.page() {
                        WizardPage::Welcome
                        | WizardPage::Maintenance
                        | WizardPage::License
                        | WizardPage::Options
                        | WizardPage::UninstallConfirm => {
                            row.button(
                                keys::BTN_CANCEL,
                                ButtonDesc::new(Rect::ZERO, s.btn_cancel)
                                    .with_variant(ButtonVariant::Subtle),
                            );
                        }
                        WizardPage::Installing => {
                            row.row_center(1810, 12.0, |left| {
                                let cancel_label = if vm.is_cancelling() {
                                    s.btn_cancelling
                                } else {
                                    s.btn_cancel
                                };
                                let mut cancel_btn = ButtonDesc::new(Rect::ZERO, cancel_label)
                                    .with_variant(ButtonVariant::Secondary);
                                cancel_btn.loading = vm.is_cancelling();
                                wizard_button(
                                    left,
                                    keys::BTN_CANCEL,
                                    cancel_btn,
                                    vm.is_cancelling(),
                                );
                                editorial_text(
                                    left,
                                    1811,
                                    &s.fmt_progress_overall_label(vm.progress_percent()),
                                    11.5,
                                    500,
                                    colors.ink_2,
                                    true,
                                );
                            });
                        }
                        WizardPage::Complete => {
                            editorial_text(
                                row,
                                1801,
                                s.complete_footer_hint,
                                12.0,
                                400,
                                colors.ink_3,
                                false,
                            );
                        }
                        WizardPage::Error => {
                            row.button(
                                keys::BTN_CANCEL,
                                ButtonDesc::new(Rect::ZERO, s.btn_close)
                                    .with_variant(ButtonVariant::Secondary),
                            );
                        }
                    }
                }

                row.row_center(1802, 8.0, |right| {
                    if vm.can_go_back() {
                        right.button(
                            keys::BTN_BACK,
                            ButtonDesc::new(Rect::ZERO, s.btn_back)
                                .with_variant(ButtonVariant::Secondary),
                        );
                    }

                    if let Some(custom_id) = vm.active_custom_page() {
                        let allowed = extension.is_none_or(|ext| ext.can_go_next(custom_id, vm));
                        let mut btn =
                            ButtonDesc::new(Rect::ZERO, s.btn_next).with_variant(if allowed {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Secondary
                            });
                        if allowed {
                            btn = btn.with_style_patch(primary_cta_patch());
                        }
                        wizard_button(right, keys::BTN_NEXT, btn, !allowed);
                    } else {
                        match vm.page() {
                            WizardPage::Welcome | WizardPage::Maintenance | WizardPage::License => {
                                let label = if vm.page() == WizardPage::Maintenance
                                    && vm.action() == InstallAction::Repair
                                {
                                    s.btn_repair
                                } else {
                                    s.btn_next
                                };
                                let enabled = vm.can_go_next();
                                let mut btn =
                                    ButtonDesc::new(Rect::ZERO, label).with_variant(if enabled {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Secondary
                                    });
                                if enabled {
                                    btn = btn.with_style_patch(primary_cta_patch());
                                }
                                wizard_button(right, keys::BTN_NEXT, btn, !enabled);
                            }
                            WizardPage::Options => {
                                let label = match vm.action() {
                                    InstallAction::Upgrade => s.btn_upgrade,
                                    InstallAction::Modify => s.btn_apply,
                                    _ => s.btn_install,
                                };
                                let enabled = vm.can_go_next();
                                let mut btn =
                                    ButtonDesc::new(Rect::ZERO, label).with_variant(if enabled {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Secondary
                                    });
                                if enabled {
                                    btn = btn.with_style_patch(primary_cta_patch());
                                }
                                wizard_button(right, keys::BTN_NEXT, btn, !enabled);
                            }
                            WizardPage::UninstallConfirm => {
                                let enabled = vm.can_go_next();
                                let mut btn = ButtonDesc::new(Rect::ZERO, s.btn_uninstall)
                                    .with_variant(if enabled {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Secondary
                                    });
                                if enabled {
                                    btn = btn.with_style_patch(danger_cta_patch());
                                }
                                wizard_button(right, keys::BTN_NEXT, btn, !enabled);
                            }
                            WizardPage::Installing => {
                                editorial_text(
                                    right,
                                    1803,
                                    s.installing_please_wait,
                                    12.0,
                                    400,
                                    colors.ink_3,
                                    false,
                                );
                            }
                            WizardPage::Complete => {
                                right.button(
                                    keys::BTN_FINISH,
                                    ButtonDesc::new(Rect::ZERO, s.btn_finish)
                                        .with_variant(ButtonVariant::Primary)
                                        .with_style_patch(primary_cta_patch()),
                                );
                            }
                            WizardPage::Error => {
                                if !vm.blocking_processes().is_empty() {
                                    right.button(
                                        keys::BTN_RETRY,
                                        ButtonDesc::new(Rect::ZERO, s.btn_retry)
                                            .with_variant(ButtonVariant::Secondary),
                                    );
                                    right.button(
                                        keys::BTN_CLOSE_AND_RETRY,
                                        ButtonDesc::new(Rect::ZERO, s.btn_close_and_retry)
                                            .with_variant(ButtonVariant::Primary)
                                            .with_style_patch(primary_cta_patch()),
                                    );
                                } else {
                                    right.button(
                                        keys::BTN_RETRY,
                                        ButtonDesc::new(Rect::ZERO, s.btn_retry)
                                            .with_variant(ButtonVariant::Primary)
                                            .with_style_patch(primary_cta_patch()),
                                    );
                                }
                            }
                        }
                    }
                });
            });
        });
    }
}

impl Application for InstallerApp {
    type State = InstallerState;

    fn init(&mut self, ctx: &mut AppContext) -> Self::State {
        let vm = self.initial_vm.clone();
        ctx.set_locale_enum(self.initial_language);
        Self::apply_manifest_theme(vm.manifest(), ctx);
        let devtools_policy = if std::env::var_os("UNBOUND_DEVTOOLS").is_some() {
            DevToolsPolicy::Enabled
        } else {
            DevToolsPolicy::HotkeyOnly
        };
        ctx.set_devtools_policy(devtools_policy);
        let app_icon_png = match self.predecoded_icon_png.clone() {
            Some(predecoded) => predecoded,
            None => Self::extract_manifest_icon_png(vm.manifest()),
        };

        let initial_dir = vm.install_dir().display().to_string();
        ctx.set_path_picker_value(keys::PATH_PICKER_INSTALL_DIR, initial_dir.clone());

        let mut state = InstallerState {
            vm,
            current_theme: ctx.theme,
            language: self.initial_language,
            lang_menu: ContextMenuState::default(),
            app_icon_png,
            cancel_token: None,
            worker_running: false,
            dir_input_cache: initial_dir,
            shared_exit_code: Arc::clone(&self.shared_exit_code),
            last_progress_paint_at: None,
            pending_progress_paint_timer: None,
        };
        if state.vm.page() == WizardPage::UninstallConfirm
            || !matches!(
                state.vm.existing_state(),
                ExistingInstallState::NotInstalled
            )
        {
            self.start_uninstall_scan(&mut state, ctx);
        }
        state
    }

    fn reduce(
        &mut self,
        state: &mut Self::State,
        event: AppEvent,
        ctx: &mut AppContext,
    ) -> EventOutcome {
        if let Some(idx) = ctx.take_context_menu_activated(keys::MENU_LANGUAGE) {
            if let Some(&lang) = Locale::ALL.as_slice().get(idx) {
                state.set_language(lang);
                ctx.set_locale_enum(lang);
            }
            state.lang_menu.close(ContextClose::Selection);
            return EventOutcome::new(DirtyFlags::PAINT);
        }

        if state.vm.active_custom_page().is_none()
            && state.vm.page() == WizardPage::Options
            && let Some(current_val) = ctx.path_picker_value(keys::PATH_PICKER_INSTALL_DIR)
            && current_val != state.dir_input_cache
        {
            state.dir_input_cache.clone_from(&current_val);
            state.vm.set_install_dir(current_val);
        }

        let mut ext_dirty = DirtyFlags::NONE;
        if let Some(ext) = &self.extension {
            let ext_out = ext.on_event(&event, &mut state.vm, ctx);
            ext_dirty = ext_out.dirty;
        }

        let built_in = match event {
            AppEvent::OverlayDismissed {
                node: keys::MENU_LANGUAGE,
            } => {
                if state.lang_menu.is_open() {
                    state.lang_menu.close(ContextClose::ClickOutside);
                    EventOutcome::new(DirtyFlags::PAINT)
                } else {
                    EventOutcome::new(DirtyFlags::NONE)
                }
            }
            AppEvent::ContextMenuAction {
                menu: keys::MENU_LANGUAGE,
                path,
            } => {
                if let Some(&idx) = path.first()
                    && let Some(&lang) = Locale::ALL.as_slice().get(idx)
                {
                    state.set_language(lang);
                }
                state.lang_menu.close(ContextClose::Selection);
                EventOutcome::new(DirtyFlags::PAINT)
            }
            AppEvent::Theme { kind } => {
                if state.vm.manifest().theme.mode == ThemePreference::System {
                    ctx.theme = kind;
                    state.current_theme = kind;
                    EventOutcome::new(DirtyFlags::PAINT)
                } else {
                    EventOutcome::new(DirtyFlags::NONE)
                }
            }
            AppEvent::Custom {
                id: EVT_DRAIN_QUEUE,
                ..
            } => EventOutcome::new(self.drain_queue(state, ctx)),
            AppEvent::Timer { token } if state.pending_progress_paint_timer == Some(token) => {
                state.pending_progress_paint_timer = None;
                state.last_progress_paint_at = Some(Instant::now());
                let _ = self.drain_queue(state, ctx);
                EventOutcome::new(DirtyFlags::PAINT)
            }
            AppEvent::Key {
                key: AppKey::Escape,
                pressed: true,
                ..
            } => {
                if state.lang_menu.is_open() {
                    state.lang_menu.close(ContextClose::Escape);
                    EventOutcome::new(DirtyFlags::PAINT)
                } else if state.vm.cancel_dialog_open() {
                    state.vm.set_cancel_dialog_open(false);
                    EventOutcome::new(DirtyFlags::PAINT)
                } else if state.vm.wipe_data_dialog_open() {
                    state.vm.set_wipe_data_dialog_open(false);
                    EventOutcome::new(DirtyFlags::PAINT)
                } else if state.vm.page() == WizardPage::Installing && !state.vm.is_cancelling() {
                    state.vm.set_cancel_dialog_open(true);
                    EventOutcome::new(DirtyFlags::PAINT)
                } else {
                    EventOutcome::new(DirtyFlags::NONE)
                }
            }
            AppEvent::Click { node, pos, .. } => self.handle_click(node, pos, state, ctx),
            _ => EventOutcome::new(DirtyFlags::NONE),
        };
        EventOutcome::new(built_in.dirty.merge(ext_dirty))
    }

    fn view(&mut self, state: &Self::State, view: &mut ViewBuilder<'_>) {
        let vm = &state.vm;
        let lang = state.language;
        let s = &UiStrings::for_locale(lang);
        let colors = editorial_surface_colors(
            state.current_theme,
            vm.manifest().theme.accent_color.as_deref(),
        );

        if self.cached_icon_asset.is_none()
            && let Some(png_bytes) = &state.app_icon_png
        {
            self.cached_icon_asset = Some(view.request_png(png_bytes.clone()));
        }
        let icon_asset = self.cached_icon_asset;

        let page_title = if let Some(spec) = vm.active_custom_page_spec() {
            spec.title.as_str()
        } else {
            Self::localized_page_title(vm.page(), s)
        };
        let ext_ref = self.extension.as_deref();

        let mut root_shell = RawNodeDesc::container()
            .column()
            .fill_rgba(colors.window_bg);
        root_shell.width = Dim::percent(100.0);
        root_shell.height = Dim::percent(100.0);
        root_shell.flex_grow = 1.0;
        root_shell.min_width = Dim::px(0.0);
        root_shell.min_height = Dim::px(0.0);

        let mut content_desc = RawNodeDesc::container()
            .column()
            .gap(10.0)
            .padding(Edges::ltrb(48.0, 32.0, 48.0, 14.0))
            .fill_rgba(colors.window_bg);
        content_desc.min_width = Dim::px(0.0);
        content_desc.min_height = Dim::px(0.0);
        content_desc.flex_grow = 1.0;
        content_desc.flex_shrink = 1.0;
        content_desc.flex_basis = Dim::px(0.0);

        let flow_badge_text = match vm.action() {
            InstallAction::Install => s.flow_badge_install,
            InstallAction::Upgrade => s.flow_badge_upgrade,
            InstallAction::Repair => s.flow_badge_repair,
            InstallAction::Modify => s.flow_badge_modify,
            InstallAction::Uninstall => s.flow_badge_uninstall,
        };

        let planned = vm.planned_steps();
        let total = planned.len().max(1);
        let current_idx = vm.step_index().clamp(1, total);
        let step_items: Vec<WizardStep> = planned
            .iter()
            .enumerate()
            .map(|(i, page)| {
                let idx = i + 1;
                let status = if vm.page() == WizardPage::Error && idx == current_idx {
                    WizardStepStatus::Error
                } else if idx < current_idx {
                    WizardStepStatus::Done
                } else if idx == current_idx {
                    WizardStepStatus::Current
                } else if vm.page() == WizardPage::Installing {
                    WizardStepStatus::Locked
                } else {
                    WizardStepStatus::Upcoming
                };
                WizardStep::new(Self::localized_page_title(*page, s), status)
            })
            .collect();
        let steps_desc = WizardStepsDesc::new(Rect::ZERO, step_items)
            .with_label(page_title)
            .with_overflow(WizardStepsOverflow::CompactTail)
            .with_disabled(vm.page() == WizardPage::Installing);

        view.container(10, root_shell, |shell| {
            shell.container(11, content_desc, |content| {
                content.row_between(keys::HEADER, |hdr| {
                    hdr.col_stretch(101, 4.0, |left| {
                        left.row_center(104, 8.0, |meta| {
                            if let Some(asset_id) = icon_asset {
                                meta.image(
                                    keys::WELCOME_APP_ICON,
                                    unbound_widgets::ImageDesc::new(
                                        Rect::new(0.0, 0.0, 18.0, 18.0),
                                        Vec2::new(18.0, 18.0),
                                        0,
                                    )
                                    .with_asset(asset_id)
                                    .with_fit(unbound_widgets::ObjectFit::Contain)
                                    .without_placeholder(),
                                );
                            }
                            editorial_text(
                                meta,
                                103,
                                &format!(
                                    "{}  ·  v{}",
                                    vm.manifest().app.name,
                                    vm.manifest().app.version
                                ),
                                11.5,
                                500,
                                colors.ink_3,
                                true,
                            );
                            meta.badge(keys::FLOW_BADGE, BadgeDesc::tag(flow_badge_text));
                        });
                        if vm.active_custom_page().is_some() || vm.page() != WizardPage::Welcome {
                            editorial_text(left, 102, page_title, 19.0, 600, colors.ink_1, false);
                        }
                    });
                });

                content.wizard_steps(keys::WIZARD_STEPS, steps_desc);
                editorial_hairline(content, 109, colors.hairline);

                let mut body_desc = RawNodeDesc::container()
                    .column()
                    .gap(12.0)
                    .flags(NodeFlags::CLIP);
                body_desc.width = Dim::percent(100.0);
                body_desc.min_width = Dim::px(0.0);
                body_desc.min_height = Dim::px(0.0);
                body_desc.flex_grow = 1.0;
                body_desc.flex_shrink = 1.0;
                body_desc.flex_basis = Dim::px(0.0);
                content.container(keys::BODY, body_desc, |body| {
                    if let Some(custom_id) = vm.active_custom_page() {
                        if let Some(ext) = ext_ref {
                            ext.render_custom_page(custom_id, vm, lang, body);
                        }
                        return;
                    }
                    if let Some(ext) = ext_ref
                        && ext.render_builtin_page(vm.page(), vm, lang, body)
                    {
                        return;
                    }
                    match vm.page() {
                        WizardPage::Welcome => Self::view_welcome(state, lang, s, colors, body),
                        WizardPage::Maintenance => Self::view_maintenance(vm, s, colors, body),
                        WizardPage::License => Self::view_license(vm, s, colors, body),
                        WizardPage::Options => Self::view_options(vm, s, colors, body),
                        WizardPage::UninstallConfirm => {
                            Self::view_uninstall_confirm(vm, s, colors, body)
                        }
                        WizardPage::Installing => Self::view_installing(vm, s, colors, body),
                        WizardPage::Complete => Self::view_complete(vm, s, colors, body),
                        WizardPage::Error => Self::view_error(vm, s, colors, body),
                    }
                });

                if !matches!(vm.page(), WizardPage::Installing | WizardPage::Error) {
                    let drawer_title = s.fmt_drawer_toggle_label(vm.log_count());
                    let chevron = if vm.drawer_open() {
                        FluentIcon::ChevronDown
                    } else {
                        FluentIcon::ChevronRight
                    };
                    let mut toggle_row = RawNodeDesc::container()
                        .row()
                        .align(Align::Center)
                        .justify(Justify::FlexStart)
                        .padding(Edges::ltrb(0.0, 6.0, 0.0, 0.0));
                    toggle_row.width = Dim::percent(100.0);
                    toggle_row.flex_shrink = 0.0;
                    content.container(145, toggle_row, |tr| {
                        tr.button(
                            keys::DRAWER_TOGGLE,
                            ButtonDesc::new(Rect::ZERO, drawer_title)
                                .with_variant(ButtonVariant::Subtle)
                                .with_size(ButtonSize::Sm)
                                .with_shell_icon(chevron),
                        );
                    });
                    if vm.drawer_open() {
                        let mut drawer_body = RawNodeDesc::container()
                            .column()
                            .gap(6.0)
                            .fill_rgba(colors.subtle_plane)
                            .border_rgba(colors.hairline, 1.0)
                            .radius(4.0)
                            .padding(Edges::all(10.0))
                            .flags(NodeFlags::CLIP);
                        drawer_body.width = Dim::percent(100.0);
                        drawer_body.flex_shrink = 0.0;
                        content.container(keys::DRAWER_BODY, drawer_body, |db| {
                            editorial_text(
                                db,
                                144,
                                &format!(
                                    "{}: {}",
                                    s.drawer_current_path_label,
                                    vm.install_dir().display()
                                ),
                                11.5,
                                400,
                                colors.ink_2,
                                true,
                            );
                            let drawer_terminal = TerminalViewDesc::new(Rect::ZERO)
                                .with_buffer(Arc::clone(vm.console_buffer()))
                                .with_filter(vm.console_filter())
                                .with_follow_tail(true)
                                .with_placeholder(s.logs_empty);
                            let mut term_layout = RawNodeDesc::container();
                            term_layout.width = Dim::percent(100.0);
                            term_layout.height = Dim::px(110.0);
                            db.add_with_layout(keys::SCROLL_LOGS, term_layout, drawer_terminal);
                        });
                    }
                }

                Self::view_footer(vm, ext_ref, s, colors, content);
            });
        });

        if vm.wipe_data_dialog_open() {
            let data_size = vm.uninstall_breakdown().map_or_else(
                || s.uninstall_size_unknown.to_owned(),
                |b| format_bytes(b.data_bytes),
            );
            let mut dialog_msg =
                s.fmt_dialog_wipe_data_message(&vm.manifest().app.name, &data_size);
            if let Some(b) = vm.uninstall_breakdown()
                && !b.data_dirs.is_empty()
            {
                let paths: Vec<String> = b
                    .data_dirs
                    .iter()
                    .map(|p| format!("• {}", p.display()))
                    .collect();
                dialog_msg = format!(
                    "{dialog_msg}\n\n{}\n{}",
                    s.dialog_wipe_data_paths_label,
                    paths.join("\n")
                );
            }
            let cancel = AlertDialogAction::new(keys::DIALOG_WIPE_DATA_CANCEL, s.btn_cancel);
            let confirm =
                AlertDialogAction::new(keys::DIALOG_WIPE_DATA_CONFIRM, s.dialog_wipe_data_confirm)
                    .variant(ButtonVariant::Danger)
                    .disabled(!vm.wipe_data_confirmed());
            let dialog = StandardAlertDialog::new(
                keys::DIALOG_WIPE_DATA,
                s.dialog_wipe_data_title,
                dialog_msg,
            )
            .severity(AlertDialogSeverity::Destructive)
            .tone(ConfirmTone::Destructive)
            .escape_dismissible(false)
            .with_checkbox(AlertDialogCheckbox::new(
                keys::DIALOG_WIPE_DATA_CHECK,
                s.dialog_wipe_data_checkbox,
                vm.wipe_data_confirmed(),
            ))
            .with_actions(cancel, confirm);
            view.alert_dialog(dialog);
        }

        if vm.cancel_dialog_open() {
            let cancel = AlertDialogAction::new(keys::DIALOG_CANCEL_KEEP, s.dialog_cancel_continue);
            let confirm =
                AlertDialogAction::new(keys::DIALOG_CANCEL_ABORT, s.dialog_cancel_confirm)
                    .variant(ButtonVariant::Danger);
            let dialog = StandardAlertDialog::new(
                keys::DIALOG_CANCEL,
                s.dialog_cancel_title,
                s.dialog_cancel_message,
            )
            .severity(AlertDialogSeverity::Warning)
            .escape_dismissible(true)
            .with_actions(cancel, confirm);
            view.alert_dialog(dialog);
        }

        let _ = view.notice_host(
            keys::NOTICE_HOST,
            &mut self.notice_manager,
            NoticeHostConfig::default(),
        );

        let window_title = s.window_title(&vm.manifest().app.name);
        let caption_labels = WindowCaptionLabels::new()
            .minimize(s.caption_minimize)
            .maximize(s.caption_maximize)
            .restore(s.caption_restore)
            .close(s.caption_close);
        let title_bar = TitleBarDesc::new(window_title)
            .height(OVERLAY_TITLE_BAR_HEIGHT)
            .show_title(false)
            .show_minimize(true)
            .show_maximize(true)
            .show_close(true)
            .show_bottom_divider(false)
            .backdrop_mode(TitleBarBackdropMode::Transparent)
            .caption_labels(caption_labels)
            .with_reserved_widths(0.0, 36.0);

        let slots = TitleBarSlots::default().actions(|bar| {
            bar.button(
                keys::BTN_LANGUAGE,
                ButtonDesc::icon_btn("")
                    .with_shell_icon(FluentIcon::Globe)
                    .with_variant(ButtonVariant::Subtle)
                    .with_size(ButtonSize::Sm),
            );
        });

        let overlay_host = RawNodeDesc::container()
            .absolute()
            .inset(Edges::ltrb(0.0, 0.0, 0.0, 0.0))
            .width(Dim::percent(100.0))
            .height(Dim::px(OVERLAY_TITLE_BAR_HEIGHT));
        view.container(12, overlay_host, |bar_host| {
            bar_host.title_bar_custom(title_bar, slots);
        });

        let lang_items: Vec<MenuItem> = Locale::ALL
            .as_slice()
            .iter()
            .map(|&item| MenuItem::radio(item.display_name(), item == lang))
            .collect();
        view.context_menu(
            keys::MENU_LANGUAGE,
            MenuDesc::context_menu(Rect::new(0.0, 0.0, 176.0, 0.0), lang_items),
            &state.lang_menu,
        );
    }
}

impl InstallerApp {
    fn handle_click(
        &mut self,
        node: u64,
        pos: Vec2,
        state: &mut InstallerState,
        ctx: &mut AppContext,
    ) -> EventOutcome {
        let browse_key = PathPickerDesc::browse_key(keys::PATH_PICKER_INSTALL_DIR);
        if node == browse_key || node == keys::BTN_BROWSE {
            if state.vm.can_change_dir() {
                let initial = state.vm.install_dir().to_path_buf();
                let queue = Arc::clone(&self.queue);
                let wake_pending = Arc::clone(&self.wake_pending);
                let sender = ctx.event_sender();
                let cfg = FileDialogConfig::new()
                    .title(UiStrings::for_locale(state.language).destination_heading)
                    .initial_dir(initial);
                pick_folder_async(cfg, move |picked| {
                    if let Some(path) = picked {
                        enqueue_worker_message(
                            &queue,
                            &wake_pending,
                            sender.as_ref(),
                            WorkerMessage::FolderPicked(path),
                        );
                    }
                });
                return EventOutcome::new(DirtyFlags::NONE);
            }
            return EventOutcome::new(DirtyFlags::NONE);
        }

        match node {
            keys::BTN_LANGUAGE => {
                if state.lang_menu.open {
                    state.lang_menu.close(ContextClose::Escape);
                } else {
                    let anchor = Vec2::new((pos.x - 100.0).max(8.0), pos.y + 14.0);
                    state
                        .lang_menu
                        .open_at(anchor, keys::BTN_LANGUAGE, Some(keys::BTN_LANGUAGE));
                }
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_BACK => {
                if state.vm.go_back() {
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::BTN_NEXT => {
                if let Some(custom_id) = state.vm.active_custom_page()
                    && let Some(ext) = &self.extension
                    && !ext.can_go_next(custom_id, &state.vm)
                {
                    return EventOutcome::new(DirtyFlags::NONE);
                }
                if state.vm.active_custom_page().is_none()
                    && state.vm.page() == WizardPage::UninstallConfirm
                    && state.vm.remove_data()
                    && !state.vm.wipe_data_dialog_open()
                {
                    state.vm.set_wipe_data_dialog_open(true);
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
                if state.vm.go_next() {
                    if state.vm.active_custom_page().is_none() {
                        if state.vm.page() == WizardPage::Options {
                            let display = state.vm.install_dir().display().to_string();
                            state.dir_input_cache.clone_from(&display);
                            ctx.set_path_picker_value(keys::PATH_PICKER_INSTALL_DIR, display);
                        } else if state.vm.page() == WizardPage::UninstallConfirm {
                            self.start_uninstall_scan(state, ctx);
                        } else if state.vm.page() == WizardPage::Installing {
                            self.start_worker(state, ctx);
                        }
                    }
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::BTN_CANCEL => {
                if state.vm.page() == WizardPage::Installing {
                    if state.vm.is_cancelling() {
                        return EventOutcome::new(DirtyFlags::NONE);
                    }
                    state.vm.set_cancel_dialog_open(true);
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
                if state.vm.page() != WizardPage::Error {
                    state.set_exit_code(ExitCode::Cancelled);
                }
                ctx.push_window_command(WindowCommand::Close);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_RETRY => {
                if state.vm.restart_from_error() {
                    if state.vm.page() == WizardPage::Installing {
                        self.start_worker(state, ctx);
                    } else {
                        let display = state.vm.install_dir().display().to_string();
                        state.dir_input_cache.clone_from(&display);
                        ctx.set_path_picker_value(keys::PATH_PICKER_INSTALL_DIR, display);
                    }
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::BTN_CLOSE_AND_RETRY => {
                if state.vm.retry_with_close_running() {
                    self.start_worker(state, ctx);
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::BTN_FINISH => {
                if state.vm.page() == WizardPage::Complete {
                    state.set_exit_code(ExitCode::Success);
                    if state.vm.launch_after_finish()
                        && let (Some(cb), Some(outcome)) = (&self.on_launch_app, state.vm.outcome())
                    {
                        cb(outcome);
                    }
                    ctx.push_window_command(WindowCommand::Close);
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::CHECK_LICENSE => {
                let next = !state.vm.license_accepted();
                state.vm.set_license_accepted(next);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::CHECK_START_MENU_SHORTCUTS => {
                if !state.vm.is_start_menu_shortcut_locked() {
                    let next = !state.vm.create_start_menu_shortcuts();
                    state.vm.set_create_start_menu_shortcuts(next);
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::CHECK_DESKTOP_SHORTCUTS => {
                if !state.vm.is_desktop_shortcut_locked() {
                    let next = !state.vm.create_desktop_shortcuts();
                    state.vm.set_create_desktop_shortcuts(next);
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::CHECK_PATH => {
                let next = !state.vm.add_to_path();
                state.vm.set_add_to_path(next);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::CHECK_LAUNCH => {
                let next = !state.vm.launch_after_finish();
                state.vm.set_launch_after_finish(next);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::CHECK_REMOVE_CACHE => {
                let next = !state.vm.remove_cache();
                state.vm.set_remove_cache(next);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::CHECK_REMOVE_DATA => {
                let next = !state.vm.remove_data();
                state.vm.set_remove_data(next);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::TREE_TOGGLE_EXPAND => {
                state.vm.toggle_components_tree_expanded();
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::TREE_CHECK_ALL => {
                if !state.vm.are_all_components_locked() {
                    state.vm.toggle_all_components();
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::SCOPE_USER => {
                let new_dir = self.resolve_scope_dir(state.vm.manifest(), InstallScope::PerUser);
                state.vm.set_scope(InstallScope::PerUser, new_dir);
                let display = state.vm.install_dir().display().to_string();
                state.dir_input_cache.clone_from(&display);
                ctx.set_path_picker_value(keys::PATH_PICKER_INSTALL_DIR, display);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::SCOPE_MACHINE => {
                let new_dir = self.resolve_scope_dir(state.vm.manifest(), InstallScope::PerMachine);
                state.vm.set_scope(InstallScope::PerMachine, new_dir);
                let display = state.vm.install_dir().display().to_string();
                state.dir_input_cache.clone_from(&display);
                ctx.set_path_picker_value(keys::PATH_PICKER_INSTALL_DIR, display);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::MAINT_UPGRADE => {
                state.vm.select_maintenance_action(InstallAction::Upgrade);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::MAINT_REPAIR => {
                state.vm.select_maintenance_action(InstallAction::Repair);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::MAINT_MODIFY => {
                state.vm.select_maintenance_action(InstallAction::Modify);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::MAINT_UNINSTALL => {
                state.vm.select_maintenance_action(InstallAction::Uninstall);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            other if (keys::COMPONENT_BASE..keys::LOG_LINE_BASE).contains(&other) => {
                let idx = (other - keys::COMPONENT_BASE) as usize;
                if let Some(comp_id) = state
                    .vm
                    .manifest()
                    .components
                    .get(idx)
                    .map(|c| c.id.clone())
                    && state.vm.toggle_component(&comp_id)
                {
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::DRAWER_TOGGLE => {
                state.vm.toggle_drawer();
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::CHECK_DOWNGRADE_CONFIRM => {
                let next = !state.vm.downgrade_confirmed();
                state.vm.set_downgrade_confirmed(next);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_RESET_DEFAULTS => {
                let sys = unbound_installer_win::default_system_adapter();
                state.vm.reset_options_to_default(sys.as_ref());
                let display = state.vm.install_dir().display().to_string();
                state.dir_input_cache.clone_from(&display);
                ctx.set_path_picker_value(keys::PATH_PICKER_INSTALL_DIR, display);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_COPY_LICENSE => {
                let s = UiStrings::for_locale(state.language);
                let text = state
                    .vm
                    .manifest()
                    .app
                    .license_text
                    .as_deref()
                    .unwrap_or(s.license_empty_fallback);
                ctx.clipboard_set(text);
                self.push_compact_pill(s.toast_license_copied, NoticeSeverity::Success);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_EXPORT_LICENSE => {
                let s = UiStrings::for_locale(state.language);
                let text = state
                    .vm
                    .manifest()
                    .app
                    .license_text
                    .as_deref()
                    .unwrap_or(s.license_empty_fallback)
                    .to_owned();
                let queue = Arc::clone(&self.queue);
                let wake_pending = Arc::clone(&self.wake_pending);
                let sender = ctx.event_sender();
                let cfg = FileDialogConfig::new()
                    .title(s.btn_export_license)
                    .default_name("LICENSE.txt");
                save_file_async(cfg, move |picked| {
                    if let Some(path) = picked {
                        let success = std::fs::write(path, text.as_bytes()).is_ok();
                        enqueue_worker_message(
                            &queue,
                            &wake_pending,
                            sender.as_ref(),
                            WorkerMessage::ExportFinished {
                                success,
                                is_logs: false,
                            },
                        );
                    }
                });
                return EventOutcome::new(DirtyFlags::NONE);
            }
            keys::BTN_LOGS_FILTER_ALL => {
                state.vm.set_log_filter_warn_error(false);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_LOGS_FILTER_WARN => {
                state.vm.set_log_filter_warn_error(true);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_LOGS_COPY => {
                let s = UiStrings::for_locale(state.language);
                let text = state.vm.export_logs_text();
                ctx.clipboard_set(&text);
                self.push_compact_pill(s.toast_logs_copied, NoticeSeverity::Success);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_LOGS_EXPORT => {
                let s = UiStrings::for_locale(state.language);
                let text = state.vm.export_logs_text();
                let queue = Arc::clone(&self.queue);
                let wake_pending = Arc::clone(&self.wake_pending);
                let sender = ctx.event_sender();
                let cfg = FileDialogConfig::new()
                    .title(s.logs_export)
                    .default_name("install.log");
                save_file_async(cfg, move |picked| {
                    if let Some(path) = picked {
                        let success = std::fs::write(path, text.as_bytes()).is_ok();
                        enqueue_worker_message(
                            &queue,
                            &wake_pending,
                            sender.as_ref(),
                            WorkerMessage::ExportFinished {
                                success,
                                is_logs: true,
                            },
                        );
                    }
                });
                return EventOutcome::new(DirtyFlags::NONE);
            }
            keys::BTN_UNINSTALL_RESCAN => {
                state.vm.retry_uninstall_scan();
                self.start_uninstall_scan(state, ctx);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_SCOPE_KEEP_CUSTOM => {
                state.vm.keep_custom_dir();
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_SCOPE_USE_DEFAULT => {
                state.vm.use_scope_default_dir();
                let display = state.vm.install_dir().display().to_string();
                state.dir_input_cache.clone_from(&display);
                ctx.set_path_picker_value(keys::PATH_PICKER_INSTALL_DIR, display);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_PREFLIGHT_RECHECK => {
                state.vm.revalidate_install_dir_with_default();
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_PREFLIGHT_SWITCH_USER => {
                let new_dir = self.resolve_scope_dir(state.vm.manifest(), InstallScope::PerUser);
                state.vm.set_scope(InstallScope::PerUser, new_dir);
                let display = state.vm.install_dir().display().to_string();
                state.dir_input_cache.clone_from(&display);
                ctx.set_path_picker_value(keys::PATH_PICKER_INSTALL_DIR, display);
                state.vm.revalidate_install_dir_with_default();
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_PREFLIGHT_USE_DEFAULT => {
                let new_dir = self.resolve_scope_dir(state.vm.manifest(), state.vm.scope());
                state.vm.set_install_dir(new_dir);
                let display = state.vm.install_dir().display().to_string();
                state.dir_input_cache.clone_from(&display);
                ctx.set_path_picker_value(keys::PATH_PICKER_INSTALL_DIR, display);
                state.vm.revalidate_install_dir_with_default();
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_PREFLIGHT_CLOSE_PROCS => {
                state.vm.set_close_running_processes(true);
                state.vm.revalidate_install_dir_with_default();
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::DIALOG_WIPE_DATA_CHECK => {
                let next = !state.vm.wipe_data_confirmed();
                state.vm.set_wipe_data_confirmed(next);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::DIALOG_WIPE_DATA_CANCEL => {
                state.vm.set_wipe_data_dialog_open(false);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::DIALOG_WIPE_DATA_CONFIRM => {
                if state.vm.wipe_data_confirmed() {
                    state.vm.set_wipe_data_dialog_open(false);
                    if state.vm.go_next() && state.vm.page() == WizardPage::Installing {
                        self.start_worker(state, ctx);
                    }
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::DIALOG_CANCEL_KEEP => {
                state.vm.set_cancel_dialog_open(false);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::DIALOG_CANCEL_ABORT => {
                state.vm.set_cancel_dialog_open(false);
                if let Some(token) = &state.cancel_token {
                    token.cancel();
                }
                state.vm.mark_cancelling();
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            other if (keys::COMPONENT_EXPAND_BASE..keys::COMPONENT_ROW_BASE).contains(&other) => {
                let idx = (other - keys::COMPONENT_EXPAND_BASE) as usize;
                if let Some(comp_id) = state
                    .vm
                    .manifest()
                    .components
                    .get(idx)
                    .map(|c| c.id.clone())
                {
                    state.vm.toggle_component_expanded(&comp_id);
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            _ => {}
        }

        EventOutcome::new(DirtyFlags::NONE)
    }
}

fn editorial_hairline(ui: &mut ViewBuilder<'_>, key: u64, color: [u8; 4]) {
    let mut line = RawNodeDesc::container()
        .width(Dim::percent(100.0))
        .height(Dim::px(1.0))
        .fill_rgba(color);
    line.flex_shrink = 0.0;
    ui.container(key, line, |_| {});
}

#[allow(clippy::too_many_arguments)]
fn editorial_spec_row(
    ui: &mut ViewBuilder<'_>,
    base_key: u64,
    label: &str,
    value: &str,
    label_color: [u8; 4],
    value_color: [u8; 4],
    mono_value: bool,
    hairline: [u8; 4],
) {
    let mut row_desc = RawNodeDesc::container()
        .row()
        .align(Align::Center)
        .justify(Justify::SpaceBetween)
        .gap(12.0)
        .padding(Edges::xy(0.0, 9.0));
    row_desc.width = Dim::percent(100.0);
    row_desc.min_width = Dim::px(0.0);
    ui.container(base_key, row_desc, |row| {
        editorial_text(row, base_key + 1, label, 11.5, 500, label_color, true);
        editorial_text(row, base_key + 2, value, 12.5, 500, value_color, mono_value);
    });
    editorial_hairline(ui, base_key + 3, hairline);
}

fn editorial_notice(
    ui: &mut ViewBuilder<'_>,
    key: u64,
    accent: [u8; 4],
    bg: [u8; 4],
    title: &str,
    message: &str,
    colors: EditorialSurfaceColors,
) {
    let mut box_desc = RawNodeDesc::container()
        .row()
        .gap(12.0)
        .fill_rgba(bg)
        .border_rgba(colors.hairline, 1.0)
        .radius(4.0)
        .padding(Edges::ltrb(0.0, 10.0, 14.0, 10.0))
        .flags(NodeFlags::CLIP);
    box_desc.width = Dim::percent(100.0);
    box_desc.min_width = Dim::px(0.0);

    ui.container(key, box_desc, |row| {
        let mut bar = RawNodeDesc::container()
            .width(Dim::px(3.0))
            .height(Dim::percent(100.0))
            .fill_rgba(accent);
        bar.flex_shrink = 0.0;
        row.container(key + 1000, bar, |_| {});

        let mut text_col = RawNodeDesc::container().column().gap(3.0);
        text_col.flex_grow = 1.0;
        text_col.flex_shrink = 1.0;
        text_col.min_width = Dim::px(0.0);
        row.container(key + 2000, text_col, |tc| {
            editorial_text_wrapped(tc, key + 3000, title, 13.0, 600, colors.ink_1);
            editorial_text_wrapped(tc, key + 4000, message, 12.0, 400, colors.ink_2);
        });
    });
}

fn editorial_text(
    ui: &mut ViewBuilder<'_>,
    key: u64,
    text: &str,
    size: f32,
    weight: u16,
    color: [u8; 4],
    monospace: bool,
) {
    let mut desc = RichTextLineDesc::new(Rect::ZERO, text, Vec::new())
        .with_default_color(color)
        .with_monospace(monospace);
    desc.base_style.font_size = size;
    desc.base_style.weight = weight;
    ui.rich_text_line(key, desc);
}

fn editorial_text_wrapped(
    ui: &mut ViewBuilder<'_>,
    key: u64,
    text: &str,
    size: f32,
    weight: u16,
    color: [u8; 4],
) {
    let mut desc = RichTextLineDesc::new(Rect::ZERO, text, Vec::new())
        .with_default_color(color)
        .with_word_wrap(true);
    desc.base_style.font_size = size;
    desc.base_style.weight = weight;
    ui.rich_text_line(key, desc);
}

#[derive(Clone, Debug)]
struct ControlledCheckboxWidget(CheckboxDesc);

impl UiWidget for ControlledCheckboxWidget {
    type State = CheckState;
    const FOCUS_CONTRACT: unbound_widgets::FocusContract = CheckboxDesc::FOCUS_CONTRACT;

    fn initial_state(&self) -> Self::State {
        self.0.state
    }

    fn sync_state(&self, state: &mut Self::State) {
        *state = self.0.state;
    }

    fn intrinsic_size(&self, text_ctx: &mut TextCtx<'_>) -> Vec2 {
        self.0.intrinsic_size(text_ctx)
    }

    fn reduce(
        &self,
        state: &mut Self::State,
        rect: Rect,
        event: &WidgetInputEvent,
        ctx: &WidgetReduceCtx,
    ) -> WidgetReduceOutcome {
        self.0.reduce(state, rect, event, ctx)
    }

    fn emit_laid_out(
        &self,
        node: u64,
        rect: Rect,
        control: ControlState,
        state: &Self::State,
        text_ctx: &mut TextCtx<'_>,
    ) -> WidgetOutput {
        self.0.emit_laid_out(node, rect, control, state, text_ctx)
    }
}

fn controlled_checkbox(ui: &mut ViewBuilder<'_>, key: u64, desc: CheckboxDesc) {
    let mut layout = RawNodeDesc::container();
    layout.flex_shrink = 0.0;
    ui.add_with_layout(key, layout, ControlledCheckboxWidget(desc));
}

fn checkbox_with_description_card(
    ui: &mut ViewBuilder<'_>,
    key: u64,
    desc: CheckBoxWithDescriptionDesc,
) {
    let mut layout = RawNodeDesc::container();
    layout.flex_grow = 1.0;
    layout.flex_shrink = 1.0;
    layout.min_width = Dim::px(0.0);
    ui.add_with_layout(key, layout, desc);
}

#[derive(Clone, Debug)]
struct DisabledAwareButton {
    inner: ButtonDesc,
    disabled: bool,
}

impl UiWidget for DisabledAwareButton {
    type State = <ButtonDesc as UiWidget>::State;
    const FOCUS_CONTRACT: unbound_widgets::FocusContract = ButtonDesc::FOCUS_CONTRACT;

    fn initial_state(&self) -> Self::State {
        self.inner.initial_state()
    }

    fn sync_state(&self, state: &mut Self::State) {
        self.inner.sync_state(state);
    }

    fn intrinsic_size(&self, text_ctx: &mut TextCtx<'_>) -> Vec2 {
        self.inner.intrinsic_size(text_ctx)
    }

    fn reduce(
        &self,
        state: &mut Self::State,
        rect: Rect,
        event: &WidgetInputEvent,
        ctx: &WidgetReduceCtx,
    ) -> WidgetReduceOutcome {
        if self.disabled {
            return WidgetReduceOutcome::ignored();
        }
        self.inner.reduce(state, rect, event, ctx)
    }

    fn emit_laid_out(
        &self,
        node: u64,
        rect: Rect,
        control: ControlState,
        state: &Self::State,
        text_ctx: &mut TextCtx<'_>,
    ) -> WidgetOutput {
        let effective = ControlState {
            disabled: control.disabled || self.disabled,
            ..control
        };
        self.inner
            .emit_laid_out(node, rect, effective, state, text_ctx)
    }
}

fn wizard_button(ui: &mut ViewBuilder<'_>, key: u64, desc: ButtonDesc, disabled: bool) {
    let mut layout = RawNodeDesc::container();
    layout.flex_shrink = 0.0;
    ui.add_with_layout(
        key,
        layout,
        DisabledAwareButton {
            inner: desc,
            disabled,
        },
    );
}

fn sanitize_app_folder_name(app_name: &str) -> String {
    let cleaned: String = app_name
        .chars()
        .filter(|&ch| {
            !matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                && !ch.is_ascii_control()
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        "Application".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[must_use]
pub fn parse_hex_accent(hex: &str) -> Option<Color> {
    let raw = hex.strip_prefix('#')?;
    if raw.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
    let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
    let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
    Some(Color::from_srgb8(r, g, b, 255))
}

pub fn run_installer_gui(config: GuiLaunchConfig) -> Result<ExitCode> {
    let _ = install_console_capture(ConsoleCaptureConfig::default());

    let lang = detect_system_locale();
    let title = UiStrings::for_locale(lang).window_title(&config.manifest.app.name);
    let use_mica = config.manifest.theme.use_mica;
    let splash_cfg = config.splash.clone();
    let icon_png = config.manifest.theme.icon_png_bytes().ok().flatten();
    let window_icon = icon_png
        .as_deref()
        .and_then(|bytes| AppIcon::from_png_bytes(bytes).ok());

    let (app, exit_code) = InstallerApp::new_with_language(config, lang);
    let app = app.with_predecoded_icon_png(icon_png);

    let initial_dark = system_prefers_dark_mode().unwrap_or(false);
    let window_config = WindowConfig {
        title,
        width: DEFAULT_WINDOW_WIDTH,
        height: DEFAULT_WINDOW_HEIGHT,
        min_width: MIN_WINDOW_WIDTH,
        min_height: MIN_WINDOW_HEIGHT,
        max_width: None,
        max_height: None,
        resizable: true,
        decorations: false,
        position: WindowPosition::CenterPrimary,
        backdrop: use_mica.then_some(WindowBackdropMaterial::Mica),
        corner_preference: WindowCornerPreference::Round,
        ..WindowConfig::default()
    };
    let window_config = if let Some(icon) = window_icon.as_ref() {
        icon.apply_to_window_config_for_theme(window_config, initial_dark)
    } else {
        AppIcon::framework_default().apply_to_window_config_for_theme(window_config, initial_dark)
    };

    let runner = create_runner_with_icon(app, &window_config, window_icon);
    let win = PlatformWindow::new(&window_config).map_err(|err| InstallerError::System {
        operation: "run_installer_gui".to_owned(),
        detail: err.to_string(),
    })?;
    run_window_with_splash(win, runner, splash_cfg)?;

    let code = *exit_code
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(code)
}

fn create_runner_with_icon(
    app: InstallerApp,
    window_config: &WindowConfig,
    window_icon: Option<AppIcon>,
) -> Box<WindowedRunner<InstallerApp>> {
    let runner = WindowedRunner::with_host_capabilities(
        app,
        window_config,
        HostCapabilities::from_profile(HostProfile::DesktopApp),
    );
    Box::new(if let Some(icon) = window_icon {
        runner.with_app_icon(icon)
    } else {
        runner
    })
}

fn run_window_with_splash(
    win: PlatformWindow,
    runner: Box<WindowedRunner<InstallerApp>>,
    splash_cfg: Option<SplashConfig>,
) -> Result<()> {
    let runner = *runner;
    let run_result = if let Some(splash_cfg) = splash_cfg
        && splash_cfg.enabled
    {
        let policy = runner.runtime().motion_policy();
        let startup_handle = StartupHandle::default();
        startup_handle.mark_ready();
        win.run(runner.with_splash_controller(
            SplashController::new(splash_cfg, std::time::Instant::now(), policy),
            startup_handle,
        ))
    } else {
        win.run(runner)
    };
    run_result.map_err(|err| InstallerError::System {
        operation: "run_installer_gui".to_owned(),
        detail: err.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use semver::Version;
    use unbound_app::prelude::PointerButton;
    use unbound_app::testing::HeadlessTestHarness;
    use unbound_installer_core::{
        AppMetadata, ComponentSpec, InstallConfig, InstallReceipt, InstallStage, ScopePolicy,
        ThemeSpec, UninstallSizeBreakdown,
    };

    use super::*;

    fn test_manifest(with_license: bool, theme: ThemeSpec) -> InstallerManifest {
        InstallerManifest {
            schema_version: unbound_installer_core::CURRENT_SCHEMA_VERSION,
            app: AppMetadata {
                id: "dev.unbound.wizard".to_owned(),
                name: "Unbound Wizard".to_owned(),
                version: "1.2.0".to_owned(),
                publisher: "Unbound Labs".to_owned(),
                description: Some("Fast native installer powered by Unbound-UI.".to_owned()),
                homepage: None,
                support_url: None,
                license_file: None,
                license_text: with_license
                    .then(|| "Apache-2.0 License\nAll rights reserved.".to_owned()),
                executable: "wizard.exe".to_owned(),
                icon: None,
                version_probe_args: Vec::new(),
            },
            install: InstallConfig {
                scope: ScopePolicy::UserChoice,
                default_scope: InstallScope::PerUser,
                ..InstallConfig::default()
            },
            components: vec![
                ComponentSpec {
                    id: "core".to_owned(),
                    name: "Core Files".to_owned(),
                    description: None,
                    required: true,
                    default_selected: true,
                    size_bytes: 16 * 1024 * 1024,
                    depends_on: Vec::new(),
                    payload_prefix: "core".to_owned(),
                    parent: None,
                },
                ComponentSpec {
                    id: "cli".to_owned(),
                    name: "CLI Tools".to_owned(),
                    description: None,
                    required: false,
                    default_selected: false,
                    size_bytes: 4 * 1024 * 1024,
                    depends_on: vec!["core".to_owned()],
                    payload_prefix: "cli".to_owned(),
                    parent: None,
                },
            ],
            storage_paths: Vec::new(),
            shortcuts: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            hooks: Default::default(),
            theme,
        }
    }

    fn test_config(manifest: InstallerManifest, worker: InstallWorkerFn) -> GuiLaunchConfig {
        GuiLaunchConfig {
            manifest,
            existing_state: ExistingInstallState::NotInstalled,
            default_dir: PathBuf::from("/opt/unbound-wizard"),
            worker,
            default_dir_resolver: None,
            on_launch_app: None,
            initial_action: None,
            uninstall_breakdown: None,
            uninstall_size_scanner: None,
            extension: None,
            splash: None,
            system: None,
        }
    }

    fn noop_worker() -> InstallWorkerFn {
        Arc::new(|_req, _sink, _cancel, _done| {})
    }

    fn click_widget(harness: &mut HeadlessTestHarness<InstallerApp>, key: u64) {
        let rect = harness
            .runtime()
            .widget_rect(key)
            .unwrap_or_else(|| panic!("expected widget rect for key {key}"));
        let center = rect.center();
        let _ = harness
            .runtime_mut()
            .pointer_down(center, PointerButton::Left);
        let _ = harness
            .runtime_mut()
            .pointer_up(center, PointerButton::Left);
        let _ = harness.step_frame(1.0 / 60.0);
    }

    fn widget_width(harness: &HeadlessTestHarness<InstallerApp>, key: u64) -> f32 {
        harness
            .runtime()
            .widget_rect(key)
            .unwrap_or_else(|| panic!("expected widget rect for key {key}"))
            .width()
    }

    fn test_receipt(version: &str) -> InstallReceipt {
        InstallReceipt {
            schema_version: unbound_installer_core::CURRENT_SCHEMA_VERSION,
            app_id: "dev.unbound.wizard".to_owned(),
            app_name: "Unbound Wizard".to_owned(),
            version: version.to_owned(),
            scope: InstallScope::PerUser,
            install_dir: PathBuf::from("/opt/unbound-wizard"),
            installed_components: vec!["core".to_owned()],
            installed_files: vec![PathBuf::from("/opt/unbound-wizard/wizard.exe")],
            shortcuts: Vec::new(),
            shortcut_locations_offered: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            created_registry_keys: Vec::new(),
            arp_registered: true,
            uninstaller_path: Some(PathBuf::from("/opt/unbound-wizard/uninstall.exe")),
            owns_install_dir: true,
            storage_paths: Vec::new(),
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
            manifest_snapshot: None,
        }
    }

    #[test]
    fn parse_hex_accent_parses_valid_and_rejects_invalid() {
        assert!(parse_hex_accent("#0078D4").is_some());
        assert!(parse_hex_accent("#ff00aa").is_some());
        assert!(parse_hex_accent("0078D4").is_none());
        assert!(parse_hex_accent("#12345").is_none());
        assert!(parse_hex_accent("#GGGGGG").is_none());
    }

    #[test]
    fn headless_initial_render_and_page_navigation_with_tree_components() {
        let manifest = test_manifest(
            true,
            ThemeSpec {
                mode: ThemePreference::Light,
                accent_color: Some("#0078D4".to_owned()),
                ..ThemeSpec::default()
            },
        );
        let (app, _exit) = InstallerApp::new(test_config(manifest, noop_worker()));
        let app = app.with_language(Locale::EnUs);

        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        harness.runtime_mut().enable_debug_sanitizers(true);

        let report = harness.step_frame(1.0 / 60.0);
        assert!(report.primitives > 0);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Welcome
        );

        click_widget(&mut harness, keys::BTN_NEXT);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::License
        );

        click_widget(&mut harness, keys::BTN_NEXT);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::License
        );

        click_widget(&mut harness, keys::CHECK_LICENSE);
        assert!(harness.runtime().state().view_model().license_accepted());
        click_widget(&mut harness, keys::BTN_NEXT);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Options
        );

        assert!(
            !harness
                .runtime()
                .state()
                .view_model()
                .is_component_selected("cli")
        );
        click_widget(&mut harness, keys::TREE_CHECK_ALL);
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .is_component_selected("cli")
        );
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .are_all_components_selected()
        );

        click_widget(&mut harness, keys::TREE_CHECK_ALL);
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .is_component_selected("core")
        );
        assert!(
            !harness
                .runtime()
                .state()
                .view_model()
                .is_component_selected("cli")
        );
    }

    #[test]
    fn headless_uninstall_confirm_page_defaults_and_toggles() {
        let mut cfg = test_config(test_manifest(false, ThemeSpec::default()), noop_worker());
        cfg.initial_action = Some(InstallAction::Uninstall);
        cfg.uninstall_breakdown = Some(UninstallSizeBreakdown {
            app_bytes: 50 * 1024 * 1024,
            cache_bytes: 12 * 1024 * 1024,
            data_bytes: 8 * 1024 * 1024,
            app_dir: PathBuf::from("/opt/unbound-wizard"),
            cache_dirs: vec![PathBuf::from("/tmp/cache")],
            data_dirs: vec![PathBuf::from("/tmp/data")],
            ..UninstallSizeBreakdown::default()
        });

        let (app, _exit) = InstallerApp::new(cfg);
        let app = app.with_language(Locale::ZhCn);
        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        let _ = harness.step_frame(1.0 / 60.0);

        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::UninstallConfirm
        );
        assert!(harness.runtime().state().view_model().remove_cache());
        assert!(!harness.runtime().state().view_model().remove_data());

        assert!(
            harness
                .runtime()
                .widget_rect(keys::CHECK_UNINSTALL_APP_LOCKED)
                .is_some(),
            "BG-02 locked app files card should be laid out"
        );
        click_widget(&mut harness, keys::CHECK_UNINSTALL_APP_LOCKED);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::UninstallConfirm
        );

        click_widget(&mut harness, keys::CHECK_REMOVE_CACHE);
        click_widget(&mut harness, keys::CHECK_REMOVE_DATA);
        assert!(!harness.runtime().state().view_model().remove_cache());
        assert!(harness.runtime().state().view_model().remove_data());
        click_widget(&mut harness, keys::CHECK_REMOVE_DATA);
        assert!(!harness.runtime().state().view_model().remove_data());
        click_widget(&mut harness, keys::CHECK_REMOVE_DATA);
        assert!(harness.runtime().state().view_model().remove_data());
    }

    #[test]
    fn headless_async_progress_and_completion_drive_redraw() {
        let (proceed_tx, proceed_rx) = std::sync::mpsc::channel::<()>();
        let proceed_rx = Arc::new(Mutex::new(proceed_rx));
        let progress_sent = Arc::new(AtomicBool::new(false));
        let progress_sent_flag = Arc::clone(&progress_sent);

        let worker: InstallWorkerFn = Arc::new(move |req, sink, _cancel, done| {
            sink.on_progress(InstallProgress::new(
                InstallStage::Extracting,
                60,
                "Extracting component core",
                Some("wizard.exe".to_owned()),
            ));
            progress_sent_flag.store(true, Ordering::SeqCst);

            let _ = proceed_rx
                .lock()
                .expect("lock receiver")
                .recv_timeout(std::time::Duration::from_secs(5));

            done(WorkerCompletion::Succeeded(Box::new(InstallOutcome {
                action: req.action,
                install_dir: req
                    .install_dir
                    .unwrap_or_else(|| PathBuf::from("/opt/unbound-wizard")),
                scope: req.scope,
                dry_run: false,
                installed_components: req.selected_components,
                installed_files: vec![PathBuf::from("/opt/unbound-wizard/wizard.exe")],
                removed_files: Vec::new(),
                receipt: None,
                warnings: Vec::new(),
            })));
        });

        let (app, exit_code) = InstallerApp::new(test_config(
            test_manifest(false, ThemeSpec::default()),
            worker,
        ));
        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        let _ = harness.step_frame(1.0 / 60.0);

        click_widget(&mut harness, keys::BTN_NEXT);
        click_widget(&mut harness, keys::BTN_NEXT);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if progress_sent.load(Ordering::SeqCst) {
                let _ = harness.runtime_mut().dispatch(AppEvent::Custom {
                    id: EVT_DRAIN_QUEUE,
                    payload: String::new(),
                });
                let _ = harness.step_frame(1.0 / 60.0);
                if harness.runtime().state().view_model().progress_percent() == 60 {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert_eq!(
            harness.runtime().state().view_model().progress_percent(),
            60
        );

        let _ = proceed_tx.send(());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let _ = harness.runtime_mut().dispatch(AppEvent::Custom {
                id: EVT_DRAIN_QUEUE,
                payload: String::new(),
            });
            let _ = harness.step_frame(1.0 / 60.0);
            if harness.runtime().state().view_model().page() == WizardPage::Complete {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Complete
        );
        assert_eq!(
            *exit_code.lock().expect("lock exit code"),
            ExitCode::Success
        );
    }

    #[test]
    fn headless_worker_panic_transitions_to_error_page() {
        let worker: InstallWorkerFn = Arc::new(move |_req, _sink, _cancel, _done| {
            panic!("simulated worker crash");
        });

        let (app, exit_code) = InstallerApp::new(test_config(
            test_manifest(false, ThemeSpec::default()),
            worker,
        ));

        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        let _ = harness.step_frame(1.0 / 60.0);

        click_widget(&mut harness, keys::BTN_NEXT);
        click_widget(&mut harness, keys::BTN_NEXT);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let _ = harness.runtime_mut().dispatch(AppEvent::Custom {
                id: EVT_DRAIN_QUEUE,
                payload: String::new(),
            });
            let _ = harness.step_frame(1.0 / 60.0);
            if harness.runtime().state().view_model().page() == WizardPage::Error {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Error
        );
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .error_message()
                .is_some_and(|msg| msg.contains("simulated worker crash"))
        );
        assert_eq!(
            *exit_code
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            ExitCode::GeneralError
        );
    }

    #[test]
    fn dropping_installer_state_cancels_running_worker() {
        let (started_tx, started_rx) = std::sync::mpsc::channel::<CancellationToken>();
        let started_tx = Arc::new(Mutex::new(Some(started_tx)));

        let worker: InstallWorkerFn = Arc::new(move |_req, _sink, cancel, _done| {
            if let Some(tx) = started_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let _ = tx.send(cancel.clone());
            }
            for _ in 0..200 {
                if cancel.is_cancelled() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });

        let (app, _exit_code) = InstallerApp::new(test_config(
            test_manifest(false, ThemeSpec::default()),
            worker,
        ));

        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        let _ = harness.step_frame(1.0 / 60.0);

        click_widget(&mut harness, keys::BTN_NEXT);
        click_widget(&mut harness, keys::BTN_NEXT);

        let token = started_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("worker should start and send cancel token");
        assert!(!token.is_cancelled());

        drop(harness);
        assert!(token.is_cancelled());
    }

    #[test]
    fn language_popup_switches_language_and_dismisses_cleanly() {
        let (app, _exit_code) = InstallerApp::new(test_config(
            test_manifest(false, ThemeSpec::default()),
            noop_worker(),
        ));
        let app = app.with_language(Locale::EnUs);
        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        let _ = harness.step_frame(1.0 / 60.0);

        assert_eq!(harness.runtime().state().language(), Locale::EnUs);

        click_widget(&mut harness, keys::BTN_LANGUAGE);
        let _ = harness.step_frame(1.0 / 60.0);
        assert!(harness.runtime().state().lang_menu.is_open());

        let _ = harness.runtime_mut().dispatch(AppEvent::ContextMenuAction {
            menu: keys::MENU_LANGUAGE,
            path: vec![1],
        });
        let _ = harness.step_frame(1.0 / 60.0);
        assert_eq!(harness.runtime().state().language(), Locale::ZhCn);
        assert!(!harness.runtime().state().lang_menu.is_open());

        click_widget(&mut harness, keys::BTN_LANGUAGE);
        let _ = harness.step_frame(1.0 / 60.0);
        assert!(harness.runtime().state().lang_menu.is_open());

        let _ = harness.runtime_mut().dispatch(AppEvent::OverlayDismissed {
            node: keys::MENU_LANGUAGE,
        });
        let _ = harness.step_frame(1.0 / 60.0);
        assert!(!harness.runtime().state().lang_menu.is_open());
    }

    #[test]
    fn embedded_icon_asset_id_is_cached_across_frames() {
        let mut manifest = test_manifest(false, ThemeSpec::default());
        manifest.theme.icon_png_base64 = Some(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
                .to_owned(),
        );
        let (app, _exit_code) = InstallerApp::new(test_config(manifest, noop_worker()));
        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        let _ = harness.step_frame(1.0 / 60.0);
        let first_id = harness
            .runtime()
            .application()
            .cached_icon_asset()
            .expect("icon asset must be requested once on first frame");

        let _ = harness.step_frame(1.0 / 60.0);
        let _ = harness.step_frame(1.0 / 60.0);
        let later_id = harness
            .runtime()
            .application()
            .cached_icon_asset()
            .expect("icon asset remains cached");
        assert_eq!(first_id, later_id);
    }

    struct SampleExtension {
        allow_next: Arc<AtomicBool>,
        override_welcome_called: Arc<AtomicBool>,
        custom_page_rendered: Arc<AtomicBool>,
    }

    impl WizardExtension for SampleExtension {
        fn custom_pages(&self) -> Vec<crate::CustomPageSpec> {
            vec![crate::CustomPageSpec::new(
                "activation",
                "License Activation",
                WizardPage::Welcome,
            )]
        }

        fn render_builtin_page(
            &self,
            page: WizardPage,
            _vm: &WizardViewModel,
            _lang: Locale,
            ui: &mut ViewBuilder<'_>,
        ) -> bool {
            if page == WizardPage::Welcome {
                self.override_welcome_called.store(true, Ordering::SeqCst);
                ui.text_primary(9001, "Custom Branded Welcome", 16.0, 600);
                return true;
            }
            false
        }

        fn render_custom_page(
            &self,
            page_id: &str,
            _vm: &WizardViewModel,
            _lang: Locale,
            ui: &mut ViewBuilder<'_>,
        ) {
            if page_id == "activation" {
                self.custom_page_rendered.store(true, Ordering::SeqCst);
                ui.text_primary(9002, "Enter Activation Key", 15.0, 600);
            }
        }

        fn can_go_next(&self, page_id: &str, _vm: &WizardViewModel) -> bool {
            if page_id == "activation" {
                self.allow_next.load(Ordering::SeqCst)
            } else {
                true
            }
        }
    }

    #[test]
    fn wizard_extension_overrides_builtin_and_inserts_custom_step_with_guard() {
        let allow_next = Arc::new(AtomicBool::new(false));
        let override_welcome_called = Arc::new(AtomicBool::new(false));
        let custom_page_rendered = Arc::new(AtomicBool::new(false));

        let mut cfg = test_config(test_manifest(false, ThemeSpec::default()), noop_worker());
        cfg.extension = Some(Arc::new(SampleExtension {
            allow_next: Arc::clone(&allow_next),
            override_welcome_called: Arc::clone(&override_welcome_called),
            custom_page_rendered: Arc::clone(&custom_page_rendered),
        }));

        let (app, _exit_code) = InstallerApp::new(cfg);
        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        let _ = harness.step_frame(1.0 / 60.0);
        assert!(override_welcome_called.load(Ordering::SeqCst));
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Welcome
        );

        click_widget(&mut harness, keys::BTN_NEXT);
        let _ = harness.step_frame(1.0 / 60.0);
        assert_eq!(
            harness.runtime().state().view_model().active_custom_page(),
            Some("activation")
        );
        assert!(custom_page_rendered.load(Ordering::SeqCst));

        click_widget(&mut harness, keys::BTN_NEXT);
        let _ = harness.step_frame(1.0 / 60.0);
        assert_eq!(
            harness.runtime().state().view_model().active_custom_page(),
            Some("activation")
        );

        allow_next.store(true, Ordering::SeqCst);
        harness.runtime_mut().request_full_rebuild();
        let _ = harness.step_frame(1.0 / 60.0);
        click_widget(&mut harness, keys::BTN_NEXT);
        let _ = harness.step_frame(1.0 / 60.0);
        assert_eq!(
            harness.runtime().state().view_model().active_custom_page(),
            None
        );
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Options
        );

        click_widget(&mut harness, keys::BTN_BACK);
        let _ = harness.step_frame(1.0 / 60.0);
        assert_eq!(
            harness.runtime().state().view_model().active_custom_page(),
            Some("activation")
        );
    }

    #[test]
    fn headless_maintenance_selection_buttons_align_to_settings_min_width_on_click() {
        use unbound_theme::typography::geometry::SETTINGS_BUTTON_MIN_WIDTH;

        const WIDTH_EPSILON: f32 = 0.5;

        let mut cfg = test_config(test_manifest(false, ThemeSpec::default()), noop_worker());
        cfg.existing_state = ExistingInstallState::SameVersion {
            version: Version::new(1, 2, 0),
            receipt: Box::new(test_receipt("1.2.0")),
        };

        let (app, _exit_code) = InstallerApp::new(cfg);
        let app = app.with_language(Locale::EnUs);
        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        harness.runtime_mut().enable_debug_sanitizers(true);

        let _ = harness.step_frame(1.0 / 60.0);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Welcome
        );
        click_widget(&mut harness, keys::BTN_NEXT);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Maintenance
        );
        assert_eq!(
            harness.runtime().state().view_model().action(),
            InstallAction::Repair
        );

        let all_keys = [
            keys::MAINT_REPAIR,
            keys::MAINT_MODIFY,
            keys::MAINT_UNINSTALL,
        ];
        for key in all_keys {
            let width = widget_width(&harness, key);
            assert!(
                (width - SETTINGS_BUTTON_MIN_WIDTH).abs() < WIDTH_EPSILON,
                "initial maintenance button {key} should match settings slot min width: got={width}, expected={SETTINGS_BUTTON_MIN_WIDTH}"
            );
        }

        let transitions = [
            (keys::MAINT_MODIFY, InstallAction::Modify),
            (keys::MAINT_UNINSTALL, InstallAction::Uninstall),
            (keys::MAINT_REPAIR, InstallAction::Repair),
        ];

        for (target_key, expected_action) in transitions {
            click_widget(&mut harness, target_key);
            assert_eq!(
                harness.runtime().state().view_model().action(),
                expected_action
            );

            for key in all_keys {
                let width = widget_width(&harness, key);
                assert!(
                    (width - SETTINGS_BUTTON_MIN_WIDTH).abs() < WIDTH_EPSILON,
                    "maintenance button {key} should stay aligned to settings slot min width after selecting {target_key}: got={width}, expected={SETTINGS_BUTTON_MIN_WIDTH}"
                );
            }
        }
    }

    #[test]
    fn options_page_renders_and_toggles_dual_shortcut_checkboxes_independently() {
        use unbound_installer_core::{ShortcutLocation, ShortcutSpec};

        let mut manifest = test_manifest(true, ThemeSpec::default());
        manifest.shortcuts = vec![
            ShortcutSpec {
                name: "Demo".to_owned(),
                target: "demo.exe".to_owned(),
                arguments: None,
                description: None,
                icon: None,
                icon_index: 0,
                working_dir: None,
                app_user_model_id: None,
                categories: Vec::new(),
                startup_wm_class: None,
                terminal: false,
                location: ShortcutLocation::StartMenuProgramFolder,
                component: None,
                default_enabled: true,
                optional: true,
            },
            ShortcutSpec {
                name: "Demo".to_owned(),
                target: "demo.exe".to_owned(),
                arguments: None,
                description: None,
                icon: None,
                icon_index: 0,
                working_dir: None,
                app_user_model_id: None,
                categories: Vec::new(),
                startup_wm_class: None,
                terminal: false,
                location: ShortcutLocation::Desktop,
                component: None,
                default_enabled: false,
                optional: true,
            },
        ];

        let cfg = test_config(manifest, noop_worker());
        let (app, _) = InstallerApp::new(cfg);
        let mut harness = HeadlessTestHarness::new(
            app.with_language(Locale::EnUs),
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
        );
        let _ = harness.step_frame(1.0 / 60.0);

        click_widget(&mut harness, keys::BTN_NEXT);
        click_widget(&mut harness, keys::CHECK_LICENSE);
        click_widget(&mut harness, keys::BTN_NEXT);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Options
        );

        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .create_start_menu_shortcuts()
        );
        assert!(
            !harness
                .runtime()
                .state()
                .view_model()
                .create_desktop_shortcuts()
        );

        click_widget(&mut harness, keys::CHECK_DESKTOP_SHORTCUTS);
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .create_desktop_shortcuts()
        );
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .create_start_menu_shortcuts()
        );

        click_widget(&mut harness, keys::CHECK_START_MENU_SHORTCUTS);
        assert!(
            !harness
                .runtime()
                .state()
                .view_model()
                .create_start_menu_shortcuts()
        );
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .create_desktop_shortcuts()
        );
    }

    #[test]
    fn uninstall_confirm_shows_async_scan_and_partial_skip_without_blocking() {
        let manifest = test_manifest(true, ThemeSpec::default());
        let mut cfg = test_config(manifest, noop_worker());
        cfg.initial_action = Some(InstallAction::Uninstall);
        let (app, _) = InstallerApp::new(cfg);
        let app_handle = app.clone();
        let mut harness = HeadlessTestHarness::new(
            app.with_language(Locale::EnUs),
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
        );
        let _ = harness.step_frame(1.0 / 60.0);

        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::UninstallConfirm
        );
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .uninstall_breakdown()
                .is_none()
        );

        app_handle.enqueue_uninstall_breakdown(Some(UninstallSizeBreakdown {
            app_bytes: 10 * 1024 * 1024,
            cache_bytes: 4 * 1024 * 1024,
            data_bytes: 2 * 1024 * 1024,
            skipped_entries: 3,
            ..UninstallSizeBreakdown::default()
        }));
        let _ = harness.runtime_mut().dispatch(AppEvent::Custom {
            id: EVT_DRAIN_QUEUE,
            payload: String::new(),
        });
        let _ = harness.step_frame(1.0 / 60.0);

        let vm = harness.runtime().state().view_model();
        assert_eq!(vm.uninstall_scan_state(), UninstallScanState::Ready);
        let breakdown = vm.uninstall_breakdown().expect("breakdown populated");
        assert_eq!(breakdown.skipped_entries, 3);
        assert_eq!(breakdown.app_bytes, 10 * 1024 * 1024);
    }

    #[test]
    fn options_page_stacks_shortcut_and_path_checkboxes_vertically_with_8px_gap_across_languages() {
        use unbound_installer_core::{ShortcutLocation, ShortcutSpec};

        let mut manifest = test_manifest(false, ThemeSpec::default());
        manifest.shortcuts = vec![
            ShortcutSpec {
                name: "Demo".to_owned(),
                target: "demo.exe".to_owned(),
                arguments: None,
                description: None,
                icon: None,
                icon_index: 0,
                working_dir: None,
                app_user_model_id: None,
                categories: Vec::new(),
                startup_wm_class: None,
                terminal: false,
                location: ShortcutLocation::StartMenuProgramFolder,
                component: None,
                default_enabled: true,
                optional: true,
            },
            ShortcutSpec {
                name: "Demo".to_owned(),
                target: "demo.exe".to_owned(),
                arguments: None,
                description: None,
                icon: None,
                icon_index: 0,
                working_dir: None,
                app_user_model_id: None,
                categories: Vec::new(),
                startup_wm_class: None,
                terminal: false,
                location: ShortcutLocation::Desktop,
                component: None,
                default_enabled: true,
                optional: true,
            },
        ];
        manifest.path_entries = vec![unbound_installer_core::PathEntrySpec {
            relative_dir: "bin".to_owned(),
            component: None,
        }];

        for &lang in Locale::ALL.as_slice() {
            let cfg = test_config(manifest.clone(), noop_worker());
            let (app, _) = InstallerApp::new(cfg);
            let mut harness = HeadlessTestHarness::new(
                app.with_language(lang),
                MIN_WINDOW_WIDTH,
                MIN_WINDOW_HEIGHT,
            );
            let _ = harness.step_frame(1.0 / 60.0);

            click_widget(&mut harness, keys::BTN_NEXT);
            assert_eq!(
                harness.runtime().state().view_model().page(),
                WizardPage::Options
            );

            let start_rect = harness
                .runtime()
                .widget_rect(keys::CHECK_START_MENU_SHORTCUTS)
                .expect("start menu checkbox rect");
            let desktop_rect = harness
                .runtime()
                .widget_rect(keys::CHECK_DESKTOP_SHORTCUTS)
                .expect("desktop checkbox rect");
            let path_rect = harness
                .runtime()
                .widget_rect(keys::CHECK_PATH)
                .expect("path checkbox rect");

            assert!(
                desktop_rect.min().y > start_rect.max().y,
                "{lang:?}: desktop checkbox should be below start menu checkbox: {start_rect:?} vs {desktop_rect:?}"
            );
            assert!(
                path_rect.min().y > desktop_rect.max().y,
                "{lang:?}: path checkbox should be below desktop checkbox: {desktop_rect:?} vs {path_rect:?}"
            );
            assert!(
                (desktop_rect.min().x - start_rect.min().x).abs() <= 0.5
                    && (path_rect.min().x - desktop_rect.min().x).abs() <= 0.5,
                "{lang:?}: vertical option checkboxes should share left edge: start={start_rect:?}, desktop={desktop_rect:?}, path={path_rect:?}"
            );

            let gap_first = desktop_rect.min().y - start_rect.max().y;
            let gap_second = path_rect.min().y - desktop_rect.max().y;
            assert!(
                (gap_first - 8.0).abs() <= 0.5 && (gap_second - 8.0).abs() <= 0.5,
                "{lang:?}: expected 8px vertical spacing, got gap1={gap_first}, gap2={gap_second}"
            );

            let max_x = MIN_WINDOW_WIDTH as f32;
            for (name, rect) in [
                ("start_menu", start_rect),
                ("desktop", desktop_rect),
                ("path", path_rect),
            ] {
                assert!(
                    rect.max().x <= max_x,
                    "{lang:?}: {name} checkbox overflowed window width {max_x}: {rect:?}"
                );
            }
        }
    }

    #[test]
    fn options_page_locks_all_required_shortcuts_and_allows_mixed_toggle() {
        use unbound_installer_core::{ShortcutLocation, ShortcutSpec};

        let mut manifest = test_manifest(false, ThemeSpec::default());
        manifest.shortcuts = vec![
            ShortcutSpec {
                name: "Demo Required".to_owned(),
                target: "demo.exe".to_owned(),
                arguments: None,
                description: None,
                icon: None,
                icon_index: 0,
                working_dir: None,
                app_user_model_id: None,
                categories: Vec::new(),
                startup_wm_class: None,
                terminal: false,
                location: ShortcutLocation::StartMenuProgramFolder,
                component: None,
                default_enabled: true,
                optional: false,
            },
            ShortcutSpec {
                name: "Demo Optional".to_owned(),
                target: "demo.exe".to_owned(),
                arguments: None,
                description: None,
                icon: None,
                icon_index: 0,
                working_dir: None,
                app_user_model_id: None,
                categories: Vec::new(),
                startup_wm_class: None,
                terminal: false,
                location: ShortcutLocation::StartMenuProgramFolder,
                component: None,
                default_enabled: true,
                optional: true,
            },
            ShortcutSpec {
                name: "Demo Desktop".to_owned(),
                target: "demo.exe".to_owned(),
                arguments: None,
                description: None,
                icon: None,
                icon_index: 0,
                working_dir: None,
                app_user_model_id: None,
                categories: Vec::new(),
                startup_wm_class: None,
                terminal: false,
                location: ShortcutLocation::Desktop,
                component: None,
                default_enabled: false,
                optional: false,
            },
        ];

        let cfg = test_config(manifest, noop_worker());
        let (app, _) = InstallerApp::new(cfg);
        let mut harness = HeadlessTestHarness::new(
            app.with_language(Locale::EnUs),
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
        );
        let _ = harness.step_frame(1.0 / 60.0);

        click_widget(&mut harness, keys::BTN_NEXT);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Options
        );

        let vm = harness.runtime().state().view_model();
        assert!(vm.is_desktop_shortcut_locked());
        assert!(vm.create_desktop_shortcuts());
        assert!(!vm.is_start_menu_shortcut_locked());
        assert!(vm.create_start_menu_shortcuts());

        click_widget(&mut harness, keys::CHECK_DESKTOP_SHORTCUTS);
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .create_desktop_shortcuts()
        );

        click_widget(&mut harness, keys::CHECK_START_MENU_SHORTCUTS);
        assert!(
            !harness
                .runtime()
                .state()
                .view_model()
                .create_start_menu_shortcuts()
        );
        click_widget(&mut harness, keys::CHECK_START_MENU_SHORTCUTS);
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .create_start_menu_shortcuts()
        );
    }

    #[test]
    fn headless_complete_page_finish_respects_launch_checkbox_state() {
        let expected_dir = PathBuf::from("/opt/unbound-wizard-launch");

        let launched_checked = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let launched_checked_cb = Arc::clone(&launched_checked);
        let dir_for_worker = expected_dir.clone();
        let worker_checked: InstallWorkerFn = Arc::new(move |req, _sink, _cancel, done| {
            done(WorkerCompletion::Succeeded(Box::new(InstallOutcome {
                action: req.action,
                install_dir: dir_for_worker.clone(),
                scope: req.scope,
                dry_run: false,
                installed_components: req.selected_components,
                installed_files: vec![dir_for_worker.join("wizard.exe")],
                removed_files: Vec::new(),
                receipt: None,
                warnings: Vec::new(),
            })));
        });

        let mut cfg_checked =
            test_config(test_manifest(false, ThemeSpec::default()), worker_checked);
        cfg_checked.default_dir = expected_dir.clone();
        cfg_checked.on_launch_app = Some(Arc::new(move |outcome| {
            launched_checked_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(outcome.install_dir.clone());
        }));

        let (app_checked, _) = InstallerApp::new(cfg_checked);
        let mut harness = HeadlessTestHarness::new(
            app_checked.with_language(Locale::EnUs),
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
        );
        let _ = harness.step_frame(1.0 / 60.0);
        click_widget(&mut harness, keys::BTN_NEXT);
        click_widget(&mut harness, keys::BTN_NEXT);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let _ = harness.runtime_mut().dispatch(AppEvent::Custom {
                id: EVT_DRAIN_QUEUE,
                payload: String::new(),
            });
            let _ = harness.step_frame(1.0 / 60.0);
            if harness.runtime().state().view_model().page() == WizardPage::Complete {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Complete
        );
        assert!(harness.runtime().state().view_model().launch_after_finish());
        click_widget(&mut harness, keys::BTN_FINISH);
        assert_eq!(
            *launched_checked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![expected_dir.clone()]
        );

        let launched_unchecked = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let launched_unchecked_cb = Arc::clone(&launched_unchecked);
        let dir_for_worker2 = expected_dir.clone();
        let worker_unchecked: InstallWorkerFn = Arc::new(move |req, _sink, _cancel, done| {
            done(WorkerCompletion::Succeeded(Box::new(InstallOutcome {
                action: req.action,
                install_dir: dir_for_worker2.clone(),
                scope: req.scope,
                dry_run: false,
                installed_components: req.selected_components,
                installed_files: vec![dir_for_worker2.join("wizard.exe")],
                removed_files: Vec::new(),
                receipt: None,
                warnings: Vec::new(),
            })));
        });

        let mut cfg_unchecked =
            test_config(test_manifest(false, ThemeSpec::default()), worker_unchecked);
        cfg_unchecked.default_dir = expected_dir;
        cfg_unchecked.on_launch_app = Some(Arc::new(move |outcome| {
            launched_unchecked_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(outcome.install_dir.clone());
        }));

        let (app_unchecked, _) = InstallerApp::new(cfg_unchecked);
        let mut harness2 = HeadlessTestHarness::new(
            app_unchecked.with_language(Locale::EnUs),
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
        );
        let _ = harness2.step_frame(1.0 / 60.0);
        click_widget(&mut harness2, keys::BTN_NEXT);
        click_widget(&mut harness2, keys::BTN_NEXT);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let _ = harness2.runtime_mut().dispatch(AppEvent::Custom {
                id: EVT_DRAIN_QUEUE,
                payload: String::new(),
            });
            let _ = harness2.step_frame(1.0 / 60.0);
            if harness2.runtime().state().view_model().page() == WizardPage::Complete {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert_eq!(
            harness2.runtime().state().view_model().page(),
            WizardPage::Complete
        );
        click_widget(&mut harness2, keys::CHECK_LAUNCH);
        assert!(
            !harness2
                .runtime()
                .state()
                .view_model()
                .launch_after_finish()
        );
        click_widget(&mut harness2, keys::BTN_FINISH);
        assert!(
            launched_unchecked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
        );
    }

    #[test]
    fn variant_b_layout_renders_steps_badge_drawer_and_body_without_overlap() {
        for mode in [ThemePreference::Light, ThemePreference::Dark] {
            let theme = ThemeSpec {
                mode,
                accent_color: Some("#4F46E5".to_owned()),
                ..ThemeSpec::default()
            };
            let manifest = test_manifest(true, theme);
            let (app, _exit) = InstallerApp::new(test_config(manifest, noop_worker()));
            let mut harness = HeadlessTestHarness::new(
                app.with_language(Locale::ZhCn),
                DEFAULT_WINDOW_WIDTH,
                DEFAULT_WINDOW_HEIGHT,
            );
            harness.runtime_mut().enable_debug_sanitizers(true);
            let _ = harness.step_frame(1.0 / 60.0);

            let steps_rect = harness
                .runtime()
                .widget_rect(keys::WIZARD_STEPS)
                .expect("variant B wizard steps rect");
            let badge_rect = harness
                .runtime()
                .widget_rect(keys::FLOW_BADGE)
                .expect("variant B flow badge rect");
            let body_rect = harness
                .runtime()
                .widget_rect(keys::BODY)
                .expect("workspace body rect");
            let drawer_rect = harness
                .runtime()
                .widget_rect(keys::DRAWER_TOGGLE)
                .expect("variant B drawer toggle rect");

            assert!(
                steps_rect.width() > 0.0 && badge_rect.width() > 0.0,
                "steps and flow badge should have non-zero width"
            );
            assert!(
                body_rect.min().y >= steps_rect.max().y - 0.5,
                "workspace body must sit below top wizard steps: steps={steps_rect:?}, body={body_rect:?}"
            );
            assert!(
                drawer_rect.min().y >= body_rect.max().y - 0.5,
                "drawer toggle must sit below workspace body: body={body_rect:?}, drawer={drawer_rect:?}"
            );

            click_widget(&mut harness, keys::BTN_NEXT);
            click_widget(&mut harness, keys::CHECK_LICENSE);
            click_widget(&mut harness, keys::BTN_NEXT);
            assert_eq!(
                harness.runtime().state().view_model().page(),
                WizardPage::Options
            );
        }
    }

    #[test]
    fn editorial_layout_reflows_cleanly_across_window_resize_dimensions() {
        let manifest = test_manifest(true, ThemeSpec::default());
        let (app, _exit) = InstallerApp::new(test_config(manifest, noop_worker()));
        let mut harness = HeadlessTestHarness::new(
            app.with_language(Locale::ZhCn),
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
        );
        harness.runtime_mut().enable_debug_sanitizers(true);

        for (w, h) in [
            (MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT),
            (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT),
            (1160, 740),
        ] {
            harness.runtime_mut().resize(Vec2::new(w as f32, h as f32));
            let _ = harness.step_frame(1.0 / 60.0);

            let steps_rect = harness
                .runtime()
                .widget_rect(keys::WIZARD_STEPS)
                .expect("wizard steps rect after resize");
            let body_rect = harness
                .runtime()
                .widget_rect(keys::BODY)
                .expect("body rect after resize");
            let drawer_rect = harness
                .runtime()
                .widget_rect(keys::DRAWER_TOGGLE)
                .expect("drawer toggle rect after resize");
            assert!(
                body_rect.min().y >= steps_rect.max().y - 0.5,
                "workspace body should never overlap top wizard steps at {w}x{h}"
            );
            assert!(
                drawer_rect.min().y >= body_rect.max().y - 0.5,
                "drawer toggle should sit below body at {w}x{h}"
            );
            assert!(
                body_rect.max().x <= w as f32 + 0.5,
                "workspace body should stay within window width {w}"
            );
            assert!(
                drawer_rect.max().y <= h as f32 + 0.5,
                "drawer toggle should stay within window height {h}"
            );
        }
    }

    #[test]
    fn headless_high_frequency_progress_batches_and_throttles_repaints_cleanly() {
        let worker: InstallWorkerFn = Arc::new(|_req, _sink, _cancel, _done| {});
        let (app, _exit_code) = InstallerApp::new(test_config(
            test_manifest(false, ThemeSpec::default()),
            worker,
        ));
        let queue_handle = Arc::clone(&app.queue);
        let wake_handle = Arc::clone(&app.wake_pending);

        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        let _ = harness.step_frame(1.0 / 60.0);
        click_widget(&mut harness, keys::BTN_NEXT);
        click_widget(&mut harness, keys::BTN_NEXT);

        wake_handle.store(true, Ordering::Release);
        {
            let mut guard = queue_handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.push_back(WorkerMessage::Progress(InstallProgress::new(
                InstallStage::Extracting,
                10,
                "Extracting files...",
                Some("a.bin".to_owned()),
            )));
        }
        let first_dirty = harness.runtime_mut().dispatch(AppEvent::Custom {
            id: EVT_DRAIN_QUEUE,
            payload: String::new(),
        });
        assert!(
            first_dirty.contains(DirtyFlags::PAINT),
            "stage transition progress must repaint immediately"
        );
        assert!(
            !wake_handle.load(Ordering::Acquire),
            "drain_queue must reset wake_pending"
        );

        {
            let mut guard = queue_handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for i in 0..120 {
                guard.push_back(WorkerMessage::Progress(InstallProgress::new(
                    InstallStage::Extracting,
                    20 + (i / 3) as u8,
                    "Extracting files...",
                    Some(format!("chunk_{i}.bin")),
                )));
            }
        }
        let throttled_dirty = harness.runtime_mut().dispatch(AppEvent::Custom {
            id: EVT_DRAIN_QUEUE,
            payload: String::new(),
        });
        assert_eq!(
            throttled_dirty,
            DirtyFlags::NONE,
            "rapid same-stage progress inside redraw window should defer repaint"
        );
        assert_eq!(
            harness.runtime().state().view_model().recent_logs().len(),
            121
        );
        assert!(
            harness
                .runtime()
                .state()
                .pending_progress_paint_timer
                .is_some(),
            "throttled progress must arm a trailing paint timer"
        );

        {
            let mut guard = queue_handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.push_back(WorkerMessage::Progress(InstallProgress::new(
                InstallStage::CreatingShortcuts,
                90,
                "Configuring shortcuts...",
                None,
            )));
        }
        let stage_dirty = harness.runtime_mut().dispatch(AppEvent::Custom {
            id: EVT_DRAIN_QUEUE,
            payload: String::new(),
        });
        assert!(
            stage_dirty.contains(DirtyFlags::PAINT),
            "subsequent stage change must bypass throttle and repaint immediately"
        );
        assert!(
            harness
                .runtime()
                .state()
                .pending_progress_paint_timer
                .is_none(),
            "immediate repaint should clear pending trailing timer"
        );
        assert_eq!(
            harness.runtime().state().view_model().progress_percent(),
            90
        );
    }
}
