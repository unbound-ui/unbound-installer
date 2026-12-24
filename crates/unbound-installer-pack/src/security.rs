//! 归档路径安全防护、条目类型限制与解压炸弹配额控制。

use std::path::{Component, Path, PathBuf};

use tar::EntryType;
use unbound_installer_core::{InstallerError, Result};

/// 默认解压总大小上限（4 GiB），用于防止解压炸弹攻击。
pub const DEFAULT_MAX_EXTRACT_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// 默认归档条目数上限（100,000），用于防范海量空文件/空目录导致的 inode 耗尽与解压炸弹攻击。
pub const DEFAULT_MAX_EXTRACT_ENTRIES: u64 = 100_000;

/// 判断文件元数据是否代表符号链接或 Windows Reparse Point / Junction。
pub(crate) fn metadata_is_symlink_or_reparse_point(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// 校验归档条目路径并规范化为安全的相对路径。
///
/// 拒绝包含 `..`、绝对路径、Windows 盘符前缀、UNC 路径、空字节以及 Windows 保留设备名的条目。
pub fn sanitize_archive_path(raw: &Path) -> Result<PathBuf> {
    let raw_str = raw.to_str().ok_or_else(|| {
        InstallerError::PayloadError("archive entry path is not valid UTF-8".to_owned())
    })?;

    if raw_str.is_empty() {
        return Err(InstallerError::PayloadError(
            "archive entry path must not be empty".to_owned(),
        ));
    }
    if raw_str.contains('\0') {
        return Err(InstallerError::PayloadError(
            "archive entry path contains null byte".to_owned(),
        ));
    }

    // 拒绝任何以 `/` 或 `\` 开头的绝对路径或 UNC 路径。
    if raw_str.starts_with('/') || raw_str.starts_with('\\') {
        return Err(InstallerError::PayloadError(format!(
            "archive entry path '{raw_str}' must not be absolute or UNC"
        )));
    }

    // 结合平台原生组件检查，防止特殊前缀逃逸。
    for comp in raw.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                return Err(InstallerError::PayloadError(format!(
                    "archive entry path '{raw_str}' must not be absolute or contain drive prefix"
                )));
            }
            Component::ParentDir => {
                return Err(InstallerError::PayloadError(format!(
                    "archive entry path '{raw_str}' contains parent traversal '..'"
                )));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }

    // 同时按 `/` 与 `\` 拆分，确保在 Linux 上也能拦截 Windows 风格反斜杠遍历与盘符路径。
    let mut clean = PathBuf::new();
    for segment in raw_str.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(InstallerError::PayloadError(format!(
                "archive entry path '{raw_str}' contains parent traversal '..'"
            )));
        }
        if segment.bytes().all(|b| b == b'.') {
            return Err(InstallerError::PayloadError(format!(
                "archive entry path '{raw_str}' contains forbidden all-dots segment '{segment}'"
            )));
        }
        if segment.ends_with('.') || segment.ends_with(' ') {
            return Err(InstallerError::PayloadError(format!(
                "archive entry path '{raw_str}' contains segment '{segment}' with trailing dot or space"
            )));
        }
        if has_windows_forbidden_chars(segment) {
            return Err(InstallerError::PayloadError(format!(
                "archive entry path '{raw_str}' contains forbidden Windows characters in '{segment}'"
            )));
        }
        if has_windows_drive_or_colon(segment) {
            return Err(InstallerError::PayloadError(format!(
                "archive entry path '{raw_str}' contains forbidden Windows drive prefix or colon"
            )));
        }
        if is_windows_reserved_device_name(segment) {
            return Err(InstallerError::PayloadError(format!(
                "archive entry path '{raw_str}' contains Windows reserved device name '{segment}'"
            )));
        }
        clean.push(segment);
    }

    if clean.as_os_str().is_empty() {
        return Err(InstallerError::PayloadError(format!(
            "archive entry path '{raw_str}' resolves to an empty path"
        )));
    }

    Ok(clean)
}

/// 规范化组件 `payload_prefix`；空字符串或 `.` 表示匹配归档根目录下的全部文件。
pub fn normalize_prefix(prefix: &str) -> Result<PathBuf> {
    let trimmed = prefix.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == "./" || trimmed == ".\\" {
        return Ok(PathBuf::new());
    }
    sanitize_archive_path(Path::new(trimmed))
}

