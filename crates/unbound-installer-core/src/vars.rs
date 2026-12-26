use std::path::PathBuf;

use crate::error::{InstallerError, Result};
use crate::manifest::InstallerManifest;
use crate::traits::SystemAdapter;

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

const PRE_INSTALL_BRACE_VARS: &[&str] = &["app_id", "app_name", "app_version", "publisher"];

const POST_INSTALL_BRACE_VARS: &[&str] = &[
    "app_id",
    "app_name",
    "app_version",
    "publisher",
    "install_dir",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateScope {
    PreInstall,
    PostInstall,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDefaultDirs {
    pub user: PathBuf,
    pub machine: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarContext {
    pub app_id: String,
    pub app_name: String,
    pub app_version: String,
    pub publisher: String,
    pub install_dir: Option<PathBuf>,
}

impl VarContext {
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

#[must_use]
pub fn expand_template(template: &str, ctx: &VarContext, sys: &dyn SystemAdapter) -> String {
    expand_template_with_lookup(template, ctx, &|name| sys.env_var(name))
}

fn expand_template_with_lookup(
    template: &str,
    ctx: &VarContext,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> String {
    let win_expanded = expand_env_vars(template, env_lookup);
    let env_expanded = expand_unix_env_vars(&win_expanded, env_lookup);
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

#[must_use]
pub fn expand_path(template: &str, ctx: &VarContext, sys: &dyn SystemAdapter) -> PathBuf {
    PathBuf::from(expand_template(template, ctx, sys))
}

pub fn expand_path_checked(
    template: &str,
    ctx: &VarContext,
    sys: &dyn SystemAdapter,
) -> Result<PathBuf> {
    let expanded = expand_template(template, ctx, sys);
    let unexpanded = find_all_unexpanded_placeholders(&expanded);
    if !unexpanded.is_empty() {
        return Err(InstallerError::ManifestValidation(format!(
            "template '{template}' contains unexpanded environment variable(s) or placeholder(s): {}",
            unexpanded.join(", ")
        )));
    }
    if has_unbalanced_braces(&expanded) {
        return Err(InstallerError::ManifestValidation(format!(
            "template '{template}' contains unbalanced braces after expansion: '{expanded}'"
        )));
    }
    Ok(PathBuf::from(expanded))
}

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

#[must_use]
pub fn find_unexpanded_unix_env_vars(input: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut chars = input.char_indices().peekable();

    while let Some((start_idx, ch)) = chars.next() {
        if ch != '$' {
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
                found.push(format!("${{{var_name}}}"));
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
            found.push(format!("${var_name}"));
            let target_end = start_idx + name_len;
            while let Some(&(idx, _)) = chars.peek() {
                if idx > target_end {
                    break;
                }
                chars.next();
            }
        }
    }

    found
}

#[must_use]
pub fn find_unexpanded_brace_vars(input: &str) -> Vec<String> {
    let mut found = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'{' {
            if i > 0 && bytes[i - 1] == b'$' {
                if let Some(rel_end) = input[i + 1..].find('}') {
                    i = i + 2 + rel_end;
                    continue;
                }
                i += 1;
                continue;
            }
            if let Some(rel_end) = input[i + 1..].find('}') {
                let inner = &input[i + 1..i + 1 + rel_end];
                if !inner.is_empty() && !is_windows_guid(inner) {
                    found.push(format!("{{{inner}}}"));
                }
                i = i + 2 + rel_end;
                continue;
            }
        }
        i += 1;
    }

    found
}

#[must_use]
pub fn find_all_unexpanded_placeholders(input: &str) -> Vec<String> {
    let mut found = find_unexpanded_env_vars(input);
    found.extend(find_unexpanded_unix_env_vars(input));
    found.extend(find_unexpanded_brace_vars(input));
    found
}

pub fn validate_template_env_vars(template: &str, field_name: &str) -> Result<()> {
    let placeholders = find_unexpanded_env_vars(template);
    let mut unknown = Vec::new();
    for raw in placeholders {
        let var_name = raw.trim_matches('%');
        if !is_known_env_var(var_name) {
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

pub fn validate_template(template: &str, field_name: &str, scope: TemplateScope) -> Result<()> {
    if has_unbalanced_braces(template) {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{template}' contains unbalanced '{{' or '}}' braces"
        )));
    }

    validate_template_env_vars(template, field_name)?;

    let unix_vars = find_unexpanded_unix_env_vars(template);
    let mut unknown_unix = Vec::new();
    for raw in unix_vars {
        let var_name = raw
            .strip_prefix("${")
            .and_then(|s| s.strip_suffix('}'))
            .or_else(|| raw.strip_prefix('$'))
            .unwrap_or(&raw);
        if !is_known_env_var(var_name) {
            unknown_unix.push(raw);
        }
    }
    if !unknown_unix.is_empty() {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{template}' references unknown environment variable(s): {}",
            unknown_unix.join(", ")
        )));
    }

    let allowed_braces = match scope {
        TemplateScope::PreInstall => PRE_INSTALL_BRACE_VARS,
        TemplateScope::PostInstall => POST_INSTALL_BRACE_VARS,
    };

    for raw in find_unexpanded_brace_vars(template) {
        let inner = raw
            .strip_prefix('{')
            .and_then(|s| s.strip_suffix('}'))
            .unwrap_or(&raw);
        if allowed_braces.contains(&inner) {
            continue;
        }
        let hint = suggest_brace_var_fix(inner, scope).map_or_else(
            || {
                format!(
                    "allowed placeholders here: {}",
                    allowed_braces
                        .iter()
                        .map(|v| format!("{{{v}}}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
            str::to_owned,
        );
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{template}' uses unsupported placeholder '{raw}' ({hint})"
        )));
    }

    Ok(())
}

pub fn preview_default_dirs(manifest: &InstallerManifest) -> Result<ResolvedDefaultDirs> {
    let user = validate_default_dir_template(
        manifest,
        &manifest.install.default_dir_user,
        "install.default_dir_user",
    )?;
    let machine = validate_default_dir_template(
        manifest,
        &manifest.install.default_dir_machine,
        "install.default_dir_machine",
    )?;
    Ok(ResolvedDefaultDirs { user, machine })
}

pub(crate) fn validate_default_dir_template(
    manifest: &InstallerManifest,
    template: &str,
    field_name: &str,
) -> Result<PathBuf> {
    validate_template(template, field_name, TemplateScope::PreInstall)?;

    let ctx = VarContext::from_manifest(manifest, None);
    let expanded = expand_template_with_lookup(template, &ctx, &synthetic_standard_env);
    let trimmed = expanded.trim();
    if trimmed.is_empty() {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{template}' resolves to an empty install directory"
        )));
    }

    let leftover = find_all_unexpanded_placeholders(trimmed);
    if !leftover.is_empty() {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{template}' resolves to '{trimmed}' with unexpanded placeholder(s): {}",
            leftover.join(", ")
        )));
    }

    if has_invalid_install_path_chars(trimmed) {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{template}' resolves to '{trimmed}' which contains invalid path characters"
        )));
    }

    if !is_absolute_install_path(trimmed) {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{template}' resolves to relative path '{trimmed}' (must be an absolute path such as '%LOCALAPPDATA%\\Programs\\{{app_name}}')"
        )));
    }

    Ok(PathBuf::from(trimmed))
}

