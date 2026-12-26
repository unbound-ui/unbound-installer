//! 静谧剧场（Editorial Noir / Ivory）图形安装向导宿主应用（`InstallerApp`）与启动入口。
//!
//! 基于 `unbound-app` 的声明式布局树、ADR-0169 三层自定义主题（`CustomPaletteSet` +
//! `WidgetStyleDefaults` + `StylePatch`）、无边框透明覆盖标题栏与 `unbound-platform`
//! 原生目录选择器构建自由可调整尺寸的编辑感安装向导，支持随系统自动切换浅/深主题与多语言、
//! 树形组件选择、路径自动补全校验、卸载分类体积确认，并通过 `AppEventSender::send_custom`
//! + 线程安全队列安全承接后台安装线程进度。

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

/// 向导默认逻辑窗口宽度（像素）。
pub const DEFAULT_WINDOW_WIDTH: u32 = 860;

/// 向导默认逻辑窗口高度（像素）。
pub const DEFAULT_WINDOW_HEIGHT: u32 = 550;

/// 向导最小逻辑窗口宽度（像素）。
pub(crate) const MIN_WINDOW_WIDTH: u32 = 660;

/// 向导最小逻辑窗口高度（像素）。
pub(crate) const MIN_WINDOW_HEIGHT: u32 = 450;

/// 顶部透明覆盖标题栏高度（像素）。
const OVERLAY_TITLE_BAR_HEIGHT: f32 = 36.0;

/// 维护页右侧选择按钮最小宽度（与 ADR-0142 设置行按钮等宽防抖契约对齐）。
const MAINTENANCE_ACTION_BTN_MIN_WIDTH: f32 = 90.0;

/// 后台队列排空自定义事件 ID。
pub const EVT_DRAIN_QUEUE: u64 = 1;

/// 同阶段高频进度更新时的最小重绘间隔（约 30 FPS），避免逐文件解压引发帧重绘风暴。
const PROGRESS_REDRAW_INTERVAL: Duration = Duration::from_millis(33);

/// 树形组件展开/折叠图标按钮（`ButtonSize::Sm` + 空标签 + 16px 图标）的精确布局宽度（逻辑像素）。
///
/// 与 `unbound_widgets` 中 `ButtonDesc::intrinsic_size` 一致：`BUTTON_SHELL_ICON_SIZE (16.0) + pad_x (18.0) = 34.0`。
const TREE_EXPAND_BTN_WIDTH: f32 = 34.0;

/// 树形组件展开/折叠图标按钮的精确布局高度（与 `ButtonSize::Sm::height()` 对齐）。
const TREE_EXPAND_BTN_HEIGHT: f32 = ButtonSize::Sm.height();

/// 树形组件递归渲染最大深度上限（防止循环父引用导致无限递归）。
const MAX_COMPONENT_TREE_DEPTH: usize = 16;

/// 向导各交互控件的稳定节点键集合（同时供无头交互测试精准定位）。
pub mod keys {
    /// 顶部标题与步骤栏容器键。
    pub const HEADER: u64 = 100;
    /// 主内容滚动/自适应区域键。
    pub const BODY: u64 = 110;
    /// 主内容区域容器键。
    pub const CONTENT_CARD: u64 = 111;
    /// 底部固定操作栏容器键。
    pub const FOOTER: u64 = 120;
    /// 左侧静谧剧场建筑感章节舞台容器键。
    pub const AURORA_STAGE: u64 = 130;
    /// 左侧舞台章节进度导轨键。
    pub const AURORA_RAIL: u64 = 131;

    /// 标题栏左侧应用图标键（保留向后兼容节点键）。
    pub const TITLE_APP_ICON: u64 = 150;
    /// 标题栏右侧语言切换按钮键（位于最小化按钮旁）。
    pub const BTN_LANGUAGE: u64 = 151;
    /// 语言切换弹出菜单键。
    pub const MENU_LANGUAGE: u64 = 152;
    /// 左侧舞台应用图标键。
    pub const WELCOME_APP_ICON: u64 = 153;

    /// 上一步按钮键。
    pub const BTN_BACK: u64 = 200;
    /// 下一步 / 开始安装 / 开始维护按钮键。
    pub const BTN_NEXT: u64 = 201;
    /// 取消 / 关闭按钮键。
    pub const BTN_CANCEL: u64 = 202;
    /// 目录浏览按钮键（对应 `PathPickerDesc::browse_key(PATH_PICKER_INSTALL_DIR)`）。
    pub const BTN_BROWSE: u64 = 400_002;
    /// 错误页重试按钮键。
    pub const BTN_RETRY: u64 = 204;
    /// 完成页结束按钮键。
    pub const BTN_FINISH: u64 = 205;
    /// 错误页“关闭运行中程序并重试”按钮键。
    pub const BTN_CLOSE_AND_RETRY: u64 = 206;

