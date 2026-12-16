//! 全链路端到端集成测试：覆盖 UPKG 打包、自包含运行时静默安装、升级、修复、卸载、
//! 篡改拦截、演练模式与进度日志写出。

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tempfile::TempDir;
use unbound_installer::core::{
    AppMetadata, ArpEntry, CURRENT_SCHEMA_VERSION, CommandOutput, ComponentSpec, ExitCode,
    FileAssociationRequest, FileAssociationSpec, InstallAction, InstallConfig, InstallReceipt,
    InstallScope, InstallerError, InstallerManifest, PathEntrySpec, ProbeStatus, RegistryEntrySpec,
    RegistryHive, RegistryValue, Result, RuntimeCliArgs, ScopePolicy, ShortcutLocation,
    ShortcutRequest, ShortcutSpec, SystemAdapter, ThemeSpec,
};
use unbound_installer::pack::{UpkgPacker, UpkgReader};
use unbound_installer::run_with_adapter;
use unbound_installer::win::MockSystemAdapter;

/// 跨平台混合系统适配器：文件与目录操作落盘至真实临时文件系统（匹配 `UpkgPayloadSource`），
/// 注册表、ARP、PATH、快捷方式与文件关联委托给内存态 `MockSystemAdapter`，
/// 保证在 Linux 与 Windows CI 环境下均可精准断言且零污染宿主系统。
struct FsBackedMockAdapter {
    mock: MockSystemAdapter,
    current_exe: PathBuf,
}

impl FsBackedMockAdapter {
    /// 使用指定当前可执行文件路径构造混合适配器。
    fn new(current_exe: PathBuf) -> Self {
        Self {
            mock: MockSystemAdapter::new(),
            current_exe,
        }
    }

    /// 获取底层 `MockSystemAdapter` 引用以便断言系统注册状态。
    fn mock(&self) -> &MockSystemAdapter {
        &self.mock
    }
}

impl SystemAdapter for FsBackedMockAdapter {
    fn env_var(&self, name: &str) -> Option<String> {
        self.mock.env_var(name)
    }

    fn available_disk_space(&self, path: &Path) -> Result<u64> {
        self.mock.available_disk_space(path)
    }

    fn is_elevated(&self) -> bool {
        self.mock.is_elevated()
    }

    fn relaunch_elevated(&self, args: &[String]) -> Result<()> {
        self.mock.relaunch_elevated(args)
    }

    fn supports_interactive_elevation(&self) -> bool {
        self.mock.supports_interactive_elevation()
    }

    fn run_elevated_and_wait(&self, args: &[String]) -> Result<u32> {
        self.mock.run_elevated_and_wait(args)
    }

    fn is_symlink_or_reparse_point(&self, path: &Path) -> Result<bool> {
        self.mock.is_symlink_or_reparse_point(path)
    }

    fn create_dir_all(&self, path: &Path) -> Result<()> {
        fs::create_dir_all(path)?;
        Ok(())
    }

    fn remove_dir(&self, path: &Path) -> Result<()> {
        fs::remove_dir(path)?;
        Ok(())
    }

    fn remove_dir_all(&self, path: &Path) -> Result<()> {
        if path.exists() {
            fs::remove_dir_all(path)?;
        }
        Ok(())
    }

    fn path_exists(&self, path: &Path) -> bool {
        path.exists() || self.mock.path_exists(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        if path.exists() {
            return Ok(fs::read(path)?);
        }
        self.mock.read_file(path)
    }

    fn write_file(&self, path: &Path, content: &[u8]) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
        Ok(())
    }

