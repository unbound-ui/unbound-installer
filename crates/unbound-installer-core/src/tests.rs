//! `unbound-installer-core` 全面单元测试集，使用纯内存 StubSystem 与 StubPayload 验证全部事务与边界场景。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::budget::{OwnershipBucket, PathOwnershipBudget, SizeScanReport};
use crate::cli::{ArtifactsSubcommand, ExitCode, RuntimeCliArgs};
use crate::engine::{
    ExistingInstallState, InstallAction, InstallEngine, InstallRequest, PathValidationCode,
    PathValidationOptions, PathValidationSeverity, ShortcutResolveMode, is_protected_system_path,
    resolve_shortcut_defaults,
};
use crate::error::{InstallerError, Result};
use crate::manifest::{
    AppMetadata, CURRENT_SCHEMA_VERSION, ComponentSpec, FileAssociationSpec, HookCommand,
    HooksSpec, InstallConfig, InstallScope, InstallerManifest, PathEntrySpec, RegistryEntrySpec,
    RegistryHive, RegistryValue, ScopePolicy, ShortcutLocation, ShortcutRequirement, ShortcutSpec,
    ThemePreference, ThemeSpec, derive_default_aumid,
};
use crate::receipt::{ARTIFACTS_PROTOCOL_VERSION, InstallReceipt};
use crate::step::{CustomStep, CustomStepPhase, StepContext};
use crate::storage::{
    CleanupPolicy, ResolvedStoragePath, STORAGE_POINTER_SCHEMA_VERSION, StorageCategory,
    StoragePathSpec, StoragePointerFile,
};
use crate::traits::{
    ArpEntry, CancellationToken, CommandOutput, FileAssociationRequest, FileExtractCallback,
    FnProgressSink, InstallProgress, InstallStage, NoopProgressSink, PayloadSource, ProbeStatus,
    ProgressTelemetry, ShortcutRequest, SystemAdapter,
};
use crate::vars::{VarContext, expand_path, expand_template};

/// 内存系统适配器状态，用于在无 Windows API 环境下完整模拟操作系统副作用。
#[derive(Debug, Default)]
struct StubSystemState {
    env: HashMap<String, String>,
    available_space: u64,
    elevated: bool,
    relaunch_calls: Vec<Vec<String>>,
    files: HashMap<PathBuf, Vec<u8>>,
    dirs: HashSet<PathBuf>,
    symlinks: HashSet<PathBuf>,
    current_exe: PathBuf,
    registry: HashMap<(RegistryHive, String, String), RegistryValue>,
    arp_entries: HashMap<(InstallScope, String), ArpEntry>,
    shortcuts: HashMap<PathBuf, ShortcutRequest>,
    path_entries: HashMap<InstallScope, Vec<PathBuf>>,
    file_associations: HashMap<(InstallScope, String), FileAssociationRequest>,
    running_processes: HashSet<String>,
    self_delete_scheduled: Option<(PathBuf, PathBuf)>,
    executed_commands: Vec<(String, Vec<String>)>,
    broadcast_count: usize,
    shortcut_cache_refreshes: Vec<InstallScope>,
    custom_start_menu_root: Option<PathBuf>,
    custom_desktop_root: Option<PathBuf>,
    extra_shortcut_copy_dir: Option<PathBuf>,
    cross_account_warning: Option<String>,
    fail_on_registry_value: Option<String>,
    fail_on_hook_program: Option<String>,
}

/// 线程安全的内存 SystemAdapter 替身实现。
struct StubSystem {
    state: Mutex<StubSystemState>,
}

impl StubSystem {
    /// 创建一个带有默认 Windows 风格环境变量与充足磁盘空间的内存系统替身。
    fn new() -> Self {
        let mut env = HashMap::new();
        env.insert(
            "LOCALAPPDATA".to_owned(),
            "/virtual/users/alice/AppData/Local".to_owned(),
        );
        env.insert(
            "APPDATA".to_owned(),
            "/virtual/users/alice/AppData/Roaming".to_owned(),
        );
        env.insert("HOME".to_owned(), "/virtual/users/alice".to_owned());
        env.insert(
            "PROGRAMFILES".to_owned(),
            "/virtual/ProgramFiles".to_owned(),
        );
        env.insert("USERPROFILE".to_owned(), "/virtual/users/alice".to_owned());
        env.insert("TEMP".to_owned(), "/virtual/temp".to_owned());

        let current_exe = PathBuf::from("/virtual/setup/demo-setup.exe");
        let mut files = HashMap::new();
        files.insert(current_exe.clone(), b"stub-installer-binary".to_vec());

        let mut dirs = HashSet::new();
        dirs.insert(PathBuf::from("/virtual/setup"));

        Self {
            state: Mutex::new(StubSystemState {
                env,
                available_space: 1024 * 1024 * 1024,
                elevated: false,
                files,
                dirs,
                current_exe,
                ..StubSystemState::default()
            }),
        }
    }

    /// 辅助方法：修改内部状态。
    fn with_state<R>(&self, f: impl FnOnce(&mut StubSystemState) -> R) -> R {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }

    /// 辅助方法：标记指定路径为符号链接或 Windows Junction。
    fn add_symlink(&self, path: impl Into<PathBuf>) {
        self.with_state(|s| {
            s.symlinks.insert(path.into());
        });
    }
}

impl SystemAdapter for StubSystem {
    fn env_var(&self, name: &str) -> Option<String> {
        self.with_state(|s| s.env.get(name).cloned())
    }

    fn is_symlink_or_reparse_point(&self, path: &Path) -> Result<bool> {
        Ok(self.with_state(|s| s.symlinks.contains(path)))
    }

    fn available_disk_space(&self, _path: &Path) -> Result<u64> {
        Ok(self.with_state(|s| s.available_space))
    }

    fn is_elevated(&self) -> bool {
        self.with_state(|s| s.elevated)
    }

    fn relaunch_elevated(&self, args: &[String]) -> Result<()> {
        self.with_state(|s| s.relaunch_calls.push(args.to_vec()));
        Ok(())
    }

    fn create_dir_all(&self, path: &Path) -> Result<()> {
        self.with_state(|s| {
            let mut current = PathBuf::new();
            for comp in path.components() {
                current.push(comp);
                s.dirs.insert(current.clone());
            }
        });
        Ok(())
    }

    fn remove_dir(&self, path: &Path) -> Result<()> {
        self.with_state(|s| {
            let has_child_file = s.files.keys().any(|f| f.starts_with(path) && f != path);
            let has_child_dir = s.dirs.iter().any(|d| d.starts_with(path) && d != path);
            if has_child_file || has_child_dir {
                return Err(InstallerError::System {
                    operation: "remove_dir".to_owned(),
                    detail: format!("directory '{}' is not empty", path.display()),
                });
            }
            s.dirs.remove(path);
            Ok(())
        })
    }

    fn remove_dir_all(&self, path: &Path) -> Result<()> {
        self.with_state(|s| {
            s.files.retain(|f, _| !f.starts_with(path));
            s.dirs.retain(|d| !d.starts_with(path));
        });
        Ok(())
    }

    fn path_exists(&self, path: &Path) -> bool {
        self.with_state(|s| s.files.contains_key(path) || s.dirs.contains(path))
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.with_state(|s| s.dirs.contains(path))
    }

    fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        self.with_state(|s| {
            s.files
                .get(path)
                .cloned()
                .ok_or_else(|| InstallerError::System {
                    operation: "read_file".to_owned(),
                    detail: format!("file '{}' not found", path.display()),
                })
        })
    }

    fn write_file(&self, path: &Path, content: &[u8]) -> Result<()> {
        if let Some(parent) = path.parent() {
            self.create_dir_all(parent)?;
        }
        self.with_state(|s| {
            s.files.insert(path.to_path_buf(), content.to_vec());
        });
        Ok(())
    }

    fn copy_file(&self, from: &Path, to: &Path) -> Result<()> {
        let data = self.read_file(from)?;
        self.write_file(to, &data)
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        self.with_state(|s| {
            s.files.remove(path);
        });
        Ok(())
    }

    fn current_executable(&self) -> Result<PathBuf> {
        Ok(self.with_state(|s| s.current_exe.clone()))
    }

    fn read_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<Option<RegistryValue>> {
        let resolved = hive.resolve(scope);
        Ok(self.with_state(|s| {
            s.registry
                .get(&(resolved, subkey.to_owned(), value_name.to_owned()))
                .cloned()
        }))
    }

    fn write_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
        value: &RegistryValue,
    ) -> Result<()> {
        let resolved = hive.resolve(scope);
        self.with_state(|s| {
            if s.fail_on_registry_value.as_deref() == Some(value_name) {
                return Err(InstallerError::System {
                    operation: "write_registry".to_owned(),
                    detail: format!("injected registry failure on '{value_name}'"),
                });
            }
            s.registry.insert(
                (resolved, subkey.to_owned(), value_name.to_owned()),
                value.clone(),
            );
            Ok(())
        })
    }

    fn delete_registry_value(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<()> {
        let resolved = hive.resolve(scope);
        self.with_state(|s| {
            s.registry
                .remove(&(resolved, subkey.to_owned(), value_name.to_owned()));
        });
        Ok(())
    }

    fn delete_registry_key(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<()> {
        let resolved = hive.resolve(scope);
        self.with_state(|s| {
            s.registry
                .retain(|(h, k, _), _| !(*h == resolved && k == subkey));
        });
        Ok(())
    }

    fn register_arp(&self, entry: &ArpEntry) -> Result<()> {
        self.with_state(|s| {
            s.arp_entries
                .insert((entry.scope, entry.app_id.clone()), entry.clone());
        });
        Ok(())
    }

    fn unregister_arp(&self, app_id: &str, scope: InstallScope) -> Result<()> {
        self.with_state(|s| {
            s.arp_entries.remove(&(scope, app_id.to_owned()));
        });
        Ok(())
    }

    fn find_installed_location(
        &self,
        app_id: &str,
        scope: InstallScope,
    ) -> Result<Option<PathBuf>> {
        let from_arp = self.with_state(|s| {
            s.arp_entries
                .get(&(scope, app_id.to_owned()))
                .map(|entry| entry.install_location.clone())
        });
        if from_arp.is_some() {
            return Ok(from_arp);
        }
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

    fn create_shortcut(&self, req: &ShortcutRequest) -> Result<PathBuf> {
        let (desktop_root, start_root) = self.with_state(|s| {
            (
                s.custom_desktop_root
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("/virtual/Desktop")),
                s.custom_start_menu_root
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("/virtual/StartMenu")),
            )
        });
        let dir = match req.location {
            ShortcutLocation::Desktop => desktop_root,
            ShortcutLocation::StartMenu => start_root,
            ShortcutLocation::StartMenuProgramFolder => {
                start_root.join(req.program_folder.as_deref().unwrap_or("App"))
            }
        };
        let path = dir.join(format!("{}.lnk", req.name));
        let payload = format!(
            "target={};args={};wd={};icon={:?}#{};aumid={}",
            req.target.display(),
            req.arguments.as_deref().unwrap_or(""),
            req.working_dir.display(),
            req.icon,
            req.icon_index,
            req.app_user_model_id.as_deref().unwrap_or(""),
        );
        self.write_file(&path, payload.as_bytes())?;
        self.with_state(|s| {
            s.shortcuts.insert(path.clone(), req.clone());
        });
        Ok(path)
    }

    fn create_shortcuts(&self, req: &ShortcutRequest) -> Result<Vec<PathBuf>> {
        let primary = self.create_shortcut(req)?;
        let mut paths = vec![primary];
        let extra_dir = self.with_state(|s| s.extra_shortcut_copy_dir.clone());
        if req.location.is_desktop()
            && let Some(dir) = extra_dir
        {
            let extra = dir.join(format!("{}.lnk", req.name));
            self.write_file(&extra, b"extra-shortcut")?;
            self.with_state(|s| {
                s.shortcuts.insert(extra.clone(), req.clone());
            });
            paths.push(extra);
        }
        Ok(paths)
    }

    fn remove_shortcut(&self, path: &Path) -> Result<()> {
        self.remove_file(path)?;
        self.with_state(|s| {
            s.shortcuts.remove(path);
        });
        Ok(())
    }

    fn start_menu_roots(&self, _scope: InstallScope) -> Vec<PathBuf> {
        let custom = self.with_state(|s| s.custom_start_menu_root.clone());
        vec![custom.unwrap_or_else(|| PathBuf::from("/virtual/StartMenu"))]
    }

    fn desktop_roots(&self, _scope: InstallScope) -> Vec<PathBuf> {
        let custom = self.with_state(|s| s.custom_desktop_root.clone());
        vec![custom.unwrap_or_else(|| PathBuf::from("/virtual/Desktop"))]
    }

    fn refresh_shortcut_cache(&self, scope: InstallScope) -> Result<()> {
        self.with_state(|s| s.shortcut_cache_refreshes.push(scope));
        Ok(())
    }

    fn check_cross_account_elevation_warning(&self, _scope: InstallScope) -> Option<String> {
        self.with_state(|s| s.cross_account_warning.clone())
    }

    fn add_to_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        Ok(self.with_state(|s| {
            let list = s.path_entries.entry(scope).or_default();
            if list.iter().any(|p| p == dir) {
                false
            } else {
                list.push(dir.to_path_buf());
                true
            }
        }))
    }

    fn remove_from_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        Ok(self.with_state(|s| {
            let list = s.path_entries.entry(scope).or_default();
            let before = list.len();
            list.retain(|p| p != dir);
            list.len() != before
        }))
    }

    fn broadcast_environment_change(&self) -> Result<()> {
        self.with_state(|s| s.broadcast_count += 1);
        Ok(())
    }

    fn register_file_association(&self, req: &FileAssociationRequest) -> Result<()> {
        self.with_state(|s| {
            s.file_associations
                .insert((req.scope, req.extension.clone()), req.clone());
        });
        Ok(())
    }

    fn unregister_file_association(
        &self,
        extension: &str,
        _prog_id: &str,
        scope: InstallScope,
    ) -> Result<()> {
        self.with_state(|s| {
            s.file_associations.remove(&(scope, extension.to_owned()));
        });
        Ok(())
    }

    fn find_running_processes(&self, names: &[String]) -> Result<Vec<String>> {
        Ok(self.with_state(|s| {
            names
                .iter()
                .filter(|name| {
                    s.running_processes
                        .iter()
                        .any(|r| r.eq_ignore_ascii_case(name))
                })
                .cloned()
                .collect()
        }))
    }

    fn terminate_processes(&self, names: &[String]) -> Result<Vec<String>> {
        Ok(self.with_state(|s| {
            let mut removed = Vec::new();
            s.running_processes.retain(|proc_name| {
                if names.iter().any(|t| proc_name.eq_ignore_ascii_case(t)) {
                    removed.push(proc_name.clone());
                    false
                } else {
                    true
                }
            });
            removed
        }))
    }

    fn schedule_self_delete(&self, exe_path: &Path, install_dir: &Path) -> Result<()> {
        self.with_state(|s| {
            s.self_delete_scheduled = Some((exe_path.to_path_buf(), install_dir.to_path_buf()));
        });
        Ok(())
    }

    fn list_dir_entries(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        Ok(self.with_state(|s| {
            let mut out = std::collections::BTreeSet::new();
            for p in s.files.keys() {
                if p.parent() == Some(dir) {
                    out.insert(p.clone());
                }
            }
            for d in &s.dirs {
                if d.parent() == Some(dir) {
                    out.insert(d.clone());
                }
            }
            out.into_iter().collect()
        }))
    }

    fn scan_size_report(&self, path: &Path, exclude: &[PathBuf]) -> SizeScanReport {
        let bytes = self.with_state(|s| {
            s.files
                .iter()
                .filter(|(p, _)| {
                    crate::traits::path_is_within(p, path)
                        && !exclude
                            .iter()
                            .any(|ex| crate::traits::path_is_within(p, ex))
                })
                .map(|(_, bytes)| bytes.len() as u64)
                .fold(0u64, u64::saturating_add)
        });
        SizeScanReport {
            bytes,
            skipped_entries: 0,
            warnings: Vec::new(),
        }
    }

    fn dir_size_bytes_excluding(&self, path: &Path, exclude: &[PathBuf]) -> Result<u64> {
        Ok(self.scan_size_report(path, exclude).bytes)
    }

    fn run_command(
        &self,
        program: &str,
        args: &[String],
        _working_dir: Option<&Path>,
    ) -> Result<CommandOutput> {
        self.with_state(|s| {
            s.executed_commands
                .push((program.to_owned(), args.to_vec()));
            if s.fail_on_hook_program.as_deref() == Some(program) {
                return Ok(CommandOutput {
                    exit_code: Some(42),
                    stdout: String::new(),
                    stderr: "injected hook error".to_owned(),
                });
            }
            Ok(CommandOutput {
                exit_code: Some(0),
                stdout: "ok".to_owned(),
                stderr: String::new(),
            })
        })
    }

    fn dir_size_bytes(&self, path: &Path) -> Result<u64> {
        Ok(self.with_state(|s| {
            s.files
                .iter()
                .filter(|(file_path, _)| *file_path == path || file_path.starts_with(path))
                .map(|(_, data)| data.len() as u64)
                .fold(0u64, u64::saturating_add)
        }))
    }
}