    /// 许可协议同意复选框键。
    pub const CHECK_LICENSE: u64 = 300;
    /// 开始菜单快捷方式复选框键。
    pub const CHECK_START_MENU_SHORTCUTS: u64 = 301;
    /// 加入 PATH 复选框键。
    pub const CHECK_PATH: u64 = 302;
    /// 安装完成后启动应用复选框键。
    pub const CHECK_LAUNCH: u64 = 303;
    /// 卸载确认页：清理缓存复选框键（默认勾选）。
    pub const CHECK_REMOVE_CACHE: u64 = 304;
    /// 卸载确认页：清理用户数据复选框键（默认不勾选）。
    pub const CHECK_REMOVE_DATA: u64 = 305;
    /// 桌面快捷方式复选框键。
    pub const CHECK_DESKTOP_SHORTCUTS: u64 = 306;

    /// 树形组件：展开/折叠按钮键。
    pub const TREE_TOGGLE_EXPAND: u64 = 310;
    /// 树形组件：根节点三态全选复选框键。
    pub const TREE_CHECK_ALL: u64 = 311;

    /// 安装目录路径选择器根键。
    pub const PATH_PICKER_INSTALL_DIR: u64 = 400;
    /// 安装目录输入框键（与 `PathPickerDesc::input_key(PATH_PICKER_INSTALL_DIR)` 一致）。
    pub const INPUT_INSTALL_DIR: u64 = 400_001;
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
    /// 组件节点展开/折叠箭头按钮起始键（按组件列表索引递增）。
    pub const COMPONENT_EXPAND_BASE: u64 = 10_000;
    /// 组件树单行水平布局容器起始键（按组件列表索引递增）。
    pub const COMPONENT_ROW_BASE: u64 = 11_000;
    /// 叶子组件等宽透明占位容器起始键（按组件列表索引递增）。
    pub const COMPONENT_SPACER_BASE: u64 = 12_000;
    /// 组件子树缩进列容器起始键（按组件列表索引递增）。
    pub const COMPONENT_SUBTREE_BASE: u64 = 13_000;

    /// Variant B 顶部水平步骤条键。
    pub const WIZARD_STEPS: u64 = 140;
    /// Variant B 顶部流程类型中性标签键。
    pub const FLOW_BADGE: u64 = 141;
    /// Variant B 底部折叠详情/日志抽屉切换按钮键。
    pub const DRAWER_TOGGLE: u64 = 142;
    /// Variant B 底部折叠详情/日志抽屉内容容器键。
    pub const DRAWER_BODY: u64 = 143;

    /// BG-10 恢复默认按钮键。
    pub const BTN_RESET_DEFAULTS: u64 = 207;
    /// BG-12 复制许可协议按钮键。
    pub const BTN_COPY_LICENSE: u64 = 208;
    /// BG-12 导出许可协议按钮键。
    pub const BTN_EXPORT_LICENSE: u64 = 209;
    /// BG-06 复制日志按钮键。
    pub const BTN_LOGS_COPY: u64 = 210;
    /// BG-06 导出日志按钮键。
    pub const BTN_LOGS_EXPORT: u64 = 211;
    /// BG-06 日志筛选：全部。
    pub const BTN_LOGS_FILTER_ALL: u64 = 212;
    /// BG-06 日志筛选：仅警告与错误。
    pub const BTN_LOGS_FILTER_WARN: u64 = 213;
    /// BG-13 卸载体积扫描失败重试按钮键。
    pub const BTN_UNINSTALL_RESCAN: u64 = 214;
    /// BG-15 切换作用域保留自定义目录按钮键。
    pub const BTN_SCOPE_KEEP_CUSTOM: u64 = 215;
    /// BG-15 切换作用域改用默认目录按钮键。
    pub const BTN_SCOPE_USE_DEFAULT: u64 = 216;
    /// BG-03 前置校验重新检测按钮键。
    pub const BTN_PREFLIGHT_RECHECK: u64 = 217;
    /// BG-03 前置校验一键切换为当前用户安装按钮键。
    pub const BTN_PREFLIGHT_SWITCH_USER: u64 = 218;
    /// BG-03 前置校验一键改用默认目录按钮键。
    pub const BTN_PREFLIGHT_USE_DEFAULT: u64 = 219;
    /// BG-03 前置校验一键开启自动关闭冲突进程按钮键。
    pub const BTN_PREFLIGHT_CLOSE_PROCS: u64 = 220;

