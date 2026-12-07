//! Win11 Fluent 图形安装向导宿主应用（`InstallerApp`）与启动入口。
//!
//! 基于 `unbound-app` 的声明式布局树、`unbound-widgets` Fluent 组件、
//! `unbound-platform` 原生目录选择器与 Win11 Mica 材质构建固定尺寸安装向导，
//! 并通过 `AppEventSender::send_custom` + 线程安全队列安全承接后台安装线程进度。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use unbound_app::{
    AppContext, AppEvent, Application, DirtyFlags, EventOutcome, ViewBuilder, WindowCommand,
    run_windowed,
};
use unbound_math::{Color, Rect};
use unbound_platform::dialogs::{FileDialogConfig, pick_folder_async};
use unbound_platform::{
    WindowBackdropMaterial, WindowConfig, WindowCornerPreference, WindowPosition,
    system_prefers_dark_mode,
};
use unbound_theme::ThemeKind;
use unbound_widgets::{
    AlertDesc, ButtonDesc, ButtonSize, ButtonVariant, CardDesc, CheckboxDesc, ProgressDesc,
    Severity, TextInputDesc, TitleBarDesc,
};

use unbound_installer_core::{
    CancellationToken, ExistingInstallState, ExitCode, FnProgressSink, InstallAction,
    InstallOutcome, InstallProgress, InstallRequest, InstallScope, InstallerError,
    InstallerManifest, ProgressSink, Result, ThemePreference, UninstallSizeBreakdown,
};

use crate::view_model::{WizardPage, WizardViewModel, format_bytes};

/// 向导默认逻辑窗口宽度（像素）。
pub const DEFAULT_WINDOW_WIDTH: u32 = 720;

/// 向导默认逻辑窗口高度（像素）。
pub const DEFAULT_WINDOW_HEIGHT: u32 = 520;

/// 后台队列排空自定义事件 ID。
pub const EVT_DRAIN_QUEUE: u64 = 1;

/// 向导各交互控件的稳定节点键集合（同时供无头交互测试精准定位）。
pub mod keys {
    /// 顶部标题与步骤栏容器键。
    pub const HEADER: u64 = 100;
    /// 主内容滚动/自适应区域键。
    pub const BODY: u64 = 110;
    /// 主内容卡片容器键。
    pub const CONTENT_CARD: u64 = 111;
    /// 底部固定操作栏容器键。
    pub const FOOTER: u64 = 120;

    /// 上一步按钮键。
    pub const BTN_BACK: u64 = 200;
    /// 下一步 / 开始安装 / 开始维护按钮键。
    pub const BTN_NEXT: u64 = 201;
    /// 取消 / 关闭按钮键。
    pub const BTN_CANCEL: u64 = 202;
    /// 目录浏览按钮键。
    pub const BTN_BROWSE: u64 = 203;
    /// 错误页重试按钮键。
    pub const BTN_RETRY: u64 = 204;
    /// 完成页结束按钮键。
    pub const BTN_FINISH: u64 = 205;

    /// 许可协议同意复选框键。
    pub const CHECK_LICENSE: u64 = 300;
    /// 快捷方式复选框键。
    pub const CHECK_SHORTCUTS: u64 = 301;
    /// 加入 PATH 复选框键。
    pub const CHECK_PATH: u64 = 302;
    /// 安装完成后启动应用复选框键。
    pub const CHECK_LAUNCH: u64 = 303;

    /// 安装目录输入框键。
    pub const INPUT_INSTALL_DIR: u64 = 400;
    /// 许可协议滚动视图键。
    pub const SCROLL_LICENSE: u64 = 401;
    /// 安装选项滚动视图键。
    pub const SCROLL_OPTIONS: u64 = 402;
    /// 安装日志滚动视图键。
    pub const SCROLL_LOGS: u64 = 403;
    /// 安装进度条键。
    pub const PROGRESS_BAR: u64 = 404;

    /// 作用域切换：当前用户按钮键。
    pub const SCOPE_USER: u64 = 500;
    /// 作用域切换：全机按钮键。
    pub const SCOPE_MACHINE: u64 = 501;

    /// 维护模式：升级按钮键。
    pub const MAINT_UPGRADE: u64 = 600;
    /// 维护模式：修复按钮键。
    pub const MAINT_REPAIR: u64 = 601;
    /// 维护模式：修改组件按钮键。
    pub const MAINT_MODIFY: u64 = 602;
    /// 维护模式：卸载按钮键。
    pub const MAINT_UNINSTALL: u64 = 603;

    /// 可选组件复选框起始键（按组件列表索引递增）。
    pub const COMPONENT_BASE: u64 = 1_000;
    /// 进度日志文本行起始键（按日志序号递增）。
    pub const LOG_LINE_BASE: u64 = 2_000;
}

/// 后台安装工作线程完成回执。
#[derive(Debug, Clone)]
pub enum WorkerCompletion {
    /// 执行成功并返回结果摘要。
    Succeeded(Box<InstallOutcome>),
    /// 执行失败或取消，附带可读原因、是否已回滚及退出码。
    Failed {
        /// 英文错误说明。
        message: String,
        /// 事务是否已执行回滚。
        rolled_back: bool,
        /// 映射后的进程退出码。
        exit_code: ExitCode,
    },
}

/// 后台工作线程结束时调用的完成回调类型。
pub type WorkerDoneFn = Box<dyn FnOnce(WorkerCompletion) + Send + 'static>;

/// 后台安装执行器回调签名。
///
/// 宿主可注入真实 `InstallEngine::execute` 封装，测试也可注入确定性模拟执行器。
pub type InstallWorkerFn = Arc<
    dyn Fn(InstallRequest, Arc<dyn ProgressSink>, CancellationToken, WorkerDoneFn) + Send + Sync,
>;

/// 作用域切换时解析对应默认安装目录的回调签名。
pub type DefaultDirResolverFn = Arc<dyn Fn(InstallScope) -> PathBuf + Send + Sync>;