/// 内存载荷源替身，按组件前缀将预置虚拟文件写入 StubSystem。
struct StubPayload<'a> {
    sys: &'a StubSystem,
    manifest: InstallerManifest,
    files_by_component: HashMap<String, Vec<(String, Vec<u8>)>>,
    fail_integrity: bool,
    cancel_after_component: Option<(String, CancellationToken)>,
    stub_size: Option<u64>,
}

impl<'a> StubPayload<'a> {
    /// 创建一个默认包含 core、cli 与 docs 三个组件载荷的测试载荷源。
    fn new(sys: &'a StubSystem, manifest: InstallerManifest, version_tag: &str) -> Self {
        let mut files_by_component = HashMap::new();
        files_by_component.insert(
            "core".to_owned(),
            vec![
                (
                    "bin/demo.exe".to_owned(),
                    format!("demo-binary-{version_tag}").into_bytes(),
                ),
                (
                    "README.txt".to_owned(),
                    format!("readme-{version_tag}").into_bytes(),
                ),
            ],
        );
        files_by_component.insert(
            "cli".to_owned(),
            vec![(
                "bin/demo-cli.exe".to_owned(),
                format!("demo-cli-{version_tag}").into_bytes(),
            )],
        );
        files_by_component.insert(
            "docs".to_owned(),
            vec![(
                "docs/manual.txt".to_owned(),
                format!("manual-{version_tag}").into_bytes(),
            )],
        );

        Self {
            sys,
            manifest,
            files_by_component,
            fail_integrity: false,
            cancel_after_component: None,
            stub_size: None,
        }
    }
}

impl PayloadSource for StubPayload<'_> {
    fn stub_size_bytes(&self) -> Option<u64> {
        self.stub_size
    }

    fn manifest(&self) -> Result<InstallerManifest> {
        Ok(self.manifest.clone())
    }

    fn verify_integrity(&self) -> Result<()> {
        if self.fail_integrity {
            return Err(InstallerError::IntegrityError(
                "sha256 digest mismatch".to_owned(),
            ));
        }
        Ok(())
    }

    fn extract_component(
        &self,
        component_id: &str,
        _payload_prefix: &str,
        dest_dir: &Path,
        cancel: &CancellationToken,
        on_file: &mut FileExtractCallback<'_>,
    ) -> Result<Vec<PathBuf>> {
        let mut extracted = Vec::new();
        if let Some(entries) = self.files_by_component.get(component_id) {
            for (rel_path, content) in entries {
                cancel.check()?;
                let full_path = dest_dir.join(rel_path);
                self.sys.write_file(&full_path, content)?;
                on_file(&full_path, content.len() as u64)?;
                extracted.push(full_path);
            }
        }
        if let Some((trigger_comp, token)) = &self.cancel_after_component
            && trigger_comp == component_id
        {
            token.cancel();
        }
        Ok(extracted)
    }
}

/// 构造一份功能齐全的测试清单。
fn sample_manifest(version: &str) -> InstallerManifest {
    InstallerManifest {
        schema_version: CURRENT_SCHEMA_VERSION,
        app: AppMetadata {
            id: "io.unbound.demo".to_owned(),
            name: "Demo App".to_owned(),
            version: version.to_owned(),
            publisher: "Unbound Labs".to_owned(),
            description: Some("Demo desktop application".to_owned()),
            homepage: Some("https://example.com/demo".to_owned()),
            support_url: Some("https://example.com/support".to_owned()),
            license_file: None,
            license_text: Some("MIT License".to_owned()),
            executable: "bin/demo.exe".to_owned(),
            icon: Some("bin/demo.exe".to_owned()),
            version_probe_args: Vec::new(),
        },
        install: InstallConfig {
            scope: ScopePolicy::UserChoice,
            default_scope: InstallScope::PerUser,
            default_dir_user: "%LOCALAPPDATA%/Programs/{app_id}".to_owned(),
            default_dir_machine: "%PROGRAMFILES%/{app_name}".to_owned(),
            allow_dir_change: true,
            allow_scope_change: true,
            min_disk_space_bytes: 1024,
            register_uninstaller: true,
            running_processes: vec!["demo.exe".to_owned()],
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
        },
        components: vec![
            ComponentSpec {
                id: "core".to_owned(),
                name: "Core Runtime".to_owned(),
                description: Some("Required application binaries".to_owned()),
                required: true,
                default_selected: true,
                size_bytes: 2048,
                depends_on: Vec::new(),
                payload_prefix: "core/".to_owned(),
                parent: None,
            },
            ComponentSpec {
                id: "cli".to_owned(),
                name: "Command Line Tool".to_owned(),
                description: Some("Optional CLI binary".to_owned()),
                required: false,
                default_selected: true,
                size_bytes: 1024,
                depends_on: vec!["core".to_owned()],
                payload_prefix: "cli/".to_owned(),
                parent: None,
            },
            ComponentSpec {
                id: "docs".to_owned(),
                name: "Offline Documentation".to_owned(),
                description: Some("Manual files".to_owned()),
                required: false,
                default_selected: false,
                size_bytes: 512,
                depends_on: vec!["cli".to_owned()],
                payload_prefix: "docs/".to_owned(),
                parent: None,
            },
        ],
        storage_paths: Vec::new(),
        shortcuts: vec![ShortcutSpec {
            name: "Demo App".to_owned(),
            target: "bin/demo.exe".to_owned(),
            arguments: Some("--from {app_id}".to_owned()),
            description: Some("Launch Demo App".to_owned()),
            icon: Some("bin/demo.exe".to_owned()),
            icon_index: 0,
            working_dir: None,
            app_user_model_id: None,
            categories: Vec::new(),
            startup_wm_class: None,
            terminal: false,
            location: ShortcutLocation::Desktop,
            component: Some("core".to_owned()),
            default_enabled: true,
            optional: true,
        }],
        path_entries: vec![PathEntrySpec {
            relative_dir: "bin".to_owned(),
            component: Some("cli".to_owned()),
        }],
        file_associations: vec![FileAssociationSpec {
            extension: ".demo".to_owned(),
            prog_id: "Unbound.DemoFile".to_owned(),
            description: Some("Demo Document".to_owned()),
            command_args: Some("\"%1\"".to_owned()),
            icon: Some("bin/demo.exe".to_owned()),
            component: Some("core".to_owned()),
        }],
        registry_entries: vec![RegistryEntrySpec {
            hive: RegistryHive::AutoScope,
            subkey: r"Software\Unbound\Demo".to_owned(),
            value_name: "InstallDir".to_owned(),
            value: RegistryValue::String("{install_dir}".to_owned()),
            component: Some("core".to_owned()),
        }],
        hooks: HooksSpec {
            pre_install: vec![HookCommand {
                program: "pre-check".to_owned(),
                args: vec!["--version".to_owned(), "{app_version}".to_owned()],
                working_dir: None,
                ignore_failure: false,
            }],
            post_install: vec![HookCommand {
                program: "post-setup".to_owned(),
                args: vec!["--dir".to_owned(), "{install_dir}".to_owned()],
                working_dir: Some("{install_dir}".to_owned()),
                ignore_failure: false,
            }],
            pre_uninstall: vec![HookCommand {
                program: "pre-uninst".to_owned(),
                args: Vec::new(),
                working_dir: None,
                ignore_failure: false,
            }],
            post_uninstall: vec![HookCommand {
                program: "post-uninst".to_owned(),
                args: Vec::new(),
                working_dir: None,
                ignore_failure: true,
            }],
        },
        theme: ThemeSpec {
            mode: ThemePreference::System,
            accent_color: Some("#0078D4".to_owned()),
            welcome_title: Some("Welcome to Demo App".to_owned()),
            welcome_subtitle: None,
            use_mica: true,
            icon_png_base64: None,
        },
    }
}

#[test]
fn manifest_toml_roundtrip_and_validation_succeeds() {
    let manifest = sample_manifest("1.0.0");
    let toml_str = manifest.to_toml_string().expect("serialize manifest");
    let reparsed = InstallerManifest::from_toml_str(&toml_str).expect("parse manifest");
    assert_eq!(manifest, reparsed);
}

#[test]
fn manifest_rejects_cyclic_component_dependencies() {
    let mut manifest = sample_manifest("1.0.0");
    manifest.components[0].depends_on.push("docs".to_owned());
    let err = manifest
        .validate()
        .expect_err("expected cyclic dependency error");
    assert!(err.to_string().contains("cyclic component dependency"));
}

#[test]
fn manifest_rejects_invalid_version_accent_color_and_extension() {
    let mut bad_ver = sample_manifest("not-a-semver");
    assert!(bad_ver.validate().is_err());

    bad_ver.app.version = "1.0.0".to_owned();
    bad_ver.theme.accent_color = Some("0078D4".to_owned());
    assert!(bad_ver.validate().is_err());

    bad_ver.theme.accent_color = Some("#0078D4".to_owned());
    bad_ver.file_associations[0].extension = "demo".to_owned();
    assert!(bad_ver.validate().is_err());
}

#[test]
fn template_variable_expansion_uses_adapter_env() {
    let sys = StubSystem::new();
    let manifest = sample_manifest("2.3.4");
    let ctx = VarContext::from_manifest(&manifest, Some(PathBuf::from("/opt/demo")));

    let expanded = expand_path("%LOCALAPPDATA%/Programs/{app_id}/{app_version}", &ctx, &sys);
    assert_eq!(
        expanded,
        PathBuf::from("/virtual/users/alice/AppData/Local/Programs/io.unbound.demo/2.3.4")
    );

    let unknown = expand_template("%UNKNOWN_VAR%/{install_dir}/{app_name}", &ctx, &sys);
    assert_eq!(unknown, "%UNKNOWN_VAR%//opt/demo/Demo App");
}

#[test]
fn resolve_components_includes_required_and_transitive_dependencies() {
    let sys = StubSystem::new();
    let engine = InstallEngine::new(&sys);
    let manifest = sample_manifest("1.0.0");

    // 仅请求 docs，应自动补齐传递依赖 cli 与 core。
    let resolved = engine
        .resolve_components(&manifest, &["docs".to_owned()])
        .expect("resolve components");
    assert_eq!(resolved, vec!["core", "cli", "docs"]);
}

#[test]
fn full_lifecycle_install_upgrade_repair_modify_and_uninstall() {
    let sys = StubSystem::new();
    let engine = InstallEngine::new(&sys);
    let cancel = CancellationToken::new();

    let stages = Mutex::new(Vec::<InstallStage>::new());
    let sink = FnProgressSink::new(|evt: InstallProgress| {
        if let Ok(mut guard) = stages.lock() {
            guard.push(evt.stage);
        }
    });

    // 1. Install v1.0.0（默认组件 core + cli）。
    let m1 = sample_manifest("1.0.0");
    let p1 = StubPayload::new(&sys, m1.clone(), "v1");
    let req1 = InstallRequest::for_manifest(m1.clone(), InstallAction::Install);
    let out1 = engine
        .execute(req1, Some(&p1), &sink, &cancel)
        .expect("install v1.0.0");

    assert_eq!(out1.installed_components, vec!["core", "cli"]);
    assert!(sys.path_exists(&out1.install_dir.join("bin/demo.exe")));
    assert!(sys.path_exists(&out1.install_dir.join("bin/demo-cli.exe")));
    assert!(sys.path_exists(&out1.install_dir.join("uninstall.exe")));
    assert_eq!(sys.with_state(|s| s.broadcast_count), 1);
    assert_eq!(sys.with_state(|s| s.arp_entries.len()), 1);
    assert!(
        stages
            .lock()
            .expect("lock stages")
            .contains(&InstallStage::Completed)
    );

    // 探测已有安装应为 SameVersion。
    let state_same = engine
        .detect_existing_install(&m1, InstallScope::PerUser, None)
        .expect("detect same");
    assert!(matches!(
        state_same,
        ExistingInstallState::SameVersion { .. }
    ));

    // 重复安装同版本在非 force 模式下应被拦截。
    let dup_err = engine
        .execute(
            InstallRequest::for_manifest(m1.clone(), InstallAction::Install),
            Some(&p1),
            &NoopProgressSink,
            &cancel,
        )
        .expect_err("expected already installed error");
    assert_eq!(dup_err.exit_code(), ExitCode::AlreadyInstalled);

    // 2. Upgrade 至 v2.0.0。
    let m2 = sample_manifest("2.0.0");
    let state_up = engine
        .detect_existing_install(&m2, InstallScope::PerUser, None)
        .expect("detect upgrade");
    assert!(matches!(
        state_up,
        ExistingInstallState::UpgradeAvailable { .. }
    ));

    let p2 = StubPayload::new(&sys, m2.clone(), "v2");
    let out2 = engine
        .execute(
            InstallRequest::for_manifest(m2.clone(), InstallAction::Upgrade),
            Some(&p2),
            &NoopProgressSink,
            &cancel,
        )
        .expect("upgrade to v2.0.0");
    assert_eq!(
        sys.read_file(&out2.install_dir.join("bin/demo.exe"))
            .expect("read v2 binary"),
        b"demo-binary-v2"
    );

    // 3. Repair v2.0.0（损坏文件后修复）。
    sys.write_file(&out2.install_dir.join("README.txt"), b"corrupted")
        .expect("corrupt file");
    let _out_repair = engine
        .execute(
            InstallRequest::for_manifest(m2.clone(), InstallAction::Repair),
            Some(&p2),
            &NoopProgressSink,
            &cancel,
        )
        .expect("repair v2.0.0");
    assert_eq!(
        sys.read_file(&out2.install_dir.join("README.txt"))
            .expect("read repaired"),
        b"readme-v2"
    );

    // 4. Modify：仅保留 core，移除 cli。
    let mut modify_req = InstallRequest::for_manifest(m2.clone(), InstallAction::Modify);
    modify_req.selected_components = vec!["core".to_owned()];
    let out_mod = engine
        .execute(modify_req, Some(&p2), &NoopProgressSink, &cancel)
        .expect("modify components");
    assert_eq!(out_mod.installed_components, vec!["core"]);
    assert!(!sys.path_exists(&out_mod.install_dir.join("bin/demo-cli.exe")));
    assert!(sys.path_exists(&out_mod.install_dir.join("bin/demo.exe")));

    // 5. Uninstall：彻底清理。
    let out_uninst = engine
        .execute(
            InstallRequest::for_manifest(m2, InstallAction::Uninstall),
            None,
            &NoopProgressSink,
            &cancel,
        )
        .expect("uninstall");
    assert!(!sys.path_exists(&out_uninst.install_dir.join("bin/demo.exe")));
    assert!(!sys.path_exists(&InstallReceipt::receipt_path(&out_uninst.install_dir)));
    assert_eq!(sys.with_state(|s| s.arp_entries.len()), 0);
    assert_eq!(sys.with_state(|s| s.shortcuts.len()), 0);
    assert_eq!(sys.with_state(|s| s.file_associations.len()), 0);
}

#[test]
fn failed_install_rolls_back_all_side_effects_in_lifo_order() {
    let sys = StubSystem::new();
    // 预设一个已有注册表值，验证回滚会恢复旧值而非直接删除。
    sys.write_registry(
        RegistryHive::CurrentUser,
        InstallScope::PerUser,
        r"Software\Unbound\Demo",
        "InstallDir",
        &RegistryValue::String("/previous/dir".to_owned()),
    )
    .expect("seed old registry value");

    // 在 post_install 钩子阶段注入失败，强制触发完整回滚。
    sys.with_state(|s| s.fail_on_hook_program = Some("post-setup".to_owned()));

    let engine = InstallEngine::new(&sys);
    let manifest = sample_manifest("1.0.0");
    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let cancel = CancellationToken::new();

    let err = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &cancel,
        )
        .expect_err("expected post_install hook failure");
    assert!(matches!(err, InstallerError::HookFailed { .. }));

    let install_dir = engine.resolve_install_dir(&manifest, InstallScope::PerUser, None);
    assert!(!sys.path_exists(&install_dir.join("bin/demo.exe")));
    assert!(!sys.path_exists(&InstallReceipt::receipt_path(&install_dir)));
    assert_eq!(sys.with_state(|s| s.shortcuts.len()), 0);
    assert_eq!(sys.with_state(|s| s.arp_entries.len()), 0);
    assert_eq!(sys.with_state(|s| s.file_associations.len()), 0);
    assert!(
        sys.with_state(|s| {
            s.path_entries
                .get(&InstallScope::PerUser)
                .cloned()
                .unwrap_or_default()
        })
        .is_empty()
    );
    assert_eq!(
        sys.read_registry(
            RegistryHive::CurrentUser,
            InstallScope::PerUser,
            r"Software\Unbound\Demo",
            "InstallDir",
        )
        .expect("read restored registry"),
        Some(RegistryValue::String("/previous/dir".to_owned()))
    );
}

