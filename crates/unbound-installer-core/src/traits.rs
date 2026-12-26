use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::budget::SizeScanReport;
use crate::error::{InstallerError, Result};
use crate::manifest::{
    InstallScope, InstallerManifest, RegistryHive, RegistryValue, ShortcutLocation,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArpEntry {
    pub app_id: String,
    pub display_name: String,
    pub display_version: String,
    pub publisher: String,
    pub install_location: PathBuf,
    pub uninstall_string: String,
    pub quiet_uninstall_string: Option<String>,
    pub display_icon: Option<PathBuf>,
    pub url_info_about: Option<String>,
    pub help_link: Option<String>,
    pub estimated_size_kb: u64,
    pub scope: InstallScope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutRequest {
    pub app_id: String,
    pub name: String,
    pub target: PathBuf,
    pub arguments: Option<String>,
    pub working_dir: PathBuf,
    pub description: Option<String>,
    pub icon: Option<PathBuf>,
    pub icon_index: i32,
    pub app_user_model_id: Option<String>,
    pub categories: Vec<String>,
    pub startup_wm_class: Option<String>,
    pub terminal: bool,
    pub location: ShortcutLocation,
    pub scope: InstallScope,
    pub program_folder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAssociationRequest {
    pub extension: String,
    pub prog_id: String,
    pub description: Option<String>,
    pub command: String,
    pub icon: Option<PathBuf>,
    pub scope: InstallScope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProbeStatus {
    Present,
    Missing,
    Drifted,
}

pub trait SystemAdapter: Send + Sync {
    fn env_var(&self, name: &str) -> Option<String>;

    fn available_disk_space(&self, path: &Path) -> Result<u64>;

    fn is_elevated(&self) -> bool;

    fn relaunch_elevated(&self, args: &[String]) -> Result<()>;

    fn supports_interactive_elevation(&self) -> bool {
        false
    }

    fn run_elevated_and_wait(&self, _args: &[String]) -> Result<u32> {
        Err(InstallerError::System {
            operation: "run_elevated_and_wait".to_owned(),
            detail: "interactive elevation is not supported on this platform".to_owned(),
        })
    }

    fn is_symlink_or_reparse_point(&self, path: &Path) -> Result<bool> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(metadata_is_symlink_or_reparse_point(&meta)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    fn create_dir_all(&self, path: &Path) -> Result<()>;

    fn remove_dir(&self, path: &Path) -> Result<()>;

    fn remove_dir_all(&self, path: &Path) -> Result<()>;

    fn path_exists(&self, path: &Path) -> bool;

    fn is_dir(&self, path: &Path) -> bool;

    fn is_path_writable(&self, path: &Path) -> Result<bool> {
        let mut probe = Some(path);
        while let Some(current) = probe {
            if self.path_exists(current) {
                if !self.is_dir(current) {
                    return Ok(false);
                }
                let probe_file =
                    current.join(format!(".unbound-write-probe-{}", std::process::id()));
                return match self.write_file(&probe_file, b"") {
                    Ok(()) => {
                        let _ = self.remove_file(&probe_file);
                        Ok(true)
                    }
                    Err(InstallerError::Io(ref err))
                        if err.kind() == std::io::ErrorKind::PermissionDenied =>
                    {
                        Ok(false)
                    }
                    Err(_) => Ok(false),
                };
            }
            probe = current.parent();
        }
        Ok(false)
    }

    fn read_file(&self, path: &Path) -> Result<Vec<u8>>;

    fn write_file(&self, path: &Path, content: &[u8]) -> Result<()>;

    fn copy_file(&self, from: &Path, to: &Path) -> Result<()>;

    fn copy_file_prefix(&self, from: &Path, to: &Path, max_bytes: u64) -> Result<()> {
        let bytes = self.read_file(from)?;
        let limit = usize::try_from(max_bytes)
            .unwrap_or(bytes.len())
            .min(bytes.len());
        self.write_file(to, &bytes[..limit])
    }

    fn rename_file(&self, from: &Path, to: &Path) -> Result<()> {
        self.copy_file(from, to)?;
        self.remove_file(from)
    }

    fn remove_file(&self, path: &Path) -> Result<()>;

    fn current_executable(&self) -> Result<PathBuf>;

    fn list_dir_entries(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let entries = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut out = Vec::new();
        for entry_res in entries {
            let entry = entry_res?;
            out.push(entry.path());
        }
        Ok(out)
    }

    fn read_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<Option<RegistryValue>>;

    fn write_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
        value: &RegistryValue,
    ) -> Result<()>;

    fn delete_registry_value(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<()>;

    fn delete_registry_key(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<()>;

    fn registry_key_exists(
        &self,
        _hive: RegistryHive,
        _scope: InstallScope,
        _subkey: &str,
    ) -> Result<bool> {
        Ok(false)
    }

    fn delete_registry_key_if_empty(
        &self,
        _hive: RegistryHive,
        _scope: InstallScope,
        _subkey: &str,
    ) -> Result<bool> {
        Ok(false)
    }

    fn register_arp(&self, entry: &ArpEntry) -> Result<()>;

    fn unregister_arp(&self, app_id: &str, scope: InstallScope) -> Result<()>;

    fn create_shortcut(&self, req: &ShortcutRequest) -> Result<PathBuf>;

    fn create_shortcuts(&self, req: &ShortcutRequest) -> Result<Vec<PathBuf>> {
        Ok(vec![self.create_shortcut(req)?])
    }

    fn remove_shortcut(&self, path: &Path) -> Result<()>;

    fn probe_shortcut(&self, _req: &ShortcutRequest) -> Result<ProbeStatus> {
        Ok(ProbeStatus::Missing)
    }

    fn expected_shortcut_paths(&self, _req: &ShortcutRequest) -> Vec<PathBuf> {
        Vec::new()
    }

    fn start_menu_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        match scope {
            InstallScope::PerUser => {
                if let Some(appdata) = self.env_var("APPDATA")
                    && !appdata.trim().is_empty()
                {
                    roots.push(
                        PathBuf::from(appdata)
                            .join("Microsoft")
                            .join("Windows")
                            .join("Start Menu")
                            .join("Programs"),
                    );
                }
                if let Some(xdg_data) = self.env_var("XDG_DATA_HOME")
                    && !xdg_data.trim().is_empty()
                {
                    roots.push(PathBuf::from(xdg_data).join("applications"));
                } else if let Some(home) = self.env_var("HOME")
                    && !home.trim().is_empty()
                {
                    roots.push(
                        PathBuf::from(home)
                            .join(".local")
                            .join("share")
                            .join("applications"),
                    );
                }
            }
            InstallScope::PerMachine => {
                if let Some(program_data) = self.env_var("PROGRAMDATA")
                    && !program_data.trim().is_empty()
                {
                    roots.push(
                        PathBuf::from(program_data)
                            .join("Microsoft")
                            .join("Windows")
                            .join("Start Menu")
                            .join("Programs"),
                    );
                }
                roots.push(PathBuf::from("/usr/share/applications"));
            }
        }
        roots
    }

    fn desktop_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        match scope {
            InstallScope::PerUser => {
                if let Some(profile) = self.env_var("USERPROFILE")
                    && !profile.trim().is_empty()
                {
                    roots.push(PathBuf::from(profile).join("Desktop"));
                }
                if let Some(home) = self.env_var("HOME")
                    && !home.trim().is_empty()
                {
                    roots.push(PathBuf::from(home).join("Desktop"));
                }
            }
            InstallScope::PerMachine => {
                if let Some(public_dir) = self.env_var("PUBLIC")
                    && !public_dir.trim().is_empty()
                {
                    roots.push(PathBuf::from(public_dir).join("Desktop"));
                }
                roots.push(PathBuf::from("/etc/skel/Desktop"));
            }
        }
        roots
    }

    fn refresh_shortcut_cache(&self, _scope: InstallScope) -> Result<()> {
        Ok(())
    }

    fn check_cross_account_elevation_warning(&self, _scope: InstallScope) -> Option<String> {
        None
    }

    fn add_to_path(&self, dir: &Path, scope: InstallScope) -> Result<bool>;

    fn remove_from_path(&self, dir: &Path, scope: InstallScope) -> Result<bool>;

    fn is_in_path(&self, _dir: &Path, _scope: InstallScope) -> Result<bool> {
        Ok(false)
    }

    fn broadcast_environment_change(&self) -> Result<()>;

    fn register_file_association(&self, req: &FileAssociationRequest) -> Result<()>;

    fn unregister_file_association(
        &self,
        extension: &str,
        prog_id: &str,
        scope: InstallScope,
    ) -> Result<()>;

    fn probe_file_association(&self, _req: &FileAssociationRequest) -> Result<ProbeStatus> {
        Ok(ProbeStatus::Missing)
    }

    fn find_running_processes(&self, names: &[String]) -> Result<Vec<String>>;

    fn terminate_processes(&self, names: &[String]) -> Result<Vec<String>> {
        let _ = names;
        Ok(Vec::new())
    }

    fn schedule_self_delete(&self, exe_path: &Path, install_dir: &Path) -> Result<()> {
        let _ = (exe_path, install_dir);
        Ok(())
    }

    fn schedule_delete_on_reboot(&self, path: &Path) -> Result<bool> {
        let _ = path;
        Ok(false)
    }

    fn wait_for_process_exit(&self, pid: u32, timeout_ms: u32) -> Result<()> {
        let _ = (pid, timeout_ms);
        Ok(())
    }

    fn spawn_detached(&self, program: &Path, args: &[String], working_dir: &Path) -> Result<()> {
        let _ = (program, args, working_dir);
        Ok(())
    }

    fn launch_application(&self, exe_path: &Path, working_dir: &Path) -> Result<()> {
        let _ = (exe_path, working_dir);
        Ok(())
    }

    fn schedule_orphan_self_cleanup(&self, exe_path: &Path) -> Result<()> {
        let _ = exe_path;
        Ok(())
    }

    fn run_command(
        &self,
        program: &str,
        args: &[String],
        working_dir: Option<&Path>,
    ) -> Result<CommandOutput>;

    fn scan_size_report(&self, path: &Path, exclude: &[PathBuf]) -> SizeScanReport {
        scan_fs_size_report(path, exclude)
    }

    fn dir_size_bytes(&self, path: &Path) -> Result<u64> {
        Ok(self.scan_size_report(path, &[]).bytes)
    }

    fn dir_size_bytes_excluding(&self, path: &Path, exclude: &[PathBuf]) -> Result<u64> {
        Ok(self.scan_size_report(path, exclude).bytes)
    }

    fn find_installed_location(
        &self,
        app_id: &str,
        scope: InstallScope,
    ) -> Result<Option<PathBuf>> {
        let subkey = format!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{app_id}");
        match self.read_registry(RegistryHive::AutoScope, scope, &subkey, "InstallLocation")? {
            Some(RegistryValue::String(val) | RegistryValue::ExpandString(val)) => {
                let trimmed = val.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(PathBuf::from(trimmed)))
                }
            }
            _ => Ok(None),
        }
    }

    fn find_installed_version(&self, app_id: &str, scope: InstallScope) -> Result<Option<String>> {
        let subkey = format!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{app_id}");
        match self.read_registry(RegistryHive::AutoScope, scope, &subkey, "DisplayVersion")? {
            Some(RegistryValue::String(val) | RegistryValue::ExpandString(val)) => {
                let trimmed = val.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(trimmed.to_owned()))
                }
            }
            _ => Ok(None),
        }
    }

    fn read_executable_version(&self, _exe_path: &Path) -> Result<Option<String>> {
        Ok(None)
    }

    fn probe_executable_cli_version(
        &self,
        _exe_path: &Path,
        _args: &[String],
        _timeout_ms: u64,
    ) -> Result<Option<String>> {
        Ok(None)
    }
}

