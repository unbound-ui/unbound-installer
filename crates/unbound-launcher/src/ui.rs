//! 极简 Fluent 更新进度与确认窗口（基于 `unbound-app` + `unbound-widgets`）。
//!
//! 仅在检测到游戏更新或需要升级启动器时弹出；日常无更新/断网时完全不创建窗口。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use unbound_abi::{Dim, Edges, RawNodeDesc};
use unbound_app::window_runner::WindowedRunner;
use unbound_app::{
    AppContext, AppEvent, Application, DirtyFlags, EventOutcome, HostCapabilities, HostProfile,
    ViewBuilder, WindowCommand,
};
use unbound_math::Rect;
use unbound_platform::backend::PlatformWindow;
use unbound_platform::{
    WindowBackdropMaterial, WindowConfig, WindowCornerPreference, WindowPosition,
    system_prefers_dark_mode,
};
use unbound_theme::ThemeKind;
use unbound_widgets::{
    AlertDesc, BadgeDesc, ButtonDesc, ButtonSize, ButtonVariant, ProgressDesc, RichTextLineDesc,
    Severity,
};

use crate::config::LauncherConfig;
use crate::runner::{
    FastCheckOutcome, LauncherError, download_and_apply_game_update,
    download_and_handoff_launcher_update, format_bytes, launch_game,
};

const WINDOW_WIDTH: u32 = 480;
const WINDOW_HEIGHT: u32 = 270;
const EVT_DRAIN: u64 = 1;

mod keys {
    pub const ROOT: u64 = 10;
    pub const HEADER: u64 = 11;
    pub const TITLE: u64 = 12;
    pub const VERSION_BADGE: u64 = 13;
    pub const BODY: u64 = 20;
    pub const STATUS_TEXT: u64 = 21;
    pub const DETAIL_TEXT: u64 = 22;
    pub const PROGRESS: u64 = 23;
    pub const ERROR_ALERT: u64 = 24;
    pub const FOOTER: u64 = 30;
    pub const BTN_PRIMARY: u64 = 31;
    pub const BTN_SECONDARY: u64 = 32;
}

#[derive(Debug, Clone)]
enum WorkerMessage {
    Progress { ratio: f32, detail: String },
    GameUpdateSucceeded,
    LauncherHandoffReady,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LauncherUiPhase {
    LauncherUpdatePrompt {
        current_launcher: String,
        required_launcher: String,
        target_game: String,
    },
    UpdatingLauncher,
    UpdatingGame {
        current_game: String,
        target_game: String,
    },
    Error {
        for_launcher: bool,
        message: String,
    },
}

struct LauncherUiState {
    phase: LauncherUiPhase,
    progress: f32,
    status_line: String,
    detail_line: String,
    worker_busy: bool,
}

struct LauncherUiApp {
    install_dir: PathBuf,
    current_exe: PathBuf,
    config: LauncherConfig,
    initial_outcome: FastCheckOutcome,
    queue: Arc<Mutex<VecDeque<WorkerMessage>>>,
    should_launch_game: Arc<Mutex<bool>>,
}

impl LauncherUiApp {
    fn resolve_theme(&self) -> ThemeKind {
        match self.config.ui.theme.trim().to_ascii_lowercase().as_str() {
            "light" => ThemeKind::Light,
            "dark" => ThemeKind::Dark,
            _ => {
                if system_prefers_dark_mode().unwrap_or(false) {
                    ThemeKind::Dark
                } else {
                    ThemeKind::Light
                }
            }
        }
    }

    fn start_game_update(&self, state: &mut LauncherUiState, ctx: &mut AppContext) {
        if state.worker_busy {
            return;
        }
        state.worker_busy = true;
        state.progress = 0.0;
        state.status_line = "Downloading and verifying game update...".to_owned();
        let install_dir = self.install_dir.clone();
        let config = self.config.clone();
        let queue = Arc::clone(&self.queue);
        let sender = ctx.event_sender();

        std::thread::spawn(move || {
            let q_prog = Arc::clone(&queue);
            let s_prog = sender.clone();
            let sink = Arc::new(move |snap: unbound_updater::UpdateProgressSnapshot| {
                let detail = if let Some(total) = snap.total_bytes {
                    format!(
                        "Downloaded {} / {}",
                        format_bytes(snap.downloaded_bytes),
                        format_bytes(total)
                    )
                } else {
                    format!("Downloaded {}", format_bytes(snap.downloaded_bytes))
                };
                q_prog
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push_back(WorkerMessage::Progress {
                        ratio: snap.progress.unwrap_or(0.0),
                        detail,
                    });
                if let Some(ref tx) = s_prog {
                    let _ = tx.send_custom(EVT_DRAIN, String::new());
                }
            });
            let msg = match download_and_apply_game_update(&install_dir, &config, sink) {
                Ok(_) => WorkerMessage::GameUpdateSucceeded,
                Err(err) => WorkerMessage::Failed(err.to_string()),
            };
            queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_back(msg);
            if let Some(ref tx) = sender {
                let _ = tx.send_custom(EVT_DRAIN, String::new());
            }
        });
    }