#[test]
fn failed_upgrade_restores_previous_version_files_and_receipt() {
    let sys = StubSystem::new();
    let engine = InstallEngine::new(&sys);
    let cancel = CancellationToken::new();

    let m1 = sample_manifest("1.0.0");
    let p1 = StubPayload::new(&sys, m1.clone(), "v1");
    let out1 = engine
        .execute(
            InstallRequest::for_manifest(m1, InstallAction::Install),
            Some(&p1),
            &NoopProgressSink,
            &cancel,
        )
        .expect("install v1");

    // 升级到 v2 时在注册表写入阶段失败，验证 v1 文件与收据完整恢复。
    sys.with_state(|s| s.fail_on_registry_value = Some("InstallDir".to_owned()));
    let m2 = sample_manifest("2.0.0");
    let p2 = StubPayload::new(&sys, m2.clone(), "v2");
    let err = engine
        .execute(
            InstallRequest::for_manifest(m2, InstallAction::Upgrade),
            Some(&p2),
            &NoopProgressSink,
            &cancel,
        )
        .expect_err("expected upgrade rollback");
    assert!(matches!(err, InstallerError::System { .. }));

    assert_eq!(
        sys.read_file(&out1.install_dir.join("bin/demo.exe"))
            .expect("restored v1 binary"),
        b"demo-binary-v1"
    );
    let restored_receipt = InstallReceipt::load_from_adapter(&sys, &out1.install_dir)
        .expect("load restored receipt")
        .expect("receipt exists");
    assert_eq!(restored_receipt.version, "1.0.0");
}

#[test]
fn cancellation_during_extraction_triggers_rollback() {
    let sys = StubSystem::new();
    let engine = InstallEngine::new(&sys);
    let cancel = CancellationToken::new();
    let manifest = sample_manifest("1.0.0");
    let mut payload = StubPayload::new(&sys, manifest.clone(), "v1");
    payload.cancel_after_component = Some(("core".to_owned(), cancel.clone()));

    let err = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &cancel,
        )
        .expect_err("expected cancelled error");
    assert!(matches!(err, InstallerError::Cancelled));
    assert_eq!(err.exit_code(), ExitCode::Cancelled);

    let install_dir = engine.resolve_install_dir(&manifest, InstallScope::PerUser, None);
    assert!(!sys.path_exists(&install_dir.join("bin/demo.exe")));
}

#[test]
fn preflight_blocks_running_process_low_disk_and_missing_elevation() {
    let sys = StubSystem::new();
    let engine = InstallEngine::new(&sys);
    let cancel = CancellationToken::new();
    let manifest = sample_manifest("1.0.0");
    let payload = StubPayload::new(&sys, manifest.clone(), "v1");

    // 1. 运行中进程冲突拦截。
    sys.with_state(|s| s.running_processes.insert("demo.exe".to_owned()));
    let proc_err = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &cancel,
        )
        .expect_err("expected process running error");
    assert_eq!(proc_err.exit_code(), ExitCode::ProcessRunning);
    sys.with_state(|s| s.running_processes.clear());

    // 2. 磁盘空间不足拦截。
    sys.with_state(|s| s.available_space = 128);
    let disk_err = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &cancel,
        )
        .expect_err("expected insufficient disk space error");
    assert_eq!(disk_err.exit_code(), ExitCode::InsufficientDiskSpace);
    sys.with_state(|s| s.available_space = 1024 * 1024 * 1024);

    // 3. PerMachine 缺少管理员权限时触发提权重启并返回 ElevationRequired。
    let mut elev_req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    elev_req.scope = InstallScope::PerMachine;
    elev_req.allow_elevation = true;
    elev_req.elevation_args = vec!["--silent".to_owned()];
    let elev_err = engine
        .execute(elev_req, Some(&payload), &NoopProgressSink, &cancel)
        .expect_err("expected elevation required");
    assert_eq!(elev_err.exit_code(), ExitCode::ElevationRequired);
    assert_eq!(
        sys.with_state(|s| s.relaunch_calls.clone()),
        vec![vec!["--silent".to_owned()]]
    );

    // 4. Dry-run 模式不写入任何文件。
    let mut dry_req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    dry_req.dry_run = true;
    let dry_out = engine
        .execute(dry_req, Some(&payload), &NoopProgressSink, &cancel)
        .expect("dry run succeeds");
    assert!(dry_out.dry_run);
    assert!(!sys.path_exists(&dry_out.install_dir.join("bin/demo.exe")));
}

#[test]
fn runtime_cli_args_parses_flags_and_rejects_conflicts() {
    let args = RuntimeCliArgs::parse_args([
        "-S",
        "--dir",
        "/opt/myapp",
        "--scope=machine",
        "--components=core,cli",
        "--upgrade",
        "--no-shortcuts",
        "--no-path",
        "--dry-run",
        "--force",
        "--log",
        "/tmp/install.log",
        "--package=/tmp/app.upkg",
    ])
    .expect("parse cli args");

    assert!(args.silent);
    assert_eq!(args.dir, Some(PathBuf::from("/opt/myapp")));
    assert_eq!(args.scope, Some(InstallScope::PerMachine));
    assert_eq!(
        args.components,
        Some(vec!["core".to_owned(), "cli".to_owned()])
    );
    assert_eq!(args.action, Some(InstallAction::Upgrade));
    assert!(args.no_shortcuts);
    assert!(args.no_path);
    assert!(args.dry_run);
    assert!(args.force);
    assert_eq!(args.log, Some(PathBuf::from("/tmp/install.log")));
    assert_eq!(args.package, Some(PathBuf::from("/tmp/app.upkg")));

    // 冲突动作参数应报错并映射到 InvalidArguments 退出码。
    let err = RuntimeCliArgs::parse_args(["--uninstall", "--repair"])
        .expect_err("expected conflicting actions error");
    assert_eq!(err.exit_code(), ExitCode::InvalidArguments);
}

#[test]
fn theme_icon_png_base64_roundtrip_and_invalid_rejected() {
    let mut theme = ThemeSpec::default();
    assert_eq!(theme.icon_png_bytes().expect("empty icon"), None);

    let sample_png = [
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x01, 0x02, 0xFE, 0xFF,
    ];
    theme.set_icon_png_bytes(&sample_png);
    assert!(theme.icon_png_base64.is_some());
    assert_eq!(
        theme.icon_png_bytes().expect("decode png"),
        Some(sample_png.to_vec())
    );

    theme.icon_png_base64 = Some("not-valid-base64!!!".to_owned());
    let err = theme
        .icon_png_bytes()
        .expect_err("invalid base64 must fail");
    assert!(matches!(err, InstallerError::ManifestValidation(_)));
}

#[test]
fn legacy_receipt_without_data_and_cache_dirs_deserializes() {
    let legacy_json = r#"{
        "schema_version": 1,
        "app_id": "com.example.legacy",
        "app_name": "Legacy App",
        "version": "1.0.0",
        "scope": "per_user",
        "install_dir": "/virtual/legacy",
        "installed_components": ["core"],
        "installed_files": ["/virtual/legacy/app.exe"],
        "shortcuts": [],
        "path_entries": [],
        "file_associations": [],
        "registry_entries": [],
        "arp_registered": true,
        "uninstaller_path": "/virtual/legacy/uninstall.exe"
    }"#;
    let receipt: InstallReceipt =
        serde_json::from_str(legacy_json).expect("deserialize legacy receipt");
    assert_eq!(receipt.schema_version, 1);
    assert!(!receipt.owns_install_dir);
    assert!(receipt.storage_paths.is_empty());
    assert!(receipt.user_data_dirs().is_empty());
    assert!(receipt.regenerable_dirs().is_empty());
}

#[test]
fn uninstall_size_breakdown_arp_accuracy_and_selective_cleanup() {
    let sys = StubSystem::new();
    let engine = InstallEngine::new(&sys);
    let cancel = CancellationToken::new();

    let mut manifest = sample_manifest("1.0.0");
    manifest.storage_paths = vec![
        StoragePathSpec {
            path: "%APPDATA%/{app_id}/data".to_owned(),
            category: StorageCategory::UserData,
            cleanup_policy: CleanupPolicy::KeepByDefault,
            prune_empty_parent: false,
            match_glob: None,
        },
        StoragePathSpec {
            path: "%LOCALAPPDATA%/{app_id}/cache".to_owned(),
            category: StorageCategory::Cache,
            cleanup_policy: CleanupPolicy::RemoveByDefault,
            prune_empty_parent: false,
            match_glob: None,
        },
    ];
    // 将组件声明大小故意设为较小值，验证 ARP 以实际磁盘写入总大小为准。
    for comp in &mut manifest.components {
        comp.size_bytes = 64;
    }

    // 预置既有缓存目录与用户数据目录文件。
    let cache_dir = PathBuf::from("/virtual/users/alice/AppData/Local/io.unbound.demo/cache");
    let data_dir = PathBuf::from("/virtual/users/alice/AppData/Roaming/io.unbound.demo/data");
    sys.write_file(&cache_dir.join("tiles.bin"), &vec![0xAAu8; 4096])
        .expect("seed cache file");
    sys.write_file(&data_dir.join("profile.db"), &vec![0xBBu8; 8192])
        .expect("seed data file");

    let mut payload = StubPayload::new(&sys, manifest.clone(), "v1");
    payload.files_by_component.insert(
        "core".to_owned(),
        vec![("bin/demo.exe".to_owned(), vec![0x11u8; 10 * 1024])],
    );
    payload.files_by_component.insert(
        "cli".to_owned(),
        vec![("bin/demo-cli.exe".to_owned(), vec![0x22u8; 6 * 1024])],
    );

    let req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    let outcome = engine
        .execute(req, Some(&payload), &NoopProgressSink, &cancel)
        .expect("install succeeds");
    let receipt = outcome.receipt.expect("receipt persisted");
    assert_eq!(receipt.regenerable_dirs(), vec![cache_dir.clone()]);
    assert_eq!(receipt.user_data_dirs(), vec![data_dir.clone()]);
    assert!(receipt.owns_install_dir);
    let snapshot = receipt
        .manifest_snapshot
        .as_ref()
        .expect("manifest snapshot persisted");
    assert_eq!(snapshot.publisher, manifest.app.publisher);
    assert_eq!(snapshot.executable, manifest.app.executable);
    assert_eq!(
        snapshot.running_processes,
        manifest.install.running_processes
    );

    // 验证阶段 8 注册的 ARP 估算大小包含实际安装文件 + 既有缓存 + 既有数据目录（远大于声明的 128B）。
    let arp = sys
        .with_state(|s| {
            s.arp_entries
                .get(&(InstallScope::PerUser, manifest.app.id.clone()))
                .cloned()
        })
        .expect("arp registered");
    assert!(
        arp.estimated_size_kb >= 28,
        "expected ARP size >= 28 KiB (16 KiB app + 4 KiB cache + 8 KiB data), got {} KiB",
        arp.estimated_size_kb
    );

    // 验证卸载前分类体积统计与 total_selected_bytes。
    let breakdown = engine
        .calculate_uninstall_sizes(&outcome.install_dir)
        .expect("calculate uninstall sizes");
    assert_eq!(breakdown.app_dir, outcome.install_dir);
    assert!(breakdown.app_bytes >= 16 * 1024);
    assert_eq!(breakdown.cache_bytes, 4096);
    assert_eq!(breakdown.data_bytes, 8192);
    assert_eq!(
        breakdown.total_selected_bytes(false, false),
        breakdown.app_bytes
    );
    assert_eq!(
        breakdown.total_selected_bytes(true, false),
        breakdown.app_bytes + 4096
    );
    assert_eq!(
        breakdown.total_selected_bytes(true, true),
        breakdown.app_bytes + 4096 + 8192
    );

    // 默认卸载请求（remove_cache=true, remove_data=false）：清理缓存但保留用户数据。
    let default_uninstall =
        InstallRequest::for_manifest(manifest.clone(), InstallAction::Uninstall);
    assert!(default_uninstall.remove_cache);
    assert!(!default_uninstall.remove_data);
    engine
        .execute(default_uninstall, None, &NoopProgressSink, &cancel)
        .expect("default uninstall succeeds");
    assert!(!sys.path_exists(&cache_dir));
    assert!(sys.path_exists(&data_dir.join("profile.db")));

    // 重新安装后再执行 remove_data=true 的卸载，验证用户数据目录也被清理。
    sys.write_file(&cache_dir.join("tiles2.bin"), &vec![0xCCu8; 2048])
        .expect("reseed cache");
    let reinstall_req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    engine
        .execute(reinstall_req, Some(&payload), &NoopProgressSink, &cancel)
        .expect("reinstall succeeds");
    let mut full_uninstall = InstallRequest::for_manifest(manifest, InstallAction::Uninstall);
    full_uninstall.remove_cache = false;
    full_uninstall.remove_data = true;
    engine
        .execute(full_uninstall, None, &NoopProgressSink, &cancel)
        .expect("full uninstall succeeds");
    assert!(sys.path_exists(&cache_dir.join("tiles2.bin")));
    assert!(!sys.path_exists(&data_dir));
}

#[test]
fn detects_existing_custom_install_dir_via_arp_and_cross_scope() {
    let sys = StubSystem::new();
    sys.with_state(|s| s.elevated = true);
    let manifest_v1 = sample_manifest("1.0.0");
    let custom_dir = PathBuf::from("/virtual/custom/apps/DemoApp");
    let payload = StubPayload::new(&sys, manifest_v1.clone(), "v1");
    let cancel = CancellationToken::new();
    let engine = InstallEngine::new(&sys);

    // 1. 安装到非默认自定义目录（PerMachine 作用域）。
    let mut req = InstallRequest::for_manifest(manifest_v1, InstallAction::Install);
    req.scope = InstallScope::PerMachine;
    req.install_dir = Some(custom_dir.clone());
    engine
        .execute(req, Some(&payload), &NoopProgressSink, &cancel)
        .expect("custom dir install succeeds");

    // 2. 新版本不传 dir_override，在同作用域下通过 ARP 自动定位自定义路径。
    let manifest_v2 = sample_manifest("2.0.0");
    assert_eq!(
        engine.resolve_install_dir(&manifest_v2, InstallScope::PerMachine, None),
        custom_dir
    );

    // 3. 即使调用方默认以 PerUser 作用域探测，也能跨作用域回退查到 PerMachine 的既有安装收据。
    let detected = engine
        .detect_existing_install(&manifest_v2, InstallScope::PerUser, None)
        .expect("detect existing");
    match detected {
        ExistingInstallState::UpgradeAvailable {
            current,
            target,
            receipt,
        } => {
            assert_eq!(current.to_string(), "1.0.0");
            assert_eq!(target.to_string(), "2.0.0");
            assert_eq!(receipt.install_dir, custom_dir);
            assert_eq!(receipt.scope, InstallScope::PerMachine);
        }
        other => panic!("expected UpgradeAvailable via ARP lookup, got {other:?}"),
    }
}

struct RecordingStep {
    id: &'static str,
    phase: CustomStepPhase,
    log: Arc<Mutex<Vec<String>>>,
    fail_execute: bool,
}

impl CustomStep for RecordingStep {
    fn id(&self) -> &str {
        self.id
    }

    fn phase(&self) -> CustomStepPhase {
        self.phase
    }

    fn execute(&self, _ctx: &StepContext<'_>) -> Result<()> {
        self.log
            .lock()
            .expect("lock log")
            .push(format!("exec:{}", self.id));
        if self.fail_execute {
            return Err(InstallerError::System {
                operation: self.id.to_owned(),
                detail: "injected custom step failure".to_owned(),
            });
        }
        Ok(())
    }

    fn rollback(&self, _ctx: &StepContext<'_>) -> Result<()> {
        self.log
            .lock()
            .expect("lock log")
            .push(format!("rollback:{}", self.id));
        Ok(())
    }
}