pub(crate) fn normalize_lexical_path_str(raw: &str, lowercase: bool) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let replaced = trimmed.replace('\\', "/");
    let text = if lowercase {
        replaced.to_ascii_lowercase()
    } else {
        replaced
    };

    enum RootKind {
        None,
        Posix,
        DriveRooted(String),
        DriveRelative(String),
        Unc(String),
    }

    let (root, rest) = if let Some(after_unc) = text.strip_prefix("//") {
        if after_unc.starts_with('/') {
            (RootKind::Posix, after_unc)
        } else {
            let mut parts = after_unc.split('/').filter(|seg| !seg.is_empty());
            match (parts.next(), parts.next()) {
                (Some(server), Some(share)) => {
                    let prefix = format!("//{server}/{share}");
                    let server_pos = after_unc.find(server).unwrap_or(0);
                    let after_server = &after_unc[server_pos + server.len()..];
                    let trimmed_after_server = after_server.trim_start_matches('/');
                    let tail = trimmed_after_server.strip_prefix(share).unwrap_or("");
                    (RootKind::Unc(prefix), tail)
                }
                (Some(server), None) => (RootKind::Unc(format!("//{server}")), ""),
                _ => (RootKind::Posix, ""),
            }
        }
    } else if text.starts_with('/') {
        (RootKind::Posix, text.as_str())
    } else {
        let bytes = text.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = text[..2].to_owned();
            let after_drive = &text[2..];
            if after_drive.starts_with('/') {
                (RootKind::DriveRooted(drive), after_drive)
            } else {
                (RootKind::DriveRelative(drive), after_drive)
            }
        } else {
            (RootKind::None, text.as_str())
        }
    };

    let is_rooted = matches!(
        root,
        RootKind::Posix | RootKind::DriveRooted(_) | RootKind::Unc(_)
    );

    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if let Some(last) = stack.last()
                && *last != ".."
            {
                stack.pop();
            } else if !is_rooted {
                stack.push("..");
            }
        } else {
            stack.push(seg);
        }
    }

    match root {
        RootKind::Posix => {
            if stack.is_empty() {
                "/".to_owned()
            } else {
                format!("/{}", stack.join("/"))
            }
        }
        RootKind::DriveRooted(drive) => {
            if stack.is_empty() {
                drive
            } else {
                format!("{drive}/{}", stack.join("/"))
            }
        }
        RootKind::DriveRelative(drive) => {
            if stack.is_empty() {
                drive
            } else {
                format!("{drive}{}", stack.join("/"))
            }
        }
        RootKind::Unc(prefix) => {
            if stack.is_empty() {
                prefix
            } else {
                format!("{prefix}/{}", stack.join("/"))
            }
        }
        RootKind::None => stack.join("/"),
    }
}

