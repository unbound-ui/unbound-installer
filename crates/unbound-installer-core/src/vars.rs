//! 内置路径与模板变量展开工具，全部环境变量均通过 SystemAdapter 获取以保证可测性。

use std::path::PathBuf;

use crate::error::{InstallerError, Result};
use crate::manifest::InstallerManifest;
use crate::traits::SystemAdapter;

/// 清单静态校验阶段认可的标准环境变量名称白名单（大小写不敏感）。
const KNOWN_TEMPLATE_ENV_VARS: &[&str] = &[
    "LOCALAPPDATA",
    "APPDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMDATA",
    "USERPROFILE",
    "TEMP",
    "TMP",
    "PUBLIC",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "WINDIR",
    "HOMEDRIVE",
    "HOMEPATH",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
];

/// 模板变量展开上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarContext {
    /// 应用唯一标识符（`{app_id}`）。
    pub app_id: String,
    /// 应用展示名称（`{app_name}`）。
    pub app_name: String,
    /// 应用版本号（`{app_version}`）。
    pub app_version: String,
    /// 应用发布者名称（`{publisher}`）。
    pub publisher: String,
    /// 可选的安装根目录（`{install_dir}`）。
    pub install_dir: Option<PathBuf>,
}

impl VarContext {
    /// 从清单元数据构建变量上下文。
    #[must_use]
    pub fn from_manifest(manifest: &InstallerManifest, install_dir: Option<PathBuf>) -> Self {
        Self {
            app_id: manifest.app.id.clone(),
            app_name: manifest.app.name.clone(),
            app_version: manifest.app.version.clone(),
            publisher: manifest.app.publisher.clone(),
            install_dir,
        }
    }
}

/// 展开字符串中的 `%ENV_VAR%` / `$ENV_VAR` / `${ENV_VAR}` 环境变量与 `{app_id}` / `{publisher}` 等内置占位符。
#[must_use]
pub fn expand_template(template: &str, ctx: &VarContext, sys: &dyn SystemAdapter) -> String {
    let win_expanded = expand_env_vars(template, sys);
    let env_expanded = expand_unix_env_vars(&win_expanded, sys);
    let mut output = env_expanded
        .replace("{app_id}", &ctx.app_id)
        .replace("{app_name}", &ctx.app_name)
        .replace("{app_version}", &ctx.app_version)
        .replace("{publisher}", &ctx.publisher);

    if let Some(dir) = &ctx.install_dir {
        output = output.replace("{install_dir}", &dir.to_string_lossy());
    }

    output
}

/// 展开路径模板并转换为 `PathBuf`。
#[must_use]
pub fn expand_path(template: &str, ctx: &VarContext, sys: &dyn SystemAdapter) -> PathBuf {
    PathBuf::from(expand_template(template, ctx, sys))
}

/// 展开路径模板并校验结果中不再残余未展开的 `%VAR%` 环境变量占位符。
pub fn expand_path_checked(
    template: &str,
    ctx: &VarContext,
    sys: &dyn SystemAdapter,
) -> Result<PathBuf> {
    let expanded = expand_template(template, ctx, sys);
    let unexpanded = find_unexpanded_env_vars(&expanded);
    if !unexpanded.is_empty() {
        return Err(InstallerError::ManifestValidation(format!(
            "template '{template}' contains unexpanded environment variable(s): {}",
            unexpanded.join(", ")
        )));
    }
    Ok(PathBuf::from(expanded))
}

/// 扫描字符串中仍未展开的 `%VAR_NAME%` 环境变量占位符列表（忽略不配对的 `%` 字面量如 `100%`）。
#[must_use]
pub fn find_unexpanded_env_vars(input: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut chars = input.char_indices().peekable();

    while let Some((start_idx, ch)) = chars.next() {
        if ch != '%' {
            continue;
        }
        let rest = &input[start_idx + 1..];
        if let Some(rel_end) = rest.find('%') {
            let var_name = &rest[..rel_end];
            if is_valid_win_env_name(var_name) {
                found.push(format!("%{var_name}%"));
                let target_end = start_idx + 1 + rel_end;
                while let Some(&(idx, _)) = chars.peek() {
                    chars.next();
                    if idx == target_end {
                        break;
                    }
                }
            }
        }
    }

    found
}