#[test]
fn custom_steps_execute_in_phase_order_and_rollback_lifo_on_failure() {
    let sys = StubSystem::new();
    let manifest = sample_manifest("1.0.0");
    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let cancel = CancellationToken::new();
    let log = Arc::new(Mutex::new(Vec::<String>::new()));

    // 1. 全阶段正常执行（安装 + 卸载）。
    let engine = InstallEngine::new(&sys)
        .with_custom_step(Arc::new(RecordingStep {
            id: "pre-extract",
            phase: CustomStepPhase::PreExtract,
            log: Arc::clone(&log),
            fail_execute: false,
        }))
        .with_custom_step(Arc::new(RecordingStep {
            id: "post-extract",
            phase: CustomStepPhase::PostExtract,
            log: Arc::clone(&log),
            fail_execute: false,
        }))
        .with_custom_step(Arc::new(RecordingStep {
            id: "post-register",
            phase: CustomStepPhase::PostRegister,
            log: Arc::clone(&log),
            fail_execute: false,
        }))
        .with_custom_step(Arc::new(RecordingStep {
            id: "pre-uninstall",
            phase: CustomStepPhase::PreUninstall,
            log: Arc::clone(&log),
            fail_execute: false,
        }))
        .with_custom_step(Arc::new(RecordingStep {
            id: "post-uninstall",
            phase: CustomStepPhase::PostUninstall,
            log: Arc::clone(&log),
            fail_execute: false,
        }));

    let req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    engine
        .execute(req, Some(&payload), &NoopProgressSink, &cancel)
        .expect("install with custom steps succeeds");
    let uninst = InstallRequest::for_manifest(manifest.clone(), InstallAction::Uninstall);
    engine
        .execute(uninst, None, &NoopProgressSink, &cancel)
        .expect("uninstall with custom steps succeeds");

    assert_eq!(
        *log.lock().expect("lock log"),
        vec![
            "exec:pre-extract",
            "exec:post-extract",
            "exec:post-register",
            "exec:pre-uninstall",
            "exec:post-uninstall",
        ]
    );

    // 2. PostRegister 失败时，已执行的 PostExtract 与 PreExtract 按严格 LIFO 逆序回滚。
    log.lock().expect("lock log").clear();
    let failing_engine = InstallEngine::new(&sys)
        .with_custom_step(Arc::new(RecordingStep {
            id: "step-1",
            phase: CustomStepPhase::PreExtract,
            log: Arc::clone(&log),
            fail_execute: false,
        }))
        .with_custom_step(Arc::new(RecordingStep {
            id: "step-2",
            phase: CustomStepPhase::PostExtract,
            log: Arc::clone(&log),
            fail_execute: false,
        }))
        .with_custom_step(Arc::new(RecordingStep {
            id: "step-3-boom",
            phase: CustomStepPhase::PostRegister,
            log: Arc::clone(&log),
            fail_execute: true,
        }));

    let req2 = InstallRequest::for_manifest(manifest, InstallAction::Install);
    let err = failing_engine
        .execute(req2, Some(&payload), &NoopProgressSink, &cancel)
        .expect_err("must fail on step-3-boom");
    assert!(err.to_string().contains("injected custom step failure"));
    assert_eq!(
        *log.lock().expect("lock log"),
        vec![
            "exec:step-1",
            "exec:step-2",
            "exec:step-3-boom",
            "rollback:step-2",
            "rollback:step-1",
        ]
    );
}

#[test]
fn detects_and_closes_running_app_executable_automatically() {
    let sys = StubSystem::new();
    let mut manifest = sample_manifest("1.0.0");
    manifest.install.running_processes.clear();
    sys.with_state(|s| {
        s.running_processes.insert("demo.exe".to_owned());
    });

    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let cancel = CancellationToken::new();
    let engine = InstallEngine::new(&sys);

    let req_block = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    let err = engine
        .execute(req_block, Some(&payload), &NoopProgressSink, &cancel)
        .expect_err("running executable must block install");
    assert!(
        matches!(err, InstallerError::ProcessRunning(ref list) if list == &vec!["demo.exe".to_owned()])
    );

    let mut req_close = InstallRequest::for_manifest(manifest, InstallAction::Install);
    req_close.close_running_processes = true;
    engine
        .execute(req_close, Some(&payload), &NoopProgressSink, &cancel)
        .expect("install succeeds after terminating running app");
    assert!(sys.with_state(|s| s.running_processes.is_empty()));
}

#[test]
fn nested_data_and_cache_dirs_are_disjoint_and_uninstall_cleans_ancestors() {
    let sys = StubSystem::new();
    let mut manifest = sample_manifest("1.0.0");
    manifest.storage_paths = vec![
        StoragePathSpec {
            path: "{install_dir}/data".to_owned(),
            category: StorageCategory::UserData,
            cleanup_policy: CleanupPolicy::KeepByDefault,
            prune_empty_parent: false,
            match_glob: None,
        },
        StoragePathSpec {
            path: "{install_dir}/data/cache".to_owned(),
            category: StorageCategory::Cache,
            cleanup_policy: CleanupPolicy::RemoveByDefault,
            prune_empty_parent: false,
            match_glob: None,
        },
    ];

    let mut payload = StubPayload::new(&sys, manifest.clone(), "v1");
    payload.files_by_component.insert(
        "core".to_owned(),
        vec![
            ("demo.exe".to_owned(), vec![0x11u8; 4096]),
            ("runtime/ffmpeg/avcodec.dll".to_owned(), vec![0x22u8; 8192]),
        ],
    );

    let cancel = CancellationToken::new();
    let engine = InstallEngine::new(&sys);
    let req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    let outcome = engine
        .execute(req, Some(&payload), &NoopProgressSink, &cancel)
        .expect("install succeeds");

    let data_dir = outcome.install_dir.join("data");
    let cache_dir = data_dir.join("cache");
    sys.write_file(&data_dir.join("user.db"), &vec![0xAAu8; 3000])
        .expect("seed user data");
    sys.write_file(&cache_dir.join("thumb.bin"), &vec![0xBBu8; 5000])
        .expect("seed cache");

    let breakdown = engine
        .calculate_uninstall_sizes(&outcome.install_dir)
        .expect("calculate disjoint sizes");
    assert_eq!(breakdown.cache_bytes, 5000);
    assert_eq!(breakdown.data_bytes, 3000);
    let installed_bytes: u64 = outcome
        .installed_files
        .iter()
        .map(|p| sys.read_file(p).expect("read installed file").len() as u64)
        .sum();
    let receipt_bytes = sys
        .read_file(&InstallReceipt::receipt_path(&outcome.install_dir))
        .expect("read receipt")
        .len() as u64;
    let uninst_bytes = sys
        .read_file(&outcome.install_dir.join("uninstall.exe"))
        .expect("read uninstaller")
        .len() as u64;
    assert_eq!(
        breakdown.app_bytes,
        installed_bytes + receipt_bytes + uninst_bytes
    );

    let uninst = InstallRequest::for_manifest(manifest, InstallAction::Uninstall);
    engine
        .execute(uninst, None, &NoopProgressSink, &cancel)
        .expect("uninstall succeeds");
    assert!(!sys.is_dir(&outcome.install_dir.join("runtime")));
    assert!(!sys.path_exists(&cache_dir));
    assert!(sys.path_exists(&data_dir.join("user.db")));
}

#[test]
fn manifest_v2_validates_storage_categories_shared_guards_and_unknown_env_vars() {
    let valid_toml = r#"
schema_version = 2

[app]
id = "com.example.v2"
name = "Example V2"
version = "2.0.0"
publisher = "ExampleOrg"
executable = "app.exe"

[install]
storage_pointer_file = "%LOCALAPPDATA%/{publisher}/{app_id}/.pointers.json"
install_dir_cleanup_globs = ["*.old", "*.bak"]

[[components]]
id = "core"
name = "Core"
required = true

[[storage_paths]]
path = "%LOCALAPPDATA%/{publisher}/data"
category = "user_data"

[[storage_paths]]
path = "%LOCALAPPDATA%/{publisher}/config"
category = "config"

[[storage_paths]]
path = "%LOCALAPPDATA%/{publisher}/cache"
category = "cache"

[[storage_paths]]
path = "%LOCALAPPDATA%/{publisher}/logs"
category = "logs"
prune_empty_parent = true

[[storage_paths]]
path = "%LOCALAPPDATA%/{publisher}/crash"
category = "crash_dumps"

[[storage_paths]]
path = "%LOCALAPPDATA%/{publisher}/updates"
category = "updates"

[[storage_paths]]
path = "%LOCALAPPDATA%/{publisher}/runtime"
category = "runtime"

[[storage_paths]]
path = "%TEMP%/{app_id}-tmp"
category = "temp"

[[storage_paths]]
path = "%LOCALAPPDATA%/unbound-ui/instances"
category = "runtime"
match_glob = "dunting-*.json"

[[shortcuts]]
name = "Example V2"
target = "app.exe"
location = "desktop"
"#;

    let manifest = InstallerManifest::from_toml_str(valid_toml).expect("valid v2 manifest");
    assert_eq!(manifest.schema_version, 2);
    assert_eq!(manifest.storage_paths.len(), 9);
    // 校验省略 cleanup_policy 时按 category 自动推导安全默认策略。
    assert_eq!(
        manifest.storage_paths[0].cleanup_policy,
        CleanupPolicy::KeepByDefault
    );
    assert_eq!(
        manifest.storage_paths[1].cleanup_policy,
        CleanupPolicy::KeepByDefault
    );
    assert_eq!(
        manifest.storage_paths[2].cleanup_policy,
        CleanupPolicy::RemoveByDefault
    );
    assert!(manifest.shortcuts[0].default_enabled);
    assert!(manifest.shortcuts[0].optional);

    // 校验 {publisher} 变量展开。
    let sys = StubSystem::new();
    let ctx = VarContext::from_manifest(&manifest, Some(PathBuf::from("/opt/example")));
    assert_eq!(
        expand_template("%LOCALAPPDATA%/{publisher}/{app_id}", &ctx, &sys),
        "/virtual/users/alice/AppData/Local/ExampleOrg/com.example.v2"
    );

    // 校验无 match_glob 的跨应用共享目录必须被拦截。
    let mut bad_shared = manifest.clone();
    bad_shared.storage_paths.push(StoragePathSpec {
        path: "%APPDATA%\\unbound-ui".to_owned(),
        category: StorageCategory::Config,
        cleanup_policy: CleanupPolicy::KeepByDefault,
        prune_empty_parent: false,
        match_glob: None,
    });
    assert!(matches!(
        bad_shared.validate(),
        Err(InstallerError::ManifestValidation(_))
    ));

    // 校验宽泛通配符 "*" 对共享目录同样被拦截。
    let mut bad_broad_glob = manifest.clone();
    bad_broad_glob.storage_paths.push(StoragePathSpec {
        path: "%LOCALAPPDATA%/unbound-ui/instances".to_owned(),
        category: StorageCategory::Runtime,
        cleanup_policy: CleanupPolicy::RemoveByDefault,
        prune_empty_parent: false,
        match_glob: Some("*".to_owned()),
    });
    assert!(matches!(
        bad_broad_glob.validate(),
        Err(InstallerError::ManifestValidation(_))
    ));

    // 校验未知/拼写错误的 %VAR% 占位符必须被拦截。
    let mut bad_env = manifest;
    bad_env.storage_paths.push(StoragePathSpec {
        path: "%LOCALAPDATA%/typo/cache".to_owned(),
        category: StorageCategory::Cache,
        cleanup_policy: CleanupPolicy::RemoveByDefault,
        prune_empty_parent: false,
        match_glob: None,
    });
    assert!(matches!(
        bad_env.validate(),
        Err(InstallerError::ManifestValidation(_))
    ));
}

#[test]
fn legacy_v1_receipt_with_data_and_cache_dirs_migrates_readonly_with_owns_false() {
    let v1_json = r#"{
        "schema_version": 1,
        "app_id": "com.example.v1",
        "app_name": "Legacy V1",
        "version": "0.9.0",
        "scope": "per_user",
        "install_dir": "/virtual/apps/v1",
        "installed_components": ["core"],
        "installed_files": ["/virtual/apps/v1/app.exe"],
        "shortcuts": [],
        "path_entries": [],
        "file_associations": [],
        "registry_entries": [],
        "arp_registered": true,
        "uninstaller_path": "/virtual/apps/v1/uninstall.exe",
        "data_dirs": ["/virtual/data/v1"],
        "cache_dirs": ["/virtual/cache/v1"]
    }"#;

    let receipt: InstallReceipt = serde_json::from_str(v1_json).expect("deserialize v1 receipt");
    assert_eq!(receipt.schema_version, 1);
    assert!(!receipt.owns_install_dir);
    assert_eq!(
        receipt.user_data_dirs(),
        vec![PathBuf::from("/virtual/data/v1")]
    );
    assert_eq!(
        receipt.regenerable_dirs(),
        vec![PathBuf::from("/virtual/cache/v1")]
    );
    assert_eq!(receipt.storage_paths.len(), 2);
}

#[test]
fn path_ownership_budget_handles_bidirectional_nesting_and_storage_pointer_discovery() {
    let sys = StubSystem::new();
    let app_dir = PathBuf::from("/virtual/app");
    let data_dir = app_dir.join("data");
    let cache_dir = data_dir.join("cache");
    let custom_cache = PathBuf::from("/virtual/custom_disk/cache");
    let nested_user_inside_cache = custom_cache.join("pinned_user");

    sys.write_file(&app_dir.join("app.exe"), &vec![1u8; 1000])
        .expect("seed app.exe");
    sys.write_file(&data_dir.join("db.sqlite"), &vec![2u8; 2000])
        .expect("seed data");
    sys.write_file(&cache_dir.join("thumb.bin"), &vec![3u8; 3000])
        .expect("seed nested cache");
    sys.write_file(&custom_cache.join("blobs.bin"), &vec![4u8; 4000])
        .expect("seed custom cache");
    sys.write_file(&nested_user_inside_cache.join("save.dat"), &vec![5u8; 5000])
        .expect("seed data inside cache");

    // 覆盖 cache ⊂ data ⊂ app 与 data ⊂ cache 双向嵌套。
    let mut budget = PathOwnershipBudget::new();
    budget.add_path(&app_dir, OwnershipBucket::App);
    budget.add_storage_paths(&[
        ResolvedStoragePath {
            path: data_dir.clone(),
            category: StorageCategory::UserData,
            cleanup_policy: CleanupPolicy::KeepByDefault,
            prune_empty_parent: false,
            match_glob: None,
        },
        ResolvedStoragePath {
            path: cache_dir.clone(),
            category: StorageCategory::Cache,
            cleanup_policy: CleanupPolicy::RemoveByDefault,
            prune_empty_parent: false,
            match_glob: None,
        },
        ResolvedStoragePath {
            path: custom_cache.clone(),
            category: StorageCategory::Cache,
            cleanup_policy: CleanupPolicy::RemoveByDefault,
            prune_empty_parent: false,
            match_glob: None,
        },
        ResolvedStoragePath {
            path: nested_user_inside_cache.clone(),
            category: StorageCategory::UserData,
            cleanup_policy: CleanupPolicy::KeepByDefault,
            prune_empty_parent: false,
            match_glob: None,
        },
    ]);

    let summary = budget.compute(&sys);
    assert_eq!(summary.app.bytes, 1000);
    assert_eq!(summary.user_data_bytes(), 2000 + 5000);
    assert_eq!(summary.regenerable_bytes(), 3000 + 4000);
    assert_eq!(summary.total_bytes(), 15000);

    // 验证运行期 StoragePointerFile 写入后可被 calculate_uninstall_sizes 自动发现并合并统计。
    let pointer_path = PathBuf::from("/virtual/pointers/app-pointers.json");
    let pointer_doc = StoragePointerFile {
        schema_version: STORAGE_POINTER_SCHEMA_VERSION,
        entries: vec![StoragePathSpec {
            path: custom_cache.to_string_lossy().into_owned(),
            category: StorageCategory::Cache,
            cleanup_policy: CleanupPolicy::RemoveByDefault,
            prune_empty_parent: false,
            match_glob: None,
        }],
    };
    let pointer_bytes = serde_json::to_vec_pretty(&pointer_doc).expect("serialize pointer");
    sys.write_file(&pointer_path, &pointer_bytes)
        .expect("write pointer file");

    let mut manifest = sample_manifest("1.0.0");
    manifest.install.storage_pointer_file = Some(pointer_path.to_string_lossy().into_owned());
    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let engine = InstallEngine::new(&sys);
    let cancel = CancellationToken::new();
    let outcome = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &cancel,
        )
        .expect("install with pointer file");

    let breakdown = engine
        .calculate_uninstall_sizes(&outcome.install_dir)
        .expect("calculate sizes with pointer file");
    assert_eq!(breakdown.cache_bytes, 4000 + 5000);
}

#[test]
fn protected_registry_key_guards_system_roots_and_allows_app_subkeys() {
    // 系统公共根键与受保护共享容器必须被拦截，绝不可删除。
    for protected in [
        "",
        "Software",
        "SOFTWARE\\",
        "Software\\Microsoft",
        "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
        "Software\\Classes",
        "Software\\Classes\\*",
        "Software\\Classes\\Directory",
        "Software\\Classes\\Folder",
        "Software\\Classes\\Applications",
        "Software\\RegisteredApplications",
        "System\\CurrentControlSet\\Control\\Session Manager\\Environment",
    ] {
        assert!(
            crate::is_protected_registry_key(protected),
            "expected registry key '{protected}' to be protected"
        );
    }

    // 应用专属子键允许在变空后安全回收。
    for allowed in [
        "Software\\Unbound",
        "Software\\Unbound\\DemoApp",
        "Software\\Classes\\.demo",
        "Software\\Classes\\Demo.Document\\shell\\open\\command",
    ] {
        assert!(
            !crate::is_protected_registry_key(allowed),
            "expected registry key '{allowed}' to be removable when empty"
        );
    }
}