    /// BG-04 降级显式知情确认复选框键。
    pub const CHECK_DOWNGRADE_CONFIRM: u64 = 307;
    /// BG-02 卸载必选应用文件锁定复选框键。
    pub const CHECK_UNINSTALL_APP_LOCKED: u64 = 308;

    /// BG-08 高危卸载二次确认对话框键。
    pub const DIALOG_WIPE_DATA: u64 = 700;
    /// BG-08 高危卸载确认复选框键。
    pub const DIALOG_WIPE_DATA_CHECK: u64 = 701;
    /// BG-08 高危卸载取消按钮键。
    pub const DIALOG_WIPE_DATA_CANCEL: u64 = 702;
    /// BG-08 高危卸载危险确认按钮键。
    pub const DIALOG_WIPE_DATA_CONFIRM: u64 = 703;

    /// BG-09 取消与回滚确认对话框键。
    pub const DIALOG_CANCEL: u64 = 710;
    /// BG-09 继续安装按钮键。
    pub const DIALOG_CANCEL_KEEP: u64 = 711;
    /// BG-09 中止并回滚按钮键。
    pub const DIALOG_CANCEL_ABORT: u64 = 712;

    /// CompactPill 轻量反馈宿主键。
    pub const NOTICE_HOST: u64 = 800;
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
        /// 若失败原因为目标程序正在运行，携带命中的进程名列表。
        running_processes: Vec<String>,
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

/// 卸载确认页后台异步磁盘体积扫描回调签名。
pub type UninstallSizeScannerFn =
    Arc<dyn Fn(&Path) -> Result<UninstallSizeBreakdown> + Send + Sync>;

/// 启动静谧剧场图形安装向导所需的完整配置。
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
    /// 可选的卸载前分类磁盘体积明细（供向导展示本体/缓存/用户数据占用；未预填时可由异步扫描器后台回填）。
    pub uninstall_breakdown: Option<UninstallSizeBreakdown>,
    /// 可选的卸载确认页后台异步体积扫描器（窗口立即弹出后在后台线程执行，避免阻塞启动）。
    pub uninstall_size_scanner: Option<UninstallSizeScannerFn>,
    /// 可选的 L2 向导扩展（覆写内置页或插入自定义步骤页）。
    pub extension: Option<Arc<dyn WizardExtension>>,
    /// 可选的启动画面配置；为 `None` 时默认禁用启动画面，零延迟直出首帧。
    pub splash: Option<SplashConfig>,
    /// 可选的平台系统适配器（用于解析平台原生根目录与旧收据快捷方式状态）；未传入时回落到默认平台适配器。
    pub system: Option<Arc<dyn SystemAdapter>>,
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
    /// 后台异步磁盘体积扫描结果（`None` 表示扫描失败）。
    UninstallBreakdownReady(Option<UninstallSizeBreakdown>),
    /// 后台异步导出文件写入结果回执。
    ExportFinished {
        /// 写入是否成功。
        success: bool,
        /// `true` 表示日志导出，`false` 表示许可协议导出。
        is_logs: bool,
    },
}

/// 将后台消息写入跨线程队列并在释放互斥锁后合并唤醒 UI 事件循环，避免持锁调用系统唤醒或引发事件风暴。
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

/// `InstallerApp` 内部运行时状态（由 `unbound-app` 状态机托管）。
pub struct InstallerState {
    /// 无头向导状态机。
    vm: WizardViewModel,
    /// 当前生效主题（Light Ivory / Dark Noir，随系统主题事件实时同步）。
    current_theme: ThemeKind,
    /// 当前界面显示语言。
    language: Locale,
    /// 标题栏语言切换下拉菜单状态。
    lang_menu: ContextMenuState,
    /// 可选的内嵌应用 PNG 图标原始字节（用于左侧舞台徽章）。
    app_icon_png: Option<Vec<u8>>,
    /// 当前活跃安装任务的协作式取消令牌。
    cancel_token: Option<CancellationToken>,
    /// 后台任务是否正在运行。
    worker_running: bool,
    /// 最近一次同步到文本框的安装目录字符串缓存。
    dir_input_cache: String,
    /// 与 `run_installer_gui` 共享的最终进程退出码。
    shared_exit_code: Arc<Mutex<ExitCode>>,
    /// 最近一次因进度更新触发重绘的时间戳（用于同阶段高频进度的帧重绘节流）。
    last_progress_paint_at: Option<Instant>,
    /// 已调度的尾缘进度补刷定时器令牌（避免节流窗口内最后一条进度滞留未绘）。
    pending_progress_paint_timer: Option<TimerToken>,
}