/// 点击 Finish 且勾选“Launch App”时的回调签名。
pub type LaunchAppFn = Arc<dyn Fn(&InstallOutcome) + Send + Sync>;

/// 启动 Win11 Fluent 图形安装向导所需的完整配置。
pub struct GuiLaunchConfig {
    /// 已校验的安装清单。
    pub manifest: InstallerManifest,
    /// 启动前探测到的既有安装状态。
    pub existing_state: ExistingInstallState,
    /// 初始默认安装目录。
    pub default_dir: PathBuf,
    /// 后台安装执行器回调。
    pub worker: InstallWorkerFn,
    /// 可选的作用域默认目录解析器。
    pub default_dir_resolver: Option<DefaultDirResolverFn>,
    /// 可选的安装后启动主应用回调。
    pub on_launch_app: Option<LaunchAppFn>,
    /// 可选的初始生命周期动作覆盖（例如双击 `uninstall.exe` 时传入 `Some(InstallAction::Uninstall)`）。
    pub initial_action: Option<InstallAction>,
    /// 可选的卸载前分类磁盘体积明细（供向导展示本体/缓存/用户数据占用）。
    pub uninstall_breakdown: Option<UninstallSizeBreakdown>,
}

/// 跨线程投递到 UI 线程的强类型事件队列项。
#[derive(Debug, Clone)]
enum WorkerMessage {
    /// 实时进度上报。
    Progress(InstallProgress),
    /// 执行完成或失败回执。
    Completed(WorkerCompletion),
    /// 原生文件夹选择器返回的目录路径。
    FolderPicked(PathBuf),
}

/// `InstallerApp` 内部运行时状态（由 `unbound-app` 状态机托管）。
pub struct InstallerState {
    /// 无头向导状态机。
    vm: WizardViewModel,
    /// 当前活跃安装任务的协作式取消令牌。
    cancel_token: Option<CancellationToken>,
    /// 后台任务是否正在运行。
    worker_running: bool,
    /// 最近一次同步到文本框的安装目录字符串缓存。
    dir_input_cache: String,
    /// 与 `run_installer_gui` 共享的最终进程退出码。
    shared_exit_code: Arc<Mutex<ExitCode>>,
}

impl InstallerState {
    /// 返回只读向导视图模型引用（便于无头测试断言状态）。
    #[must_use]
    pub const fn view_model(&self) -> &WizardViewModel {
        &self.vm
    }

    /// 返回当前记录的退出码快照。
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        *self
            .shared_exit_code
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 更新共享进程退出码。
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
        // 窗口异常关闭或状态机释放时，若后台安装线程仍在运行则主动触发取消信号。
        if self.worker_running
            && let Some(token) = &self.cancel_token
        {
            token.cancel();
        }
    }
}

/// 基于 Unbound-UI 的 Win11 Fluent 图形安装向导应用壳。
pub struct InstallerApp {
    /// 初始向导视图模型模板（在 `init` 中克隆移入状态）。
    initial_vm: WizardViewModel,
    /// 后台安装执行器。
    worker: InstallWorkerFn,
    /// 可选的作用域默认目录解析器。
    default_dir_resolver: Option<DefaultDirResolverFn>,
    /// 可选的安装后启动回调。
    on_launch_app: Option<LaunchAppFn>,
    /// 跨线程事件缓冲队列（由 `AppEventSender::send_custom` 唤醒排空）。
    queue: Arc<Mutex<VecDeque<WorkerMessage>>>,
    /// 与外部启动入口共享的最终退出码。
    shared_exit_code: Arc<Mutex<ExitCode>>,
}

impl InstallerApp {
    /// 根据启动配置构造向导应用实例，同时返回共享退出码句柄。
    #[must_use]
    pub fn new(config: GuiLaunchConfig) -> (Self, Arc<Mutex<ExitCode>>) {
        let mut vm =
            WizardViewModel::new(config.manifest, config.existing_state, config.default_dir);
        if let Some(action) = config.initial_action {
            vm.apply_initial_action(action);
        }
        if let Some(breakdown) = config.uninstall_breakdown {
            vm.set_uninstall_breakdown(breakdown);
        }
        let shared_exit_code = Arc::new(Mutex::new(ExitCode::Cancelled));
        let app = Self {
            initial_vm: vm,
            worker: config.worker,
            default_dir_resolver: config.default_dir_resolver,
            on_launch_app: config.on_launch_app,
            queue: Arc::new(Mutex::new(VecDeque::new())),
            shared_exit_code: Arc::clone(&shared_exit_code),
        };
        (app, shared_exit_code)
    }

    /// 供无头测试或宿主直接向异步队列注入一条进度事件。
    pub fn enqueue_progress(&self, event: InstallProgress) {
        let mut guard = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push_back(WorkerMessage::Progress(event));
    }

    /// 供无头测试或宿主直接向异步队列注入一条完成回执。
    pub fn enqueue_completion(&self, completion: WorkerCompletion) {
        let mut guard = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push_back(WorkerMessage::Completed(completion));
    }

    /// 将当前清单的主题偏好与可选强调色应用到 `AppContext`。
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