    fn copy_file(&self, from: &Path, to: &Path) -> Result<()> {
        if let Some(parent) = to.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        if from.exists() {
            fs::copy(from, to)?;
            return Ok(());
        }
        let bytes = self.mock.read_file(from)?;
        fs::write(to, bytes)?;
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        if path.exists() {
            fs::remove_file(path)?;
            return Ok(());
        }
        Err(InstallerError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("file not found: {}", path.display()),
        )))
    }

    fn current_executable(&self) -> Result<PathBuf> {
        Ok(self.current_exe.clone())
    }

    fn read_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<Option<RegistryValue>> {
        self.mock.read_registry(hive, scope, subkey, value_name)
    }

    fn write_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
        value: &RegistryValue,
    ) -> Result<()> {
        self.mock
            .write_registry(hive, scope, subkey, value_name, value)
    }

    fn delete_registry_value(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<()> {
        self.mock
            .delete_registry_value(hive, scope, subkey, value_name)
    }

    fn delete_registry_key(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<()> {
        self.mock.delete_registry_key(hive, scope, subkey)
    }

    fn register_arp(&self, entry: &ArpEntry) -> Result<()> {
        self.mock.register_arp(entry)
    }

    fn unregister_arp(&self, app_id: &str, scope: InstallScope) -> Result<()> {
        self.mock.unregister_arp(app_id, scope)
    }

    fn create_shortcut(&self, req: &ShortcutRequest) -> Result<PathBuf> {
        self.mock.create_shortcut(req)
    }

    fn remove_shortcut(&self, path: &Path) -> Result<()> {
        self.mock.remove_shortcut(path)
    }

    fn probe_shortcut(&self, req: &ShortcutRequest) -> Result<ProbeStatus> {
        self.mock.probe_shortcut(req)
    }

    fn start_menu_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        self.mock.start_menu_roots(scope)
    }

    fn desktop_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        self.mock.desktop_roots(scope)
    }

    fn refresh_shortcut_cache(&self, scope: InstallScope) -> Result<()> {
        self.mock.refresh_shortcut_cache(scope)
    }

    fn add_to_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        self.mock.add_to_path(dir, scope)
    }

    fn remove_from_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        self.mock.remove_from_path(dir, scope)
    }

    fn is_in_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        self.mock.is_in_path(dir, scope)
    }

    fn broadcast_environment_change(&self) -> Result<()> {
        self.mock.broadcast_environment_change()
    }

    fn register_file_association(&self, req: &FileAssociationRequest) -> Result<()> {
        self.mock.register_file_association(req)
    }

    fn unregister_file_association(
        &self,
        extension: &str,
        prog_id: &str,
        scope: InstallScope,
    ) -> Result<()> {
        self.mock
            .unregister_file_association(extension, prog_id, scope)
    }

    fn probe_file_association(&self, req: &FileAssociationRequest) -> Result<ProbeStatus> {
        self.mock.probe_file_association(req)
    }

    fn find_running_processes(&self, names: &[String]) -> Result<Vec<String>> {
        self.mock.find_running_processes(names)
    }

    fn run_command(
        &self,
        program: &str,
        args: &[String],
        working_dir: Option<&Path>,
    ) -> Result<CommandOutput> {
        self.mock.run_command(program, args, working_dir)
    }
}