impl InstallerState {
    /// 返回只读向导视图模型引用（便于无头测试断言状态）。
    #[must_use]
    pub const fn view_model(&self) -> &WizardViewModel {
        &self.vm
    }

    /// 返回当前生效的主题模式。
    #[must_use]
    pub const fn current_theme(&self) -> ThemeKind {
        self.current_theme
    }

    /// 返回当前界面语言。
    #[must_use]
    pub const fn language(&self) -> Locale {
        self.language
    }

    /// 切换当前界面语言，并同步更新 `unbound-ui` 框架全局语种。
    pub fn set_language(&mut self, language: Locale) {
        self.language = language;
        unbound_widgets::set_global_locale(language);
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

/// 基于 Unbound-UI 的静谧剧场（Editorial Noir / Ivory）图形安装向导应用壳。
#[derive(Clone)]
pub struct InstallerApp {
    /// 初始向导视图模型模板（在 `init` 中克隆移入状态）。
    initial_vm: WizardViewModel,
    /// 初始界面语言（默认自动探测系统语言）。
    initial_language: Locale,
    /// 后台安装执行器。
    worker: InstallWorkerFn,
    /// 可选的作用域默认目录解析器。
    default_dir_resolver: Option<DefaultDirResolverFn>,
    /// 可选的安装后启动回调。
    on_launch_app: Option<LaunchAppFn>,
    /// 可选的卸载确认页后台异步体积扫描器。
    uninstall_size_scanner: Option<UninstallSizeScannerFn>,
    /// 可选的 L2 向导扩展（覆写内置页或插入自定义步骤页）。
    extension: Option<Arc<dyn WizardExtension>>,
    /// 缓存的应用图标资产句柄（首帧申请一次并跨帧复用，避免逐帧重建导致图片无法就绪）。
    cached_icon_asset: Option<AssetId>,
    /// 预解码的应用 PNG 图标原始字节（`None` 表示尚未解码，将在 `init` 中兜底解码）。
    predecoded_icon_png: Option<Option<Vec<u8>>>,
    /// 跨线程事件缓冲队列（由 `AppEventSender::send_custom` 唤醒排空）。
    queue: Arc<Mutex<VecDeque<WorkerMessage>>>,
    /// 是否已有未消费的 `EVT_DRAIN_QUEUE` 唤醒事件在途（用于合并高频后台唤醒）。
    wake_pending: Arc<AtomicBool>,
    /// 与外部启动入口共享的最终退出码。
    shared_exit_code: Arc<Mutex<ExitCode>>,
    /// CompactPill 轻量反馈管理器（仅用于复制/导出成功或失败提示）。
    notice_manager: NoticeManager,
    /// 递增通知 ID 计数器。
    next_notice_id: u64,
}

impl InstallerApp {
    /// 根据启动配置构造向导应用实例，同时返回共享退出码句柄。
    #[must_use]
    pub fn new(config: GuiLaunchConfig) -> (Self, Arc<Mutex<ExitCode>>) {
        Self::new_with_language(config, detect_system_locale())
    }

    /// 使用已探测的初始语言构造向导应用实例，避免与 `run_installer_gui` 重复探测系统语言。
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

    /// 直接基于已构造好的 [`WizardViewModel`] 创建向导应用（供视觉预览场景使用）。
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

    /// 推送一条轻量 CompactPill 反馈（复制/导出成功或失败）。
    fn push_compact_pill(&mut self, title: impl Into<String>, severity: NoticeSeverity) {
        let id = self.next_notice_id;
        self.next_notice_id = self.next_notice_id.saturating_add(1);
        let entry = NoticeEntry::compact_pill(id, title)
            .with_severity(severity)
            .with_dedup("installer-feedback", DedupPolicy::ReplaceInPlace);
        let _ = self.notice_manager.push(entry);
    }

    /// 注入已预解码的应用 PNG 图标原始字节，避免在 `init` 中重复 Base64 解码。
    #[must_use]
    fn with_predecoded_icon_png(mut self, icon_png: Option<Vec<u8>>) -> Self {
        self.predecoded_icon_png = Some(icon_png);
        self
    }

    /// 返回当前已缓存的应用图标资产句柄（供无头测试验证资产未逐帧重复申请）。
    #[must_use]
    pub const fn cached_icon_asset(&self) -> Option<AssetId> {
        self.cached_icon_asset
    }

    /// 指定初始界面语言（链式构造，便于无头测试固定语言断言）。
    #[must_use]
    pub const fn with_language(mut self, language: Locale) -> Self {
        self.initial_language = language;
        self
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

    /// 供无头测试或宿主直接向异步队列注入一条卸载体积扫描结果。
    pub fn enqueue_uninstall_breakdown(&self, breakdown: Option<UninstallSizeBreakdown>) {
        let mut guard = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push_back(WorkerMessage::UninstallBreakdownReady(breakdown));
    }

    /// 若尚未启动卸载磁盘体积扫描且已配置扫描器，则在独立后台线程异步计算并回填卸载体积明细。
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

    /// 将当前清单的主题偏好与静谧剧场自定义调色板/样式表应用到 `AppContext`。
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

    /// 提取清单内嵌的应用 PNG 图标字节（零解压直接读取）。
    fn extract_manifest_icon_png(manifest: &InstallerManifest) -> Option<Vec<u8>> {
        manifest.theme.icon_png_bytes().ok().flatten()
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

    /// 排空跨线程事件队列并同步更新向导状态机，返回是否需要立即重绘。
    ///
    /// - 在锁外先复位唤醒合并标志，再以 `mem::take` O(1) 取出全部积压消息，最大化压缩锁持有时间；
    /// - 连续的 `Progress` 事件合并为单次 `apply_progress_batch` 批量写入 `ConsoleBuffer`；
    /// - 同阶段高频进度更新受 `PROGRESS_REDRAW_INTERVAL` 节流并挂接尾缘补刷定时器，阶段切换/100%/完成态则立即重绘。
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

    /// 解析切换安装作用域后的默认目录路径。
    fn resolve_scope_dir(&self, manifest: &InstallerManifest, scope: InstallScope) -> PathBuf {
        if let Some(resolver) = &self.default_dir_resolver {
            resolver(scope)
        } else {
            PathBuf::from(manifest.default_dir_for_scope(scope))
        }
    }

    /// 根据当前语言返回指定页面的本地化标题。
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

    /// 渲染欢迎页（零卡片包裹，以编辑感标题、极细分割线规格表与克制状态提示呈现）。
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
            // 标题与可选自定义副标题块（避免与下方规格表的版本/发布者重复）。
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

            // 极细 1px 水平分割线规格表（零圆角卡片堆叠）。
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

    /// 渲染维护模式选择页（版本对比 + 极细分割线行表 + 90px 等宽单色选中按钮）。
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

    /// 渲染许可协议页（平直细线可滚动正文框 + 同意复选框）。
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

    /// 渲染安装选项与树形组件勾选页（零嵌套卡片，以极细分割线划分作用域、路径与组件树）。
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
            // 首屏固定顶部操作行：左侧提示 + 右侧低强调「恢复默认设置」按钮（BG-10 / D-08）。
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
                    // 1. 安装作用域与目录路径。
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

                        // BG-15：切换作用域时保留了自定义目录，提供显式二选一确认。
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

                        // BG-03：前置路径/权限/空间/进程校验结果与去重一键修复按钮。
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
                            // BG-14：仅当清单声明了 path_entries 时展示 PATH 选项。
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

                    // 2. 树形组件勾选列表（根节点三态全选 + 展开/折叠 + 缩进子节点）。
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

    /// 递归渲染指定父节点下的组件勾选框树层（支持任意深度并带 `depth < 16` 防环保护）。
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

            // BG-12：展示组件说明与依赖提示。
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

    /// 渲染卸载确认页（极细分割线分类体积明细 + 危险提示条 + 预计释放总计）。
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

                // BG-13：体积扫描失败时明确提示并提供重新扫描按钮（不伪装成 0 B）。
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

                // 1. 软件本体（BG-02：上游 CheckBoxWithDescriptionDesc 恒勾选禁用卡片行）。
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

                // 2. 缓存文件（默认勾选，可取消）。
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

                // 3. 用户数据（BG-08：上游 CheckBoxWithDescriptionDesc 勾选后切至 Danger 语义高亮）。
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

    /// 渲染安装执行页（BG-05 双层进度 + 遥测指标 + BG-06/R2 单一持久化日志区）。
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

                // BG-05：阶段子进度条（引擎上报时显示）。
                if let Some(sub_pct) = vm.stage_percent() {
                    hdr_box.progress(
                        1508,
                        ProgressDesc::new(Rect::ZERO).value(f32::from(sub_pct) / 100.0),
                    );
                }

                // BG-05：字节比率、平滑速率、ETA 与已耗时等宽遥测行。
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

    /// 渲染 BG-06 / R2 #1 单一持久化日志区（全量 ConsoleBuffer + 筛选 + 复制 + 导出 `.log`）。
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

    /// 渲染安装完成页（完成提示条 + BG-11 本地化非致命警告 + 结果规格行 + 启动复选框）。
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

                // BG-11 & R2 #2 & D-06：保留并本地化引擎非致命警告；未匹配通用文案时内联附加原始正文。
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

    /// 渲染错误与回滚状态页（R2 #2 全量本地化 + R2 #1 单一持久化日志区）。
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

            // R2 #1 & BG-06：错误页直接复用同一持久化日志区（底栏抽屉已隐藏，杜绝双日志区）。
            Self::view_single_log_panel(vm, s, colors, col);
        });
    }

    /// 渲染底部固定操作栏（顶部 1px 极细分割线 + 单色高对比主按钮）。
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

            // BG-01：主按钮禁用时紧邻操作栏内联展示具体原因。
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
                            // BG-09 取消防连点 + R2 #1 与进度卡共享同一 vm.progress_percent() 数据源。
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
        // 默认禁止向业务下拉菜单注入「Inspect Element」，开发者仍可通过热键或设置 `UNBOUND_DEVTOOLS` 开启。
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
        // 检查标题栏语言菜单项激活事件。
        if let Some(idx) = ctx.take_context_menu_activated(keys::MENU_LANGUAGE) {
            if let Some(&lang) = Locale::ALL.as_slice().get(idx) {
                state.set_language(lang);
                ctx.set_locale_enum(lang);
            }
            state.lang_menu.close(ContextClose::Selection);
            return EventOutcome::new(DirtyFlags::PAINT);
        }

        // 同步 Options 页路径选择器输入框文本变更到视图模型。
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
                    // BG-08：StrongModal，Esc 仅允许安全取消（不执行销毁）。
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

        // 首帧为应用图标申请一次 GPU 资产句柄并跨帧复用，避免逐帧重建导致图片始终处于加载态。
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

        // 1. Variant B 壳层：顶部水平步骤条 + 居中宽裕内容区 + 底部折叠详情/日志抽屉 + 单源底栏。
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

        // 构造顶部水平 WizardStepsDesc 步骤列表（使用各流程真实语义步骤名，Installing 期锁定）。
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
                // 顶部：应用名 + 流程类型中性标签 + 页面标题。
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

                // Variant B 顶部水平步骤条。
                content.wizard_steps(keys::WIZARD_STEPS, steps_desc);
                editorial_hairline(content, 109, colors.hairline);

                // 主内容区域（优先委托给 L2 扩展自定义页或内置页覆写）；强制 CLIP 杜绝与底栏抽屉重叠（D-01）。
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

                // R2 #1 强制红线：Installing / Error 页已内联单一日志区，杜绝与底栏抽屉重复渲染！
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

                // 底部固定操作栏（单屏唯一 Primary CTA + BG-01 内联禁用原因 + 单源进度摘要）。
                Self::view_footer(vm, ext_ref, s, colors, content);
            });
        });

        // BG-08 & D-07：高危卸载（清理用户数据）二次确认对话框（StrongModal + CancelSafe + Danger），列出受影响目录路径。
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

        // BG-09：安装过程中取消与回滚确认对话框。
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

        // CompactPill 轻量反馈宿主（仅用于复制/导出提示）。
        let _ = view.notice_host(
            keys::NOTICE_HOST,
            &mut self.notice_manager,
            NoticeHostConfig::default(),
        );

        // 2. 全窗透明覆盖标题栏（绝对定位浮于顶部，保留系统拖拽、最小化/最大化/关闭与右侧语言切换按钮）。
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

        // 3. 语言切换下拉菜单浮层。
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
    /// 处理向导内所有按钮与复选框点击事件。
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
                // BG-08：卸载确认页勾选了清理用户数据时，弹出 StrongModal 高危二次确认对话框。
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
                    // BG-09：防连点 + 弹出取消与回滚确认对话框。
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