#[test]
fn runtime_cli_parses_uninstall_relay_and_cleanup_orphan_flags() {
    let relay = RuntimeCliArgs::parse_args([
        "--uninstall-relay",
        "4242",
        "C:\\Apps\\Demo\\uninstall.exe",
        "--uninstall",
        "--dir",
        "C:\\Apps\\Demo",
    ])
    .expect("parse --uninstall-relay");
    assert_eq!(
        relay.uninstall_relay,
        Some((4242, PathBuf::from("C:\\Apps\\Demo\\uninstall.exe")))
    );
    assert_eq!(relay.action, Some(InstallAction::Uninstall));
    assert_eq!(relay.dir, Some(PathBuf::from("C:\\Apps\\Demo")));

    let orphan = RuntimeCliArgs::parse_args([
        "--cleanup-orphan",
        "9001",
        "C:\\Temp\\orphan.exe",
        "--cleanup-dir",
        "C:\\Apps\\Demo",
    ])
    .expect("parse --cleanup-orphan");
    assert_eq!(
        orphan.cleanup_orphan,
        Some((9001, PathBuf::from("C:\\Temp\\orphan.exe")))
    );
    assert_eq!(orphan.cleanup_dir, Some(PathBuf::from("C:\\Apps\\Demo")));

    // 非法 PID 必须返回参数错误。
    assert!(matches!(
        RuntimeCliArgs::parse_args(["--uninstall-relay", "not-a-pid", "x.exe"]),
        Err(InstallerError::InvalidArguments(_))
    ));
    assert!(matches!(
        RuntimeCliArgs::parse_args(["--cleanup-orphan", "42"]),
        Err(InstallerError::InvalidArguments(_))
    ));
}

#[test]
fn install_writes_pure_stub_uninstaller_when_payload_reports_stub_size() {
    let sys = StubSystem::new();
    let current_exe = sys.current_executable().expect("current exe");
    // 模拟带内嵌 UPKG 载荷的安装包：前 16 字节为纯 Stub，后 64 字节为打包载荷。
    let mut bundled = b"PURE_STUB_HEADER".to_vec();
    bundled.extend_from_slice(&[0xABu8; 64]);
    sys.write_file(&current_exe, &bundled)
        .expect("seed bundled installer exe");

    let manifest = sample_manifest("1.0.0");
    let mut payload = StubPayload::new(&sys, manifest.clone(), "v1");
    payload.stub_size = Some(16);

    let engine = InstallEngine::new(&sys);
    let outcome = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install with pure stub truncation");

    let installed_uninstaller = outcome.install_dir.join("uninstall.exe");
    let written = sys
        .read_file(&installed_uninstaller)
        .expect("read truncated uninstaller");
    assert_eq!(written, b"PURE_STUB_HEADER");

    // 校验收据同步落盘了完整的 manifest_snapshot。
    let receipt = InstallReceipt::load_from_adapter(&sys, &outcome.install_dir)
        .expect("load receipt")
        .expect("receipt exists");
    let snapshot = receipt
        .manifest_snapshot
        .expect("manifest_snapshot populated");
    assert_eq!(snapshot.executable, "bin/demo.exe");
    assert_eq!(snapshot.publisher, "Unbound Labs");
}

#[test]
fn parse_loose_semver_handles_pe_cli_and_arp_formats() {
    use crate::engine::parse_loose_semver;

    assert_eq!(
        parse_loose_semver("0.1.30"),
        Some(semver::Version::new(0, 1, 30))
    );
    assert_eq!(
        parse_loose_semver("v0.1.30"),
        Some(semver::Version::new(0, 1, 30))
    );
    assert_eq!(
        parse_loose_semver("dunting 0.1.30\n"),
        Some(semver::Version::new(0, 1, 30))
    );
    assert_eq!(
        parse_loose_semver("0.1.30.0"),
        Some(semver::Version::new(0, 1, 30))
    );
    assert_eq!(
        parse_loose_semver("MyApp (v2.3.4-rc.1)"),
        Some(semver::Version::parse("2.3.4-rc.1").unwrap())
    );
    assert_eq!(parse_loose_semver("0.0.0.0"), None);
    assert_eq!(parse_loose_semver("no version here"), None);
}

#[test]
fn cli_parses_dual_shortcut_and_uninstall_cleanup_flags() {
    let args = RuntimeCliArgs::parse_args([
        "--silent",
        "--no-desktop-shortcut",
        "--start-menu-shortcut",
        "--uninstall",
        "--remove-data",
        "--keep-cache",
        "--remove-categories",
        "cache, logs, temp",
    ])
    .expect("parse dual shortcut and cleanup flags");
    assert!(args.silent);
    assert_eq!(args.desktop_shortcut, Some(false));
    assert_eq!(args.start_menu_shortcut, Some(true));
    assert!(args.remove_data);
    assert!(args.keep_cache);
    assert_eq!(
        args.remove_categories,
        Some(vec![
            StorageCategory::Cache,
            StorageCategory::Logs,
            StorageCategory::Temp,
        ])
    );

    let eq_args = RuntimeCliArgs::parse_args([
        "--desktop-shortcut",
        "--no-start-menu-shortcut",
        "--remove-categories=user_data,config",
    ])
    .expect("parse equals form");
    assert_eq!(eq_args.desktop_shortcut, Some(true));
    assert_eq!(eq_args.start_menu_shortcut, Some(false));
    assert_eq!(
        eq_args.remove_categories,
        Some(vec![StorageCategory::UserData, StorageCategory::Config])
    );

    let invalid = RuntimeCliArgs::parse_args(["--remove-categories", "nonexistent"]);
    assert!(invalid.is_err());
}

#[test]
fn upgrade_removes_unchecked_shortcuts_and_rolls_back_on_failure() {
    let sys = StubSystem::new();
    let mut manifest = sample_manifest("1.0.0");
    manifest.shortcuts = vec![
        ShortcutSpec {
            name: "Demo App".to_owned(),
            target: "bin/demo.exe".to_owned(),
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
            component: Some("core".to_owned()),
            default_enabled: true,
            optional: true,
        },
        ShortcutSpec {
            name: "Demo App".to_owned(),
            target: "bin/demo.exe".to_owned(),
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
            component: Some("core".to_owned()),
            default_enabled: true,
            optional: true,
        },
    ];

    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let engine = InstallEngine::new(&sys);
    let sink = NoopProgressSink;
    let cancel = CancellationToken::new();

    // 1. 首次安装同时创建开始菜单与桌面双快捷方式。
    let install_req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    assert!(install_req.create_start_menu_shortcuts);
    assert!(install_req.create_desktop_shortcuts);
    let outcome = engine
        .execute(install_req, Some(&payload), &sink, &cancel)
        .expect("initial install");
    let receipt = outcome.receipt.expect("receipt created");
    assert_eq!(receipt.shortcuts.len(), 2);
    let desktop_lnk = receipt
        .shortcuts
        .iter()
        .find(|p| p.to_string_lossy().contains("Desktop"))
        .expect("desktop shortcut")
        .clone();
    let start_menu_lnk = receipt
        .shortcuts
        .iter()
        .find(|p| p.to_string_lossy().contains("StartMenu"))
        .expect("start menu shortcut")
        .clone();
    assert!(sys.path_exists(&desktop_lnk));
    assert!(sys.path_exists(&start_menu_lnk));

    // 2. Upgrade 取消桌面快捷方式并注入后续注册表写入失败，验证 LIFO 回滚还原被删的旧桌面快捷方式。
    let mut manifest_v2 = manifest.clone();
    manifest_v2.app.version = "2.0.0".to_owned();
    let payload_v2 = StubPayload::new(&sys, manifest_v2.clone(), "v2");
    let mut failing_upgrade =
        InstallRequest::for_manifest(manifest_v2.clone(), InstallAction::Upgrade);
    failing_upgrade.create_desktop_shortcuts = false;
    failing_upgrade.create_start_menu_shortcuts = true;
    sys.state.lock().expect("lock").fail_on_registry_value = Some("InstallDir".to_owned());
    let err = engine
        .execute(failing_upgrade, Some(&payload_v2), &sink, &cancel)
        .expect_err("upgrade should fail on injected registry error");
    assert!(matches!(err, InstallerError::System { .. }));
    assert!(
        sys.path_exists(&desktop_lnk),
        "LIFO rollback must restore removed desktop shortcut"
    );
    assert!(sys.path_exists(&start_menu_lnk));

    // 3. 再次 Upgrade 取消桌面快捷方式且不注入故障，验证桌面快捷方式被差量删除、开始菜单快捷方式保留。
    sys.state.lock().expect("lock").fail_on_registry_value = None;
    let mut upgrade_req = InstallRequest::for_manifest(manifest_v2, InstallAction::Upgrade);
    upgrade_req.create_desktop_shortcuts = false;
    upgrade_req.create_start_menu_shortcuts = true;
    let upgraded = engine
        .execute(upgrade_req, Some(&payload_v2), &sink, &cancel)
        .expect("upgrade succeeds");
    assert!(!sys.path_exists(&desktop_lnk));
    assert!(sys.path_exists(&start_menu_lnk));
    let upgraded_receipt = upgraded.receipt.expect("upgraded receipt");
    assert_eq!(upgraded_receipt.shortcuts, vec![start_menu_lnk]);
}

#[test]
fn uninstall_remove_categories_filters_exact_categories() {
    let sys = StubSystem::new();
    let mut manifest = sample_manifest("1.0.0");
    manifest.storage_paths = vec![
        StoragePathSpec {
            path: "/virtual/cache_dir".to_owned(),
            category: StorageCategory::Cache,
            cleanup_policy: CleanupPolicy::RemoveByDefault,
            prune_empty_parent: false,
            match_glob: None,
        },
        StoragePathSpec {
            path: "/virtual/logs_dir".to_owned(),
            category: StorageCategory::Logs,
            cleanup_policy: CleanupPolicy::RemoveByDefault,
            prune_empty_parent: false,
            match_glob: None,
        },
        StoragePathSpec {
            path: "/virtual/data_dir".to_owned(),
            category: StorageCategory::UserData,
            cleanup_policy: CleanupPolicy::KeepByDefault,
            prune_empty_parent: false,
            match_glob: None,
        },
    ];

    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let engine = InstallEngine::new(&sys);
    let sink = NoopProgressSink;
    let cancel = CancellationToken::new();

    let install_req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    engine
        .execute(install_req, Some(&payload), &sink, &cancel)
        .expect("install");

    sys.create_dir_all(Path::new("/virtual/cache_dir")).unwrap();
    sys.write_file(Path::new("/virtual/cache_dir/c.bin"), b"CACHE")
        .unwrap();
    sys.create_dir_all(Path::new("/virtual/logs_dir")).unwrap();
    sys.write_file(Path::new("/virtual/logs_dir/app.log"), b"LOG")
        .unwrap();
    sys.create_dir_all(Path::new("/virtual/data_dir")).unwrap();
    sys.write_file(Path::new("/virtual/data_dir/db.sqlite"), b"DATA")
        .unwrap();

    let mut uninstall_req = InstallRequest::for_manifest(manifest, InstallAction::Uninstall);
    uninstall_req.remove_categories = Some(vec![StorageCategory::Logs]);
    engine
        .execute(uninstall_req, None, &sink, &cancel)
        .expect("uninstall with explicit remove_categories");

    assert!(!sys.path_exists(Path::new("/virtual/logs_dir")));
    assert!(sys.path_exists(Path::new("/virtual/cache_dir/c.bin")));
    assert!(sys.path_exists(Path::new("/virtual/data_dir/db.sqlite")));
}

#[test]
fn shortcut_spec_schema_v2_backward_compat_and_validation() {
    // 1. 不包含任何新增可选字段的旧版 v2 TOML 应完全向后兼容反序列化。
    let legacy_toml = r#"
schema_version = 2

[app]
id = "com.example.legacy"
name = "Legacy App"
version = "1.0.0"
publisher = "Example"
executable = "bin/app.exe"

[[components]]
id = "core"
name = "Core"
required = true

[[shortcuts]]
name = "Legacy App"
target = "bin/app.exe"
location = "desktop"
"#;
    let parsed_legacy =
        InstallerManifest::from_toml_str(legacy_toml).expect("legacy v2 manifest parses");
    assert_eq!(parsed_legacy.shortcuts.len(), 1);
    let s = &parsed_legacy.shortcuts[0];
    assert_eq!(s.app_user_model_id, None);
    assert_eq!(s.icon_index, 0);
    assert_eq!(s.working_dir, None);
    assert!(s.categories.is_empty());
    assert_eq!(s.startup_wm_class, None);
    assert!(!s.terminal);

    // 2. 包含全部新增可选字段的新版 v2 TOML 应准确解析。
    let full_toml = r#"
schema_version = 2

[app]
id = "com.example.full"
name = "Full App"
version = "2.0.0"
publisher = "Example"
executable = "bin/app.exe"
icon = "assets/app.ico"

[[components]]
id = "core"
name = "Core"
required = true

[[shortcuts]]
name = "Full App"
target = "bin/app.exe"
location = "desktop"
app_user_model_id = "Example.FullApp.Desktop"
icon_index = 2
working_dir = "{install_dir}/bin"
categories = ["AudioVideo", "Utility"]
startup_wm_class = "full-app"
terminal = true
"#;
    let parsed_full = InstallerManifest::from_toml_str(full_toml).expect("full v2 manifest parses");
    let sf = &parsed_full.shortcuts[0];
    assert_eq!(
        sf.app_user_model_id.as_deref(),
        Some("Example.FullApp.Desktop")
    );
    assert_eq!(sf.icon_index, 2);
    assert_eq!(sf.working_dir.as_deref(), Some("{install_dir}/bin"));
    assert_eq!(sf.categories, vec!["AudioVideo", "Utility"]);
    assert_eq!(sf.startup_wm_class.as_deref(), Some("full-app"));
    assert!(sf.terminal);

    // 3. 非法快捷方式名称、路径穿越、前后空白/尾点与 Windows 保留设备名均应被 validate() 拦截。
    let bad_names = [
        "",
        "   ",
        " Leading",
        "Trailing ",
        "TrailingDot.",
        "..",
        "foo/../bar",
        "bad/slash",
        r"bad\backslash",
        "bad:colon",
        "bad*star",
        "bad?question",
        "bad\"quote",
        "bad<lt",
        "bad>gt",
        "bad|pipe",
        "CON",
        "nul",
        "COM1",
        "Lpt9.extra",
        "AUX.lnk",
    ];
    for bad in bad_names {
        let mut m = parsed_legacy.clone();
        m.shortcuts[0].name = bad.to_owned();
        assert!(
            m.validate().is_err(),
            "shortcut name '{bad}' should be rejected by validate()"
        );
    }

    // 4. 非法 AUMID 与超长 AUMID 也应被拦截。
    let mut bad_aumid = parsed_full.clone();
    bad_aumid.shortcuts[0].app_user_model_id = Some("has space".to_owned());
    assert!(bad_aumid.validate().is_err());

    let mut long_aumid = parsed_full.clone();
    long_aumid.shortcuts[0].app_user_model_id = Some("a".repeat(129));
    assert!(long_aumid.validate().is_err());

    assert_eq!(derive_default_aumid("com.example.demo"), "com.example.demo");
    assert_eq!(derive_default_aumid(&"x".repeat(150)).len(), 128);
}

#[test]
fn cli_rejects_mutually_exclusive_shortcut_flags() {
    assert!(RuntimeCliArgs::parse_args(["--desktop-shortcut", "--no-desktop-shortcut"]).is_err());
    assert!(RuntimeCliArgs::parse_args(["--no-desktop-shortcut", "--desktop-shortcut"]).is_err());
    assert!(
        RuntimeCliArgs::parse_args(["--start-menu-shortcut", "--no-start-menu-shortcut"]).is_err()
    );
    assert!(
        RuntimeCliArgs::parse_args(["--no-start-menu-shortcut", "--start-menu-shortcut"]).is_err()
    );

    // 重复相同标志幂等；--no-shortcuts 与单侧显式覆盖组合保持合法。
    let ok = RuntimeCliArgs::parse_args([
        "--no-shortcuts",
        "--start-menu-shortcut",
        "--start-menu-shortcut",
    ])
    .expect("override after --no-shortcuts should remain valid");
    assert!(ok.no_shortcuts);
    assert_eq!(ok.start_menu_shortcut, Some(true));
    assert_eq!(ok.desktop_shortcut, None);
}