        if let Some(hex) = manifest.theme.accent_color.as_deref()
            && let Some(color) = parse_hex_accent(hex)
        {
            ctx.set_system_accent(Some(color));
        }
    }

    /// 启动后台安装执行线程并绑定跨线程进度/完成回传通道。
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
        let sender_progress = ctx.event_sender();
        let sender_done = ctx.event_sender();
        let sender_panic = ctx.event_sender();
        let done_sent = Arc::new(AtomicBool::new(false));
        let done_sent_cb = Arc::clone(&done_sent);

        let progress_sink: Arc<dyn ProgressSink> = Arc::new(FnProgressSink::new(move |ev| {
            let mut guard = queue_progress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.push_back(WorkerMessage::Progress(ev));
            if let Some(tx) = &sender_progress {
                let _ = tx.send_custom(EVT_DRAIN_QUEUE, "");
            }
        }));

        let on_done: WorkerDoneFn = Box::new(move |completion| {
            if !done_sent_cb.swap(true, Ordering::SeqCst) {
                let mut guard = queue_done
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.push_back(WorkerMessage::Completed(completion));
                if let Some(tx) = &sender_done {
                    let _ = tx.send_custom(EVT_DRAIN_QUEUE, "");
                }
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
                let mut guard = queue_panic
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.push_back(WorkerMessage::Completed(WorkerCompletion::Failed {
                    message: format!("Installer worker panicked: {panic_msg}"),
                    rolled_back: false,
                    exit_code: ExitCode::GeneralError,
                }));
                if let Some(tx) = &sender_panic {
                    let _ = tx.send_custom(EVT_DRAIN_QUEUE, "");
                }
            }
        });
    }

    /// 排空跨线程事件队列并同步更新向导状态机。
    fn drain_queue(&self, state: &mut InstallerState, ctx: &mut AppContext) -> bool {
        let messages: Vec<WorkerMessage> = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect();
        if messages.is_empty() {
            return false;
        }

        for msg in messages {
            match msg {
                WorkerMessage::Progress(event) => {
                    state.vm.apply_progress(event);
                }
                WorkerMessage::Completed(WorkerCompletion::Succeeded(outcome)) => {
                    state.worker_running = false;
                    state.cancel_token = None;
                    state.set_exit_code(ExitCode::Success);
                    state.vm.finish_success(*outcome);
                }
                WorkerMessage::Completed(WorkerCompletion::Failed {
                    message,
                    rolled_back,
                    exit_code,
                }) => {
                    state.worker_running = false;
                    state.cancel_token = None;
                    state.set_exit_code(exit_code);
                    state.vm.finish_error(message, rolled_back);
                }
                WorkerMessage::FolderPicked(path) => {
                    state.vm.set_install_dir(&path);
                    let display = state.vm.install_dir().display().to_string();
                    state.dir_input_cache.clone_from(&display);
                    ctx.set_text_input_value(keys::INPUT_INSTALL_DIR, display);
                }
            }
        }
        true
    }

    /// 解析切换安装作用域后的默认目录路径。
    fn resolve_scope_dir(&self, manifest: &InstallerManifest, scope: InstallScope) -> PathBuf {
        if let Some(resolver) = &self.default_dir_resolver {
            resolver(scope)
        } else {
            PathBuf::from(manifest.default_dir_for_scope(scope))
        }
    }

    /// 渲染欢迎页内容卡片。
    fn view_welcome(vm: &WizardViewModel, ui: &mut ViewBuilder<'_>) {
        let app = &vm.manifest().app;
        let welcome_title = vm
            .manifest()
            .theme
            .welcome_title
            .clone()
            .unwrap_or_else(|| format!("Welcome to {} Setup", app.name));
        let welcome_subtitle = vm
            .manifest()
            .theme
            .welcome_subtitle
            .clone()
            .unwrap_or_else(|| format!("Version {} by {}", app.version, app.publisher));

        ui.card(keys::CONTENT_CARD, CardDesc::new(Rect::ZERO), |v| {
            v.text_primary(1101, welcome_title, 20.0, 600);
            v.text_muted(1102, welcome_subtitle, 13.0);

            if let Some(description) = app.description.as_deref() {
                v.text_wrapped(1103, description, 14.0, 400);
            }

            match vm.existing_state() {
                ExistingInstallState::NotInstalled => {
                    v.text_wrapped_muted(
                        1104,
                        "This wizard will guide you through installing the application on your computer.",
                        13.0,
                    );
                }
                ExistingInstallState::UpgradeAvailable {
                    current, target, ..
                } => {
                    v.alert(
                        1105,
                        AlertDesc::new(Rect::ZERO, Severity::Info, "Upgrade Available")
                            .with_message(format!(
                                "Version {current} is currently installed. You can upgrade to {target} or manage the installation."
                            )),
                    );
                }
                ExistingInstallState::SameVersion { version, .. } => {
                    v.alert(
                        1106,
                        AlertDesc::new(Rect::ZERO, Severity::Info, "Existing Installation Found")
                            .with_message(format!(
                                "Version {version} is already installed. Continue to repair, modify, or uninstall."
                            )),
                    );
                }
                ExistingInstallState::DowngradeDetected {
                    current, target, ..
                } => {
                    v.alert(
                        1107,
                        AlertDesc::new(Rect::ZERO, Severity::Warning, "Newer Version Detected")
                            .with_message(format!(
                                "A newer version ({current}) is installed compared to this package ({target})."
                            )),
                    );
                }
            }
        });
    }

    /// 渲染维护模式选择页。
    fn view_maintenance(vm: &WizardViewModel, ui: &mut ViewBuilder<'_>) {
        let actions = vm.available_maintenance_actions();
        ui.settings_card(keys::CONTENT_CARD, |card| {
            if actions.contains(&InstallAction::Upgrade) {
                card.row(
                    1201u64,
                    "Upgrade",
                    "Update the existing installation to the latest version while keeping settings.",
                    |v, _| {
                        let selected = vm.action() == InstallAction::Upgrade;
                        v.button(
                            keys::MAINT_UPGRADE,
                            ButtonDesc::new(Rect::ZERO, if selected { "Selected" } else { "Select" })
                                .with_variant(if selected {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Secondary
                                })
                                .with_size(ButtonSize::Sm),
                        );
                    },
                );
            }
            if actions.contains(&InstallAction::Repair) {
                card.row(
                    1202u64,
                    "Repair",
                    "Reinstall missing or corrupted files and restore shortcuts.",
                    |v, _| {
                        let selected = vm.action() == InstallAction::Repair;
                        v.button(
                            keys::MAINT_REPAIR,
                            ButtonDesc::new(Rect::ZERO, if selected { "Selected" } else { "Select" })
                                .with_variant(if selected {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Secondary
                                })
                                .with_size(ButtonSize::Sm),
                        );
                    },
                );
            }
            if actions.contains(&InstallAction::Modify) {
                card.row(
                    1203u64,
                    "Modify",
                    "Add or remove optional application components.",
                    |v, _| {
                        let selected = vm.action() == InstallAction::Modify;
                        v.button(
                            keys::MAINT_MODIFY,
                            ButtonDesc::new(Rect::ZERO, if selected { "Selected" } else { "Select" })
                                .with_variant(if selected {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Secondary
                                })
                                .with_size(ButtonSize::Sm),
                        );
                    },
                );
            }
            if actions.contains(&InstallAction::Uninstall) {
                card.row(
                    1204u64,
                    "Uninstall",
                    "Remove the application, shortcuts, and registered entries from this computer.",
                    |v, _| {
                        let selected = vm.action() == InstallAction::Uninstall;
                        v.button(
                            keys::MAINT_UNINSTALL,
                            ButtonDesc::new(Rect::ZERO, if selected { "Selected" } else { "Select" })
                                .with_variant(if selected {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Secondary
                                })
                                .with_size(ButtonSize::Sm),
                        );
                    },
                );
            }
        });
    }

    /// 渲染许可协议页（可滚动正文 + 必须勾选同意复选框）。
    fn view_license(vm: &WizardViewModel, ui: &mut ViewBuilder<'_>) {
        let license_text = vm
            .manifest()
            .app
            .license_text
            .as_deref()
            .unwrap_or("No license agreement provided.");

        ui.col_grow(1300, 10.0, |v| {
            v.text_muted(
                1301,
                "Please read the following license agreement carefully before continuing.",
                13.0,
            );
            v.col_grow(1302, 0.0, |scroll_host| {
                scroll_host.scroll_view(keys::SCROLL_LICENSE, true, |sv| {
                    sv.card(1303, CardDesc::new(Rect::ZERO), |card| {
                        card.text_wrapped(1304, license_text, 13.0, 400);
                    });
                });
            });
            v.checkbox(
                keys::CHECK_LICENSE,
                CheckboxDesc::new(Rect::ZERO, "I accept the license agreement")
                    .with_checked(vm.license_accepted()),
            );
        });
    }

    /// 渲染安装选项与组件页。
    fn view_options(vm: &WizardViewModel, ui: &mut ViewBuilder<'_>) {
        ui.scroll_view(keys::SCROLL_OPTIONS, true, |sv| {
            sv.col_stretch(1400, 12.0, |v| {
                // 作用域与目录配置卡片。
                v.card(1401, CardDesc::new(Rect::ZERO), |card| {
                    if vm.can_change_scope() {
                        card.row_between(1402, |row| {
                            row.text_primary(1403, "Installation Scope", 13.0, 600);
                            row.row_center(1404, 8.0, |btns| {
                                let is_user = vm.scope() == InstallScope::PerUser;
                                btns.button(
                                    keys::SCOPE_USER,
                                    ButtonDesc::new(Rect::ZERO, "Current User")
                                        .with_variant(if is_user {
                                            ButtonVariant::Primary
                                        } else {
                                            ButtonVariant::Secondary
                                        })
                                        .with_size(ButtonSize::Sm),
                                );
                                btns.button(
                                    keys::SCOPE_MACHINE,
                                    ButtonDesc::new(Rect::ZERO, "All Users")
                                        .with_variant(if !is_user {
                                            ButtonVariant::Primary
                                        } else {
                                            ButtonVariant::Secondary
                                        })
                                        .with_size(ButtonSize::Sm),
                                );
                            });
                        });
                    }

                    card.text_primary(1405, "Destination Folder", 13.0, 600);
                    card.row_start(1406, 8.0, |row| {
                        row.col_grow(1407, 0.0, |input_col| {
                            input_col.text_input(
                                keys::INPUT_INSTALL_DIR,
                                TextInputDesc::new(Rect::ZERO)
                                    .with_placeholder("Select installation directory...")
                                    .read_only(!vm.can_change_dir()),
                            );
                        });
                        if vm.can_change_dir() {
                            row.button(
                                keys::BTN_BROWSE,
                                ButtonDesc::new(Rect::ZERO, "Browse...")
                                    .with_variant(ButtonVariant::Secondary)
                                    .with_size(ButtonSize::Sm),
                            );
                        }
                    });

                    card.row_start(1408, 16.0, |opts| {
                        opts.checkbox(
                            keys::CHECK_SHORTCUTS,
                            CheckboxDesc::new(Rect::ZERO, "Create shortcuts")
                                .with_checked(vm.create_shortcuts()),
                        );
                        opts.checkbox(
                            keys::CHECK_PATH,
                            CheckboxDesc::new(Rect::ZERO, "Add to PATH")
                                .with_checked(vm.add_to_path()),
                        );
                    });
                });

                // 组件勾选列表卡片。
                v.card(1410, CardDesc::new(Rect::ZERO), |card| {
                    card.row_between(1411, |hdr| {
                        hdr.text_primary(1412, "Components", 13.0, 600);
                        hdr.text_muted(
                            1413,
                            format!(
                                "Estimated space: {}",
                                format_bytes(vm.estimated_size_bytes())
                            ),
                            12.0,
                        );
                    });

                    for (idx, comp) in vm.manifest().components.iter().enumerate() {
                        let key = keys::COMPONENT_BASE + idx as u64;
                        let selected = vm.is_component_selected(&comp.id);
                        let label = if comp.required {
                            format!(
                                "{} (Required, {})",
                                comp.name,
                                format_bytes(comp.size_bytes)
                            )
                        } else {
                            format!("{} ({})", comp.name, format_bytes(comp.size_bytes))
                        };
                        card.checkbox(
                            key,
                            CheckboxDesc::new(Rect::ZERO, label).with_checked(selected),
                        );
                    }
                });
            });
        });
    }

    /// 渲染安装执行页（实时阶段、进度条、日志滚动区）。
    fn view_installing(vm: &WizardViewModel, ui: &mut ViewBuilder<'_>) {
        let fraction = f32::from(vm.progress_percent()) / 100.0;
        ui.col_grow(1500, 12.0, |v| {
            v.card(1501, CardDesc::new(Rect::ZERO), |card| {
                card.row_between(1502, |hdr| {
                    hdr.text_primary(1503, vm.stage_label(), 14.0, 600);
                    hdr.text_accent(1504, format!("{}%", vm.progress_percent()), 14.0, 600);
                });
                card.progress(
                    keys::PROGRESS_BAR,
                    ProgressDesc::new(Rect::ZERO)
                        .value(fraction)
                        .with_label(vm.stage_label()),
                );
            });

            v.col_grow(1505, 0.0, |log_host| {
                log_host.scroll_view(keys::SCROLL_LOGS, true, |sv| {
                    sv.card(1506, CardDesc::new(Rect::ZERO), |card| {
                        if vm.recent_logs().is_empty() {
                            card.text_muted(1507, "Waiting for installation tasks...", 12.0);
                        } else {
                            for (idx, line) in vm.recent_logs().iter().enumerate() {
                                card.text_muted(keys::LOG_LINE_BASE + idx as u64, line, 12.0);
                            }
                        }
                    });
                });
            });
        });
    }

    /// 渲染安装完成页。
    fn view_complete(vm: &WizardViewModel, ui: &mut ViewBuilder<'_>) {
        let app_name = &vm.manifest().app.name;
        let summary = match vm.outcome() {
            Some(outcome) => match outcome.action {
                InstallAction::Uninstall => {
                    format!("{app_name} has been removed from your computer.")
                }
                InstallAction::Repair => {
                    format!(
                        "{app_name} has been repaired in {}.",
                        outcome.install_dir.display()
                    )
                }
                InstallAction::Modify => {
                    format!(
                        "{app_name} components have been updated in {}.",
                        outcome.install_dir.display()
                    )
                }
                InstallAction::Upgrade => {
                    format!(
                        "{app_name} has been upgraded to version {} in {}.",
                        vm.manifest().app.version,
                        outcome.install_dir.display()
                    )
                }
                InstallAction::Install => {
                    format!(
                        "{app_name} {} has been installed to {}.",
                        vm.manifest().app.version,
                        outcome.install_dir.display()
                    )
                }
            },
            None => format!("{app_name} setup has finished."),
        };

        ui.card(keys::CONTENT_CARD, CardDesc::new(Rect::ZERO), |card| {
            card.alert(
                1601,
                AlertDesc::new(Rect::ZERO, Severity::Success, "Setup Completed")
                    .with_message(summary),
            );

            let can_launch = vm
                .outcome()
                .is_none_or(|outcome| outcome.action != InstallAction::Uninstall);
            if can_launch {
                card.checkbox(
                    keys::CHECK_LAUNCH,
                    CheckboxDesc::new(Rect::ZERO, format!("Launch {app_name}"))
                        .with_checked(vm.launch_after_finish()),
                );
            }
        });
    }

    /// 渲染错误与回滚状态页。
    fn view_error(vm: &WizardViewModel, ui: &mut ViewBuilder<'_>) {
        let detail = vm
            .error_message()
            .unwrap_or("An unexpected error occurred during setup.");
        let rollback_note = if vm.rolled_back() {
            "All partial changes were automatically rolled back to keep your system clean."
        } else {
            "No rollback was required or changes could not be reverted automatically."
        };

        ui.card(keys::CONTENT_CARD, CardDesc::new(Rect::ZERO), |card| {
            card.alert(
                1701,
                AlertDesc::new(Rect::ZERO, Severity::Error, "Setup Did Not Complete")
                    .with_message(detail),
            );
            card.text_wrapped_muted(1702, rollback_note, 13.0);
        });
    }

    /// 渲染底部固定操作栏。
    fn view_footer(vm: &WizardViewModel, ui: &mut ViewBuilder<'_>) {
        ui.row_between(keys::FOOTER, |row| {
            match vm.page() {
                WizardPage::Welcome
                | WizardPage::Maintenance
                | WizardPage::License
                | WizardPage::Options => {
                    row.button(
                        keys::BTN_CANCEL,
                        ButtonDesc::new(Rect::ZERO, "Cancel").with_variant(ButtonVariant::Subtle),
                    );
                }
                WizardPage::Installing => {
                    let cancel_label = if vm.is_cancelling() {
                        "Cancelling..."
                    } else {
                        "Cancel"
                    };
                    row.button(
                        keys::BTN_CANCEL,
                        ButtonDesc::new(Rect::ZERO, cancel_label)
                            .with_variant(ButtonVariant::Secondary),
                    );
                }
                WizardPage::Complete => {
                    row.text_muted(1801, "Click Finish to exit Setup.", 12.0);
                }
                WizardPage::Error => {
                    row.button(
                        keys::BTN_CANCEL,
                        ButtonDesc::new(Rect::ZERO, "Close").with_variant(ButtonVariant::Secondary),
                    );
                }
            }

            row.row_center(1802, 8.0, |right| {
                if vm.can_go_back() {
                    right.button(
                        keys::BTN_BACK,
                        ButtonDesc::new(Rect::ZERO, "Back").with_variant(ButtonVariant::Secondary),
                    );
                }

                match vm.page() {
                    WizardPage::Welcome | WizardPage::Maintenance | WizardPage::License => {
                        let label = if vm.page() == WizardPage::Maintenance
                            && matches!(
                                vm.action(),
                                InstallAction::Repair | InstallAction::Uninstall
                            ) {
                            match vm.action() {
                                InstallAction::Repair => "Repair",
                                InstallAction::Uninstall => "Uninstall",
                                _ => "Next",
                            }
                        } else {
                            "Next"
                        };
                        right.button(
                            keys::BTN_NEXT,
                            ButtonDesc::new(Rect::ZERO, label).with_variant(ButtonVariant::Primary),
                        );
                    }
                    WizardPage::Options => {
                        let label = match vm.action() {
                            InstallAction::Upgrade => "Upgrade",
                            InstallAction::Modify => "Apply",
                            _ => "Install",
                        };
                        right.button(
                            keys::BTN_NEXT,
                            ButtonDesc::new(Rect::ZERO, label).with_variant(ButtonVariant::Primary),
                        );
                    }
                    WizardPage::Installing => {
                        right.text_muted(1803, "Please wait...", 12.0);
                    }
                    WizardPage::Complete => {
                        right.button(
                            keys::BTN_FINISH,
                            ButtonDesc::new(Rect::ZERO, "Finish")
                                .with_variant(ButtonVariant::Primary),
                        );
                    }
                    WizardPage::Error => {
                        right.button(
                            keys::BTN_RETRY,
                            ButtonDesc::new(Rect::ZERO, "Retry")
                                .with_variant(ButtonVariant::Primary),
                        );
                    }
                }
            });
        });
    }
}