/// 发射 1px 全宽极细水平分割线。
fn editorial_hairline(ui: &mut ViewBuilder<'_>, key: u64, color: [u8; 4]) {
    let mut line = RawNodeDesc::container()
        .width(Dim::percent(100.0))
        .height(Dim::px(1.0))
        .fill_rgba(color);
    line.flex_shrink = 0.0;
    ui.container(key, line, |_| {});
}

/// 发射静谧剧场单行规格表条目（左标签 + 右等宽/正文值 + 底部 1px 分割线）。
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

/// 发射极简左侧 2px 强调竖条提示带（替代厚重 Fluent Alert 弹窗感）。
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

/// 发射单行编辑感文本。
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

/// 发射自动换行编辑感文本。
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

/// 受控复选框包装器：每帧以外部 [`CheckboxDesc::state`] 同步内部状态，避免与视图模型不同步。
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

/// 发射完全受控的复选框（直接按每帧 `CheckboxDesc::state` 渲染，避免内部缓存状态与视图模型不同步）。
fn controlled_checkbox(ui: &mut ViewBuilder<'_>, key: u64, desc: CheckboxDesc) {
    let mut layout = RawNodeDesc::container();
    layout.flex_shrink = 0.0;
    ui.add_with_layout(key, layout, ControlledCheckboxWidget(desc));
}