#[test]
fn resolve_shortcut_defaults_enforces_non_resurrection_and_legacy_transition() {
    let sys = StubSystem::new();
    let mut manifest = sample_manifest("2.0.0");
    manifest.shortcuts = vec![
        ShortcutSpec {
            name: "Demo App".to_owned(),
            target: "bin/demo.exe".to_owned(),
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
            component: Some("core".to_owned()),
            default_enabled: true,
            optional: true,
        },
        ShortcutSpec {
            name: "Demo App".to_owned(),
            target: "bin/demo.exe".to_owned(),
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
            component: Some("core".to_owned()),
            default_enabled: true,
            optional: true,
        },
    ];

    let desktop_lnk = PathBuf::from("/virtual/Desktop/Demo App.lnk");
    let start_lnk = PathBuf::from("/virtual/StartMenu/Demo App/Demo App.lnk");
    sys.write_file(&desktop_lnk, b"lnk").unwrap();
    sys.write_file(&start_lnk, b"lnk").unwrap();

    let mut receipt = InstallReceipt {
        schema_version: CURRENT_SCHEMA_VERSION,
        app_id: manifest.app.id.clone(),
        app_name: manifest.app.name.clone(),
        version: "1.0.0".to_owned(),
        scope: InstallScope::PerUser,
        install_dir: PathBuf::from("/virtual/install"),
        installed_components: vec!["core".to_owned()],
        installed_files: Vec::new(),
        shortcuts: vec![desktop_lnk.clone(), start_lnk.clone()],
        shortcut_locations_offered: vec![
            ShortcutLocation::StartMenuProgramFolder,
            ShortcutLocation::Desktop,
        ],
        path_entries: Vec::new(),
        file_associations: Vec::new(),
        registry_entries: Vec::new(),
        created_registry_keys: Vec::new(),
        arp_registered: true,
        uninstaller_path: None,
        owns_install_dir: true,
        storage_paths: Vec::new(),
        storage_pointer_file: None,
        install_dir_cleanup_globs: Vec::new(),
        manifest_snapshot: None,
    };

    // 1. 磁盘仍存在 -> 继承 true。
    let both_present = resolve_shortcut_defaults(
        &manifest,
        InstallAction::Upgrade,
        Some(&receipt),
        &sys,
        ShortcutResolveMode::Silent,
    );
    assert!(both_present.desktop);
    assert!(both_present.start_menu);

    // 2. 用户手动从桌面删除图标 -> GUI 与静默模式均不复活（false），开始菜单仍保持 true。
    sys.remove_file(&desktop_lnk).unwrap();
    let gui_deleted = resolve_shortcut_defaults(
        &manifest,
        InstallAction::Upgrade,
        Some(&receipt),
        &sys,
        ShortcutResolveMode::Interactive,
    );
    let silent_deleted = resolve_shortcut_defaults(
        &manifest,
        InstallAction::Repair,
        Some(&receipt),
        &sys,
        ShortcutResolveMode::Silent,
    );
    assert!(!gui_deleted.desktop);
    assert!(gui_deleted.start_menu);
    assert!(!silent_deleted.desktop);
    assert!(silent_deleted.start_menu);

    // 3. 上次安装已提供 desktop（在 shortcut_locations_offered 中）但用户主动取消（shortcuts 中无桌面路径）-> 继承 false。
    receipt.shortcuts = vec![start_lnk.clone()];
    let opt_out = resolve_shortcut_defaults(
        &manifest,
        InstallAction::Modify,
        Some(&receipt),
        &sys,
        ShortcutResolveMode::Interactive,
    );
    assert!(!opt_out.desktop);
    assert!(opt_out.start_menu);

    // 4. 历史旧收据缺失 shortcut_locations_offered 且无桌面路径 -> GUI 默认勾选，静默保守 false。
    receipt.shortcut_locations_offered.clear();
    let legacy_gui = resolve_shortcut_defaults(
        &manifest,
        InstallAction::Upgrade,
        Some(&receipt),
        &sys,
        ShortcutResolveMode::Interactive,
    );
    let legacy_silent = resolve_shortcut_defaults(
        &manifest,
        InstallAction::Upgrade,
        Some(&receipt),
        &sys,
        ShortcutResolveMode::Silent,
    );
    assert!(legacy_gui.desktop);
    assert!(legacy_gui.start_menu);
    assert!(!legacy_silent.desktop);
    assert!(legacy_silent.start_menu);
}

#[test]
fn optional_false_shortcuts_are_enforced_including_mixed_location() {
    let sys = StubSystem::new();
    let mut manifest = sample_manifest("1.0.0");
    manifest.app.icon = Some("assets/fallback.ico".to_owned());
    manifest.shortcuts = vec![
        ShortcutSpec {
            name: "Required Desktop".to_owned(),
            target: "bin/demo.exe".to_owned(),
            arguments: None,
            description: None,
            icon: None,
            icon_index: 3,
            working_dir: Some("bin".to_owned()),
            app_user_model_id: None,
            categories: vec!["Utility".to_owned()],
            startup_wm_class: Some("demo-app".to_owned()),
            terminal: false,
            location: ShortcutLocation::Desktop,
            component: Some("core".to_owned()),
            default_enabled: false,
            optional: false,
        },
        ShortcutSpec {
            name: "Optional Desktop".to_owned(),
            target: "bin/demo.exe".to_owned(),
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
            component: Some("core".to_owned()),
            default_enabled: true,
            optional: true,
        },
        ShortcutSpec {
            name: "Required StartMenu".to_owned(),
            target: "bin/demo.exe".to_owned(),
            arguments: None,
            description: None,
            icon: None,
            icon_index: 0,
            working_dir: None,
            app_user_model_id: Some("Custom.AUMID".to_owned()),
            categories: Vec::new(),
            startup_wm_class: None,
            terminal: false,
            location: ShortcutLocation::StartMenuProgramFolder,
            component: Some("core".to_owned()),
            default_enabled: false,
            optional: false,
        },
    ];

    assert_eq!(
        manifest.desktop_shortcut_requirement(None),
        ShortcutRequirement::Mixed
    );
    assert_eq!(
        manifest.start_menu_shortcut_requirement(None),
        ShortcutRequirement::AllRequired
    );

    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let engine = InstallEngine::new(&sys);
    let sink = NoopProgressSink;
    let cancel = CancellationToken::new();

    // 即使显式关闭桌面与开始菜单开关，optional = false 条目仍强制创建，optional = true 条目被跳过。
    let mut req = InstallRequest::for_manifest(manifest, InstallAction::Install);
    req.create_desktop_shortcuts = false;
    req.create_start_menu_shortcuts = false;
    let outcome = engine
        .execute(req, Some(&payload), &sink, &cancel)
        .expect("install with required shortcuts");
    let receipt = outcome.receipt.expect("receipt");

    assert_eq!(receipt.shortcuts.len(), 2);
    assert!(
        receipt
            .shortcuts
            .iter()
            .any(|p| p.ends_with("Required Desktop.lnk"))
    );
    assert!(
        !receipt
            .shortcuts
            .iter()
            .any(|p| p.ends_with("Optional Desktop.lnk"))
    );
    assert!(
        receipt
            .shortcuts
            .iter()
            .any(|p| p.ends_with("Required StartMenu.lnk"))
    );
    assert!(
        receipt
            .shortcut_locations_offered
            .contains(&ShortcutLocation::Desktop)
    );
    assert!(
        receipt
            .shortcut_locations_offered
            .contains(&ShortcutLocation::StartMenuProgramFolder)
    );

    // 验证图标回退 app.icon、icon_index、working_dir、默认派生 AUMID 与显式 AUMID。
    let req_desktop = sys.with_state(|s| {
        s.shortcuts
            .get(&PathBuf::from("/virtual/Desktop/Required Desktop.lnk"))
            .cloned()
            .expect("required desktop request recorded")
    });
    assert!(
        req_desktop
            .icon
            .as_ref()
            .is_some_and(|p| p.ends_with("assets/fallback.ico"))
    );
    assert_eq!(req_desktop.icon_index, 3);
    assert!(req_desktop.working_dir.ends_with("bin"));
    assert_eq!(
        req_desktop.app_user_model_id.as_deref(),
        Some("io.unbound.demo")
    );
    assert_eq!(req_desktop.categories, vec!["Utility"]);
    assert_eq!(req_desktop.startup_wm_class.as_deref(), Some("demo-app"));

    let req_start = sys.with_state(|s| {
        s.shortcuts
            .values()
            .find(|r| r.name == "Required StartMenu")
            .cloned()
            .expect("required start menu request recorded")
    });
    assert_eq!(req_start.app_user_model_id.as_deref(), Some("Custom.AUMID"));
    assert_eq!(
        sys.with_state(|s| s.shortcut_cache_refreshes.clone()),
        vec![InstallScope::PerUser]
    );
}

#[test]
fn upgrade_overwrite_backs_up_existing_shortcut_and_restores_original_bytes_on_rollback() {
    let sys = StubSystem::new();
    let mut manifest_v1 = sample_manifest("1.0.0");
    manifest_v1.shortcuts[0].arguments = Some("--v1-flag".to_owned());

    let payload_v1 = StubPayload::new(&sys, manifest_v1.clone(), "v1");
    let engine = InstallEngine::new(&sys);
    let sink = NoopProgressSink;
    let cancel = CancellationToken::new();

    let v1_out = engine
        .execute(
            InstallRequest::for_manifest(manifest_v1, InstallAction::Install),
            Some(&payload_v1),
            &sink,
            &cancel,
        )
        .expect("v1 install");
    let lnk_path = v1_out.receipt.expect("v1 receipt").shortcuts[0].clone();
    let original_bytes = sys.read_file(&lnk_path).expect("read v1 shortcut");
    assert!(String::from_utf8_lossy(&original_bytes).contains("--v1-flag"));

    // v2 修改快捷方式参数并在后续注册表阶段注入故障，验证被覆写的快捷方式通过 BackedUpFile 精确复原为 v1 内容。
    let mut manifest_v2 = sample_manifest("2.0.0");
    manifest_v2.shortcuts[0].arguments = Some("--v2-flag".to_owned());
    let payload_v2 = StubPayload::new(&sys, manifest_v2.clone(), "v2");
    sys.with_state(|s| {
        s.fail_on_registry_value = Some("InstallDir".to_owned());
    });

    let err = engine
        .execute(
            InstallRequest::for_manifest(manifest_v2, InstallAction::Upgrade),
            Some(&payload_v2),
            &sink,
            &cancel,
        )
        .expect_err("upgrade must fail on injected registry error");
    assert!(matches!(err, InstallerError::System { .. }));

    let restored_bytes = sys.read_file(&lnk_path).expect("shortcut must remain");
    assert_eq!(
        restored_bytes, original_bytes,
        "overwritten shortcut must be restored to exact v1 bytes on LIFO rollback"
    );
}

#[test]
fn platform_start_menu_root_prunes_custom_redirected_subfolder_and_refreshes_cache() {
    let sys = StubSystem::new();
    // 配置完全非英文、非标准重定向路径作为开始菜单根目录，验证零英文路径硬编码。
    let custom_menu_root = PathBuf::from("/enterprise/profiles/alice/redirected_menu");
    sys.with_state(|s| {
        s.custom_start_menu_root = Some(custom_menu_root.clone());
        s.extra_shortcut_copy_dir = Some(PathBuf::from("/virtual/extra-desktop"));
        s.cross_account_warning = Some("cross-account per-user elevation detected".to_owned());
    });

    let mut manifest = sample_manifest("1.0.0");
    manifest.shortcuts = vec![
        ShortcutSpec {
            name: "Demo App".to_owned(),
            target: "bin/demo.exe".to_owned(),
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
            component: Some("core".to_owned()),
            default_enabled: true,
            optional: true,
        },
        ShortcutSpec {
            name: "Demo App".to_owned(),
            target: "bin/demo.exe".to_owned(),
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
            component: Some("core".to_owned()),
            default_enabled: true,
            optional: true,
        },
    ];

    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let engine = InstallEngine::new(&sys);
    let sink = NoopProgressSink;
    let cancel = CancellationToken::new();

    let installed = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &sink,
            &cancel,
        )
        .expect("install");
    assert!(
        installed
            .warnings
            .iter()
            .any(|w| w.contains("cross-account"))
    );
    let receipt = installed.receipt.expect("receipt");
    // 验证多落盘快捷方式全部写入收据（1 开始菜单 + 2 桌面副本）。
    assert_eq!(receipt.shortcuts.len(), 3);
    let app_subfolder = custom_menu_root.join(&manifest.app.name);
    assert!(sys.is_dir(&app_subfolder));

    // 卸载后应清理所有快捷方式、回收自定义重定向开始菜单空子目录（但保留根本身）并刷新快捷方式缓存。
    engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Uninstall),
            None,
            &sink,
            &cancel,
        )
        .expect("uninstall");
    assert!(!sys.is_dir(&app_subfolder));
    assert!(sys.is_dir(&custom_menu_root));
    assert_eq!(sys.with_state(|s| s.shortcut_cache_refreshes.len()), 2);
}

#[test]
fn legacy_receipt_without_shortcut_locations_offered_deserializes_cleanly() {
    let raw = r#"{
        "schema_version": 2,
        "app_id": "com.example.demo",
        "app_name": "Demo",
        "version": "1.0.0",
        "scope": "per_user",
        "install_dir": "/opt/demo",
        "installed_components": ["core"],
        "installed_files": [],
        "shortcuts": ["/virtual/StartMenu/Demo/Demo.lnk"],
        "path_entries": [],
        "file_associations": [],
        "registry_entries": [],
        "arp_registered": true,
        "uninstaller_path": null,
        "owns_install_dir": true
    }"#;
    let receipt: InstallReceipt = serde_json::from_str(raw).expect("legacy v2 receipt parses");
    assert!(receipt.shortcut_locations_offered.is_empty());
    assert_eq!(receipt.shortcuts.len(), 1);
}

#[test]
fn system_adapter_launch_application_default_is_noop_ok() {
    let sys = StubSystem::new();
    let exe_path = PathBuf::from("/opt/demo/app.exe");
    let working_dir = PathBuf::from("/opt/demo");
    sys.launch_application(&exe_path, &working_dir)
        .expect("default launch_application implementation should return Ok(())");
}

#[test]
fn elevation_cancelled_error_maps_to_cancelled_exit_code() {
    assert_eq!(
        InstallerError::ElevationCancelled.exit_code(),
        ExitCode::Cancelled
    );
}

#[test]
fn legacy_v2_receipt_without_artifact_declarations_deserializes_losslessly() {
    let legacy_v2_json = r#"{
        "schema_version": 2,
        "app_id": "com.example.legacyv2",
        "app_name": "Legacy V2",
        "version": "1.2.3",
        "scope": "per_user",
        "install_dir": "/opt/legacyv2",
        "installed_components": ["core"],
        "installed_files": ["/opt/legacyv2/app.exe"],
        "shortcuts": [],
        "path_entries": [],
        "file_associations": [],
        "registry_entries": [],
        "arp_registered": true,
        "uninstaller_path": "/opt/legacyv2/uninstall.exe",
        "owns_install_dir": true,
        "manifest_snapshot": {
            "publisher": "Legacy Corp",
            "executable": "app.exe"
        }
    }"#;

    let receipt: InstallReceipt =
        serde_json::from_str(legacy_v2_json).expect("legacy v2 receipt should deserialize");
    assert_eq!(receipt.schema_version, CURRENT_SCHEMA_VERSION);
    let snapshot = receipt
        .manifest_snapshot
        .as_ref()
        .expect("manifest_snapshot should exist");
    assert_eq!(snapshot.publisher, "Legacy Corp");
    assert_eq!(snapshot.executable, "app.exe");
    assert_eq!(snapshot.icon, None);
    assert_eq!(snapshot.artifacts_protocol_version, None);
    assert_eq!(snapshot.shortcuts, None);
    assert_eq!(snapshot.path_entries, None);
    assert_eq!(snapshot.file_associations, None);

    // 未设置的可选字段在序列化时应跳过，保持最小 JSON 体积。
    let reserialized = serde_json::to_string(&receipt).expect("serialize legacy v2 receipt");
    assert!(!reserialized.contains("artifacts_protocol_version"));
}

#[test]
fn engine_install_and_upgrade_persist_artifact_declaration_snapshot_in_v2_receipt() {
    let sys = StubSystem::new();
    let engine = InstallEngine::new(&sys);
    let cancel = CancellationToken::new();

    let mut manifest = sample_manifest("1.0.0");
    manifest.app.icon = Some("assets/demo.ico".to_owned());
    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);

    let out = engine
        .execute(req, Some(&payload), &NoopProgressSink, &cancel)
        .expect("install should succeed");

    let receipt = InstallReceipt::load_from_adapter(&sys, &out.install_dir)
        .expect("load receipt")
        .expect("receipt should exist");
    assert_eq!(receipt.schema_version, CURRENT_SCHEMA_VERSION);
    let snapshot = receipt
        .manifest_snapshot
        .as_ref()
        .expect("manifest_snapshot should be persisted");
    assert_eq!(
        snapshot.artifacts_protocol_version,
        Some(ARTIFACTS_PROTOCOL_VERSION)
    );
    assert_eq!(snapshot.icon.as_deref(), Some("assets/demo.ico"));
    assert_eq!(snapshot.shortcuts.as_ref(), Some(&manifest.shortcuts));
    assert_eq!(snapshot.path_entries.as_ref(), Some(&manifest.path_entries));
    assert_eq!(
        snapshot.file_associations.as_ref(),
        Some(&manifest.file_associations)
    );

    // 升级到新版本且变更产物声明后，收据快照应同步更新。
    let mut upgraded_manifest = manifest;
    upgraded_manifest.app.version = "2.0.0".to_owned();
    upgraded_manifest.path_entries.push(PathEntrySpec {
        relative_dir: "tools".to_owned(),
        component: None,
    });
    let upgraded_payload = StubPayload::new(&sys, upgraded_manifest.clone(), "v2");
    let upgrade_req =
        InstallRequest::for_manifest(upgraded_manifest.clone(), InstallAction::Upgrade);
    let upgraded_out = engine
        .execute(
            upgrade_req,
            Some(&upgraded_payload),
            &NoopProgressSink,
            &cancel,
        )
        .expect("upgrade should succeed");

    let upgraded_receipt = InstallReceipt::load_from_adapter(&sys, &upgraded_out.install_dir)
        .expect("load upgraded receipt")
        .expect("upgraded receipt should exist");
    let upgraded_snapshot = upgraded_receipt
        .manifest_snapshot
        .as_ref()
        .expect("upgraded snapshot should exist");
    assert_eq!(
        upgraded_snapshot.artifacts_protocol_version,
        Some(ARTIFACTS_PROTOCOL_VERSION)
    );
    assert_eq!(
        upgraded_snapshot.path_entries.as_ref(),
        Some(&upgraded_manifest.path_entries)
    );
}