impl Application for InstallerApp {
    type State = InstallerState;

    fn init(&mut self, ctx: &mut AppContext) -> Self::State {
        let vm = self.initial_vm.clone();
        Self::apply_manifest_theme(vm.manifest(), ctx);

        let initial_dir = vm.install_dir().display().to_string();
        ctx.set_text_input_value(keys::INPUT_INSTALL_DIR, initial_dir.clone());

        InstallerState {
            vm,
            cancel_token: None,
            worker_running: false,
            dir_input_cache: initial_dir,
            shared_exit_code: Arc::clone(&self.shared_exit_code),
        }
    }

    fn reduce(
        &mut self,
        state: &mut Self::State,
        event: AppEvent,
        ctx: &mut AppContext,
    ) -> EventOutcome {
        // 同步 Options 页目录输入框文本变更到视图模型。
        if state.vm.page() == WizardPage::Options
            && ctx.sync_text(keys::INPUT_INSTALL_DIR, &mut state.dir_input_cache)
        {
            state.vm.set_install_dir(state.dir_input_cache.clone());
        }

        match event {
            AppEvent::Theme { kind } => {
                if state.vm.manifest().theme.mode == ThemePreference::System {
                    ctx.theme = kind;
                    EventOutcome::new(DirtyFlags::PAINT)
                } else {
                    EventOutcome::new(DirtyFlags::NONE)
                }
            }
            AppEvent::Custom {
                id: EVT_DRAIN_QUEUE,
                ..
            } => {
                if self.drain_queue(state, ctx) {
                    EventOutcome::new(DirtyFlags::PAINT)
                } else {
                    EventOutcome::new(DirtyFlags::NONE)
                }
            }
            AppEvent::Click { node, .. } => self.handle_click(node, state, ctx),
            _ => EventOutcome::new(DirtyFlags::NONE),
        }
    }