pub(crate) fn normalize_lexical_path(path: &Path, lowercase: bool) -> String {
    normalize_lexical_path_str(&path.to_string_lossy(), lowercase)
}

#[must_use]
pub fn path_is_within(candidate: &Path, root: &Path) -> bool {
    let c = normalize_lexical_path(candidate, cfg!(windows));
    let r = normalize_lexical_path(root, cfg!(windows));
    if r.is_empty() {
        return false;
    }
    if r == "/" {
        return c == "/" || (c.starts_with('/') && !c.starts_with("//"));
    }
    c == r || c.starts_with(&format!("{r}/"))
}

fn metadata_is_symlink_or_reparse_point(meta: &std::fs::Metadata) -> bool {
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

#[must_use]
pub fn scan_fs_size_report(path: &Path, exclude: &[PathBuf]) -> SizeScanReport {
    let mut report = SizeScanReport::default();
    if exclude.iter().any(|ex| path_is_within(path, ex)) {
        return report;
    }

    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return report,
        Err(err) => {
            report.skipped_entries += 1;
            report.warnings.push(format!(
                "skipped '{}' while scanning size: {err}",
                path.display()
            ));
            return report;
        }
    };

    if metadata_is_symlink_or_reparse_point(&meta) {
        return report;
    }
    let file_type = meta.file_type();
    if file_type.is_file() {
        report.bytes = meta.len();
        return report;
    }
    if !file_type.is_dir() {
        return report;
    }

    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if exclude.iter().any(|ex| path_is_within(&dir, ex)) {
            continue;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                report.skipped_entries += 1;
                report.warnings.push(format!(
                    "skipped directory '{}' while scanning size: {err}",
                    dir.display()
                ));
                continue;
            }
        };
        for entry_res in entries {
            let entry = match entry_res {
                Ok(e) => e,
                Err(err) => {
                    report.skipped_entries += 1;
                    report.warnings.push(format!(
                        "skipped unreadable entry under '{}': {err}",
                        dir.display()
                    ));
                    continue;
                }
            };
            let entry_path = entry.path();
            if exclude.iter().any(|ex| path_is_within(&entry_path, ex)) {
                continue;
            }
            let entry_meta = match std::fs::symlink_metadata(&entry_path) {
                Ok(m) => m,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    report.skipped_entries += 1;
                    report.warnings.push(format!(
                        "skipped '{}' while reading metadata: {err}",
                        entry_path.display()
                    ));
                    continue;
                }
            };
            if metadata_is_symlink_or_reparse_point(&entry_meta) {
                continue;
            }
            let ft = entry_meta.file_type();
            if ft.is_dir() {
                stack.push(entry_path);
            } else if ft.is_file() {
                report.bytes = report.bytes.saturating_add(entry_meta.len());
            }
        }
    }

    report
}

