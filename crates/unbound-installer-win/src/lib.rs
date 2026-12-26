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

#[cfg(windows)]
pub type DefaultSystemAdapter = WindowsSystemAdapter;

#[cfg(not(windows))]
pub type DefaultSystemAdapter = NativeSystemAdapter;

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

#[must_use]
pub fn format_windows_command_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| escape_windows_command_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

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