    fn view(&mut self, state: &Self::State, view: &mut ViewBuilder<'_>) {
        let vm = &state.vm;
        let window_title = format!("{} Setup", vm.manifest().app.name);
        let title_bar = TitleBarDesc::new(window_title).show_maximize(false);
        view.title_bar_with(title_bar);

        view.col_grow(10, 0.0, |root| {
            root.col_grow(11, 14.0, |content| {
                // 顶部步骤条与页面标题。
                content.row_between(keys::HEADER, |hdr| {
                    hdr.col_stretch(101, 2.0, |left| {
                        left.text_primary(102, vm.page().title(), 18.0, 600);
                        left.text_muted(
                            103,
                            format!(
                                "{} {}  |  Step {} of {}",
                                vm.manifest().app.name,
                                vm.manifest().app.version,
                                vm.step_index(),
                                vm.total_steps()
                            ),
                            12.0,
                        );
                    });
                });

                // 主内容区域。
                content.col_grow(keys::BODY, 10.0, |body| match vm.page() {
                    WizardPage::Welcome => Self::view_welcome(vm, body),
                    WizardPage::Maintenance => Self::view_maintenance(vm, body),
                    WizardPage::License => Self::view_license(vm, body),
                    WizardPage::Options => Self::view_options(vm, body),
                    WizardPage::Installing => Self::view_installing(vm, body),
                    WizardPage::Complete => Self::view_complete(vm, body),
                    WizardPage::Error => Self::view_error(vm, body),
                });

                // 底部固定操作栏。
                Self::view_footer(vm, content);
            });
        });
    }
}