#[must_use]
pub(crate) fn has_invalid_install_path_chars(raw: &str) -> bool {
    if raw.starts_with(r"\\.\") || raw.starts_with("//./") {
        return true;
    }
    let bytes = raw.as_bytes();
    let has_drive_prefix = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let rest = if has_drive_prefix { &raw[2..] } else { raw };
    rest.chars()
        .any(|ch| ch.is_control() || matches!(ch, '<' | '>' | '"' | '|' | '?' | '*' | ':'))
}

#[must_use]
pub(crate) fn is_absolute_install_path(raw: &str) -> bool {
    if raw.starts_with('/') || raw.starts_with("\\\\") || raw.starts_with("//") {
        return true;
    }
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn synthetic_standard_env(name: &str) -> Option<String> {
    let upper = name.to_ascii_uppercase();
    let value = match upper.as_str() {
        "LOCALAPPDATA" => r"C:\Users\User\AppData\Local",
        "APPDATA" => r"C:\Users\User\AppData\Roaming",
        "PROGRAMFILES" => r"C:\Program Files",
        "PROGRAMFILES(X86)" => r"C:\Program Files (x86)",
        "PROGRAMDATA" => r"C:\ProgramData",
        "USERPROFILE" => r"C:\Users\User",
        "TEMP" | "TMP" => r"C:\Users\User\AppData\Local\Temp",
        "PUBLIC" => r"C:\Users\Public",
        "SYSTEMDRIVE" => "C:",
        "SYSTEMROOT" | "WINDIR" => r"C:\Windows",
        "HOMEDRIVE" => "C:",
        "HOMEPATH" => r"\Users\User",
        "COMMONPROGRAMFILES" => r"C:\Program Files\Common Files",
        "COMMONPROGRAMFILES(X86)" => r"C:\Program Files (x86)\Common Files",
        "HOME" => "/home/user",
        "XDG_CONFIG_HOME" => "/home/user/.config",
        "XDG_DATA_HOME" => "/home/user/.local/share",
        "XDG_CACHE_HOME" => "/home/user/.cache",
        "XDG_STATE_HOME" => "/home/user/.local/state",
        "XDG_RUNTIME_DIR" => "/run/user/1000",
        _ => return None,
    };
    Some(value.to_owned())
}

fn is_known_env_var(var_name: &str) -> bool {
    KNOWN_TEMPLATE_ENV_VARS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(var_name))
}

