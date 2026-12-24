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

pub use crate::mock::{
    CommandHandler, ElevatedRunHandler, ExecutedCommand, FaultInjection, MockSystemAdapter,
};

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

/// 在 Windows GUI 子系统进程中按需附加到父进程控制台（用于 `--silent` / `--help` / `--version` 输出）。
///
/// 双击启动图形界面时不应调用此函数，避免弹出控制台黑框；非 Windows 平台为空操作。
pub fn attach_parent_console() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: AttachConsole 仅尝试将无控制台进程附加到父进程控制台，失败时安全忽略。
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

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

/// 将命令行参数列表按 Windows CRT（`CommandLineToArgvW`）规则转义并拼接为单个参数字符串。
///
/// 针对包含空白、引号或空字符串的实参，按双倍反斜杠规则转义引号前与闭合引号前的连续反斜杠。
#[must_use]
pub fn format_windows_command_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| escape_windows_command_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// 按 Windows CRT 规则转义单个命令行参数，并剥离非法 NUL 字节。
fn escape_windows_command_arg(arg: &str) -> String {
    let needs_quoting = arg.is_empty()
        || arg
            .chars()
            .any(|ch| ch.is_whitespace() || ch == '"' || ch.is_control());
    if !needs_quoting {
        return arg.to_owned();
    }

    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\0' {
            continue;
        }
        match ch {
            '\\' => {
                backslashes += 1;
            }
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    // 闭合引号前的连续反斜杠必须加倍，防止转义掉闭合引号。
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::format_windows_command_args;

    #[test]
    fn format_windows_command_args_escapes_trailing_and_quote_backslashes() {
        let args = vec![
            "--silent".to_owned(),
            "--dir".to_owned(),
            r"C:\Program Files\My App\".to_owned(),
            r#"say "hi" \"there\"#.to_owned(),
            String::new(),
        ];
        let formatted = format_windows_command_args(&args);
        assert_eq!(
            formatted,
            r#"--silent --dir "C:\Program Files\My App\\" "say \"hi\" \\\"there\\" """#
        );
    }

    #[test]
    fn format_windows_command_args_quotes_control_whitespace_and_strips_nul() {
        let args = vec![
            "line1\nline2".to_owned(),
            "has\0nul".to_owned(),
            "plain-flag".to_owned(),
        ];
        let formatted = format_windows_command_args(&args);
        assert_eq!(formatted, "\"line1\nline2\" \"hasnul\" plain-flag");
    }
}