    fn start_launcher_update(&self, state: &mut LauncherUiState, ctx: &mut AppContext) {
        if state.worker_busy {
            return;
        }
        state.worker_busy = true;
        state.phase = LauncherUiPhase::UpdatingLauncher;
        state.progress = 0.0;
        state.status_line = "Downloading launcher update...".to_owned();
        state.detail_line =
            "The launcher will restart automatically to continue updating.".to_owned();

        let install_dir = self.install_dir.clone();
        let current_exe = self.current_exe.clone();
        let config = self.config.clone();
        let queue = Arc::clone(&self.queue);
        let sender = ctx.event_sender();

        std::thread::spawn(move || {
            let q_prog = Arc::clone(&queue);
            let s_prog = sender.clone();
            let sink = Arc::new(move |snap: unbound_updater::UpdateProgressSnapshot| {
                let detail = if let Some(total) = snap.total_bytes {
                    format!(
                        "Downloaded {} / {}",
                        format_bytes(snap.downloaded_bytes),
                        format_bytes(total)
                    )
                } else {
                    format!("Downloaded {}", format_bytes(snap.downloaded_bytes))
                };
                q_prog
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push_back(WorkerMessage::Progress {
                        ratio: snap.progress.unwrap_or(0.0),
                        detail,
                    });
                if let Some(ref tx) = s_prog {
                    let _ = tx.send_custom(EVT_DRAIN, String::new());
                }
            });
            let msg = match download_and_handoff_launcher_update(
                &install_dir,
                &config,
                &current_exe,
                sink,
            ) {
                Ok(()) => WorkerMessage::LauncherHandoffReady,
                Err(err) => WorkerMessage::Failed(err.to_string()),
            };
            queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_back(msg);
            if let Some(ref tx) = sender {
                let _ = tx.send_custom(EVT_DRAIN, String::new());
            }
        });
    }
}

fn draw_text(
    ui: &mut ViewBuilder<'_>,
    key: u64,
    text: &str,
    size: f32,
    weight: u16,
    color: [u8; 4],
) {
    let mut desc = RichTextLineDesc::new(Rect::ZERO, text, Vec::new()).with_default_color(color);
    desc.base_style.font_size = size;
    desc.base_style.weight = weight;
    ui.rich_text_line(key, desc);
}

impl Application for LauncherUiApp {
    type State = LauncherUiState;

    fn init(&mut self, ctx: &mut AppContext) -> Self::State {
        ctx.set_theme(self.resolve_theme());
        let mut state = match &self.initial_outcome {
            FastCheckOutcome::LauncherUpdateRequired {
                current_launcher_version,
                required_launcher_version,
                game_summary,
            } => LauncherUiState {
                phase: LauncherUiPhase::LauncherUpdatePrompt {
                    current_launcher: current_launcher_version.clone(),
                    required_launcher: required_launcher_version.clone(),
                    target_game: game_summary.target_version.clone(),
                },
                progress: 0.0,
                status_line: format!(
                    "Game v{} requires launcher v{} or newer",
                    game_summary.target_version, required_launcher_version
                ),
                detail_line: format!(
                    "Current launcher is v{current_launcher_version}. Update the launcher to continue."
                ),
                worker_busy: false,
            },
            FastCheckOutcome::GameUpdateAvailable {
                current_game_version,
                summary,
            } => LauncherUiState {
                phase: LauncherUiPhase::UpdatingGame {
                    current_game: current_game_version.clone(),
                    target_game: summary.target_version.clone(),
                },
                progress: 0.0,
                status_line: format!(
                    "Update v{} available ({})",
                    summary.target_version,
                    format_bytes(summary.delta.download_bytes)
                ),
                detail_line: "Preparing incremental update...".to_owned(),
                worker_busy: false,
            },
            _ => LauncherUiState {
                phase: LauncherUiPhase::Error {
                    for_launcher: false,
                    message: "No pending update detected".to_owned(),
                },
                progress: 0.0,
                status_line: "Ready to launch".to_owned(),
                detail_line: String::new(),
                worker_busy: false,
            },
        };

        if matches!(state.phase, LauncherUiPhase::UpdatingGame { .. }) {
            self.start_game_update(&mut state, ctx);
        }
        state
    }