#[test]
fn system_adapter_default_probe_and_elevation_methods_return_safe_defaults() {
    let sys = StubSystem::new();
    assert!(!sys.supports_interactive_elevation());
    assert!(matches!(
        sys.run_elevated_and_wait(&["--maintain".to_owned()]),
        Err(InstallerError::System { ref operation, .. }) if operation == "run_elevated_and_wait"
    ));
    assert!(
        !sys.is_in_path(Path::new("/opt/demo/bin"), InstallScope::PerUser)
            .expect("default is_in_path")
    );
    assert!(
        !sys.is_symlink_or_reparse_point(Path::new("/nonexistent/unbound_probe_path"))
            .expect("missing path should return false")
    );
    let sc_req = ShortcutRequest {
        app_id: "com.example.demo".to_owned(),
        name: "Demo".to_owned(),
        target: PathBuf::from("/opt/demo/app.exe"),
        arguments: None,
        working_dir: PathBuf::from("/opt/demo"),
        description: None,
        icon: None,
        icon_index: 0,
        app_user_model_id: None,
        categories: Vec::new(),
        startup_wm_class: None,
        terminal: false,
        location: ShortcutLocation::Desktop,
        scope: InstallScope::PerUser,
        program_folder: None,
    };
    assert_eq!(
        sys.probe_shortcut(&sc_req).expect("default probe_shortcut"),
        ProbeStatus::Missing
    );
    let assoc_req = FileAssociationRequest {
        extension: ".demo".to_owned(),
        prog_id: "Unbound.Demo.v1".to_owned(),
        description: None,
        command: r#""/opt/demo/app.exe" "%1""#.to_owned(),
        icon: None,
        scope: InstallScope::PerUser,
    };
    assert_eq!(
        sys.probe_file_association(&assoc_req)
            .expect("default probe_file_association"),
        ProbeStatus::Missing
    );
}

#[test]
fn cli_parses_artifacts_query_and_apply_subcommands_while_preserving_flat_flags() {
    let query_args =
        RuntimeCliArgs::parse_args(["artifacts", "query", "--json", "--dir", "/opt/demo"])
            .expect("parse artifacts query");
    assert_eq!(
        query_args.artifacts,
        Some(ArtifactsSubcommand::Query { json: true })
    );
    assert_eq!(query_args.dir, Some(PathBuf::from("/opt/demo")));
    assert!(!query_args.silent);
    assert!(query_args.action.is_none());

    let query_leading_dir =
        RuntimeCliArgs::parse_args(["--dir=/opt/demo", "artifacts", "query", "--json"])
            .expect("parse artifacts query with leading --dir");
    assert_eq!(
        query_leading_dir.artifacts,
        Some(ArtifactsSubcommand::Query { json: true })
    );
    assert_eq!(query_leading_dir.dir, Some(PathBuf::from("/opt/demo")));

    let apply_stdio = RuntimeCliArgs::parse_args(["artifacts", "apply", "--json"])
        .expect("parse artifacts apply stdio");
    assert_eq!(
        apply_stdio.artifacts,
        Some(ArtifactsSubcommand::Apply {
            json: true,
            plan_file: None,
            result_file: None,
        })
    );
    assert!(apply_stdio.dir.is_none());

    let apply_files = RuntimeCliArgs::parse_args([
        "artifacts",
        "apply",
        "--dir",
        "C:/Program Files/Demo",
        "--plan-file",
        "C:/Temp/plan.json",
        "--result-file=C:/Temp/result.json",
    ])
    .expect("parse artifacts apply with files");
    assert_eq!(
        apply_files.artifacts,
        Some(ArtifactsSubcommand::Apply {
            json: false,
            plan_file: Some(PathBuf::from("C:/Temp/plan.json")),
            result_file: Some(PathBuf::from("C:/Temp/result.json")),
        })
    );
    assert_eq!(
        apply_files.dir,
        Some(PathBuf::from("C:/Program Files/Demo"))
    );

    // 既有扁平参数与无参数双击语义保持 100% 零回归。
    let flat = RuntimeCliArgs::parse_args(["--silent", "--uninstall", "--dir", "/opt/demo"])
        .expect("parse flat uninstall flags");
    assert!(flat.silent);
    assert_eq!(flat.action, Some(InstallAction::Uninstall));
    assert!(flat.artifacts.is_none());

    let double_click = RuntimeCliArgs::parse_args(std::iter::empty::<&str>())
        .expect("parse empty double-click args");
    assert_eq!(double_click, RuntimeCliArgs::default());

    let help = RuntimeCliArgs::help_text("uninstall.exe");
    assert!(help.contains("artifacts query --json"));
    assert!(help.contains("artifacts apply"));
}

#[test]
fn cli_rejects_invalid_and_conflicting_artifacts_subcommand_args() {
    assert!(matches!(
        RuntimeCliArgs::parse_args(["artifacts"]),
        Err(InstallerError::InvalidArguments(_))
    ));
    assert!(matches!(
        RuntimeCliArgs::parse_args(["artifacts", "unknown"]),
        Err(InstallerError::InvalidArguments(_))
    ));
    assert!(matches!(
        RuntimeCliArgs::parse_args(["artifacts", "query", "--plan-file", "p.json"]),
        Err(InstallerError::InvalidArguments(_))
    ));
    assert!(matches!(
        RuntimeCliArgs::parse_args(["artifacts", "apply", "--plan-file="]),
        Err(InstallerError::InvalidArguments(_))
    ));
    assert!(matches!(
        RuntimeCliArgs::parse_args(["artifacts", "apply", "--result-file="]),
        Err(InstallerError::InvalidArguments(_))
    ));
    assert!(matches!(
        RuntimeCliArgs::parse_args(["--uninstall", "artifacts", "query", "--json"]),
        Err(InstallerError::InvalidArguments(_))
    ));
    assert!(matches!(
        RuntimeCliArgs::parse_args(["--package", "demo.upkg", "artifacts", "apply"]),
        Err(InstallerError::InvalidArguments(_))
    ));
    assert!(matches!(
        RuntimeCliArgs::parse_args(["--silent", "artifacts", "query", "--json"]),
        Err(InstallerError::InvalidArguments(_))
    ));
    assert!(matches!(
        RuntimeCliArgs::parse_args(["artifacts", "query", "--json", "--silent"]),
        Err(InstallerError::InvalidArguments(_))
    ));
}

#[test]
fn validate_install_dir_reports_structured_format_and_protected_path_errors() {
    let sys = StubSystem::new();
    sys.with_state(|s| {
        s.dirs
            .insert(PathBuf::from("/virtual/users/alice/AppData/Local"));
        s.files.insert(
            PathBuf::from("/virtual/users/alice/AppData/Local/existing-file"),
            b"content".to_vec(),
        );
        s.env
            .insert("SYSTEMROOT".to_owned(), r"C:\Windows".to_owned());
    });
    let engine = InstallEngine::new(&sys);
    let base_opts = PathValidationOptions {
        check_writable: false,
        check_disk_space: false,
        check_elevation: false,
        ..PathValidationOptions::default()
    };

    // 空路径与空白路径
    let empty = engine.validate_install_dir(Path::new("   "), &base_opts);
    assert!(!empty.is_valid());
    assert!(empty.has_errors());
    assert_eq!(
        empty.first_error().map(|i| i.code),
        Some(PathValidationCode::Empty)
    );

    // 相对路径
    let rel = engine.validate_install_dir(Path::new("apps/demo"), &base_opts);
    assert_eq!(
        rel.first_error().map(|i| i.code),
        Some(PathValidationCode::Relative)
    );

    // 非法字符（含路径内部冒号与通配符）
    let bad_chars = engine.validate_install_dir(Path::new(r"C:\Apps\Demo*?"), &base_opts);
    assert!(
        bad_chars
            .errors()
            .any(|i| i.code == PathValidationCode::InvalidChars)
    );

    // 超长路径
    let long_path = format!("/virtual/{}", "a".repeat(250));
    let too_long = engine.validate_install_dir(Path::new(&long_path), &base_opts);
    assert!(
        too_long
            .errors()
            .any(|i| i.code == PathValidationCode::TooLong)
    );

    // 指向已有普通文件
    let is_file = engine.validate_install_dir(
        Path::new("/virtual/users/alice/AppData/Local/existing-file"),
        &base_opts,
    );
    assert!(
        is_file
            .errors()
            .any(|i| i.code == PathValidationCode::IsFile)
    );

    // 受保护系统目录（根目录、Windows 系统目录及容器根）
    for protected in [
        "/",
        "/etc/demo",
        "/usr/bin",
        r"C:\",
        r"C:\Windows\System32",
        r"C:\Program Files",
        r"C:\Program Files (x86)",
        r"C:\ProgramData",
    ] {
        assert!(
            is_protected_system_path(Path::new(protected), &sys),
            "expected protected path: {protected}"
        );
        let report = engine.validate_install_dir(Path::new(protected), &base_opts);
        assert!(
            report
                .errors()
                .any(|i| i.code == PathValidationCode::SystemProtected),
            "expected SystemProtected for: {protected}"
        );
    }

    // 合法应用子目录不被误判为受保护目录
    for allowed in [
        r"C:\Program Files\DemoApp",
        r"C:\Program Files (x86)\DemoApp",
        "/opt/demo-app",
        "/virtual/users/alice/AppData/Local/DemoApp",
    ] {
        assert!(
            !is_protected_system_path(Path::new(allowed), &sys),
            "expected allowed path: {allowed}"
        );
    }
}

#[test]
fn validate_install_dir_checks_elevation_writability_disk_space_and_processes() {
    let sys = StubSystem::new();
    sys.with_state(|s| {
        s.dirs
            .insert(PathBuf::from("/virtual/users/alice/AppData/Local"));
        s.available_space = 1024;
        s.elevated = false;
        s.running_processes.insert("demo.exe".to_owned());
    });
    let engine = InstallEngine::new(&sys);

    // 触发提权、空间不足、进程占用组合错误
    let opts = PathValidationOptions {
        scope: InstallScope::PerMachine,
        required_disk_bytes: 4096,
        running_process_names: vec!["demo.exe".to_owned()],
        ..PathValidationOptions::default()
    };
    let report = engine.validate_install_dir(
        Path::new("/virtual/users/alice/AppData/Local/DemoApp"),
        &opts,
    );
    assert!(!report.is_valid());
    assert_eq!(report.available_disk_bytes, Some(1024));
    assert_eq!(report.required_disk_bytes, 4096);
    assert_eq!(report.running_processes, vec!["demo.exe".to_owned()]);
    assert!(
        report
            .errors()
            .any(|i| i.code == PathValidationCode::ElevationRequired)
    );
    assert!(report.errors().any(|i| {
        i.code == PathValidationCode::InsufficientDiskSpace
            && i.required_bytes == Some(4096)
            && i.available_bytes == Some(1024)
            && i.severity == PathValidationSeverity::Error
    }));
    assert!(report.errors().any(|i| {
        i.code == PathValidationCode::ProcessRunning
            && i.conflicting_processes == vec!["demo.exe".to_owned()]
    }));

    // 不可写路径（父路径为普通文件，无法写入子目录）
    sys.with_state(|s| {
        s.files
            .insert(PathBuf::from("/unmounted/readonly"), Vec::new());
    });
    let unwritable = engine.validate_install_dir(
        Path::new("/unmounted/readonly/DemoApp"),
        &PathValidationOptions {
            check_disk_space: false,
            check_elevation: false,
            ..PathValidationOptions::default()
        },
    );
    assert!(
        unwritable
            .errors()
            .any(|i| i.code == PathValidationCode::NotWritable)
    );

    // 全部条件满足时通过
    sys.with_state(|s| {
        s.elevated = true;
        s.available_space = 10 * 1024 * 1024;
        s.running_processes.clear();
    });
    let ok = engine.validate_install_dir(
        Path::new("/virtual/users/alice/AppData/Local/DemoApp"),
        &opts,
    );
    assert!(ok.is_valid());
    assert!(!ok.has_errors());
    assert!(!ok.has_warnings());
}

#[test]
fn downgrade_blocked_by_default_and_allowed_with_explicit_policy() {
    let sys = StubSystem::new();
    let engine = InstallEngine::new(&sys);
    let cancel = CancellationToken::new();

    // 先安装 2.0.0
    let v2 = sample_manifest("2.0.0");
    let payload_v2 = StubPayload::new(&sys, v2.clone(), "v2");
    engine
        .execute(
            InstallRequest::for_manifest(v2, InstallAction::Install),
            Some(&payload_v2),
            &NoopProgressSink,
            &cancel,
        )
        .expect("install 2.0.0");

    // 探测 1.0.0 应返回 DowngradeDetected
    let v1 = sample_manifest("1.0.0");
    let detected = engine
        .detect_existing_install(&v1, v1.install.default_scope, None)
        .expect("detect downgrade");
    assert!(detected.is_downgrade());
    assert!(matches!(
        detected,
        ExistingInstallState::DowngradeDetected { .. }
    ));

    // 默认 allow_downgrade = false 时，Install 与 Upgrade 均返回 DowngradeBlocked
    let payload_v1 = StubPayload::new(&sys, v1.clone(), "v1");
    for action in [InstallAction::Install, InstallAction::Upgrade] {
        let req = InstallRequest::for_manifest(v1.clone(), action);
        assert!(!req.allow_downgrade);
        let err = engine
            .execute(req, Some(&payload_v1), &NoopProgressSink, &cancel)
            .expect_err("downgrade should be blocked by default");
        assert!(matches!(
            err,
            InstallerError::DowngradeBlocked { ref current, ref requested }
                if current == "2.0.0" && requested == "1.0.0"
        ));
    }

    // 显式授权 allow_downgrade = true 后放行降级并更新收据
    let allowed_req =
        InstallRequest::for_manifest(v1.clone(), InstallAction::Upgrade).with_allow_downgrade(true);
    let outcome = engine
        .execute(allowed_req, Some(&payload_v1), &NoopProgressSink, &cancel)
        .expect("downgrade should succeed when explicitly allowed");
    let receipt = outcome.receipt.expect("receipt after downgrade");
    assert_eq!(receipt.version, "1.0.0");
}

#[test]
fn progress_telemetry_computes_smoothed_rate_eta_and_stage_percent() {
    // 验证 InstallProgress::new 默认向后兼容
    let plain = InstallProgress::new(InstallStage::Preflight, 150, "Checking", None);
    assert_eq!(plain.percent, 100);
    assert_eq!(plain.bytes_processed, 0);
    assert_eq!(plain.total_bytes, 0);
    assert_eq!(plain.bytes_per_second, None);
    assert_eq!(plain.eta_seconds, None);
    assert_eq!(plain.elapsed_ms, 0);
    assert_eq!(plain.stage_percent, None);

    // 验证 ProgressTelemetry 同毫秒累积、EMA 平滑与 ETA 向上取整
    let mut telemetry = ProgressTelemetry::new(10_000).with_alpha_per_mille(300);
    telemetry.record_bytes(1_000, 0);
    assert_eq!(telemetry.bytes_processed(), 1_000);
    assert_eq!(telemetry.bytes_per_second(), None);
    assert_eq!(telemetry.eta_seconds(), None);
    assert_eq!(telemetry.stage_percent(), Some(10));

    // 首次跨毫秒采样：1000 bytes / 1s = 1000 B/s，剩余 9000 bytes -> ETA = 9s
    telemetry.record_bytes(0, 1_000);
    assert_eq!(telemetry.bytes_per_second(), Some(1_000));
    assert_eq!(telemetry.eta_seconds(), Some(9));

    // 第二次采样：1s 内新增 2000 bytes（瞬时 2000 B/s），EMA = (2000*300 + 1000*700)/1000 = 1300 B/s
    // 剩余 7000 bytes / 1300 B/s -> ceil = 6s
    telemetry.record_bytes(2_000, 2_000);
    assert_eq!(telemetry.bytes_per_second(), Some(1_300));
    assert_eq!(telemetry.eta_seconds(), Some(6));
    assert_eq!(telemetry.stage_percent(), Some(30));

    // 完成时 ETA 归零且阶段进度钳制在 100
    telemetry.record_total_processed(12_000, 3_000);
    assert_eq!(telemetry.eta_seconds(), Some(0));
    assert_eq!(telemetry.stage_percent(), Some(100));

    let enriched = telemetry.enrich(
        InstallProgress::new(InstallStage::Extracting, 70, "Done", None).with_stage_percent(120),
    );
    assert_eq!(enriched.stage_percent, Some(100));
    assert_eq!(enriched.bytes_processed, 12_000);
    assert_eq!(enriched.total_bytes, 10_000);
    assert_eq!(enriched.elapsed_ms, 3_000);

    // 未知总字节数时 stage_percent 与 eta_seconds 均为 None
    let unknown_total = ProgressTelemetry::new(0);
    assert_eq!(unknown_total.stage_percent(), None);
    assert_eq!(unknown_total.eta_seconds(), None);
}