/// 根据组件前缀剥离条目相对路径；不匹配前缀或指向前缀目录本身时返回 `None`。
#[must_use]
pub fn strip_component_prefix(entry_path: &Path, normalized_prefix: &Path) -> Option<PathBuf> {
    if normalized_prefix.as_os_str().is_empty() {
        return Some(entry_path.to_path_buf());
    }
    let stripped = entry_path.strip_prefix(normalized_prefix).ok()?;
    if stripped.as_os_str().is_empty() {
        None
    } else {
        Some(stripped.to_path_buf())
    }
}

/// 校验 Tar 条目类型，严格拒绝符号链接、硬链接及设备节点。
pub fn ensure_entry_type_allowed(entry_type: EntryType, path: &Path) -> Result<()> {
    match entry_type {
        EntryType::Regular | EntryType::Directory => Ok(()),
        EntryType::Symlink | EntryType::Link => Err(InstallerError::PayloadError(format!(
            "archive entry '{}' uses forbidden symlink or hardlink entry type",
            path.display()
        ))),
        other => Err(InstallerError::PayloadError(format!(
            "archive entry '{}' uses unsupported entry type {other:?}",
            path.display()
        ))),
    }
}

/// 流式解压字节与条目配额跟踪器，用于防范解压炸弹与 inode 耗尽攻击。
#[derive(Debug, Clone, Copy)]
pub struct ExtractionQuota {
    extracted_bytes: u64,
    max_bytes: u64,
    extracted_entries: u64,
    max_entries: u64,
}

impl ExtractionQuota {
    /// 使用指定上限创建配额跟踪器。
    #[must_use]
    pub fn new(max_bytes: u64) -> Self {
        Self {
            extracted_bytes: 0,
            max_bytes,
            extracted_entries: 0,
            max_entries: DEFAULT_MAX_EXTRACT_ENTRIES,
        }
    }

    /// 配置允许解压的最大归档条目数上限（默认 `DEFAULT_MAX_EXTRACT_ENTRIES`）。
    #[must_use]
    pub fn with_max_entries(mut self, max_entries: u64) -> Self {
        self.max_entries = max_entries;
        self
    }

    /// 累加已处理归档条目数；若超出条目上限则返回 `PayloadError`。
    pub fn consume_entry(&mut self) -> Result<()> {
        let next = self.extracted_entries.checked_add(1).ok_or_else(|| {
            InstallerError::PayloadError("extraction entry count overflowed u64 limit".to_owned())
        })?;
        if next > self.max_entries {
            return Err(InstallerError::PayloadError(format!(
                "extraction entry count limit exceeded: attempted {next} entries, limit {} entries",
                self.max_entries
            )));
        }
        self.extracted_entries = next;
        Ok(())
    }

    /// 累加已解压字节数；若超出配额上限则返回 `PayloadError`。
    pub fn consume(&mut self, bytes: u64) -> Result<()> {
        let next = self.extracted_bytes.checked_add(bytes).ok_or_else(|| {
            InstallerError::PayloadError("extraction size overflowed u64 limit".to_owned())
        })?;
        if next > self.max_bytes {
            return Err(InstallerError::PayloadError(format!(
                "extraction size limit exceeded: attempted {next} bytes, limit {} bytes",
                self.max_bytes
            )));
        }
        self.extracted_bytes = next;
        Ok(())
    }

    /// 返回当前已累计解压的字节数。
    #[must_use]
    pub fn extracted_bytes(&self) -> u64 {
        self.extracted_bytes
    }

    /// 返回当前已累计处理的归档条目数。
    #[must_use]
    pub fn extracted_entries(&self) -> u64 {
        self.extracted_entries
    }
}

/// 检查路径段是否包含 Windows 非法字符（`< > " | ? *` 或 ASCII 控制字符 `0x00..=0x1F`）。
fn has_windows_forbidden_chars(segment: &str) -> bool {
    segment
        .chars()
        .any(|ch| matches!(ch, '<' | '>' | '"' | '|' | '?' | '*') || ch.is_ascii_control())
}

/// 检查路径段是否包含 Windows 盘符前缀（如 `C:`）或冒号字符（如 NTFS ADS）。
fn has_windows_drive_or_colon(segment: &str) -> bool {
    segment.contains(':')
}

/// 检查路径段是否命中 Windows 保留设备名（忽略大小写、扩展名及尾部空格/点）。
fn is_windows_reserved_device_name(segment: &str) -> bool {
    let trimmed = segment.trim_end_matches([' ', '.']);
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}