impl InstallerApp {
    /// 处理向导内所有按钮与复选框点击事件。
    fn handle_click(
        &self,
        node: u64,
        state: &mut InstallerState,
        ctx: &mut AppContext,
    ) -> EventOutcome {
        match node {
            keys::BTN_BACK => {
                if state.vm.go_back() {
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::BTN_NEXT => {
                if state.vm.go_next() {
                    if state.vm.page() == WizardPage::Options {
                        let display = state.vm.install_dir().display().to_string();
                        state.dir_input_cache.clone_from(&display);
                        ctx.set_text_input_value(keys::INPUT_INSTALL_DIR, display);
                    } else if state.vm.page() == WizardPage::Installing {
                        self.start_worker(state, ctx);
                    }
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
            }
            keys::BTN_CANCEL => {
                if state.vm.page() == WizardPage::Installing {
                    if let Some(token) = &state.cancel_token {
                        token.cancel();
                    }
                    state.vm.mark_cancelling();
                    return EventOutcome::new(DirtyFlags::PAINT);
                }
                if state.vm.page() != WizardPage::Error {
                    state.set_exit_code(ExitCode::Cancelled);
                }
                ctx.push_window_command(WindowCommand::Close);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::BTN_BROWSE => {
                if state.vm.can_change_dir() {
                    let initial = state.vm.install_dir().to_path_buf();
                    let queue = Arc::clone(&self.queue);
                    let sender = ctx.event_sender();
                    let cfg = FileDialogConfig::new()
                        .title("Select Installation Directory")
                        .initial_dir(initial);
                    pick_folder_async(cfg, move |picked| {
                        if let Some(path) = picked {
                            let mut guard = queue
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.push_back(WorkerMessage::FolderPicked(path));
                            if let Some(tx) = sender {
                                let _ = tx.send_custom(EVT_DRAIN_QUEUE, "");
                            }
                        }
                    });
                    return EventOutcome::new(DirtyFlags::NONE);
                }
            }
            keys::BTN_RETRY => {
                if state.vm.restart_from_error() {
                    let display = state.vm.install_dir().display().to_string();
                    state.dir_input_cache.clone_from(&display);
                    ctx.set_text_input_value(keys::INPUT_INSTALL_DIR, display);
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
            keys::CHECK_SHORTCUTS => {
                let next = !state.vm.create_shortcuts();
                state.vm.set_create_shortcuts(next);
                return EventOutcome::new(DirtyFlags::PAINT);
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
            keys::SCOPE_USER => {
                let new_dir = self.resolve_scope_dir(state.vm.manifest(), InstallScope::PerUser);
                state.vm.set_scope(InstallScope::PerUser, new_dir);
                let display = state.vm.install_dir().display().to_string();
                state.dir_input_cache.clone_from(&display);
                ctx.set_text_input_value(keys::INPUT_INSTALL_DIR, display);
                return EventOutcome::new(DirtyFlags::PAINT);
            }
            keys::SCOPE_MACHINE => {
                let new_dir = self.resolve_scope_dir(state.vm.manifest(), InstallScope::PerMachine);
                state.vm.set_scope(InstallScope::PerMachine, new_dir);
                let display = state.vm.install_dir().display().to_string();
                state.dir_input_cache.clone_from(&display);
                ctx.set_text_input_value(keys::INPUT_INSTALL_DIR, display);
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
            _ => {}
        }

        EventOutcome::new(DirtyFlags::NONE)
    }
}

/// 解析 `#RRGGBB` 十六进制强调色字符串为 `unbound_math::Color`。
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

/// 启动 Win11 Fluent 图形安装向导窗口并阻塞直到用户关闭窗口，返回标准化退出码。
pub fn run_installer_gui(config: GuiLaunchConfig) -> Result<ExitCode> {
    let title = format!("{} Setup", config.manifest.app.name);
    let use_mica = config.manifest.theme.use_mica;
    let (app, exit_code) = InstallerApp::new(config);

    let window_config = WindowConfig {
        title,
        width: DEFAULT_WINDOW_WIDTH,
        height: DEFAULT_WINDOW_HEIGHT,
        min_width: DEFAULT_WINDOW_WIDTH,
        min_height: DEFAULT_WINDOW_HEIGHT,
        resizable: false,
        position: WindowPosition::CenterPrimary,
        backdrop: use_mica.then_some(WindowBackdropMaterial::Mica),
        corner_preference: WindowCornerPreference::Round,
        ..WindowConfig::default()
    };

    run_windowed(app, window_config).map_err(|err| InstallerError::System {
        operation: "run_windowed".to_owned(),
        detail: err.to_string(),
    })?;

    let code = *exit_code
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(code)
}

#[cfg(test)]
mod tests {
    use unbound_app::prelude::PointerButton;
    use unbound_app::testing::HeadlessTestHarness;
    use unbound_installer_core::{
        AppMetadata, ComponentSpec, InstallConfig, InstallStage, ScopePolicy, ThemeSpec,
    };

    use super::*;

    /// 构造测试用清单。
    fn test_manifest(with_license: bool, theme: ThemeSpec) -> InstallerManifest {
        InstallerManifest {
            schema_version: 1,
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
                },
            ],
            shortcuts: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            hooks: Default::default(),
            theme,
        }
    }

    /// 构造在无头测试中不会真实执行磁盘 IO 的空操作安装执行器。
    fn noop_worker() -> InstallWorkerFn {
        Arc::new(|_req, _sink, _cancel, _done| {})
    }

    /// 在无头测试中点击指定节点键的中心坐标并推进一帧。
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

    #[test]
    fn parse_hex_accent_parses_valid_and_rejects_invalid() {
        assert!(parse_hex_accent("#0078D4").is_some());
        assert!(parse_hex_accent("#ff00aa").is_some());
        assert!(parse_hex_accent("0078D4").is_none());
        assert!(parse_hex_accent("#12345").is_none());
        assert!(parse_hex_accent("#GGGGGG").is_none());
    }

    #[test]
    fn headless_initial_render_and_page_navigation() {
        let manifest = test_manifest(
            true,
            ThemeSpec {
                mode: ThemePreference::Light,
                accent_color: Some("#0078D4".to_owned()),
                ..ThemeSpec::default()
            },
        );
        let (app, _exit) = InstallerApp::new(GuiLaunchConfig {
            manifest,
            existing_state: ExistingInstallState::NotInstalled,
            default_dir: PathBuf::from("/opt/unbound-wizard"),
            worker: noop_worker(),
            default_dir_resolver: None,
            on_launch_app: None,
            initial_action: None,
            uninstall_breakdown: None,
        });

        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        harness.runtime_mut().enable_debug_sanitizers(true);

        // 首帧渲染并确认无布局异常。
        let report = harness.step_frame(1.0 / 60.0);
        assert!(report.primitives > 0);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Welcome
        );
        assert!(
            harness
                .runtime_mut()
                .inspector_mut()
                .violations()
                .is_empty(),
            "unexpected layout sanitizer violations on Welcome page: {:?}",
            harness.runtime_mut().inspector_mut().violations()
        );

        // 点击 Next 进入 License 页。
        click_widget(&mut harness, keys::BTN_NEXT);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::License
        );

        // 未勾选协议时点击 Next 保持在 License 页。
        click_widget(&mut harness, keys::BTN_NEXT);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::License
        );

        // 勾选许可协议并进入 Options 页。
        click_widget(&mut harness, keys::CHECK_LICENSE);
        assert!(harness.runtime().state().view_model().license_accepted());
        click_widget(&mut harness, keys::BTN_NEXT);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Options
        );

        // 在 Options 页勾选可选组件 cli。
        click_widget(&mut harness, keys::COMPONENT_BASE + 1);
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .is_component_selected("cli")
        );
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

            // 等待主测试断言中间进度后再完成安装。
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

        let (app, exit_code) = InstallerApp::new(GuiLaunchConfig {
            manifest: test_manifest(false, ThemeSpec::default()),
            existing_state: ExistingInstallState::NotInstalled,
            default_dir: PathBuf::from("/opt/unbound-wizard"),
            worker,
            default_dir_resolver: None,
            on_launch_app: None,
            initial_action: None,
            uninstall_breakdown: None,
        });

        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        harness.runtime_mut().enable_debug_sanitizers(true);
        let _ = harness.step_frame(1.0 / 60.0);

        // Welcome -> Options -> Installing。
        click_widget(&mut harness, keys::BTN_NEXT);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Options
        );
        click_widget(&mut harness, keys::BTN_NEXT);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Installing
        );

