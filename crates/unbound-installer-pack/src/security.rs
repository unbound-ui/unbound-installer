use std::path::{Component, Path, PathBuf};

use tar::EntryType;
use unbound_installer_core::{InstallerError, Result};

pub const DEFAULT_MAX_EXTRACT_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub const DEFAULT_MAX_EXTRACT_ENTRIES: u64 = 100_000;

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

    if raw_str.starts_with('/') || raw_str.starts_with('\\') {
        return Err(InstallerError::PayloadError(format!(
            "archive entry path '{raw_str}' must not be absolute or UNC"
        )));
    }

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

pub fn normalize_prefix(prefix: &str) -> Result<PathBuf> {
    let trimmed = prefix.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == "./" || trimmed == ".\\" {
        return Ok(PathBuf::new());
    }
    sanitize_archive_path(Path::new(trimmed))
}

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

#[derive(Debug, Clone, Copy)]
pub struct ExtractionQuota {
    extracted_bytes: u64,
    max_bytes: u64,
    extracted_entries: u64,
    max_entries: u64,
}

impl ExtractionQuota {
    #[must_use]
    pub fn new(max_bytes: u64) -> Self {
        Self {
            extracted_bytes: 0,
            max_bytes,
            extracted_entries: 0,
            max_entries: DEFAULT_MAX_EXTRACT_ENTRIES,
        }
    }

    #[must_use]
    pub fn with_max_entries(mut self, max_entries: u64) -> Self {
        self.max_entries = max_entries;
        self
    }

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

    #[must_use]
    pub fn extracted_bytes(&self) -> u64 {
        self.extracted_bytes
    }

    #[must_use]
    pub fn extracted_entries(&self) -> u64 {
        self.extracted_entries
    }
}

fn has_windows_forbidden_chars(segment: &str) -> bool {
    segment
        .chars()
        .any(|ch| matches!(ch, '<' | '>' | '"' | '|' | '?' | '*') || ch.is_ascii_control())
}

fn has_windows_drive_or_colon(segment: &str) -> bool {
    segment.contains(':')
}

fn is_windows_reserved_device_name(segment: &str) -> bool {
    let trimmed = segment.trim_end_matches([' ', '.']);
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    RESERVED.iter().any(|name| stem.eq_ignore_ascii_case(name))
}