/// 构造包含多组件、快捷方式、PATH、注册表与文件关联的测试清单。
fn build_e2e_manifest(version: &str) -> InstallerManifest {
    InstallerManifest {
        schema_version: CURRENT_SCHEMA_VERSION,
        app: AppMetadata {
            id: "com.unbound.e2e".to_owned(),
            name: "Unbound E2E App".to_owned(),
            version: version.to_owned(),
            publisher: "Unbound UI".to_owned(),
            description: Some("End-to-end installer verification app".to_owned()),
            homepage: Some("https://unbound.example/e2e".to_owned()),
            support_url: Some("https://unbound.example/support".to_owned()),
            license_file: None,
            license_text: Some("MIT License".to_owned()),
            executable: "bin/e2e.exe".to_owned(),
            icon: None,
            version_probe_args: Vec::new(),
        },
        install: InstallConfig {
            scope: ScopePolicy::UserChoice,
            default_scope: InstallScope::PerUser,
            default_dir_user: r"%LOCALAPPDATA%\Programs\{app_id}".to_owned(),
            default_dir_machine: r"%PROGRAMFILES%\{app_name}".to_owned(),
            allow_dir_change: true,
            allow_scope_change: true,
            min_disk_space_bytes: 512,
            register_uninstaller: true,
            running_processes: Vec::new(),
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
        },
        components: vec![
            ComponentSpec {
                id: "core".to_owned(),
                name: "Core Runtime".to_owned(),
                description: Some("Core binaries".to_owned()),
                required: true,
                default_selected: true,
                size_bytes: 1024,
                depends_on: Vec::new(),
                payload_prefix: "core".to_owned(),
                parent: None,
            },
            ComponentSpec {
                id: "cli".to_owned(),
                name: "CLI Tools".to_owned(),
                description: Some("Command-line helpers".to_owned()),
                required: false,
                default_selected: true,
                size_bytes: 512,
                depends_on: vec!["core".to_owned()],
                payload_prefix: "cli".to_owned(),
                parent: None,
            },
            ComponentSpec {
                id: "docs".to_owned(),
                name: "Offline Docs".to_owned(),
                description: Some("Optional user manual".to_owned()),
                required: false,
                default_selected: false,
                size_bytes: 256,
                depends_on: vec!["core".to_owned()],
                payload_prefix: "docs".to_owned(),
                parent: None,
            },
        ],
        storage_paths: Vec::new(),
        shortcuts: vec![
            ShortcutSpec {
                name: "Unbound E2E".to_owned(),
                target: "bin/e2e.exe".to_owned(),
                arguments: None,
                description: Some("Launch Unbound E2E".to_owned()),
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
                name: "Unbound E2E Start".to_owned(),
                target: "bin/e2e.exe".to_owned(),
                arguments: None,
                description: Some("Start menu entry".to_owned()),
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
        ],
        path_entries: vec![PathEntrySpec {
            relative_dir: "bin".to_owned(),
            component: Some("cli".to_owned()),
        }],
        file_associations: vec![FileAssociationSpec {
            extension: ".ue2e".to_owned(),
            prog_id: "Unbound.E2E.Document".to_owned(),
            description: Some("Unbound E2E Document".to_owned()),
            command_args: Some(r#""%1""#.to_owned()),
            icon: None,
            component: Some("core".to_owned()),
        }],
        registry_entries: vec![RegistryEntrySpec {
            hive: RegistryHive::AutoScope,
            subkey: r"Software\Unbound\E2E".to_owned(),
            value_name: "InstalledVersion".to_owned(),
            value: RegistryValue::String("{app_version}".to_owned()),
            component: Some("core".to_owned()),
        }],
        hooks: Default::default(),
        theme: ThemeSpec::default(),
    }
}

/// 准备载荷源目录并打包为单文件 `UPKG` 安装包。
fn build_package(tmp_root: &Path, version: &str, out_name: &str) -> PathBuf {
    let source_dir = tmp_root.join(format!("payload-{version}"));
    fs::create_dir_all(source_dir.join("core/bin")).expect("create core/bin");
    fs::create_dir_all(source_dir.join("cli/bin")).expect("create cli/bin");
    fs::create_dir_all(source_dir.join("docs/manual")).expect("create docs/manual");

    fs::write(
        source_dir.join("core/bin/e2e.exe"),
        format!("e2e-binary-{version}"),
    )
    .expect("write e2e.exe");
    fs::write(
        source_dir.join("core/config.toml"),
        format!("version = \"{version}\"\n"),
    )
    .expect("write config.toml");
    fs::write(
        source_dir.join("cli/bin/e2e-cli.exe"),
        format!("e2e-cli-{version}"),
    )
    .expect("write e2e-cli.exe");
    fs::write(
        source_dir.join("docs/manual/guide.txt"),
        format!("guide-{version}"),
    )
    .expect("write guide.txt");

    let stub_path = tmp_root.join("fake-stub.exe");
    if !stub_path.exists() {
        fs::write(&stub_path, b"MZ-FAKE-STUB-BINARY").expect("write fake stub");
    }

    let manifest = build_e2e_manifest(version);
    let output_path = tmp_root.join(out_name);
    UpkgPacker::new()
        .pack(Some(&stub_path), &manifest, &source_dir, &output_path)
        .expect("pack UPKG");
    output_path
}

#[test]
fn e2e_pack_install_upgrade_repair_uninstall_cycle() {
    let tmp = TempDir::new().expect("tempdir");
    let pkg_v1 = build_package(tmp.path(), "1.0.0", "setup-v1.exe");
    let pkg_v2 = build_package(tmp.path(), "2.0.0", "setup-v2.exe");
    let install_dir = tmp.path().join("installed");

    let stub_exe = tmp.path().join("fake-stub.exe");
    let adapter = Arc::new(FsBackedMockAdapter::new(stub_exe));
    let sys: Arc<dyn SystemAdapter> = adapter.clone();

    // 1. 静默安装 v1.0.0。
    let install_args = RuntimeCliArgs {
        silent: true,
        dir: Some(install_dir.clone()),
        package: Some(pkg_v1),
        ..RuntimeCliArgs::default()
    };
    assert_eq!(
        run_with_adapter(&install_args, Arc::clone(&sys)),
        ExitCode::Success
    );

    // 校验文件、收据、ARP、快捷方式、PATH、注册表与文件关联全部就绪。
    assert_eq!(
        fs::read_to_string(install_dir.join("bin/e2e.exe")).expect("read v1 exe"),
        "e2e-binary-1.0.0"
    );
    assert_eq!(
        fs::read_to_string(install_dir.join("bin/e2e-cli.exe")).expect("read v1 cli"),
        "e2e-cli-1.0.0"
    );
    assert!(
        !install_dir.join("manual/guide.txt").exists(),
        "non-default optional component docs should not be installed"
    );

    let receipt_v1 = InstallReceipt::load_from_adapter(sys.as_ref(), &install_dir)
        .expect("load v1 receipt")
        .expect("v1 receipt should exist");
    assert_eq!(receipt_v1.version, "1.0.0");
    assert_eq!(receipt_v1.installed_components, vec!["core", "cli"]);

    let arp_v1 = adapter
        .mock()
        .arp_entry(InstallScope::PerUser, "com.unbound.e2e")
        .expect("ARP entry registered");
    assert_eq!(arp_v1.display_version, "1.0.0");
    assert_eq!(adapter.mock().shortcuts().len(), 2);
    assert_eq!(
        adapter.mock().path_entries(InstallScope::PerUser),
        vec![install_dir.join("bin")]
    );
    assert_eq!(adapter.mock().file_associations().len(), 1);
    assert_eq!(
        adapter.mock().registry_value(
            RegistryHive::AutoScope,
            InstallScope::PerUser,
            r"Software\Unbound\E2E",
            "InstalledVersion",
        ),
        Some(RegistryValue::String("1.0.0".to_owned()))
    );

    // 2. 静默升级至 v2.0.0。
    let upgrade_args = RuntimeCliArgs {
        silent: true,
        dir: Some(install_dir.clone()),
        action: Some(InstallAction::Upgrade),
        package: Some(pkg_v2.clone()),
        ..RuntimeCliArgs::default()
    };
    assert_eq!(
        run_with_adapter(&upgrade_args, Arc::clone(&sys)),
        ExitCode::Success
    );

    assert_eq!(
        fs::read_to_string(install_dir.join("bin/e2e.exe")).expect("read v2 exe"),
        "e2e-binary-2.0.0"
    );
    let receipt_v2 = InstallReceipt::load_from_adapter(sys.as_ref(), &install_dir)
        .expect("load v2 receipt")
        .expect("v2 receipt should exist");
    assert_eq!(receipt_v2.version, "2.0.0");
    assert_eq!(
        adapter
            .mock()
            .arp_entry(InstallScope::PerUser, "com.unbound.e2e")
            .expect("ARP entry updated")
            .display_version,
        "2.0.0"
    );
    assert_eq!(
        adapter.mock().registry_value(
            RegistryHive::AutoScope,
            InstallScope::PerUser,
            r"Software\Unbound\E2E",
            "InstalledVersion",
        ),
        Some(RegistryValue::String("2.0.0".to_owned()))
    );

    // 3. 破坏已安装文件并删除其中一个文件，通过 --silent --repair 自动修复。
    fs::write(install_dir.join("bin/e2e.exe"), b"CORRUPTED-DATA").expect("corrupt exe");
    fs::remove_file(install_dir.join("config.toml")).expect("delete config");

    let repair_args = RuntimeCliArgs {
        silent: true,
        dir: Some(install_dir.clone()),
        action: Some(InstallAction::Repair),
        package: Some(pkg_v2),
        ..RuntimeCliArgs::default()
    };
    assert_eq!(
        run_with_adapter(&repair_args, Arc::clone(&sys)),
        ExitCode::Success
    );

    assert_eq!(
        fs::read_to_string(install_dir.join("bin/e2e.exe")).expect("repaired exe"),
        "e2e-binary-2.0.0"
    );
    assert_eq!(
        fs::read_to_string(install_dir.join("config.toml")).expect("repaired config"),
        "version = \"2.0.0\"\n"
    );

    // 4. 静默卸载（不传 --package，验证纯收据回退卸载路径）。
    let uninstall_args = RuntimeCliArgs {
        silent: true,
        dir: Some(install_dir.clone()),
        action: Some(InstallAction::Uninstall),
        ..RuntimeCliArgs::default()
    };
    assert_eq!(
        run_with_adapter(&uninstall_args, Arc::clone(&sys)),
        ExitCode::Success
    );

    // 断言所有已安装文件、收据与系统配置全部清理干净。
    assert!(!install_dir.join("bin/e2e.exe").exists());
    assert!(!install_dir.join("bin/e2e-cli.exe").exists());
    assert!(!install_dir.join("config.toml").exists());
    assert!(
        InstallReceipt::load_from_adapter(sys.as_ref(), &install_dir)
            .expect("check receipt after uninstall")
            .is_none()
    );
    assert!(
        adapter
            .mock()
            .arp_entry(InstallScope::PerUser, "com.unbound.e2e")
            .is_none()
    );
    assert!(adapter.mock().shortcuts().is_empty());
    assert!(
        adapter
            .mock()
            .path_entries(InstallScope::PerUser)
            .is_empty()
    );
    assert!(adapter.mock().file_associations().is_empty());
    assert_eq!(adapter.mock().registry_len(), 0);
}

#[test]
fn e2e_tampered_package_fails_with_integrity_exit_code() {
    let tmp = TempDir::new().expect("tempdir");
    let pkg = build_package(tmp.path(), "1.0.0", "tampered.exe");
    let install_dir = tmp.path().join("target-tampered");

    // 翻转载荷区首字节，触发 SHA-256 校验失败。
    let payload_offset = UpkgReader::open(&pkg)
        .expect("open pkg")
        .layout()
        .payload_offset;
    {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pkg)
            .expect("open pkg rw");
        file.seek(SeekFrom::Start(payload_offset))
            .expect("seek payload");
        let mut byte = [0u8; 1];
        file.read_exact(&mut byte).expect("read byte");
        byte[0] ^= 0xFF;
        file.seek(SeekFrom::Start(payload_offset))
            .expect("seek back");
        file.write_all(&byte).expect("write tampered byte");
    }

    let stub_exe = tmp.path().join("fake-stub.exe");
    let adapter = Arc::new(FsBackedMockAdapter::new(stub_exe));
    let sys: Arc<dyn SystemAdapter> = adapter.clone();

    let args = RuntimeCliArgs {
        silent: true,
        dir: Some(install_dir.clone()),
        package: Some(pkg),
        ..RuntimeCliArgs::default()
    };
    let code = run_with_adapter(&args, sys);
    assert_eq!(code, ExitCode::IntegrityError);
    assert!(
        !install_dir.exists(),
        "target install directory must not be written when integrity verification fails"
    );
    assert!(
        adapter
            .mock()
            .arp_entry(InstallScope::PerUser, "com.unbound.e2e")
            .is_none()
    );
}

#[test]
fn e2e_dry_run_makes_no_changes() {
    let tmp = TempDir::new().expect("tempdir");
    let pkg = build_package(tmp.path(), "1.0.0", "dryrun.exe");
    let install_dir = tmp.path().join("target-dryrun");

    let stub_exe = tmp.path().join("fake-stub.exe");
    let adapter = Arc::new(FsBackedMockAdapter::new(stub_exe));
    let sys: Arc<dyn SystemAdapter> = adapter.clone();

    let args = RuntimeCliArgs {
        silent: true,
        dry_run: true,
        dir: Some(install_dir.clone()),
        package: Some(pkg),
        ..RuntimeCliArgs::default()
    };
    assert_eq!(run_with_adapter(&args, sys), ExitCode::Success);

    assert!(
        !install_dir.exists(),
        "dry-run must not create or modify the target directory"
    );
    assert!(adapter.mock().shortcuts().is_empty());
    assert!(adapter.mock().arp_entries().is_empty());
    assert!(
        adapter
            .mock()
            .path_entries(InstallScope::PerUser)
            .is_empty()
    );
}

#[test]
fn e2e_log_file_records_install_progress() {
    let tmp = TempDir::new().expect("tempdir");
    let pkg = build_package(tmp.path(), "1.0.0", "logged.exe");
    let install_dir = tmp.path().join("target-logged");
    let log_path = tmp.path().join("logs/install.log");

    let stub_exe = tmp.path().join("fake-stub.exe");
    let adapter = Arc::new(FsBackedMockAdapter::new(stub_exe));
    let sys: Arc<dyn SystemAdapter> = adapter;

    let args = RuntimeCliArgs {
        silent: true,
        dir: Some(install_dir),
        log: Some(log_path.clone()),
        package: Some(pkg),
        ..RuntimeCliArgs::default()
    };
    assert_eq!(run_with_adapter(&args, sys), ExitCode::Success);

    let log_content = fs::read_to_string(&log_path).expect("read log file");
    assert!(
        log_content.contains("Preflight"),
        "log file should record Preflight stage: {log_content}"
    );
    assert!(
        log_content.contains("VerifyingPayload"),
        "log file should record VerifyingPayload stage: {log_content}"
    );
    assert!(
        log_content.contains("Extracting"),
        "log file should record Extracting stage: {log_content}"
    );
    assert!(
        log_content.contains("Completed"),
        "log file should record Completed summary: {log_content}"
    );
}

#[cfg(not(windows))]
#[test]
fn e2e_native_unix_adapter_install_and_uninstall() {
    use unbound_installer::win::NativeSystemAdapter;

    let tmp = TempDir::new().expect("tempdir");
    let pkg = build_package(tmp.path(), "1.0.0", "native.exe");
    let install_dir = tmp.path().join("native-install");
    let state_dir = tmp.path().join("native-state");

    let sys: Arc<dyn SystemAdapter> = Arc::new(NativeSystemAdapter::with_state_dir(state_dir));

    let install_args = RuntimeCliArgs {
        silent: true,
        dir: Some(install_dir.clone()),
        package: Some(pkg),
        ..RuntimeCliArgs::default()
    };
    assert_eq!(
        run_with_adapter(&install_args, Arc::clone(&sys)),
        ExitCode::Success
    );
    assert!(install_dir.join("bin/e2e.exe").exists());

    let uninstall_args = RuntimeCliArgs {
        silent: true,
        dir: Some(install_dir.clone()),
        action: Some(InstallAction::Uninstall),
        ..RuntimeCliArgs::default()
    };
    assert_eq!(run_with_adapter(&uninstall_args, sys), ExitCode::Success);
    assert!(!install_dir.join("bin/e2e.exe").exists());
}

#[test]
fn e2e_pure_stub_artifacts_maintenance_and_self_elevation() {
    use std::io::Cursor;

    use unbound_installer::InstallerRuntime;
    use unbound_installer::core::{
        ARTIFACT_ID_DESKTOP_SHORTCUT, ARTIFACT_ID_PATH_ENTRY, ARTIFACTS_PROTOCOL_VERSION,
        ApplyOverallStatus, ArtifactAction, ArtifactOperation, ArtifactOperationOutcome,
        ArtifactState, ArtifactsApplyPlan, ArtifactsApplyResult, ArtifactsQueryResponse,
        ReceiptManifestSnapshot,
    };

    let install_dir = PathBuf::from("C:/Program Files/UnboundE2EMaintenance");
    let uninstaller = install_dir.join("uninstall.exe");
    let mock = Arc::new(MockSystemAdapter::new());
    mock.set_current_executable(&uninstaller, b"PURE_STUB_E2E".to_vec());
    mock.seed_file(install_dir.join("bin/e2e.exe"), b"APP_BIN".to_vec());
    mock.set_elevated(false);
    mock.set_interactive_elevation_supported(true);

    let receipt = InstallReceipt {
        schema_version: CURRENT_SCHEMA_VERSION,
        app_id: "com.unbound.e2e.maintenance".to_owned(),
        app_name: "Unbound E2E Maintenance".to_owned(),
        version: "1.2.0".to_owned(),
        scope: InstallScope::PerMachine,
        install_dir: install_dir.clone(),
        installed_components: vec!["core".to_owned()],
        installed_files: vec![install_dir.join("bin/e2e.exe")],
        shortcuts: Vec::new(),
        shortcut_locations_offered: vec![ShortcutLocation::Desktop],
        path_entries: Vec::new(),
        file_associations: Vec::new(),
        registry_entries: Vec::new(),
        created_registry_keys: Vec::new(),
        arp_registered: true,
        uninstaller_path: Some(uninstaller),
        owns_install_dir: true,
        storage_paths: Vec::new(),
        storage_pointer_file: None,
        install_dir_cleanup_globs: Vec::new(),
        manifest_snapshot: Some(ReceiptManifestSnapshot {
            publisher: "Unbound Labs".to_owned(),
            executable: "bin/e2e.exe".to_owned(),
            artifacts_protocol_version: Some(ARTIFACTS_PROTOCOL_VERSION),
            shortcuts: Some(vec![ShortcutSpec {
                name: "Unbound E2E Maintenance".to_owned(),
                target: "bin/e2e.exe".to_owned(),
                arguments: None,
                description: Some("Launch E2E App".to_owned()),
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
            }]),
            path_entries: Some(vec![PathEntrySpec {
                relative_dir: "bin".to_owned(),
                component: Some("core".to_owned()),
            }]),
            ..ReceiptManifestSnapshot::default()
        }),
    };
    receipt
        .save_to_adapter(mock.as_ref())
        .expect("save PerMachine receipt");

    let runtime = InstallerRuntime::default();

    // 1. 纯 Stub 无载荷直接执行 artifacts query --json，准确探测缺失产物与提权需求。
    let query_args =
        RuntimeCliArgs::parse_args(["artifacts", "query", "--json"]).expect("parse query");
    let mut empty_in = Cursor::new(Vec::<u8>::new());
    let mut query_out = Vec::<u8>::new();
    let query_code = runtime
        .run_artifacts_with_io(&query_args, mock.as_ref(), &mut empty_in, &mut query_out)
        .expect("run query");
    assert_eq!(query_code, ExitCode::Success);
    let query_resp: ArtifactsQueryResponse =
        serde_json::from_slice(&query_out).expect("parse query JSON");
    assert_eq!(query_resp.scope, InstallScope::PerMachine);
    assert!(query_resp.elevation_required);
    assert!(query_resp.elevation_supported);
    assert_eq!(query_resp.artifacts.len(), 2);
    assert!(
        query_resp
            .artifacts
            .iter()
            .all(|item| item.state == ArtifactState::Missing)
    );

    // 2. 通过 --plan-file / --result-file 执行 PerMachine 自提权，完整应用两类产物变更。
    let plan_path = PathBuf::from("C:/Temp/e2e-artifacts/plan.json");
    let result_path = PathBuf::from("C:/Temp/e2e-artifacts/result.json");
    let plan = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![
            ArtifactOperation {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                action: ArtifactAction::Enable,
            },
            ArtifactOperation {
                id: ARTIFACT_ID_PATH_ENTRY.to_owned(),
                action: ArtifactAction::Enable,
            },
        ],
    };
    mock.write_file(
        &plan_path,
        &serde_json::to_vec(&plan).expect("serialize plan"),
    )
    .expect("write plan file");

    let mock_child = Arc::clone(&mock);
    mock.set_elevated_run_handler(Arc::new(move |child_argv| {
        let child_args = RuntimeCliArgs::parse_args(child_argv.iter().cloned())?;
        mock_child.set_elevated(true);
        let mut child_in = Cursor::new(Vec::<u8>::new());
        let mut child_out = Vec::<u8>::new();
        let code = InstallerRuntime::default().run_artifacts_with_io(
            &child_args,
            mock_child.as_ref(),
            &mut child_in,
            &mut child_out,
        )?;
        mock_child.set_elevated(false);
        Ok(u32::try_from(code.code()).unwrap_or(1))
    }));

    let apply_args = RuntimeCliArgs::parse_args([
        "artifacts",
        "apply",
        "--plan-file",
        "C:/Temp/e2e-artifacts/plan.json",
        "--result-file",
        "C:/Temp/e2e-artifacts/result.json",
    ])
    .expect("parse apply");
    let mut apply_out = Vec::<u8>::new();
    let apply_code = runtime
        .run_artifacts_with_io(&apply_args, mock.as_ref(), &mut empty_in, &mut apply_out)
        .expect("run elevated apply");
    assert_eq!(apply_code, ExitCode::Success);
    assert_eq!(mock.elevated_run_calls().len(), 1);

    let file_result: ArtifactsApplyResult =
        serde_json::from_slice(&mock.read_file(&result_path).expect("read result file"))
            .expect("parse result file JSON");
    assert_eq!(file_result.status, ApplyOverallStatus::Ok);
    assert_eq!(file_result.results.len(), 2);
    assert!(
        file_result
            .results
            .iter()
            .all(|r| r.outcome == ArtifactOperationOutcome::Applied
                && r.new_state == ArtifactState::Present)
    );
    assert_eq!(mock.shortcuts().len(), 1);
    assert_eq!(mock.path_entries(InstallScope::PerMachine).len(), 1);

    // 3. 提权取消（UAC 拒绝）同步写回 --result-file 并返回 ExitCode::Cancelled。
    mock.inject_elevation_cancelled();
    let mut cancel_out = Vec::<u8>::new();
    let cancel_code = runtime
        .run_artifacts_with_io(&apply_args, mock.as_ref(), &mut empty_in, &mut cancel_out)
        .expect("run cancelled apply");
    assert_eq!(cancel_code, ExitCode::Cancelled);
    let cancel_result: ArtifactsApplyResult =
        serde_json::from_slice(&mock.read_file(&result_path).expect("read cancel result"))
            .expect("parse cancel result JSON");
    assert_eq!(cancel_result.status, ApplyOverallStatus::ElevationCancelled);

    // 4. 重解析点父目录拦截：将父目录标记为 symlink 后必须直接拒绝。
    let symlink_dir = PathBuf::from("C:/Temp/e2e-symlink-dir");
    let symlink_result = symlink_dir.join("result.json");
    mock.add_symlink(&symlink_dir);
    let bad_args = RuntimeCliArgs::parse_args([
        "artifacts",
        "apply",
        "--plan-file",
        "C:/Temp/e2e-artifacts/plan.json",
        "--result-file",
        &symlink_result.to_string_lossy(),
    ])
    .expect("parse symlink result args");
    let mut bad_out = Vec::<u8>::new();
    let err = runtime
        .run_artifacts_with_io(&bad_args, mock.as_ref(), &mut empty_in, &mut bad_out)
        .expect_err("reparse point parent directory must be rejected");
    assert!(matches!(err, InstallerError::InvalidArguments(_)));
}