/// 在清单静态校验阶段检查模板中的 `%VAR%` 是否均属于已知标准环境变量，拦截拼写错误或未知占位符。
pub fn validate_template_env_vars(template: &str, field_name: &str) -> Result<()> {
    let placeholders = find_unexpanded_env_vars(template);
    let mut unknown = Vec::new();
    for raw in placeholders {
        let var_name = raw.trim_matches('%');
        let is_known = KNOWN_TEMPLATE_ENV_VARS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(var_name));
        if !is_known {
            unknown.push(raw);
        }
    }
    if !unknown.is_empty() {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{template}' references unknown environment variable(s): {}",
            unknown.join(", ")
        )));
    }
    Ok(())
}

/// 判断字符串是否符合 Windows 环境变量名格式（至少包含一个字母且仅含合法字符）。
fn is_valid_win_env_name(var_name: &str) -> bool {
    !var_name.is_empty()
        && var_name.chars().any(|c| c.is_ascii_alphabetic())
        && var_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '(' || c == ')')
}

/// 解析并替换 Windows 风格的 `%VAR_NAME%` 环境变量占位符。
fn expand_env_vars(input: &str, sys: &dyn SystemAdapter) -> String {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();

    while let Some((start_idx, ch)) = chars.next() {
        if ch != '%' {
            result.push(ch);
            continue;
        }

        // 查找配对的结束百分号。
        let rest = &input[start_idx + 1..];
        if let Some(rel_end) = rest.find('%') {
            let var_name = &rest[..rel_end];
            if is_valid_win_env_name(var_name) {
                if let Some(value) = sys.env_var(var_name) {
                    result.push_str(&value);
                } else {
                    result.push('%');
                    result.push_str(var_name);
                    result.push('%');
                }
                // 跳过已消费的变量名与闭合百分号。
                let target_end = start_idx + 1 + rel_end;
                while let Some(&(idx, _)) = chars.peek() {
                    chars.next();
                    if idx == target_end {
                        break;
                    }
                }
                continue;
            }
        }

        result.push('%');
    }

    result
}

/// 解析并替换 Unix 风格的 `$VAR_NAME` 与 `${VAR_NAME}` 环境变量占位符。
fn expand_unix_env_vars(input: &str, sys: &dyn SystemAdapter) -> String {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();

    while let Some((start_idx, ch)) = chars.next() {
        if ch != '$' {
            result.push(ch);
            continue;
        }

        let rest = &input[start_idx + 1..];
        if let Some(after_brace) = rest.strip_prefix('{')
            && let Some(rel_end) = after_brace.find('}')
        {
            let var_name = &after_brace[..rel_end];
            if !var_name.is_empty()
                && var_name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                if let Some(value) = sys.env_var(var_name) {
                    result.push_str(&value);
                } else {
                    result.push_str("${");
                    result.push_str(var_name);
                    result.push('}');
                }
                let target_end = start_idx + 2 + rel_end;
                while let Some(&(idx, _)) = chars.peek() {
                    chars.next();
                    if idx == target_end {
                        break;
                    }
                }
                continue;
            }
        }

        let name_len = rest
            .char_indices()
            .take_while(|(i, c)| {
                if *i == 0 {
                    c.is_ascii_alphabetic() || *c == '_'
                } else {
                    c.is_ascii_alphanumeric() || *c == '_'
                }
            })
            .last()
            .map_or(0, |(i, c)| i + c.len_utf8());

        if name_len > 0 {
            let var_name = &rest[..name_len];
            if let Some(value) = sys.env_var(var_name) {
                result.push_str(&value);
            } else {
                result.push('$');
                result.push_str(var_name);
            }
            let target_end = start_idx + name_len;
            while let Some(&(idx, _)) = chars.peek() {
                if idx > target_end {
                    break;
                }
                chars.next();
            }
            continue;
        }

        result.push('$');
    }

    result
}