fn suggest_brace_var_fix(name: &str, scope: TemplateScope) -> Option<&'static str> {
    if name == "install_dir" && scope == TemplateScope::PreInstall {
        return Some(
            "'{install_dir}' is not available before the install directory is chosen; use '%LOCALAPPDATA%' or '%PROGRAMFILES%' instead",
        );
    }
    let normalized: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match normalized.as_str() {
        "localappdata" => Some("use '%LOCALAPPDATA%' instead"),
        "appdata" | "roamingappdata" => Some("use '%APPDATA%' instead"),
        "programfiles" => Some("use '%PROGRAMFILES%' instead"),
        "programfilesx86" | "programfiles86" => Some("use '%PROGRAMFILES(X86)%' instead"),
        "programdata" => Some("use '%PROGRAMDATA%' instead"),
        "userprofile" => Some("use '%USERPROFILE%' instead"),
        "home" | "homedir" => Some("use '%USERPROFILE%' (Windows) or '$HOME' (Unix) instead"),
        "temp" | "tmp" | "tempdir" => Some("use '%TEMP%' instead"),
        "version" => Some("use '{app_version}' instead"),
        "name" => Some("use '{app_name}' instead"),
        "id" => Some("use '{app_id}' instead"),
        _ => None,
    }
}

fn is_windows_guid(inner: &str) -> bool {
    let bytes = inner.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn has_unbalanced_braces(input: &str) -> bool {
    let mut depth: i32 = 0;
    for ch in input.chars() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return true;
                }
            }
            _ => {}
        }
    }
    depth != 0
}

fn is_valid_win_env_name(var_name: &str) -> bool {
    !var_name.is_empty()
        && var_name.chars().any(|c| c.is_ascii_alphabetic())
        && var_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '(' || c == ')')
}

fn expand_env_vars(input: &str, env_lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();

    while let Some((start_idx, ch)) = chars.next() {
        if ch != '%' {
            result.push(ch);
            continue;
        }

        let rest = &input[start_idx + 1..];
        if let Some(rel_end) = rest.find('%') {
            let var_name = &rest[..rel_end];
            if is_valid_win_env_name(var_name) {
                if let Some(value) = env_lookup(var_name) {
                    result.push_str(&value);
                } else {
                    result.push('%');
                    result.push_str(var_name);
                    result.push('%');
                }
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

fn expand_unix_env_vars(input: &str, env_lookup: &dyn Fn(&str) -> Option<String>) -> String {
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
                if let Some(value) = env_lookup(var_name) {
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
            if let Some(value) = env_lookup(var_name) {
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