    fn reduce(
        &mut self,
        state: &mut Self::State,
        event: AppEvent,
        ctx: &mut AppContext,
    ) -> EventOutcome {
        match event {
            AppEvent::Custom { id: EVT_DRAIN, .. } => {
                let messages: Vec<WorkerMessage> = {
                    let mut guard = self
                        .queue
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.drain(..).collect()
                };
                for msg in messages {
                    match msg {
                        WorkerMessage::Progress { ratio, detail } => {
                            state.progress = ratio.clamp(0.0, 1.0);
                            state.detail_line = detail;
                        }
                        WorkerMessage::GameUpdateSucceeded => {
                            state.worker_busy = false;
                            state.progress = 1.0;
                            state.status_line = "Update complete. Launching game...".to_owned();
                            *self
                                .should_launch_game
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
                            ctx.push_window_command(WindowCommand::Close);
                        }
                        WorkerMessage::LauncherHandoffReady => {
                            state.worker_busy = false;
                            state.progress = 1.0;
                            state.status_line = "Handing off to external updater...".to_owned();
                            *self
                                .should_launch_game
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
                            ctx.push_window_command(WindowCommand::Close);
                        }
                        WorkerMessage::Failed(err) => {
                            let for_launcher =
                                matches!(state.phase, LauncherUiPhase::UpdatingLauncher);
                            state.worker_busy = false;
                            state.phase = LauncherUiPhase::Error {
                                for_launcher,
                                message: err,
                            };
                            state.status_line =
                                "Update failed (current version untouched)".to_owned();
                        }
                    }
                }
                EventOutcome::new(DirtyFlags::PAINT)
            }
            AppEvent::Click {
                node: keys::BTN_PRIMARY,
                ..
            } => {
                match state.phase.clone() {
                    LauncherUiPhase::LauncherUpdatePrompt { .. } => {
                        self.start_launcher_update(state, ctx);
                    }
                    LauncherUiPhase::Error { for_launcher, .. } => {
                        if for_launcher {
                            self.start_launcher_update(state, ctx);
                        } else {
                            self.start_game_update(state, ctx);
                        }
                    }
                    _ => {}
                }
                EventOutcome::new(DirtyFlags::PAINT)
            }
            AppEvent::Click {
                node: keys::BTN_SECONDARY,
                ..
            } => {
                *self
                    .should_launch_game
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
                ctx.push_window_command(WindowCommand::Close);
                EventOutcome::new(DirtyFlags::PAINT)
            }
            _ => EventOutcome::default(),
        }
    }