#[test]
fn e2e_maintenance_disable_prevents_upgrade_resurrection_and_cleans_on_uninstall() {
    use std::io::Cursor;

    use unbound_installer::InstallerRuntime;
    use unbound_installer::core::{
        ARTIFACT_ID_DESKTOP_SHORTCUT, ARTIFACT_ID_FILE_ASSOCIATIONS, ARTIFACT_ID_PATH_ENTRY,
        ARTIFACT_ID_START_MENU_SHORTCUT, ARTIFACTS_PROTOCOL_VERSION, ApplyOverallStatus,
        ArtifactAction, ArtifactOperation, ArtifactOperationOutcome, ArtifactState,
        ArtifactsApplyPlan, ArtifactsApplyResult, ArtifactsQueryResponse,
    };

    let tmp = TempDir::new().expect("tempdir");
    let pkg_v1 = build_package(tmp.path(), "1.0.0", "maint-v1.exe");
    let pkg_v2 = build_package(tmp.path(), "2.0.0", "maint-v2.exe");
    let install_dir = tmp.path().join("installed-maint");
    let stub_exe = tmp.path().join("fake-stub.exe");

    let adapter = Arc::new(FsBackedMockAdapter::new(stub_exe));
    let sys: Arc<dyn SystemAdapter> = adapter.clone();
    let runtime = InstallerRuntime::default();

    // 1. 静默安装 v1.0.0，建立完整双快捷方式、PATH、文件关联与收据快照。
    let install_args = RuntimeCliArgs {
        silent: true,
        dir: Some(install_dir.clone()),
        package: Some(pkg_v1),
        ..RuntimeCliArgs::default()
    };
    assert_eq!(
        run_with_adapter(&install_args, Arc::clone(&sys)),
        ExitCode::Success
    );
    assert_eq!(adapter.mock().shortcuts().len(), 2);

    // 2. 模拟用户手动删除桌面快捷方式，通过纯 Stub `artifacts query --json` 识别 `missing` 且不泄露原始注册表项。
    let desktop_path = adapter
        .mock()
        .shortcuts()
        .into_iter()
        .find_map(|(path, req)| (req.location == ShortcutLocation::Desktop).then_some(path))
        .expect("desktop shortcut should exist after install");
    sys.remove_shortcut(&desktop_path)
        .expect("simulate user removing desktop shortcut");

    let dir_str = install_dir.to_string_lossy().into_owned();
    let query_args =
        RuntimeCliArgs::parse_args(["artifacts", "query", "--json", "--dir", &dir_str])
            .expect("parse artifacts query");
    let mut empty_in = Cursor::new(Vec::<u8>::new());
    let mut query_out = Vec::<u8>::new();
    let query_code = runtime
        .run_artifacts_with_io(&query_args, sys.as_ref(), &mut empty_in, &mut query_out)
        .expect("run artifacts query");
    assert_eq!(query_code, ExitCode::Success);

    let query_resp: ArtifactsQueryResponse =
        serde_json::from_slice(&query_out).expect("parse query response JSON");
    assert_eq!(query_resp.protocol_version, ARTIFACTS_PROTOCOL_VERSION);
    assert_eq!(
        query_resp.artifacts.len(),
        4,
        "only the 4 declared first-class artifacts should be projected (no raw registry_entries)"
    );
    let state_of = |id: &str| {
        query_resp
            .artifacts
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.state)
            .expect("artifact descriptor should exist")
    };
    assert_eq!(
        state_of(ARTIFACT_ID_DESKTOP_SHORTCUT),
        ArtifactState::Missing
    );
    assert_eq!(
        state_of(ARTIFACT_ID_START_MENU_SHORTCUT),
        ArtifactState::Present
    );
    assert_eq!(state_of(ARTIFACT_ID_PATH_ENTRY), ArtifactState::Present);
    assert_eq!(
        state_of(ARTIFACT_ID_FILE_ASSOCIATIONS),
        ArtifactState::Present
    );

    // 3. 通过纯 Stub `artifacts apply`（stdin/stdout 通道）重建桌面快捷方式并核验收据同步。
    let apply_args = RuntimeCliArgs::parse_args(["artifacts", "apply", "--dir", &dir_str])
        .expect("parse artifacts apply");
    let enable_plan = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![ArtifactOperation {
            id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
            action: ArtifactAction::Enable,
        }],
    };
    let mut enable_in = Cursor::new(serde_json::to_vec(&enable_plan).expect("serialize enable"));
    let mut enable_out = Vec::<u8>::new();
    let enable_code = runtime
        .run_artifacts_with_io(&apply_args, sys.as_ref(), &mut enable_in, &mut enable_out)
        .expect("run artifacts apply enable");
    assert_eq!(enable_code, ExitCode::Success);
    let enable_res: ArtifactsApplyResult =
        serde_json::from_slice(&enable_out).expect("parse enable result JSON");
    assert_eq!(enable_res.status, ApplyOverallStatus::Ok);
    assert_eq!(
        enable_res.results[0].outcome,
        ArtifactOperationOutcome::Applied
    );
    assert_eq!(enable_res.results[0].new_state, ArtifactState::Present);
    assert_eq!(adapter.mock().shortcuts().len(), 2);

    // 4. 通过纯 Stub `artifacts apply` 禁用桌面快捷方式，校验删除与收据 `shortcuts`/`shortcut_locations_offered` 同步。
    let disable_plan = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![ArtifactOperation {
            id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
            action: ArtifactAction::Disable,
        }],
    };
    let mut disable_in = Cursor::new(serde_json::to_vec(&disable_plan).expect("serialize disable"));
    let mut disable_out = Vec::<u8>::new();
    let disable_code = runtime
        .run_artifacts_with_io(&apply_args, sys.as_ref(), &mut disable_in, &mut disable_out)
        .expect("run artifacts apply disable");
    assert_eq!(disable_code, ExitCode::Success);
    let disable_res: ArtifactsApplyResult =
        serde_json::from_slice(&disable_out).expect("parse disable result JSON");
    assert_eq!(disable_res.status, ApplyOverallStatus::Ok);
    assert_eq!(
        disable_res.results[0].outcome,
        ArtifactOperationOutcome::Applied
    );
    assert_eq!(disable_res.results[0].new_state, ArtifactState::Missing);
    assert_eq!(adapter.mock().shortcuts().len(), 1);

    let receipt_after_disable = InstallReceipt::load_from_adapter(sys.as_ref(), &install_dir)
        .expect("load receipt after disable")
        .expect("receipt should exist after disable");
    assert_eq!(receipt_after_disable.shortcuts.len(), 1);
    assert!(
        receipt_after_disable
            .shortcut_locations_offered
            .contains(&ShortcutLocation::Desktop),
        "shortcut_locations_offered must retain Desktop after maintenance disable"
    );

    // 5. 执行静默升级至 v2.0.0（不传显式快捷方式开关），断言已禁用的桌面快捷方式绝不复活。
    let upgrade_args = RuntimeCliArgs {
        silent: true,
        dir: Some(install_dir.clone()),
        action: Some(InstallAction::Upgrade),
        package: Some(pkg_v2),
        ..RuntimeCliArgs::default()
    };
    assert_eq!(
        run_with_adapter(&upgrade_args, Arc::clone(&sys)),
        ExitCode::Success
    );
    let receipt_v2 = InstallReceipt::load_from_adapter(sys.as_ref(), &install_dir)
        .expect("load receipt after upgrade")
        .expect("v2 receipt should exist");
    assert_eq!(receipt_v2.version, "2.0.0");
    assert_eq!(
        adapter.mock().shortcuts().len(),
        1,
        "upgrade must not resurrect desktop shortcut disabled via maintenance stub"
    );
    assert!(
        adapter
            .mock()
            .shortcuts()
            .values()
            .all(|req| req.location == ShortcutLocation::StartMenuProgramFolder),
        "only start menu shortcut should remain after upgrade"
    );

    // 6. 执行纯收据静默卸载，验证文件、剩余快捷方式、PATH、文件关联、注册表与 ARP 完整清理。
    let uninstall_args = RuntimeCliArgs {
        silent: true,
        dir: Some(install_dir.clone()),
        action: Some(InstallAction::Uninstall),
        ..RuntimeCliArgs::default()
    };
    assert_eq!(
        run_with_adapter(&uninstall_args, Arc::clone(&sys)),
        ExitCode::Success
    );
    assert!(!install_dir.join("bin/e2e.exe").exists());
    assert!(
        InstallReceipt::load_from_adapter(sys.as_ref(), &install_dir)
            .expect("check receipt after uninstall")
            .is_none()
    );
    assert!(adapter.mock().shortcuts().is_empty());
    assert!(
        adapter
            .mock()
            .path_entries(InstallScope::PerUser)
            .is_empty()
    );
    assert!(adapter.mock().file_associations().is_empty());
    assert_eq!(adapter.mock().registry_len(), 0);
    assert!(
        adapter
            .mock()
            .arp_entry(InstallScope::PerUser, "com.unbound.e2e")
            .is_none()
    );
}