        // 等待后台线程上报 60% 进度并通过事件循环驱动重绘。
        for _ in 0..100 {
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
            harness.runtime().state().view_model().page(),
            WizardPage::Installing
        );
        assert_eq!(
            harness.runtime().state().view_model().progress_percent(),
            60
        );
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .recent_logs()
                .iter()
                .any(|line| line.contains("wizard.exe"))
        );

        // 放行后台线程完成安装并断言进入 Complete 页。
        let _ = proceed_tx.send(());
        for _ in 0..100 {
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
            harness.runtime().state().view_model().progress_percent(),
            100
        );
        assert_eq!(
            *exit_code.lock().expect("lock exit code"),
            ExitCode::Success
        );
    }

    #[test]
    fn headless_error_page_and_retry_flow() {
        let worker: InstallWorkerFn = Arc::new(move |_req, _sink, _cancel, done| {
            done(WorkerCompletion::Failed {
                message: "Disk full during extraction".to_owned(),
                rolled_back: true,
                exit_code: ExitCode::InsufficientDiskSpace,
            });
        });

        let (app, exit_code) = InstallerApp::new(GuiLaunchConfig {
            manifest: test_manifest(false, ThemeSpec::default()),
            existing_state: ExistingInstallState::NotInstalled,
            default_dir: PathBuf::from("/opt/unbound-wizard"),
            worker,
            default_dir_resolver: None,
            on_launch_app: None,
            initial_action: None,
            uninstall_breakdown: None,
        });

        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        harness.runtime_mut().enable_debug_sanitizers(true);
        let _ = harness.step_frame(1.0 / 60.0);

        click_widget(&mut harness, keys::BTN_NEXT); // Options
        click_widget(&mut harness, keys::BTN_NEXT); // Installing

        for _ in 0..100 {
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
        assert!(harness.runtime().state().view_model().rolled_back());
        assert_eq!(
            *exit_code.lock().expect("lock exit code"),
            ExitCode::InsufficientDiskSpace
        );

        // 点击 Retry 返回 Options 页。
        click_widget(&mut harness, keys::BTN_RETRY);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Options
        );
    }

    #[test]
    fn headless_theme_event_respects_manifest_preference() {
        let (app, _exit) = InstallerApp::new(GuiLaunchConfig {
            manifest: test_manifest(
                false,
                ThemeSpec {
                    mode: ThemePreference::System,
                    ..ThemeSpec::default()
                },
            ),
            existing_state: ExistingInstallState::NotInstalled,
            default_dir: PathBuf::from("/opt/unbound-wizard"),
            worker: noop_worker(),
            default_dir_resolver: None,
            on_launch_app: None,
            initial_action: None,
            uninstall_breakdown: None,
        });

        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        let _ = harness.step_frame(1.0 / 60.0);

        let dirty = harness.runtime_mut().dispatch(AppEvent::Theme {
            kind: ThemeKind::Dark,
        });
        assert!(dirty.contains(DirtyFlags::PAINT));
        let _ = harness.step_frame(1.0 / 60.0);
        assert_eq!(harness.runtime_mut().context_mut().theme, ThemeKind::Dark);
    }

    #[test]
    fn headless_worker_panic_transitions_to_error_page() {
        let worker: InstallWorkerFn = Arc::new(move |_req, _sink, _cancel, _done| {
            panic!("simulated worker crash");
        });

        let (app, exit_code) = InstallerApp::new(GuiLaunchConfig {
            manifest: test_manifest(false, ThemeSpec::default()),
            existing_state: ExistingInstallState::NotInstalled,
            default_dir: PathBuf::from("/opt/unbound-wizard"),
            worker,
            default_dir_resolver: None,
            on_launch_app: None,
            initial_action: None,
            uninstall_breakdown: None,
        });

        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        let _ = harness.step_frame(1.0 / 60.0);

        click_widget(&mut harness, keys::BTN_NEXT); // Options
        click_widget(&mut harness, keys::BTN_NEXT); // Installing

        for _ in 0..100 {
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

        let (app, _exit_code) = InstallerApp::new(GuiLaunchConfig {
            manifest: test_manifest(false, ThemeSpec::default()),
            existing_state: ExistingInstallState::NotInstalled,
            default_dir: PathBuf::from("/opt/unbound-wizard"),
            worker,
            default_dir_resolver: None,
            on_launch_app: None,
            initial_action: None,
            uninstall_breakdown: None,
        });

        let mut harness =
            HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
        let _ = harness.step_frame(1.0 / 60.0);

        click_widget(&mut harness, keys::BTN_NEXT); // Options
        click_widget(&mut harness, keys::BTN_NEXT); // Installing

        let token = started_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("worker should start and send cancel token");
        assert!(!token.is_cancelled());

        drop(harness);
        assert!(token.is_cancelled());
    }
}