    fn view(&mut self, state: &Self::State, view: &mut ViewBuilder<'_>) {
        let is_dark = matches!(self.resolve_theme(), ThemeKind::Dark);
        let bg = if is_dark {
            [24, 24, 27, 255]
        } else {
            [249, 250, 251, 255]
        };
        let text_primary = if is_dark {
            [244, 244, 245, 255]
        } else {
            [24, 24, 27, 255]
        };
        let text_secondary = if is_dark {
            [161, 161, 170, 255]
        } else {
            [82, 82, 91, 255]
        };

        let badge_text = match &state.phase {
            LauncherUiPhase::LauncherUpdatePrompt {
                required_launcher, ..
            } => format!("Launcher v{required_launcher}"),
            LauncherUiPhase::UpdatingLauncher => "Launcher Update".to_owned(),
            LauncherUiPhase::UpdatingGame {
                current_game,
                target_game,
            } => format!("v{current_game} -> v{target_game}"),
            LauncherUiPhase::Error { .. } => "Update Error".to_owned(),
        };

        let mut root_desc = RawNodeDesc::container()
            .column()
            .gap(14.0)
            .padding(Edges::all(24.0))
            .fill_rgba(bg);
        root_desc.width = Dim::percent(100.0);
        root_desc.height = Dim::percent(100.0);

        let mut body_desc = RawNodeDesc::container().column().gap(10.0);
        body_desc.width = Dim::percent(100.0);
        body_desc.flex_grow = 1.0;

        view.container(keys::ROOT, root_desc, |v| {
            v.row_between(keys::HEADER, |hv| {
                draw_text(
                    hv,
                    keys::TITLE,
                    &self.config.app.name,
                    18.0,
                    600,
                    text_primary,
                );
                hv.badge(keys::VERSION_BADGE, BadgeDesc::tag(badge_text));
            });

            v.container(keys::BODY, body_desc, |bv| {
                draw_text(
                    bv,
                    keys::STATUS_TEXT,
                    &state.status_line,
                    14.0,
                    500,
                    text_primary,
                );
                if !state.detail_line.is_empty() {
                    draw_text(
                        bv,
                        keys::DETAIL_TEXT,
                        &state.detail_line,
                        12.0,
                        400,
                        text_secondary,
                    );
                }

                match &state.phase {
                    LauncherUiPhase::UpdatingGame { .. } | LauncherUiPhase::UpdatingLauncher => {
                        bv.progress(
                            keys::PROGRESS,
                            ProgressDesc::new(Rect::ZERO).value(state.progress),
                        );
                    }
                    LauncherUiPhase::Error { message, .. } => {
                        bv.alert(
                            keys::ERROR_ALERT,
                            AlertDesc::new(Rect::ZERO, Severity::Warning, message),
                        );
                    }
                    LauncherUiPhase::LauncherUpdatePrompt { .. } => {}
                }
            });

            v.row_center(keys::FOOTER, 10.0, |fv| {
                fv.button(
                    keys::BTN_SECONDARY,
                    ButtonDesc::new(Rect::ZERO, "Skip & Launch")
                        .with_variant(ButtonVariant::Secondary)
                        .with_size(ButtonSize::Md),
                );
                match &state.phase {
                    LauncherUiPhase::LauncherUpdatePrompt { .. } => {
                        fv.button(
                            keys::BTN_PRIMARY,
                            ButtonDesc::new(Rect::ZERO, "Update Launcher")
                                .with_variant(ButtonVariant::Primary)
                                .with_size(ButtonSize::Md),
                        );
                    }
                    LauncherUiPhase::Error { .. } => {
                        fv.button(
                            keys::BTN_PRIMARY,
                            ButtonDesc::new(Rect::ZERO, "Retry Update")
                                .with_variant(ButtonVariant::Primary)
                                .with_size(ButtonSize::Md),
                        );
                    }
                    _ => {}
                }
            });
        });
    }
}

/// 弹出极简 Fluent 更新窗口并在完成后按结果决定是否拉起游戏。
pub fn run_update_dialog(
    install_dir: PathBuf,
    current_exe: PathBuf,
    config: LauncherConfig,
    outcome: FastCheckOutcome,
) -> Result<(), LauncherError> {
    let should_launch_game = Arc::new(Mutex::new(false));
    let app = LauncherUiApp {
        install_dir: install_dir.clone(),
        current_exe,
        config: config.clone(),
        initial_outcome: outcome,
        queue: Arc::new(Mutex::new(VecDeque::new())),
        should_launch_game: Arc::clone(&should_launch_game),
    };

    let window_config = WindowConfig {
        title: format!("{} - Updater", config.app.name),
        width: WINDOW_WIDTH,
        height: WINDOW_HEIGHT,
        min_width: WINDOW_WIDTH,
        min_height: WINDOW_HEIGHT,
        max_width: Some(WINDOW_WIDTH),
        max_height: Some(WINDOW_HEIGHT),
        resizable: false,
        decorations: true,
        position: WindowPosition::CenterPrimary,
        backdrop: Some(WindowBackdropMaterial::Mica),
        corner_preference: WindowCornerPreference::Round,
        ..WindowConfig::default()
    };

    let runner = WindowedRunner::with_host_capabilities(
        app,
        &window_config,
        HostCapabilities::from_profile(HostProfile::DesktopApp),
    );
    let win = PlatformWindow::new(&window_config)
        .map_err(|err| LauncherError::Update(format!("failed to create updater window: {err}")))?;
    win.run(runner)
        .map_err(|err| LauncherError::Update(format!("updater window exited with error: {err}")))?;

    let launch_now = *should_launch_game
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if launch_now {
        launch_game(&install_dir, &config)?;
    }
    Ok(())
}