/// 发射带说明文本的复合复选框卡片（占满同行剩余宽度并与右侧体积列对齐）。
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

/// 包装标准 [`ButtonDesc`] 以在无 `ButtonDesc::disabled` 字段时真实禁用点击与渲染禁用态（BG-01 / BG-09）。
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

/// 渲染支持真实禁用态的标准按钮（与 `unbound-app::dialogs::DisabledAwareWidget` 同构）。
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

/// 将应用展示名清洗为安全的单级目录名片段（用于自动补全安装路径）。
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

/// 启动静谧剧场（Editorial Noir / Ivory）图形安装向导窗口并阻塞直到用户关闭窗口，返回标准化退出码。
///
/// 通过 `unbound-app` 单窗口运行器启动，自动启用自定义应用图标；默认禁用启动画面以零延迟直出首帧，
/// 仅在显式配置 `config.splash` 时启用。
pub fn run_installer_gui(config: GuiLaunchConfig) -> Result<ExitCode> {
    // 启用进程内标准输出与日志捕获，使无控制台 GUI 安装器可通过 F12 DevTools Console 查看完整诊断日志。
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

/// 在堆上构造并按需绑定应用图标的桌面窗口运行器，避免调试构建单函数栈帧过大。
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

/// 按需挂载启动画面控制器并运行桌面窗口事件循环。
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

    /// 构造测试用清单。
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

    /// 构造测试用默认 `GuiLaunchConfig`。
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

    /// 获取无头测试中指定节点键的当前布局宽度（逻辑像素）。
    fn widget_width(harness: &HeadlessTestHarness<InstallerApp>, key: u64) -> f32 {
        harness
            .runtime()
            .widget_rect(key)
            .unwrap_or_else(|| panic!("expected widget rect for key {key}"))
            .width()
    }

    /// 构造测试用既有安装收据（用于触发维护模式页面）。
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

        // 首帧渲染并确认在 Welcome 页。
        let report = harness.step_frame(1.0 / 60.0);
        assert!(report.primitives > 0);
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::Welcome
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

        // 在 Options 页点击树形根节点复选框：一键全选所有组件。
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

        // 再次点击根节点复选框：仅保留必选组件 core。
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

        // 双击 uninstall 启动直接进入 UninstallConfirm 页：默认勾选缓存、不勾选用户数据。
        assert_eq!(
            harness.runtime().state().view_model().page(),
            WizardPage::UninstallConfirm
        );
        assert!(harness.runtime().state().view_model().remove_cache());
        assert!(!harness.runtime().state().view_model().remove_data());

        // BG-02：软件本体为恒勾选禁用态 CheckBoxWithDescriptionDesc，正常参与布局但点击不产生副作用。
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

        // 切换缓存与数据复选框（BG-08 使用 CheckBoxWithDescriptionDesc，勾选后切至 Danger 语义）。
        click_widget(&mut harness, keys::CHECK_REMOVE_CACHE);
        click_widget(&mut harness, keys::CHECK_REMOVE_DATA);
        assert!(!harness.runtime().state().view_model().remove_cache());
        assert!(harness.runtime().state().view_model().remove_data());
        // BG-08 勾选后仍保持可点击切换回未勾选安全态。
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

        click_widget(&mut harness, keys::BTN_NEXT); // Options
        click_widget(&mut harness, keys::BTN_NEXT); // Installing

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

        click_widget(&mut harness, keys::BTN_NEXT); // Options
        click_widget(&mut harness, keys::BTN_NEXT); // Installing

        // Windows 调试构建下并发跑测时 panic 栈展开耗时可能超过 500ms，使用墙钟超时避免假失败。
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

        click_widget(&mut harness, keys::BTN_NEXT); // Options
        click_widget(&mut harness, keys::BTN_NEXT); // Installing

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

        // 点击标题栏语言地球按钮弹出菜单。
        click_widget(&mut harness, keys::BTN_LANGUAGE);
        let _ = harness.step_frame(1.0 / 60.0);
        assert!(harness.runtime().state().lang_menu.is_open());

        // 通过上下文菜单激活第 1 项（简体中文）并验证菜单关闭。
        let _ = harness.runtime_mut().dispatch(AppEvent::ContextMenuAction {
            menu: keys::MENU_LANGUAGE,
            path: vec![1],
        });
        let _ = harness.step_frame(1.0 / 60.0);
        assert_eq!(harness.runtime().state().language(), Locale::ZhCn);
        assert!(!harness.runtime().state().lang_menu.is_open());

        // 再次打开后通过 OverlayDismissed 关闭。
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
        // 最小合法 1x1 PNG 数据（Base64）。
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

        // 连续多帧渲染后 AssetId 必须保持稳定（绝不逐帧重新申请）。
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

        // 从 Welcome 点击 Next 进入自定义页 "activation"。
        click_widget(&mut harness, keys::BTN_NEXT);
        let _ = harness.step_frame(1.0 / 60.0);
        assert_eq!(
            harness.runtime().state().view_model().active_custom_page(),
            Some("activation")
        );
        assert!(custom_page_rendered.load(Ordering::SeqCst));

        // 守卫未放行时点击 Next 保持在自定义页。
        click_widget(&mut harness, keys::BTN_NEXT);
        let _ = harness.step_frame(1.0 / 60.0);
        assert_eq!(
            harness.runtime().state().view_model().active_custom_page(),
            Some("activation")
        );

        // 放行后请求重建并刷新一帧使真实禁用态解除，再点击 Next 进入 Options。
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

        // 点击 Back 退回自定义页 "activation"。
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

        // 首帧渲染确认位于 Welcome 页，随后点击 Next 进入 Maintenance 页（默认选中 Repair）。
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

        // 验证 ADR-0142 设置卡片右侧槽位最小宽契约：Select / Selected 按钮均对齐 90px 最小宽。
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

        // 依次通过真实指针点击切换 Modify -> Uninstall -> Repair，验证状态切换且按钮保持零抖动等宽对齐。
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

        // Welcome -> License -> Options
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

            // Welcome -> Options（无许可页）。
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

            // 垂直堆叠顺序与左对齐校验。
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

            // Spacious 8px 垂直间距校验。
            let gap_first = desktop_rect.min().y - start_rect.max().y;
            let gap_second = path_rect.min().y - desktop_rect.max().y;
            assert!(
                (gap_first - 8.0).abs() <= 0.5 && (gap_second - 8.0).abs() <= 0.5,
                "{lang:?}: expected 8px vertical spacing, got gap1={gap_first}, gap2={gap_second}"
            );

            // 最小窗口宽度下六语种均不水平溢出窗口右边界。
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
            // 开始菜单：必选 + 可选混合，允许用户点击切换以控制可选条目。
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
            // 桌面：全必选，强制勾选且禁用不可取消。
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

        // 点击全必选桌面复选框应被禁用拦截，维持勾选态。
        click_widget(&mut harness, keys::CHECK_DESKTOP_SHORTCUTS);
        assert!(
            harness
                .runtime()
                .state()
                .view_model()
                .create_desktop_shortcuts()
        );

        // 点击混合开始菜单复选框可正常取消与恢复。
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

        // 1. 默认勾选状态下点击 BTN_FINISH 应触发 on_launch_app 并传入正确安装目录。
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
        click_widget(&mut harness, keys::BTN_NEXT); // Options
        click_widget(&mut harness, keys::BTN_NEXT); // Installing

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

        // 2. 取消勾选后点击 BTN_FINISH 不应触发 on_launch_app 回调。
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
        click_widget(&mut harness2, keys::BTN_NEXT); // Options
        click_widget(&mut harness2, keys::BTN_NEXT); // Installing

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

            // 沿 Welcome -> License -> Options 步进并验证调试洁净检查全程零告警。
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
        click_widget(&mut harness, keys::BTN_NEXT); // Options
        click_widget(&mut harness, keys::BTN_NEXT); // Installing

        // 1. 首批进入 Extracting 阶段：发生阶段切换，应立即触发 PAINT 并重置唤醒标志。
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

        // 2. 紧接着在同一帧节流窗口内注入 120 条同阶段进度：视图模型须全部入账，但重绘被节流并挂接尾缘定时器。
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

        // 3. 阶段切换（CreatingShortcuts）应绕过节流窗口并立即触发 PAINT。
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
