//! 原生 Rust 可插拔安装步骤抽象（`CustomStep`）与生命周期阶段定义。
//!
//! 允许自定义安装器在核心事务引擎的关键阶段注入原生 Rust 逻辑，
//! 并自动接入 [`crate::TransactionJournal`] 参与严格 LIFO 逆序回滚。

use std::path::Path;

use crate::engine::InstallAction;
use crate::error::Result;
use crate::manifest::{InstallScope, InstallerManifest};
use crate::traits::{CancellationToken, ProgressSink, SystemAdapter};

/// 自定义安装步骤挂载的事务生命周期阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CustomStepPhase {
    /// 文件解包之前（紧接 `pre_install` 钩子之后）。
    PreExtract,
    /// 组件文件解包完成之后、系统注册（快捷方式/PATH/注册表/ARP）之前。
    PostExtract,
    /// 全部系统注册、收据落盘与 `post_install` 钩子完成之后。
    PostRegister,
    /// 卸载清理开始之前（紧接 `pre_uninstall` 钩子之后）。
    PreUninstall,
    /// 卸载清理与 `post_uninstall` 钩子完成之后。
    PostUninstall,
}

/// 传递给 [`CustomStep::execute`] 与 [`CustomStep::rollback`] 的事务上下文视图。
pub struct StepContext<'a> {
    /// 已校验的安装清单。
    pub manifest: &'a InstallerManifest,
    /// 当前执行的生命周期动作。
    pub action: InstallAction,
    /// 当前生效的安装作用域。
    pub scope: InstallScope,
    /// 当前生效的安装根目录。
    pub install_dir: &'a Path,
    /// 操作系统副作用抽象适配器。
    pub sys: &'a dyn SystemAdapter,
    /// 进度上报接收器。
    pub progress: &'a dyn ProgressSink,
    /// 协作式取消令牌。
    pub cancel: &'a CancellationToken,
}

/// 原生 Rust 自定义安装步骤扩展接口。
///
/// 实现该 trait 并通过 [`crate::InstallEngine::with_custom_step`] 或
/// 根包 `InstallerRuntimeBuilder::with_custom_step` 注册后，
/// 引擎将在指定 [`CustomStepPhase`] 执行该步骤，并在后续任意步骤失败或取消时
/// 按 LIFO 逆序调用 [`Self::rollback`]。
pub trait CustomStep: Send + Sync {
    /// 返回在单次安装事务中唯一的步骤标识符（用于日志与事务回滚匹配）。
    fn id(&self) -> &str;

    /// 返回该步骤挂载的事务生命周期阶段。
    fn phase(&self) -> CustomStepPhase;

    /// 执行自定义步骤逻辑。
    fn execute(&self, ctx: &StepContext<'_>) -> Result<()>;

    /// 事务失败或取消时的逆向回滚逻辑（默认为空操作）。
    fn rollback(&self, ctx: &StepContext<'_>) -> Result<()> {
        let _ = ctx;
        Ok(())
    }
}