#[test]
fn engine_extract_stage_emits_byte_telemetry_and_sub_progress() {
    let sys = StubSystem::new();
    let engine = InstallEngine::new(&sys);
    let manifest = sample_manifest("1.0.0");
    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let events = Arc::new(Mutex::new(Vec::<InstallProgress>::new()));
    let events_sink = Arc::clone(&events);
    let sink = FnProgressSink::new(move |evt| {
        if let Ok(mut list) = events_sink.lock() {
            list.push(evt);
        }
    });

    engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &sink,
            &CancellationToken::new(),
        )
        .expect("install succeeds");

    let captured = events.lock().expect("lock events");
    let extract_events: Vec<&InstallProgress> = captured
        .iter()
        .filter(|e| e.stage == InstallStage::Extracting)
        .collect();
    assert!(extract_events.len() >= 2);
    assert!(extract_events.iter().any(|e| e.bytes_processed > 0));
    assert!(extract_events.iter().all(|e| e.stage_percent.is_some()));
    assert!(extract_events.iter().all(|e| e.percent <= 70));
}

#[test]
fn lexical_path_guards_block_traversal_and_duplicate_separators() {
    let sys = StubSystem::new();

    // 受保护系统路径：拦截 .. 穿越与冗余斜杠绕过。
    for protected in [
        "/etc/foo/..",
        "///etc/.",
        "/usr/local/..",
        "/opt/app/..",
        "C:\\Windows\\..\\Windows\\System32",
        "C:\\\\Windows",
        "C:\\Program Files\\MyApp\\..",
        "C:\\Windows\\System32\\..\\..",
    ] {
        assert!(
            crate::is_protected_system_path(Path::new(protected), &sys),
            "expected protected system path to be blocked: {protected}"
        );
    }

    // 清理安全根与共享命名空间守卫：拦截 .. 穿越、冗余斜杠与空字节。
    for unsafe_cleanup in [
        "/virtual/users/alice/AppData/Local/MyApp/..",
        "/virtual/users/alice/.config/MyApp/..",
        "///etc",
        "/opt/app\0bad",
    ] {
        assert!(
            !crate::is_safe_cleanup_path(Path::new(unsafe_cleanup), &sys),
            "expected unsafe cleanup path to be blocked: {unsafe_cleanup}"
        );
    }

    assert!(crate::is_shared_namespace_path(Path::new(
        "C:\\Users\\Tester\\AppData\\Local\\unbound-ui\\sub\\.."
    )));
    assert!(crate::is_shared_namespace_path(Path::new(
        "/home/tester/.local/share/unbound-ui/instances/sub/.."
    )));

    // 子树包含判定：防止 .. 逃逸根目录，同时兼容冗余斜杠与 POSIX 根。
    assert!(!crate::traits::path_is_within(
        Path::new("/opt/app/sub/../../etc/passwd"),
        Path::new("/opt/app")
    ));
    assert!(crate::traits::path_is_within(
        Path::new("/opt/app//sub/./bin"),
        Path::new("/opt/app/")
    ));
    assert!(crate::traits::path_is_within(
        Path::new("/opt/app"),
        Path::new("/")
    ));

    // 清单存储路径校验：拒绝 .. 与空字节，同时收紧宽泛通配符。
    let traversal_spec = StoragePathSpec {
        path: "%LOCALAPPDATA%/MyApp/..".to_owned(),
        category: StorageCategory::Cache,
        cleanup_policy: CleanupPolicy::RemoveByDefault,
        prune_empty_parent: false,
        match_glob: None,
    };
    assert!(crate::validate_storage_path_spec(&traversal_spec).is_err());

    let nul_spec = StoragePathSpec {
        path: "%LOCALAPPDATA%/MyApp\0bad".to_owned(),
        category: StorageCategory::Cache,
        cleanup_policy: CleanupPolicy::RemoveByDefault,
        prune_empty_parent: false,
        match_glob: None,
    };
    assert!(crate::validate_storage_path_spec(&nul_spec).is_err());

    for broad in [
        "*", "**", "***", "*.*", "*.*.*", "?*", "??", ".*", "../a.log",
    ] {
        assert!(
            !crate::is_scoped_match_glob(broad),
            "expected broad or unsafe glob to be rejected: {broad}"
        );
    }
    for scoped in ["*.log", "dunting-*.json", "app_?"] {
        assert!(
            crate::is_scoped_match_glob(scoped),
            "expected scoped glob to be accepted: {scoped}"
        );
    }
}

#[test]
fn uninstall_blocks_receipt_files_and_uninstaller_outside_install_dir() {
    let sys = StubSystem::new();
    let engine = InstallEngine::new(&sys);
    let manifest = sample_manifest("1.0.0");
    let payload = StubPayload::new(&sys, manifest.clone(), "v1");

    let install_outcome = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("initial install succeeds");

    // 在安装目录之外预置哨兵文件，并篡改收据企图借卸载删除越界路径。
    let outside_file = PathBuf::from("C:\\Outside\\sentinel.txt");
    let outside_uninstaller = PathBuf::from("C:\\Outside\\keep-uninstall.exe");
    sys.write_file(&outside_file, b"do-not-delete")
        .expect("write outside sentinel");
    sys.write_file(&outside_uninstaller, b"do-not-delete-uninstaller")
        .expect("write outside uninstaller");

    let mut receipt = InstallReceipt::load_from_adapter(&sys, &install_outcome.install_dir)
        .expect("load receipt")
        .expect("receipt present");
    receipt.installed_files.push(outside_file.clone());
    receipt.installed_files.push(
        install_outcome
            .install_dir
            .join("sub/../../Outside/sentinel.txt"),
    );
    receipt.uninstaller_path = Some(outside_uninstaller.clone());
    receipt
        .save_to_adapter(&sys)
        .expect("save tampered receipt");

    let mut uninstall_req = InstallRequest::for_manifest(manifest, InstallAction::Uninstall);
    uninstall_req.install_dir = Some(install_outcome.install_dir.clone());
    let uninstall_outcome = engine
        .execute(
            uninstall_req,
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("uninstall succeeds while blocking out-of-bounds files");

    assert!(
        sys.path_exists(&outside_file),
        "outside file must not be deleted during uninstall"
    );
    assert!(
        sys.path_exists(&outside_uninstaller),
        "outside uninstaller path must not be deleted during uninstall"
    );
    assert!(
        !uninstall_outcome.removed_files.contains(&outside_file),
        "outside file must not appear in removed_files"
    );
    assert!(
        uninstall_outcome
            .warnings
            .iter()
            .any(|w| w.contains("blocked unsafe removal of receipt file outside install directory")),
        "expected warning for out-of-bounds receipt file, got: {:?}",
        uninstall_outcome.warnings
    );
    assert!(
        uninstall_outcome
            .warnings
            .iter()
            .any(|w| w.contains("blocked unsafe removal of uninstaller outside install directory")),
        "expected warning for out-of-bounds uninstaller, got: {:?}",
        uninstall_outcome.warnings
    );
}

#[test]
fn manifest_validate_rejects_unknown_brace_and_env_placeholders_with_actionable_hints() {
    use crate::vars::{
        TemplateScope, expand_path_checked, find_all_unexpanded_placeholders, preview_default_dirs,
        validate_template,
    };

    // 1. 复现真实事故：{local_app_data}\Unbound\EngineHub 必须在 manifest.validate() 阶段被直接拒绝并给出修复建议。
    let mut manifest = sample_manifest("1.0.0");
    manifest.install.default_dir_user = "{local_app_data}\\Unbound\\EngineHub".to_owned();
    let err = manifest
        .validate()
        .expect_err("illegal {local_app_data} placeholder must fail manifest.validate()");
    let msg = err.to_string();
    assert!(
        msg.contains("{local_app_data}") && msg.contains("%LOCALAPPDATA%"),
        "error should cite the bad placeholder and suggest %LOCALAPPDATA%, got: {msg}"
    );

    // 2. PreInstall 作用域不允许引用 {install_dir}（安装目录尚未确定）。
    let mut manifest_pre = sample_manifest("1.0.0");
    manifest_pre.install.default_dir_user = "{install_dir}\\SubDir".to_owned();
    let err = manifest_pre
        .validate()
        .expect_err("{install_dir} must be rejected in default_dir_user (PreInstall scope)");
    assert!(
        err.to_string().contains("{install_dir}"),
        "expected {{install_dir}} error, got: {}",
        err
    );

    // 3. 未知 Unix 风格 $VAR / ${VAR} 占位符必须被拒绝。
    let mut manifest_unix = sample_manifest("1.0.0");
    manifest_unix.install.default_dir_user = "$UNKNOWN_ROOT/Unbound/EngineHub".to_owned();
    let err = manifest_unix
        .validate()
        .expect_err("unknown $UNKNOWN_ROOT must fail manifest.validate()");
    assert!(
        err.to_string().contains("$UNKNOWN_ROOT"),
        "expected $UNKNOWN_ROOT error, got: {}",
        err
    );

    // 4. 相对默认安装路径必须被预展开门禁拒绝。
    let mut manifest_rel = sample_manifest("1.0.0");
    manifest_rel.install.default_dir_user = "Unbound\\EngineHub".to_owned();
    let err = manifest_rel
        .validate()
        .expect_err("relative default_dir_user must fail dry-run validation");
    assert!(
        err.to_string().contains("absolute"),
        "expected absolute path error, got: {}",
        err
    );

    // 5. 不成对花括号必须被 validate_template 与 expand_path_checked 拒绝。
    assert!(
        validate_template(
            "%LOCALAPPDATA%\\Unbound\\{broken",
            "install.default_dir_user",
            TemplateScope::PreInstall
        )
        .is_err()
    );
    let valid_manifest = sample_manifest("1.0.0");
    let sys = StubSystem::new();
    let ctx = VarContext::from_manifest(&valid_manifest, None);
    assert!(expand_path_checked("C:\\Apps\\{unknown_var}\\Hub", &ctx, &sys).is_err());
    assert!(expand_path_checked("C:\\Apps\\$UNKNOWN_ENV\\Hub", &ctx, &sys).is_err());
    assert!(expand_path_checked("C:\\Apps\\{unclosed", &ctx, &sys).is_err());

    // 6. Windows GUID（如注册表 CLSID）不被误报为非法花括号占位符。
    let guid_subkey = "Software\\Classes\\CLSID\\{12345678-1234-1234-1234-1234567890AB}";
    assert!(
        find_all_unexpanded_placeholders(guid_subkey).is_empty(),
        "Windows GUID must not be treated as unexpanded placeholder"
    );
    assert!(
        validate_template(
            guid_subkey,
            "registry_entries[0].subkey",
            TemplateScope::PostInstall
        )
        .is_ok()
    );

    // 7. PostInstall 作用域（如 storage_paths、shortcuts、hooks）对未知花括号占位符同样拒绝。
    let mut manifest_post = sample_manifest("1.0.0");
    manifest_post.storage_paths.push(StoragePathSpec {
        path: "{local_app_data}\\MyApp\\Cache".to_owned(),
        category: StorageCategory::Cache,
        cleanup_policy: CleanupPolicy::RemoveByDefault,
        prune_empty_parent: false,
        match_glob: None,
    });
    assert!(
        manifest_post.validate().is_err(),
        "storage_paths with {{local_app_data}} must be rejected"
    );

    // 8. 合法清单应通过 preview_default_dirs 并产出无占位符的绝对路径预览。
    let preview = preview_default_dirs(&valid_manifest).expect("valid manifest preview succeeds");
    let user_str = preview.user.to_string_lossy();
    let machine_str = preview.machine.to_string_lossy();
    assert!(
        !user_str.contains('%') && !user_str.contains('{'),
        "unexpected user preview: {user_str}"
    );
    assert!(
        !machine_str.contains('%') && !machine_str.contains('{'),
        "unexpected machine preview: {machine_str}"
    );
}

#[test]
fn execute_install_blocks_unsafe_protected_device_relative_and_symlink_install_dirs() {
    let sys = StubSystem::new();
    let manifest = sample_manifest("1.0.0");
    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let engine = InstallEngine::new(&sys);
    let cancel = CancellationToken::new();

    // 1. 相对路径、Win32 设备命名空间与受保护系统根目录必须被执行引擎直接拦截。
    for bad_dir in [
        "relative/demo",
        r"\\.\PhysicalDrive0",
        r"\\server\share",
        "/etc/demo",
        "/",
    ] {
        let mut req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
        req.install_dir = Some(PathBuf::from(bad_dir));
        let err = engine
            .execute(req, Some(&payload), &NoopProgressSink, &cancel)
            .expect_err(&format!("unsafe install_dir '{bad_dir}' must be rejected"));
        assert!(
            matches!(err, InstallerError::InvalidArguments(_)),
            "expected InvalidArguments for '{bad_dir}', got: {err:?}"
        );
    }

    // 2. 安装目录自身或其既有祖先为符号链接/Junction 时必须被拦截。
    let hijacked_parent = PathBuf::from("/virtual/users/alice/HijackedLink");
    sys.add_symlink(hijacked_parent.clone());
    let mut req = InstallRequest::for_manifest(manifest, InstallAction::Install);
    req.install_dir = Some(hijacked_parent.join("DemoApp"));
    let err = engine
        .execute(req, Some(&payload), &NoopProgressSink, &cancel)
        .expect_err("symlink ancestor must be rejected");
    assert!(
        matches!(err, InstallerError::InvalidArguments(_))
            && err.to_string().contains("symlink or junction"),
        "expected symlink/junction rejection, got: {err:?}"
    );
}

#[test]
fn is_protected_system_path_blocks_bare_unc_and_device_paths_but_allows_unc_subdir() {
    let sys = StubSystem::new();
    assert!(is_protected_system_path(Path::new(r"\\server"), &sys));
    assert!(is_protected_system_path(Path::new(r"\\server\share"), &sys));
    assert!(is_protected_system_path(
        Path::new(r"\\.\C:\Program Files\Demo"),
        &sys
    ));
    assert!(is_protected_system_path(Path::new(r"\\?\C:\Windows"), &sys));
    assert!(!is_protected_system_path(
        Path::new(r"\\server\share\DemoApp"),
        &sys
    ));
}

#[test]
fn arp_uninstall_string_escapes_trailing_backslash_for_command_line() {
    let sys = StubSystem::new();
    let manifest = sample_manifest("1.0.0");
    let payload = StubPayload::new(&sys, manifest.clone(), "v1");
    let engine = InstallEngine::new(&sys);
    let cancel = CancellationToken::new();

    let app_id = manifest.app.id.clone();
    let mut req = InstallRequest::for_manifest(manifest, InstallAction::Install);
    req.install_dir = Some(PathBuf::from(r"/virtual/users/alice/DemoApp\"));
    engine
        .execute(req, Some(&payload), &NoopProgressSink, &cancel)
        .expect("install should succeed");

    let arp = sys
        .with_state(|s| {
            s.arp_entries
                .get(&(InstallScope::PerUser, app_id.clone()))
                .cloned()
        })
        .expect("arp entry should be registered");
    assert!(
        arp.uninstall_string
            .contains(r#""/virtual/users/alice/DemoApp\\""#),
        "trailing backslash must be doubled before closing quote, got: {}",
        arp.uninstall_string
    );
}

#[test]
fn glob_matches_ascii_fast_path_and_unicode_equivalence() {
    use crate::storage::glob_matches;

    assert!(glob_matches("*.LOG", "app-2026.log"));
    assert!(glob_matches("cache-?.tmp", "CACHE-9.TMP"));
    assert!(!glob_matches("cache-?.tmp", "cache-10.tmp"));
    assert!(glob_matches("*.日志", "运行记录.日志"));
    assert!(glob_matches("前缀*后缀.TXT", "前缀ABC后缀.txt"));
    assert!(!glob_matches("前缀*后缀.TXT", "前缀ABC其他.txt"));
}
