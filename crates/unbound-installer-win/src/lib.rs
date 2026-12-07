//! `unbound-installer-win`：内存模拟适配器与 Windows 原生系统集成层。
//!
//! - 全平台提供可编程故障注入的内存态适配器 [`MockSystemAdapter`]，用于跨平台事务引擎与 LIFO 回滚测试。
//! - Windows 平台提供基于 Win32/COM 的 [`WindowsSystemAdapter`]。
//! - 非 Windows 平台提供基于本地真实文件系统与 JSON 状态文件的 [`NativeSystemAdapter`]，
//!   使跨平台端到端静默 CLI 测试无需 Windows 即可完整跑通。
//! - 可通过 [`default_system_adapter`] 统一获取当前平台的默认 [`SystemAdapter`] 实现。

pub mod mock;

#[cfg(not(windows))]
pub mod native_unix;

#[cfg(windows)]
pub mod windows_impl;

use unbound_installer_core::SystemAdapter;

pub use crate::mock::{CommandHandler, ExecutedCommand, FaultInjection, MockSystemAdapter};

#[cfg(not(windows))]
pub use crate::native_unix::NativeSystemAdapter;

#[cfg(windows)]
pub use crate::windows_impl::WindowsSystemAdapter;

/// 当前编译目标的默认平台原生系统适配器类型别名。
#[cfg(windows)]
pub type DefaultSystemAdapter = WindowsSystemAdapter;

/// 当前编译目标的默认平台原生系统适配器类型别名。
#[cfg(not(windows))]
pub type DefaultSystemAdapter = NativeSystemAdapter;

/// 构造当前编译目标对应的默认 [`SystemAdapter`] 实例。
#[must_use]
pub fn default_system_adapter() -> Box<dyn SystemAdapter> {
    #[cfg(windows)]
    {
        Box::new(WindowsSystemAdapter::new())
    }
    #[cfg(not(windows))]
    {
        Box::new(NativeSystemAdapter::new())
    }
}