pub type FileExtractCallback<'a> = dyn FnMut(&Path, u64) -> Result<()> + 'a;

pub trait PayloadSource: Send + Sync {
    fn manifest(&self) -> Result<InstallerManifest>;

    fn verify_integrity(&self) -> Result<()>;

    fn extract_component(
        &self,
        component_id: &str,
        payload_prefix: &str,
        dest_dir: &Path,
        cancel: &CancellationToken,
        on_file: &mut FileExtractCallback<'_>,
    ) -> Result<Vec<PathBuf>>;

    fn preview_component_entries(
        &self,
        _component_id: &str,
        _payload_prefix: &str,
    ) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        Ok((Vec::new(), Vec::new()))
    }

    fn stub_size_bytes(&self) -> Option<u64> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstallStage {
    Preflight,
    VerifyingPayload,
    RunningPreHooks,
    BackingUp,
    Extracting,
    CreatingShortcuts,
    UpdatingPath,
    RegisteringFileAssociations,
    WritingRegistry,
    RegisteringUninstaller,
    WritingReceipt,
    RunningPostHooks,
    Uninstalling,
    RollingBack,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallProgress {
    pub stage: InstallStage,
    pub percent: u8,
    pub message: String,
    pub detail: Option<String>,
    pub bytes_processed: u64,
    pub total_bytes: u64,
    pub bytes_per_second: Option<u64>,
    pub eta_seconds: Option<u64>,
    pub elapsed_ms: u64,
    pub stage_percent: Option<u8>,
}

impl InstallProgress {
    #[must_use]
    pub fn new(
        stage: InstallStage,
        percent: u8,
        message: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self {
            stage,
            percent: percent.min(100),
            message: message.into(),
            detail,
            bytes_processed: 0,
            total_bytes: 0,
            bytes_per_second: None,
            eta_seconds: None,
            elapsed_ms: 0,
            stage_percent: None,
        }
    }

    #[must_use]
    pub const fn with_bytes(mut self, processed: u64, total: u64) -> Self {
        self.bytes_processed = processed;
        self.total_bytes = total;
        self
    }

    #[must_use]
    pub const fn with_rate_and_eta(
        mut self,
        bytes_per_second: Option<u64>,
        eta_seconds: Option<u64>,
    ) -> Self {
        self.bytes_per_second = bytes_per_second;
        self.eta_seconds = eta_seconds;
        self
    }

    #[must_use]
    pub const fn with_elapsed_ms(mut self, elapsed_ms: u64) -> Self {
        self.elapsed_ms = elapsed_ms;
        self
    }

    #[must_use]
    pub fn with_stage_percent(mut self, stage_percent: u8) -> Self {
        self.stage_percent = Some(stage_percent.min(100));
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressTelemetry {
    total_bytes: u64,
    bytes_processed: u64,
    elapsed_ms: u64,
    last_sample_ms: u64,
    last_sample_bytes: u64,
    smoothed_bps: Option<u64>,
    alpha_per_mille: u16,
}

impl ProgressTelemetry {
    pub const DEFAULT_ALPHA_PER_MILLE: u16 = 300;

    #[must_use]
    pub const fn new(total_bytes: u64) -> Self {
        Self {
            total_bytes,
            bytes_processed: 0,
            elapsed_ms: 0,
            last_sample_ms: 0,
            last_sample_bytes: 0,
            smoothed_bps: None,
            alpha_per_mille: Self::DEFAULT_ALPHA_PER_MILLE,
        }
    }

    #[must_use]
    pub fn with_alpha_per_mille(mut self, alpha_per_mille: u16) -> Self {
        self.alpha_per_mille = alpha_per_mille.clamp(1, 1000);
        self
    }

    pub fn set_total_bytes(&mut self, total_bytes: u64) {
        self.total_bytes = total_bytes;
    }

    pub fn record_bytes(&mut self, delta_bytes: u64, elapsed_ms: u64) {
        let next_total = self.bytes_processed.saturating_add(delta_bytes);
        self.record_total_processed(next_total, elapsed_ms);
    }

    pub fn record_total_processed(&mut self, total_processed: u64, elapsed_ms: u64) {
        self.bytes_processed = total_processed;
        self.elapsed_ms = self.elapsed_ms.max(elapsed_ms);

        let delta_ms = self.elapsed_ms.saturating_sub(self.last_sample_ms);
        let delta_bytes = self.bytes_processed.saturating_sub(self.last_sample_bytes);
        if delta_ms > 0 && delta_bytes > 0 {
            let instant_bps =
                u64::try_from((u128::from(delta_bytes) * 1000) / u128::from(delta_ms))
                    .unwrap_or(u64::MAX);
            self.smoothed_bps = Some(match self.smoothed_bps {
                Some(prev) => {
                    let alpha = u128::from(self.alpha_per_mille);
                    let inv = 1000u128.saturating_sub(alpha);
                    u64::try_from((u128::from(instant_bps) * alpha + u128::from(prev) * inv) / 1000)
                        .unwrap_or(u64::MAX)
                }
                None => instant_bps,
            });
            self.last_sample_ms = self.elapsed_ms;
            self.last_sample_bytes = self.bytes_processed;
        }
    }

    #[must_use]
    pub const fn bytes_processed(&self) -> u64 {
        self.bytes_processed
    }

    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    #[must_use]
    pub const fn elapsed_ms(&self) -> u64 {
        self.elapsed_ms
    }

    #[must_use]
    pub const fn bytes_per_second(&self) -> Option<u64> {
        self.smoothed_bps
    }

    #[must_use]
    pub fn eta_seconds(&self) -> Option<u64> {
        if self.total_bytes == 0 {
            return None;
        }
        if self.bytes_processed >= self.total_bytes {
            return Some(0);
        }
        let bps = self.smoothed_bps?;
        if bps == 0 {
            return None;
        }
        let remaining = self.total_bytes.saturating_sub(self.bytes_processed);
        let eta = (u128::from(remaining) + u128::from(bps) - 1) / u128::from(bps);
        Some(u64::try_from(eta).unwrap_or(u64::MAX))
    }

    #[must_use]
    pub fn stage_percent(&self) -> Option<u8> {
        if self.total_bytes == 0 {
            return None;
        }
        let clamped = self.bytes_processed.min(self.total_bytes);
        let pct = (u128::from(clamped) * 100) / u128::from(self.total_bytes);
        Some(u8::try_from(pct).unwrap_or(100))
    }

    #[must_use]
    pub fn enrich(&self, mut progress: InstallProgress) -> InstallProgress {
        progress.bytes_processed = self.bytes_processed;
        progress.total_bytes = self.total_bytes;
        progress.bytes_per_second = self.smoothed_bps;
        progress.eta_seconds = self.eta_seconds();
        progress.elapsed_ms = self.elapsed_ms;
        if progress.stage_percent.is_none() {
            progress.stage_percent = self.stage_percent();
        }
        progress
    }
}

pub trait ProgressSink: Send + Sync {
    fn on_progress(&self, event: InstallProgress);
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoopProgressSink;

impl ProgressSink for NoopProgressSink {
    fn on_progress(&self, _event: InstallProgress) {}
}

pub struct FnProgressSink<F>
where
    F: Fn(InstallProgress) + Send + Sync,
{
    callback: F,
}

impl<F> FnProgressSink<F>
where
    F: Fn(InstallProgress) + Send + Sync,
{
    #[must_use]
    pub fn new(callback: F) -> Self {
        Self { callback }
    }
}

impl<F> ProgressSink for FnProgressSink<F>
where
    F: Fn(InstallProgress) + Send + Sync,
{
    fn on_progress(&self, event: InstallProgress) {
        (self.callback)(event);
    }
}

#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    #[must_use]
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(InstallerError::Cancelled)
        } else {
            Ok(())
        }
    }
}
