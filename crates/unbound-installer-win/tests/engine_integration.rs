//! 基于 `MockSystemAdapter`（及非 Windows `NativeSystemAdapter`）与 `InstallEngine` 的全面端到端集成测试。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use unbound_installer_core::{
    ARTIFACT_ID_DESKTOP_SHORTCUT, ARTIFACT_ID_FILE_ASSOCIATIONS, ARTIFACT_ID_PATH_ENTRY,
    ARTIFACT_ID_START_MENU_SHORTCUT, ARTIFACTS_PROTOCOL_VERSION, AppMetadata, ApplyOverallStatus,
    ArtifactAction, ArtifactCategory, ArtifactKind, ArtifactOperation, ArtifactOperationOutcome,
    ArtifactRegistry, ArtifactState, ArtifactsApplyPlan, CURRENT_SCHEMA_VERSION, CancellationToken,
    ComponentSpec, ExistingInstallState, FileAssociationRequest, FileAssociationSpec,
    FileExtractCallback, HookCommand, HooksSpec, InstallAction, InstallConfig, InstallEngine,
    InstallReceipt, InstallRequest, InstallScope, InstallerError, InstallerManifest,
    NoopProgressSink, PathEntrySpec, PayloadSource, RegistryEntrySpec, RegistryHive, RegistryValue,
    Result, ScopePolicy, ShortcutLocation, ShortcutResolveMode, ShortcutSpec, SystemAdapter,
    ThemeSpec, derive_default_aumid, resolve_shortcut_defaults,
};
use unbound_installer_win::MockSystemAdapter;

/// 内存载荷源，将组件映射为内存文件表并通过 `SystemAdapter` 写入目标安装目录。
struct InMemoryPayload<'a> {
    manifest: InstallerManifest,
    files_by_prefix: BTreeMap<String, Vec<(String, Vec<u8>)>>,
    sys: &'a dyn SystemAdapter,
    stub_size: Option<u64>,
}

impl<'a> InMemoryPayload<'a> {
    /// 构造指定清单与文件映射的内存载荷源。
    fn new(
        manifest: InstallerManifest,
        files_by_prefix: BTreeMap<String, Vec<(String, Vec<u8>)>>,
        sys: &'a dyn SystemAdapter,
    ) -> Self {
        Self {
            manifest,
            files_by_prefix,
            sys,
            stub_size: None,
        }
    }

    /// 设定虚拟内嵌载荷前的纯 Stub 字节长度。
    fn with_stub_size(mut self, stub_size: u64) -> Self {
        self.stub_size = Some(stub_size);
        self
    }
}

impl PayloadSource for InMemoryPayload<'_> {
    fn stub_size_bytes(&self) -> Option<u64> {
        self.stub_size
    }

    fn manifest(&self) -> Result<InstallerManifest> {
        Ok(self.manifest.clone())
    }

    fn verify_integrity(&self) -> Result<()> {
        Ok(())
    }

    fn extract_component(
        &self,
        _component_id: &str,
        payload_prefix: &str,
        dest_dir: &Path,
        cancel: &CancellationToken,
        on_file: &mut FileExtractCallback<'_>,
    ) -> Result<Vec<PathBuf>> {
        let mut written = Vec::new();
        if let Some(entries) = self.files_by_prefix.get(payload_prefix) {
            for (rel_path, content) in entries {
                cancel.check()?;
                let full_path = dest_dir.join(rel_path);
                self.sys.write_file(&full_path, content)?;
                on_file(&full_path, content.len() as u64)?;
                written.push(full_path);
            }
        }
        Ok(written)
    }
}

/// 构造包含多组件、快捷方式、PATH、文件关联、注册表与钩子的标准测试清单。
fn build_sample_manifest(version: &str) -> InstallerManifest {
    InstallerManifest {
        schema_version: CURRENT_SCHEMA_VERSION,
        app: AppMetadata {
            id: "com.unbound.demo".to_owned(),
            name: "Unbound Demo".to_owned(),
            version: version.to_owned(),
            publisher: "Unbound UI".to_owned(),
            description: Some("Demo desktop application".to_owned()),
            homepage: Some("https://unbound.example/demo".to_owned()),
            support_url: Some("https://unbound.example/support".to_owned()),
            license_file: None,
            license_text: Some("MIT License".to_owned()),
            executable: "bin/demo.exe".to_owned(),
            icon: Some("assets/demo.ico".to_owned()),
            version_probe_args: Vec::new(),
        },
        install: InstallConfig {
            scope: ScopePolicy::UserChoice,
            default_scope: InstallScope::PerUser,
            default_dir_user: r"%LOCALAPPDATA%\Programs\{app_id}".to_owned(),
            default_dir_machine: r"%PROGRAMFILES%\{app_name}".to_owned(),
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
                description: Some("Essential application files".to_owned()),
                required: true,
                default_selected: true,
                size_bytes: 4096,
                depends_on: Vec::new(),
                payload_prefix: "core".to_owned(),
                parent: None,
            },
            ComponentSpec {
                id: "cli".to_owned(),
                name: "CLI Tools".to_owned(),
                description: Some("Command line interface".to_owned()),
                required: false,
                default_selected: true,
                size_bytes: 2048,
                depends_on: vec!["core".to_owned()],
                payload_prefix: "cli".to_owned(),
                parent: None,
            },
            ComponentSpec {
                id: "docs".to_owned(),
                name: "Documentation".to_owned(),
                description: Some("Offline manual".to_owned()),
                required: false,
                default_selected: false,
                size_bytes: 1024,
                depends_on: vec!["core".to_owned()],
                payload_prefix: "docs".to_owned(),
                parent: None,
            },
        ],
        storage_paths: Vec::new(),
        shortcuts: vec![
            ShortcutSpec {
                name: "Unbound Demo".to_owned(),
                target: "bin/demo.exe".to_owned(),
                arguments: Some("--from-shortcut".to_owned()),
                description: Some("Launch Unbound Demo".to_owned()),
                icon: Some("assets/demo.ico".to_owned()),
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
                name: "Unbound Demo Start".to_owned(),
                target: "bin/demo.exe".to_owned(),
                arguments: None,
                description: Some("Start Menu entry".to_owned()),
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
                name: "Unbound Manual".to_owned(),
                target: "docs/manual.txt".to_owned(),
                arguments: None,
                description: Some("Open offline manual".to_owned()),
                icon: None,
                icon_index: 0,
                working_dir: None,
                app_user_model_id: None,
                categories: Vec::new(),
                startup_wm_class: None,
                terminal: false,
                location: ShortcutLocation::StartMenuProgramFolder,
                component: Some("docs".to_owned()),
                default_enabled: true,
                optional: true,
            },
        ],
        path_entries: vec![PathEntrySpec {
            relative_dir: "bin".to_owned(),
            component: Some("cli".to_owned()),
        }],
        file_associations: vec![FileAssociationSpec {
            extension: ".udemo".to_owned(),
            prog_id: "Unbound.Demo.Document".to_owned(),
            description: Some("Unbound Demo Document".to_owned()),
            command_args: Some("\"%1\"".to_owned()),
            icon: Some("assets/demo.ico".to_owned()),
            component: Some("core".to_owned()),
        }],
        registry_entries: vec![
            RegistryEntrySpec {
                hive: RegistryHive::AutoScope,
                subkey: r"Software\Unbound\Demo".to_owned(),
                value_name: "InstallDir".to_owned(),
                value: RegistryValue::String("{install_dir}".to_owned()),
                component: Some("core".to_owned()),
            },
            RegistryEntrySpec {
                hive: RegistryHive::AutoScope,
                subkey: r"Software\Unbound\Demo".to_owned(),
                value_name: "SchemaRev".to_owned(),
                value: RegistryValue::Dword(1),
                component: Some("core".to_owned()),
            },
        ],
        hooks: HooksSpec {
            pre_install: vec![HookCommand {
                program: "pre-check.exe".to_owned(),
                args: vec!["--version".to_owned(), "{app_version}".to_owned()],
                working_dir: None,
                ignore_failure: false,
            }],
            post_install: vec![HookCommand {
                program: "{install_dir}/bin/demo.exe".to_owned(),
                args: vec!["--register".to_owned()],
                working_dir: Some("{install_dir}".to_owned()),
                ignore_failure: false,
            }],
            pre_uninstall: Vec::new(),
            post_uninstall: Vec::new(),
        },
        theme: ThemeSpec::default(),
    }
}

/// 构造 v1.0.0 载荷文件映射。
fn build_v1_payload_files() -> BTreeMap<String, Vec<(String, Vec<u8>)>> {
    let mut map = BTreeMap::new();
    map.insert(
        "core".to_owned(),
        vec![
            ("bin/demo.exe".to_owned(), b"DEMO_V1_BINARY".to_vec()),
            ("assets/demo.ico".to_owned(), b"ICO_V1".to_vec()),
            ("bin/legacy.dll".to_owned(), b"LEGACY_V1_DLL".to_vec()),
        ],
    );
    map.insert(
        "cli".to_owned(),
        vec![("bin/demo-cli.exe".to_owned(), b"CLI_V1_BINARY".to_vec())],
    );
    map.insert(
        "docs".to_owned(),
        vec![("docs/manual.txt".to_owned(), b"MANUAL_V1".to_vec())],
    );
    map
}

/// 构造 v2.0.0 载荷文件映射（移除 legacy.dll，新增 engine_v2.dll）。
fn build_v2_payload_files() -> BTreeMap<String, Vec<(String, Vec<u8>)>> {
    let mut map = BTreeMap::new();
    map.insert(
        "core".to_owned(),
        vec![
            ("bin/demo.exe".to_owned(), b"DEMO_V2_BINARY".to_vec()),
            ("assets/demo.ico".to_owned(), b"ICO_V2".to_vec()),
            ("bin/engine_v2.dll".to_owned(), b"ENGINE_V2_DLL".to_vec()),
        ],
    );
    map.insert(
        "cli".to_owned(),
        vec![("bin/demo-cli.exe".to_owned(), b"CLI_V2_BINARY".to_vec())],
    );
    map.insert(
        "docs".to_owned(),
        vec![("docs/manual.txt".to_owned(), b"MANUAL_V2".to_vec())],
    );
    map
}

#[test]
fn fresh_install_full_pipeline_with_dependencies_and_registrations() {
    let sys = MockSystemAdapter::new();
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);
    let engine = InstallEngine::new(&sys);

    // 仅显式请求 cli 组件，验证引擎自动展开其依赖 core。
    let mut req = InstallRequest::for_manifest(manifest, InstallAction::Install);
    req.selected_components = vec!["cli".to_owned()];

    let outcome = engine
        .execute(
            req,
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("fresh install should succeed");

    assert_eq!(outcome.action, InstallAction::Install);
    assert_eq!(
        outcome.installed_components,
        vec!["core".to_owned(), "cli".to_owned()]
    );
    assert!(sys.path_exists(&outcome.install_dir.join("bin/demo.exe")));
    assert!(sys.path_exists(&outcome.install_dir.join("bin/demo-cli.exe")));
    assert!(!sys.path_exists(&outcome.install_dir.join("docs/manual.txt")));
    assert!(sys.path_exists(&outcome.install_dir.join("uninstall.exe")));
    assert!(sys.path_exists(&InstallReceipt::receipt_path(&outcome.install_dir)));

    // 验证仅创建了 core 对应的 2 个快捷方式（docs 未选中）。
    assert_eq!(sys.shortcuts().len(), 2);

    // 验证 PATH、文件关联、注册表、ARP 与广播计数。
    assert_eq!(sys.path_entries(InstallScope::PerUser).len(), 1);
    assert_eq!(sys.file_associations().len(), 1);
    assert_eq!(sys.file_associations()[0].extension, ".udemo");

    assert_eq!(
        sys.registry_value(
            RegistryHive::CurrentUser,
            InstallScope::PerUser,
            r"Software\Unbound\Demo",
            "SchemaRev",
        ),
        Some(RegistryValue::Dword(1))
    );
    assert!(matches!(
        sys.registry_value(
            RegistryHive::CurrentUser,
            InstallScope::PerUser,
            r"Software\Unbound\Demo",
            "InstallDir",
        ),
        Some(RegistryValue::String(ref v)) if v.contains("com.unbound.demo")
    ));

    let arp = sys
        .arp_entry(InstallScope::PerUser, "com.unbound.demo")
        .expect("ARP entry should be registered");
    assert_eq!(arp.display_version, "1.0.0");
    assert_eq!(arp.publisher, "Unbound UI");
    assert_eq!(sys.broadcast_count(), 1);

    // 验证前置与后置钩子按顺序执行。
    let cmds = sys.executed_commands();
    assert_eq!(cmds.len(), 2);
    assert_eq!(cmds[0].program, "pre-check.exe");
    assert_eq!(cmds[0].args, vec!["--version", "1.0.0"]);
    assert!(cmds[1].program.ends_with("bin/demo.exe"));
    assert_eq!(cmds[1].args, vec!["--register"]);
}

#[test]
fn upgrade_from_v1_to_v2_updates_files_and_arp_version() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);

    let v1_manifest = build_sample_manifest("1.0.0");
    let v1_payload = InMemoryPayload::new(v1_manifest.clone(), build_v1_payload_files(), &sys);
    let v1_req = InstallRequest::for_manifest(v1_manifest, InstallAction::Install);
    let v1_outcome = engine
        .execute(
            v1_req,
            Some(&v1_payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("v1 install should succeed");
    assert!(sys.path_exists(&v1_outcome.install_dir.join("bin/legacy.dll")));

    // 探测已有安装状态应识别为可升级。
    let v2_manifest = build_sample_manifest("2.0.0");
    let state = engine
        .detect_existing_install(&v2_manifest, InstallScope::PerUser, None)
        .expect("detect_existing_install should succeed");
    assert!(matches!(
        state,
        ExistingInstallState::UpgradeAvailable {
            ref current,
            ref target,
            ..
        } if current.to_string() == "1.0.0" && target.to_string() == "2.0.0"
    ));

    let v2_payload = InMemoryPayload::new(v2_manifest.clone(), build_v2_payload_files(), &sys);
    let v2_req = InstallRequest::for_manifest(v2_manifest, InstallAction::Upgrade);
    let v2_outcome = engine
        .execute(
            v2_req,
            Some(&v2_payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("upgrade should succeed");

    // 旧文件已清理，新文件已写入，ARP 与收据均更新至 2.0.0。
    assert!(!sys.path_exists(&v2_outcome.install_dir.join("bin/legacy.dll")));
    assert!(sys.path_exists(&v2_outcome.install_dir.join("bin/engine_v2.dll")));
    assert_eq!(
        sys.read_file(&v2_outcome.install_dir.join("bin/demo.exe"))
            .expect("updated binary should exist"),
        b"DEMO_V2_BINARY"
    );
    let arp = sys
        .arp_entry(InstallScope::PerUser, "com.unbound.demo")
        .expect("ARP should remain registered");
    assert_eq!(arp.display_version, "2.0.0");
    assert_eq!(
        v2_outcome.receipt.as_ref().map(|r| r.version.as_str()),
        Some("2.0.0")
    );
}

#[test]
fn repair_restores_deleted_files_and_registrations() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let install_outcome = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("initial install should succeed");

    // 人为破坏：删除主程序并清空一条注册表值。
    let exe_path = install_outcome.install_dir.join("bin/demo.exe");
    sys.remove_file(&exe_path)
        .expect("simulated corruption should delete exe");
    sys.delete_registry_value(
        RegistryHive::CurrentUser,
        InstallScope::PerUser,
        r"Software\Unbound\Demo",
        "SchemaRev",
    )
    .expect("simulated corruption should delete registry value");
    assert!(!sys.path_exists(&exe_path));

    let repair_outcome = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Repair),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("repair should succeed");

    assert_eq!(repair_outcome.action, InstallAction::Repair);
    assert!(sys.path_exists(&exe_path));
    assert_eq!(
        sys.read_file(&exe_path).expect("repaired exe should exist"),
        b"DEMO_V1_BINARY"
    );
    assert_eq!(
        sys.registry_value(
            RegistryHive::CurrentUser,
            InstallScope::PerUser,
            r"Software\Unbound\Demo",
            "SchemaRev",
        ),
        Some(RegistryValue::Dword(1))
    );
}

#[test]
fn modify_components_adds_and_removes_optional_components() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    // 初始安装全部组件（core + cli + docs）。
    let mut install_req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    install_req.selected_components = vec!["core".to_owned(), "cli".to_owned(), "docs".to_owned()];
    let initial = engine
        .execute(
            install_req,
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("initial full install should succeed");
    assert!(sys.path_exists(&initial.install_dir.join("docs/manual.txt")));
    assert_eq!(sys.shortcuts().len(), 3);

    // 修改组件：移除 docs，仅保留 core 与 cli。
    let mut modify_req = InstallRequest::for_manifest(manifest, InstallAction::Modify);
    modify_req.selected_components = vec!["core".to_owned(), "cli".to_owned()];
    let modified = engine
        .execute(
            modify_req,
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("modify should succeed");

    assert_eq!(modified.action, InstallAction::Modify);
    assert_eq!(
        modified.installed_components,
        vec!["core".to_owned(), "cli".to_owned()]
    );
    assert!(!sys.path_exists(&modified.install_dir.join("docs/manual.txt")));
    assert!(sys.path_exists(&modified.install_dir.join("bin/demo-cli.exe")));
    assert!(
        modified
            .removed_files
            .iter()
            .any(|p| p.ends_with("docs/manual.txt"))
    );
    let receipt = modified.receipt.expect("modify should produce receipt");
    assert_eq!(receipt.shortcuts.len(), 2);
}

#[test]
fn uninstall_cleans_all_files_shortcuts_path_associations_registry_and_arp() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let install_outcome = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install should succeed");

    let broadcasts_after_install = sys.broadcast_count();
    let uninstall_outcome = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Uninstall),
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("uninstall should succeed");

    assert_eq!(uninstall_outcome.action, InstallAction::Uninstall);
    assert!(!sys.path_exists(&install_outcome.install_dir.join("bin/demo.exe")));
    assert!(!sys.path_exists(&install_outcome.install_dir.join("uninstall.exe")));
    assert!(!sys.path_exists(&InstallReceipt::receipt_path(&install_outcome.install_dir)));
    assert!(!sys.is_dir(&install_outcome.install_dir));
    assert!(sys.shortcuts().is_empty());
    assert!(sys.path_entries(InstallScope::PerUser).is_empty());
    assert!(sys.file_associations().is_empty());
    assert_eq!(sys.registry_len(), 0);
    assert!(sys.arp_entries().is_empty());
    assert_eq!(sys.broadcast_count(), broadcasts_after_install + 1);
}

#[test]
fn fault_injection_at_shortcut_rolls_back_cleanly() {
    let sys = MockSystemAdapter::new();
    sys.inject_fail_on_shortcut(Some("Unbound Demo Start".to_owned()));

    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let install_dir = engine.resolve_install_dir(&manifest, InstallScope::PerUser, None);
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let err = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("shortcut fault should abort installation");

    assert!(matches!(
        err,
        InstallerError::System { ref operation, .. } if operation == "create_shortcut"
    ));

    // 验证 LIFO 回滚后文件系统、快捷方式、PATH、注册表与 ARP 全部零残留。
    assert!(!sys.path_exists(&install_dir.join("bin/demo.exe")));
    assert!(!sys.path_exists(&install_dir.join("bin/demo-cli.exe")));
    assert!(sys.shortcuts().is_empty());
    assert!(sys.path_entries(InstallScope::PerUser).is_empty());
    assert!(sys.file_associations().is_empty());
    assert_eq!(sys.registry_len(), 0);
    assert!(sys.arp_entries().is_empty());
}

#[test]
fn fault_injection_at_path_add_rolls_back_shortcuts_and_files() {
    let sys = MockSystemAdapter::new();
    sys.inject_fail_on_path_add();

    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let install_dir = engine.resolve_install_dir(&manifest, InstallScope::PerUser, None);
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let err = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("PATH fault should abort installation");

    assert!(matches!(
        err,
        InstallerError::System { ref operation, .. } if operation == "add_to_path"
    ));

    assert!(!sys.path_exists(&install_dir.join("bin/demo.exe")));
    assert!(sys.shortcuts().is_empty());
    assert!(sys.path_entries(InstallScope::PerUser).is_empty());
    assert!(sys.file_associations().is_empty());
    assert_eq!(sys.registry_len(), 0);
    assert!(sys.arp_entries().is_empty());
}

#[test]
fn fault_injection_at_arp_rolls_back_all_side_effects_and_restores_previous_registry() {
    let sys = MockSystemAdapter::new();
    // 预置一条已有注册表值，验证回滚时会精准恢复旧值而非直接删除。
    sys.write_registry(
        RegistryHive::CurrentUser,
        InstallScope::PerUser,
        r"Software\Unbound\Demo",
        "SchemaRev",
        &RegistryValue::Dword(99),
    )
    .expect("seeding pre-existing registry value should succeed");
    sys.inject_fail_on_arp();

    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let install_dir = engine.resolve_install_dir(&manifest, InstallScope::PerUser, None);
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let err = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("ARP fault should abort installation");

    assert!(matches!(
        err,
        InstallerError::System { ref operation, .. } if operation == "register_arp"
    ));

    // 所有新建文件、卸载器副本、快捷方式、PATH、文件关联与新增注册表项全部清理干净。
    assert!(!sys.path_exists(&install_dir.join("bin/demo.exe")));
    assert!(!sys.path_exists(&install_dir.join("uninstall.exe")));
    assert!(sys.shortcuts().is_empty());
    assert!(sys.path_entries(InstallScope::PerUser).is_empty());
    assert!(sys.file_associations().is_empty());
    assert!(sys.arp_entries().is_empty());

    // 新增的 InstallDir 被回滚删除，原有的 SchemaRev 精准恢复为 99。
    assert_eq!(
        sys.registry_value(
            RegistryHive::CurrentUser,
            InstallScope::PerUser,
            r"Software\Unbound\Demo",
            "InstallDir",
        ),
        None
    );
    assert_eq!(
        sys.registry_value(
            RegistryHive::CurrentUser,
            InstallScope::PerUser,
            r"Software\Unbound\Demo",
            "SchemaRev",
        ),
        Some(RegistryValue::Dword(99))
    );
}

#[test]
fn fault_injection_during_upgrade_restores_v1_backup() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);

    let v1_manifest = build_sample_manifest("1.0.0");
    let v1_payload = InMemoryPayload::new(v1_manifest.clone(), build_v1_payload_files(), &sys);
    let v1_outcome = engine
        .execute(
            InstallRequest::for_manifest(v1_manifest, InstallAction::Install),
            Some(&v1_payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("v1 install should succeed");

    // 升级到 v2.0.0 时在 ARP 阶段注入失败，验证备份还原到 v1.0.0。
    sys.inject_fail_on_arp();
    let v2_manifest = build_sample_manifest("2.0.0");
    let v2_payload = InMemoryPayload::new(v2_manifest.clone(), build_v2_payload_files(), &sys);
    let err = engine
        .execute(
            InstallRequest::for_manifest(v2_manifest, InstallAction::Upgrade),
            Some(&v2_payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("upgrade should fail on injected ARP fault");
    assert!(matches!(
        err,
        InstallerError::System { ref operation, .. } if operation == "register_arp"
    ));

    // v1 二进制、legacy.dll 与 v1 收据均从备份完整恢复，v2 新增文件已清理。
    assert_eq!(
        sys.read_file(&v1_outcome.install_dir.join("bin/demo.exe"))
            .expect("v1 binary should be restored"),
        b"DEMO_V1_BINARY"
    );
    assert!(sys.path_exists(&v1_outcome.install_dir.join("bin/legacy.dll")));
    assert!(!sys.path_exists(&v1_outcome.install_dir.join("bin/engine_v2.dll")));

    let restored_receipt = InstallReceipt::load_from_adapter(&sys, &v1_outcome.install_dir)
        .expect("receipt should load")
        .expect("v1 receipt should be restored");
    assert_eq!(restored_receipt.version, "1.0.0");
}

#[test]
fn preflight_blocks_running_process_and_allows_force() {
    let sys = MockSystemAdapter::new();
    // 使用不同大小写验证进程名大小写不敏感匹配。
    sys.set_running_processes(vec!["DEMO.EXE".to_owned()]);

    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let err = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("running process should block installation");
    assert!(
        matches!(err, InstallerError::ProcessRunning(ref procs) if procs == &vec!["demo.exe".to_owned()])
    );

    // 启用 force 后可绕过进程拦截。
    let mut forced_req = InstallRequest::for_manifest(manifest, InstallAction::Install);
    forced_req.force = true;
    engine
        .execute(
            forced_req,
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("force install should bypass running process check");
}

#[test]
fn preflight_blocks_insufficient_disk_space() {
    let sys = MockSystemAdapter::new();
    sys.set_available_disk_space(512);

    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let err = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("insufficient disk space should block installation");

    assert!(matches!(
        err,
        InstallerError::InsufficientDiskSpace { available: 512, .. }
    ));
}

#[test]
fn per_machine_requires_elevation_and_records_relaunch_args() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    // 未提权且不允许自动重启：直接返回 ElevationRequired，不调用 relaunch_elevated。
    let mut req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    req.scope = InstallScope::PerMachine;
    req.allow_elevation = false;
    let err = engine
        .execute(
            req,
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("non-elevated per-machine install should require elevation");
    assert!(matches!(err, InstallerError::ElevationRequired));
    assert!(sys.relaunch_calls().is_empty());

    // 允许提权重启时，应记录透传参数并返回 ElevationRequired 让当前进程退出。
    let mut relaunch_req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    relaunch_req.scope = InstallScope::PerMachine;
    relaunch_req.allow_elevation = true;
    relaunch_req.elevation_args = vec![
        "--silent".to_owned(),
        "--scope".to_owned(),
        "machine".to_owned(),
    ];
    let err = engine
        .execute(
            relaunch_req,
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("relaunch should still return ElevationRequired to terminate unelevated host");
    assert!(matches!(err, InstallerError::ElevationRequired));
    assert_eq!(
        sys.relaunch_calls(),
        vec![vec![
            "--silent".to_owned(),
            "--scope".to_owned(),
            "machine".to_owned()
        ]]
    );

    // 提权后 Per-Machine 安装顺利完成并写入 Machine 作用域。
    sys.set_elevated(true);
    let mut elevated_req = InstallRequest::for_manifest(manifest, InstallAction::Install);
    elevated_req.scope = InstallScope::PerMachine;
    let outcome = engine
        .execute(
            elevated_req,
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("elevated per-machine install should succeed");
    assert_eq!(outcome.scope, InstallScope::PerMachine);
    assert!(
        sys.arp_entry(InstallScope::PerMachine, "com.unbound.demo")
            .is_some()
    );
    assert_eq!(sys.path_entries(InstallScope::PerMachine).len(), 1);
}

#[test]
fn mock_command_handler_and_nth_write_fault_injection() {
    let sys = MockSystemAdapter::new();
    sys.set_command_handler(Arc::new(|program, _args, _dir| {
        Ok(unbound_installer_core::CommandOutput {
            exit_code: Some(0),
            stdout: format!("handled {program}"),
            stderr: String::new(),
        })
    }));
    // 第 2 次文件写入时触发故障注入。
    sys.inject_fail_on_nth_write(2);

    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let install_dir = engine.resolve_install_dir(&manifest, InstallScope::PerUser, None);
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let err = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("2nd file write should fail");
    assert!(matches!(
        err,
        InstallerError::System { ref operation, .. } if operation == "write_file"
    ));

    // 第 1 次写入的文件应已被回滚清理。
    assert!(!sys.path_exists(&install_dir.join("bin/demo.exe")));
    assert_eq!(sys.executed_commands().len(), 1);
}

#[cfg(not(windows))]
#[test]
fn native_unix_adapter_real_filesystem_install_and_uninstall() {
    use unbound_installer_win::NativeSystemAdapter;

    let temp_dir = tempfile::tempdir().expect("tempdir should be created");
    let state_dir = temp_dir.path().join("state");
    let install_dir = temp_dir.path().join("app-install");

    let sys = NativeSystemAdapter::with_state_dir(state_dir);
    let engine = InstallEngine::new(&sys);

    let mut manifest = build_sample_manifest("1.0.0");
    manifest.hooks = HooksSpec::default();
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let mut req = InstallRequest::for_manifest(manifest.clone(), InstallAction::Install);
    req.install_dir = Some(install_dir.clone());
    let installed = engine
        .execute(
            req,
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("native unix install should succeed");

    assert!(install_dir.join("bin/demo.exe").exists());
    assert!(InstallReceipt::receipt_path(&install_dir).exists());
    assert_eq!(installed.install_dir, install_dir);

    let mut uninstall_req = InstallRequest::for_manifest(manifest, InstallAction::Uninstall);
    uninstall_req.install_dir = Some(install_dir.clone());
    engine
        .execute(
            uninstall_req,
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("native unix uninstall should succeed");

    assert!(!install_dir.join("bin/demo.exe").exists());
    assert!(!InstallReceipt::receipt_path(&install_dir).exists());
}

#[test]
fn upgrade_rollback_preserves_previous_arp_shortcuts_and_file_associations() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);

    // 先完整安装 1.0.0 版本（不含外部钩子，聚焦系统集成项回滚）。
    let mut v1 = build_sample_manifest("1.0.0");
    v1.hooks = HooksSpec::default();
    let payload_v1 = InMemoryPayload::new(v1.clone(), build_v1_payload_files(), &sys);
    let outcome_v1 = engine
        .execute(
            InstallRequest::for_manifest(v1, InstallAction::Install),
            Some(&payload_v1),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("v1 install should succeed");
    let v1_receipt = outcome_v1.receipt.expect("v1 receipt");
    assert!(!v1_receipt.shortcuts.is_empty());
    assert!(!v1_receipt.file_associations.is_empty());
    assert_eq!(
        sys.arp_entry(InstallScope::PerUser, "com.unbound.demo")
            .expect("v1 ARP must exist")
            .display_version,
        "1.0.0"
    );

    // 升级到 2.0.0 时在最后广播阶段注入失败，强制触发事务回滚。
    sys.set_fault_injection(unbound_installer_win::FaultInjection {
        fail_on_broadcast: true,
        ..unbound_installer_win::FaultInjection::default()
    });
    let mut v2 = build_sample_manifest("2.0.0");
    v2.hooks = HooksSpec::default();
    let payload_v2 = InMemoryPayload::new(v2.clone(), build_v2_payload_files(), &sys);
    let err = engine
        .execute(
            InstallRequest::for_manifest(v2, InstallAction::Upgrade),
            Some(&payload_v2),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("upgrade should fail on broadcast");
    assert!(matches!(err, InstallerError::System { .. }));

    // 确认回滚后旧版 ARP 仍然存在且版本已恢复为 1.0.0。
    let restored_arp = sys
        .arp_entry(InstallScope::PerUser, "com.unbound.demo")
        .expect("previous ARP must be preserved after failed upgrade rollback");
    assert_eq!(restored_arp.display_version, "1.0.0");

    // 确认旧版快捷方式与文件关联均未被回滚误删。
    for shortcut in &v1_receipt.shortcuts {
        assert!(
            sys.path_exists(shortcut),
            "existing shortcut '{}' must survive failed upgrade rollback",
            shortcut.display()
        );
    }
    let current_assocs = sys.file_associations();
    for assoc in &v1_receipt.file_associations {
        assert!(
            current_assocs.iter().any(
                |item| item.scope == InstallScope::PerUser && item.extension == assoc.extension
            ),
            "existing file association '{}' must survive failed upgrade rollback",
            assoc.extension
        );
    }
}

#[test]
fn uninstall_downgrades_locked_self_uninstaller_removal_to_warning() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);

    let mut manifest = build_sample_manifest("1.0.0");
    manifest.hooks = HooksSpec::default();
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);
    let installed = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install should succeed");

    let uninstaller_path = installed
        .receipt
        .expect("receipt")
        .uninstaller_path
        .expect("uninstaller path");

    // 通过包装适配器精准模拟仅锁定正在运行的 uninstall.exe（路径大小写与分隔符不同）。
    let receipt_path = InstallReceipt::receipt_path(&installed.install_dir);
    assert!(sys.path_exists(&receipt_path));
    struct LockedSelfUninstallerAdapter<'a> {
        inner: &'a MockSystemAdapter,
        locked_target: PathBuf,
    }

    impl SystemAdapter for LockedSelfUninstallerAdapter<'_> {
        fn env_var(&self, name: &str) -> Option<String> {
            self.inner.env_var(name)
        }
        fn available_disk_space(&self, path: &Path) -> Result<u64> {
            self.inner.available_disk_space(path)
        }
        fn is_elevated(&self) -> bool {
            self.inner.is_elevated()
        }
        fn relaunch_elevated(&self, args: &[String]) -> Result<()> {
            self.inner.relaunch_elevated(args)
        }
        fn create_dir_all(&self, path: &Path) -> Result<()> {
            self.inner.create_dir_all(path)
        }
        fn remove_dir(&self, path: &Path) -> Result<()> {
            self.inner.remove_dir(path)
        }
        fn remove_dir_all(&self, path: &Path) -> Result<()> {
            self.inner.remove_dir_all(path)
        }
        fn path_exists(&self, path: &Path) -> bool {
            self.inner.path_exists(path)
        }
        fn is_dir(&self, path: &Path) -> bool {
            self.inner.is_dir(path)
        }
        fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
            self.inner.read_file(path)
        }
        fn write_file(&self, path: &Path, content: &[u8]) -> Result<()> {
            self.inner.write_file(path, content)
        }
        fn copy_file(&self, from: &Path, to: &Path) -> Result<()> {
            self.inner.copy_file(from, to)
        }
        fn remove_file(&self, path: &Path) -> Result<()> {
            if path == self.locked_target {
                return Err(InstallerError::System {
                    operation: "remove_file".to_owned(),
                    detail: "sharing violation: uninstaller executable is running".to_owned(),
                });
            }
            self.inner.remove_file(path)
        }
        fn current_executable(&self) -> Result<PathBuf> {
            Ok(PathBuf::from(
                self.locked_target
                    .to_string_lossy()
                    .replace('/', "\\")
                    .to_ascii_uppercase(),
            ))
        }
        fn read_registry(
            &self,
            hive: RegistryHive,
            scope: InstallScope,
            subkey: &str,
            value_name: &str,
        ) -> Result<Option<RegistryValue>> {
            self.inner.read_registry(hive, scope, subkey, value_name)
        }
        fn write_registry(
            &self,
            hive: RegistryHive,
            scope: InstallScope,
            subkey: &str,
            value_name: &str,
            value: &RegistryValue,
        ) -> Result<()> {
            self.inner
                .write_registry(hive, scope, subkey, value_name, value)
        }
        fn delete_registry_value(
            &self,
            hive: RegistryHive,
            scope: InstallScope,
            subkey: &str,
            value_name: &str,
        ) -> Result<()> {
            self.inner
                .delete_registry_value(hive, scope, subkey, value_name)
        }
        fn delete_registry_key(
            &self,
            hive: RegistryHive,
            scope: InstallScope,
            subkey: &str,
        ) -> Result<()> {
            self.inner.delete_registry_key(hive, scope, subkey)
        }
        fn register_arp(&self, entry: &unbound_installer_core::ArpEntry) -> Result<()> {
            self.inner.register_arp(entry)
        }
        fn unregister_arp(&self, app_id: &str, scope: InstallScope) -> Result<()> {
            self.inner.unregister_arp(app_id, scope)
        }
        fn create_shortcut(
            &self,
            req: &unbound_installer_core::ShortcutRequest,
        ) -> Result<PathBuf> {
            self.inner.create_shortcut(req)
        }
        fn remove_shortcut(&self, path: &Path) -> Result<()> {
            self.inner.remove_shortcut(path)
        }
        fn add_to_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
            self.inner.add_to_path(dir, scope)
        }
        fn remove_from_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
            self.inner.remove_from_path(dir, scope)
        }
        fn broadcast_environment_change(&self) -> Result<()> {
            self.inner.broadcast_environment_change()
        }
        fn register_file_association(
            &self,
            req: &unbound_installer_core::FileAssociationRequest,
        ) -> Result<()> {
            self.inner.register_file_association(req)
        }
        fn unregister_file_association(
            &self,
            extension: &str,
            prog_id: &str,
            scope: InstallScope,
        ) -> Result<()> {
            self.inner
                .unregister_file_association(extension, prog_id, scope)
        }
        fn find_running_processes(&self, names: &[String]) -> Result<Vec<String>> {
            self.inner.find_running_processes(names)
        }
        fn run_command(
            &self,
            program: &str,
            args: &[String],
            working_dir: Option<&Path>,
        ) -> Result<unbound_installer_core::CommandOutput> {
            self.inner.run_command(program, args, working_dir)
        }
        fn schedule_self_delete(&self, exe_path: &Path, install_dir: &Path) -> Result<()> {
            self.inner.schedule_self_delete(exe_path, install_dir)
        }
    }

    let wrapped = LockedSelfUninstallerAdapter {
        inner: &sys,
        locked_target: uninstaller_path.clone(),
    };
    let wrapped_engine = InstallEngine::new(&wrapped);
    let mut uninstall_req = InstallRequest::for_manifest(manifest, InstallAction::Uninstall);
    uninstall_req.install_dir = Some(installed.install_dir.clone());
    let outcome = wrapped_engine
        .execute(
            uninstall_req,
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("uninstall should succeed and defer running uninstaller via schedule_self_delete");

    assert!(!sys.path_exists(&receipt_path));
    let norm = |p: &Path| p.to_string_lossy().replace('\\', "/");
    assert!(
        sys.self_delete_calls()
            .iter()
            .any(|(exe, dir)| norm(exe) == norm(&uninstaller_path)
                && norm(dir) == norm(&installed.install_dir)),
        "expected schedule_self_delete to be invoked for running uninstaller, got: {:?}, warnings: {:?}",
        sys.self_delete_calls(),
        outcome.warnings
    );
}

#[test]
fn mock_adapter_budget_dedup_symlink_and_partial_permission_denied() {
    use unbound_installer_core::{
        CleanupPolicy, OwnershipBucket, PathOwnershipBudget, ResolvedStoragePath, StorageCategory,
        StoragePathSpec,
    };

    let sys = MockSystemAdapter::new();
    let app_dir = PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/com.unbound.demo");
    let data_dir = app_dir.join("data");
    let cache_dir = data_dir.join("cache");
    let locked_dir = data_dir.join("locked_sub");
    let symlink_loop = cache_dir.join("loop_link");
    let shared_instances = PathBuf::from("C:/Users/TestUser/AppData/Local/unbound-ui/instances");

    sys.seed_file(app_dir.join("bin/demo.exe"), vec![0x11u8; 4096]);
    sys.seed_file(data_dir.join("state.db"), vec![0x22u8; 2048]);
    sys.seed_file(cache_dir.join("shader.bin"), vec![0x33u8; 1024]);
    sys.seed_file(locked_dir.join("secret.bin"), vec![0x44u8; 8192]);
    sys.add_permission_denied(&locked_dir);
    sys.seed_file(symlink_loop.join("huge.bin"), vec![0x55u8; 16384]);
    sys.add_symlink(&symlink_loop);
    sys.seed_file(shared_instances.join("demo-1.json"), vec![0x66u8; 512]);
    sys.seed_file(shared_instances.join("other-app.json"), vec![0x77u8; 9999]);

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
            path: shared_instances.clone(),
            category: StorageCategory::Runtime,
            cleanup_policy: CleanupPolicy::RemoveByDefault,
            prune_empty_parent: false,
            match_glob: Some("demo-*.json".to_owned()),
        },
    ]);

    let summary = budget.compute(&sys);
    // 1. 零重复计费 + symlink 跳过 + 共享目录仅统计匹配 glob 的本应用文件。
    assert_eq!(summary.app.bytes, 4096);
    assert_eq!(summary.user_data_bytes(), 2048);
    assert_eq!(summary.regenerable_bytes(), 1024 + 512);
    assert_eq!(summary.total_bytes(), 4096 + 2048 + 1024 + 512);
    // 2. 局部 PermissionDenied 仅跳过并计数，绝不退化为 0 或 Unknown。
    assert_eq!(summary.skipped_entries(), 1);
    assert!(!summary.all_warnings().is_empty());

    // 3. 验证通过引擎卸载时，共享目录仅删 demo-*.json 而完整保留 other-app.json。
    let mut manifest = build_sample_manifest("1.0.0");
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
        StoragePathSpec {
            path: "%LOCALAPPDATA%/unbound-ui/instances".to_owned(),
            category: StorageCategory::Runtime,
            cleanup_policy: CleanupPolicy::RemoveByDefault,
            prune_empty_parent: false,
            match_glob: Some("demo-*.json".to_owned()),
        },
    ];

    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);
    let engine = InstallEngine::new(&sys);
    let cancel = CancellationToken::new();

    let install_out = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &cancel,
        )
        .expect("install succeeds");

    // 校验 ARP EstimatedSize 零重复计费（不包含 symlink 与 other-app.json）。
    let arp = sys
        .arp_entry(InstallScope::PerUser, &manifest.app.id)
        .expect("arp registered");
    assert!(arp.estimated_size_kb > 0);
    assert!(arp.estimated_size_kb < 64);

    // 卸载：默认清理可再生资产（cache + runtime glob），保留 user_data 与跨应用文件。
    let uninst = InstallRequest::for_manifest(manifest, InstallAction::Uninstall);
    engine
        .execute(uninst, None, &NoopProgressSink, &cancel)
        .expect("uninstall succeeds");
    assert!(!sys.path_exists(&shared_instances.join("demo-1.json")));
    assert!(sys.path_exists(&shared_instances.join("other-app.json")));
    assert!(!sys.path_exists(&install_out.install_dir.join("data/cache")));
    assert!(sys.path_exists(&install_out.install_dir.join("data/state.db")));
}

/// 构造单组件精简测试清单（便于按需定制卸载策略、注册表、快捷方式与钩子）。
fn make_minimal_manifest(app_id: &str, version: &str) -> InstallerManifest {
    let mut manifest = build_sample_manifest(version);
    manifest.app.id = app_id.to_owned();
    manifest.app.name = app_id.to_owned();
    manifest.components = vec![ComponentSpec {
        id: "core".to_owned(),
        name: "Core".to_owned(),
        description: None,
        required: true,
        default_selected: true,
        size_bytes: 1024,
        depends_on: Vec::new(),
        payload_prefix: String::new(),
        parent: None,
    }];
    manifest.storage_paths.clear();
    manifest.shortcuts.clear();
    manifest.path_entries.clear();
    manifest.file_associations.clear();
    manifest.registry_entries.clear();
    manifest.hooks = HooksSpec::default();
    manifest
}

#[test]
fn uninstall_uses_receipt_manifest_snapshot_for_processes_and_hooks_without_payload() {
    let mut manifest = make_minimal_manifest("com.unbound.snapshot", "1.0.0");
    manifest.app.executable = "real-editor.exe".to_owned();
    manifest.install.running_processes = vec!["real-helper.exe".to_owned()];
    manifest.hooks = HooksSpec {
        pre_uninstall: vec![HookCommand {
            program: "hook-pre.exe".to_owned(),
            args: vec!["--phase".to_owned(), "pre".to_owned()],
            working_dir: None,
            ignore_failure: false,
        }],
        post_uninstall: vec![HookCommand {
            program: "hook-post.exe".to_owned(),
            args: vec!["--phase".to_owned(), "post".to_owned()],
            working_dir: None,
            ignore_failure: false,
        }],
        ..HooksSpec::default()
    };

    let sys = MockSystemAdapter::new();
    let installer_exe = PathBuf::from("C:/Downloads/snapshot-setup.exe");
    let mut bundled = b"STUB_PURE".to_vec();
    bundled.extend_from_slice(&[0xEEu8; 128]);
    sys.set_current_executable(&installer_exe, bundled);

    let mut files = BTreeMap::new();
    files.insert(
        String::new(),
        vec![("real-editor.exe".to_owned(), b"EDITOR_BIN".to_vec())],
    );
    let payload = InMemoryPayload::new(manifest.clone(), files, &sys).with_stub_size(9);

    let engine = InstallEngine::new(&sys);
    let installed = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install with snapshot");

    // 校验安装期生成的 uninstall.exe 已被截断为纯 Stub，不包含载荷。
    let uninstaller_bytes = sys
        .read_file(&installed.install_dir.join("uninstall.exe"))
        .expect("read truncated uninstall.exe");
    assert_eq!(uninstaller_bytes, b"STUB_PURE");

    // 模拟残留的真实进程仍在运行，且无载荷卸载时仅传入极简占位 manifest（依赖 receipt.manifest_snapshot）。
    sys.set_running_processes(vec!["real-helper.exe".to_owned()]);
    let minimal_manifest = make_minimal_manifest("com.unbound.snapshot", "1.0.0");
    let mut blocked_req =
        InstallRequest::for_manifest(minimal_manifest.clone(), InstallAction::Uninstall);
    blocked_req.install_dir = Some(installed.install_dir.clone());
    let err = engine
        .execute(
            blocked_req,
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("snapshot running_processes must block uninstall when active");
    assert!(matches!(
        err,
        InstallerError::ProcessRunning(ref procs) if procs.iter().any(|p| p == "real-helper.exe")
    ));

    // 进程退出后无载荷卸载应成功执行快照中的 pre_uninstall 与 post_uninstall hooks。
    sys.set_running_processes(Vec::new());
    let mut ok_req = InstallRequest::for_manifest(minimal_manifest, InstallAction::Uninstall);
    ok_req.install_dir = Some(installed.install_dir.clone());
    let outcome = engine
        .execute(ok_req, None, &NoopProgressSink, &CancellationToken::new())
        .expect("payload-less uninstall using snapshot");
    assert!(
        outcome.warnings.is_empty(),
        "unexpected warnings: {:?}",
        outcome.warnings
    );

    let cmds = sys.executed_commands();
    assert!(cmds.iter().any(|c| c.program == "hook-pre.exe"));
    assert!(cmds.iter().any(|c| c.program == "hook-post.exe"));
}

#[test]
fn uninstall_owns_install_dir_and_globs_preserves_kept_nested_user_data() {
    use unbound_installer_core::{CleanupPolicy, StorageCategory, StoragePathSpec};

    let mut manifest = make_minimal_manifest("com.unbound.owns", "1.0.0");
    manifest.install.install_dir_cleanup_globs = vec!["*.old".to_owned(), "*.bak".to_owned()];
    manifest.storage_paths.push(StoragePathSpec {
        path: "{install_dir}/user_data".to_owned(),
        category: StorageCategory::UserData,
        cleanup_policy: CleanupPolicy::KeepByDefault,
        prune_empty_parent: false,
        match_glob: None,
    });

    let sys = MockSystemAdapter::new();
    let mut files = BTreeMap::new();
    files.insert(
        String::new(),
        vec![("bin/demo.exe".to_owned(), b"DEMO".to_vec())],
    );
    let payload = InMemoryPayload::new(manifest.clone(), files, &sys);
    let engine = InstallEngine::new(&sys);

    let installed = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install owns");

    // 模拟运行期动态写入：更新器产生的未登记脏文件、glob 备份文件、以及嵌套 user_data 目录。
    let runtime_dirty = installed.install_dir.join("updater/staging.tmp");
    let glob_old = installed.install_dir.join("demo.exe.old");
    let kept_user_file = installed.install_dir.join("user_data/profile.json");
    sys.seed_file(&runtime_dirty, b"DIRTY".to_vec());
    sys.seed_file(&glob_old, b"OLD".to_vec());
    sys.seed_file(&kept_user_file, b"USER_PROFILE".to_vec());

    // 默认卸载（不勾选删除用户数据）：应清光脏文件与 glob 文件，但保留嵌套 user_data/profile.json。
    let mut uninstall_req = InstallRequest::for_manifest(manifest, InstallAction::Uninstall);
    uninstall_req.install_dir = Some(installed.install_dir.clone());
    uninstall_req.remove_data = false;
    let outcome = engine
        .execute(
            uninstall_req,
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("uninstall owns_install_dir");
    assert!(
        outcome.warnings.is_empty(),
        "unexpected warnings: {:?}",
        outcome.warnings
    );
    assert!(
        !sys.path_exists(&runtime_dirty),
        "dirty runtime file should be removed"
    );
    assert!(
        !sys.path_exists(&glob_old),
        "glob-matched file should be removed"
    );
    assert!(
        sys.path_exists(&kept_user_file),
        "kept nested user_data must be preserved"
    );
}

#[test]
fn uninstall_prunes_created_registry_keys_and_respects_system_boundaries() {
    let mut manifest = make_minimal_manifest("com.unbound.reg", "1.0.0");
    manifest.registry_entries = vec![
        RegistryEntrySpec {
            hive: RegistryHive::CurrentUser,
            subkey: "Software\\Unbound\\RegTest\\Settings".to_owned(),
            value_name: "Mode".to_owned(),
            value: RegistryValue::String("fast".to_owned()),
            component: None,
        },
        RegistryEntrySpec {
            hive: RegistryHive::CurrentUser,
            subkey: "Software\\RegisteredApplications".to_owned(),
            value_name: "RegTest".to_owned(),
            value: RegistryValue::String("Software\\Unbound\\RegTest".to_owned()),
            component: None,
        },
    ];

    let sys = MockSystemAdapter::new();
    // 预设系统公共键与既有父键（Software\Unbound 下已有其他应用的键）。
    sys.seed_registry_key(RegistryHive::CurrentUser, InstallScope::PerUser, "Software");
    sys.seed_registry_key(
        RegistryHive::CurrentUser,
        InstallScope::PerUser,
        "Software\\RegisteredApplications",
    );
    sys.seed_registry_key(
        RegistryHive::CurrentUser,
        InstallScope::PerUser,
        "Software\\Unbound",
    );
    sys.seed_registry_key(
        RegistryHive::CurrentUser,
        InstallScope::PerUser,
        "Software\\Unbound\\OtherApp",
    );

    let mut files = BTreeMap::new();
    files.insert(
        String::new(),
        vec![("bin/demo.exe".to_owned(), b"DEMO".to_vec())],
    );
    let payload = InMemoryPayload::new(manifest.clone(), files, &sys);
    let engine = InstallEngine::new(&sys);
    let installed = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install reg");

    let receipt = InstallReceipt::load_from_adapter(&sys, &installed.install_dir)
        .expect("load receipt")
        .expect("receipt exists");
    assert!(
        receipt.created_registry_keys.iter().any(|k| k
            .subkey
            .eq_ignore_ascii_case("Software\\Unbound\\RegTest\\Settings")),
        "expected created_registry_keys to record new Settings key, got: {:?}",
        receipt.created_registry_keys
    );
    assert!(
        !receipt.created_registry_keys.iter().any(|k| k
            .subkey
            .eq_ignore_ascii_case("Software\\RegisteredApplications")),
        "protected system key must never be recorded as created_registry_keys"
    );

    let mut uninstall_req = InstallRequest::for_manifest(manifest, InstallAction::Uninstall);
    uninstall_req.install_dir = Some(installed.install_dir.clone());
    engine
        .execute(
            uninstall_req,
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("uninstall reg");

    assert!(!sys.has_registry_key(
        RegistryHive::CurrentUser,
        InstallScope::PerUser,
        "Software\\Unbound\\RegTest\\Settings"
    ));
    assert!(!sys.has_registry_key(
        RegistryHive::CurrentUser,
        InstallScope::PerUser,
        "Software\\Unbound\\RegTest"
    ));
    // 既有父键与系统公共键必须完好保留。
    assert!(sys.has_registry_key(
        RegistryHive::CurrentUser,
        InstallScope::PerUser,
        "Software\\Unbound"
    ));
    assert!(sys.has_registry_key(
        RegistryHive::CurrentUser,
        InstallScope::PerUser,
        "Software\\Unbound\\OtherApp"
    ));
    assert!(sys.has_registry_key(
        RegistryHive::CurrentUser,
        InstallScope::PerUser,
        "Software\\RegisteredApplications"
    ));
    assert!(sys.has_registry_key(RegistryHive::CurrentUser, InstallScope::PerUser, "Software"));
}

#[test]
fn uninstall_cleans_stale_cross_scope_arp_and_prunes_empty_start_menu_subfolder() {
    use unbound_installer_core::ArpEntry;

    let mut manifest = make_minimal_manifest("com.unbound.arpsm", "1.0.0");
    manifest.shortcuts = vec![ShortcutSpec {
        name: "ArpSm App".to_owned(),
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
        optional: false,
        default_enabled: true,
        component: None,
    }];

    let sys = MockSystemAdapter::new();
    let mut files = BTreeMap::new();
    files.insert(
        String::new(),
        vec![("bin/demo.exe".to_owned(), b"DEMO".to_vec())],
    );
    let payload = InMemoryPayload::new(manifest.clone(), files, &sys);
    let engine = InstallEngine::new(&sys);

    let installed = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install arp_sm");

    // 额外在 PerMachine 作用域注入一条指向同一 install_dir 的旧 ARP 记录。
    sys.register_arp(&ArpEntry {
        app_id: manifest.app.id.clone(),
        display_name: manifest.app.name.clone(),
        display_version: "0.9.0".to_owned(),
        publisher: manifest.app.publisher.clone(),
        install_location: installed.install_dir.clone(),
        uninstall_string: String::new(),
        quiet_uninstall_string: None,
        display_icon: None,
        url_info_about: None,
        help_link: None,
        estimated_size_kb: 1,
        scope: InstallScope::PerMachine,
    })
    .expect("seed stale cross-scope ARP");

    let receipt = InstallReceipt::load_from_adapter(&sys, &installed.install_dir)
        .expect("load receipt")
        .expect("receipt exists");
    let start_menu_subfolder = receipt.shortcuts[0]
        .parent()
        .expect("start menu shortcut has parent subfolder")
        .to_path_buf();
    assert!(sys.is_dir(&start_menu_subfolder));

    let mut uninstall_req =
        InstallRequest::for_manifest(manifest.clone(), InstallAction::Uninstall);
    uninstall_req.install_dir = Some(installed.install_dir.clone());
    engine
        .execute(
            uninstall_req,
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("uninstall arp_sm");

    assert!(
        sys.arp_entry(InstallScope::PerUser, &manifest.app.id)
            .is_none()
    );
    assert!(
        sys.arp_entry(InstallScope::PerMachine, &manifest.app.id)
            .is_none(),
        "stale cross-scope ARP pointing to same install_dir must be removed"
    );
    assert!(
        !sys.path_exists(&start_menu_subfolder),
        "empty Start Menu subfolder should be pruned"
    );
    assert!(
        sys.is_dir(start_menu_subfolder.parent().expect("Programs root")),
        "Start Menu/Programs root must never be deleted"
    );
}

#[test]
fn uninstall_downgrades_locked_files_to_reboot_delete_and_reports_warnings() {
    let manifest = make_minimal_manifest("com.unbound.locked", "1.0.0");
    let sys = MockSystemAdapter::new();
    let mut files = BTreeMap::new();
    files.insert(
        String::new(),
        vec![
            ("bin/demo.exe".to_owned(), b"DEMO".to_vec()),
            ("locked.dll".to_owned(), b"DLL".to_vec()),
        ],
    );
    let payload = InMemoryPayload::new(manifest.clone(), files, &sys);
    let engine = InstallEngine::new(&sys);

    let installed = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install locked");

    let locked_dll = installed.install_dir.join("locked.dll");
    sys.add_locked_path(&locked_dll);

    let mut uninstall_req = InstallRequest::for_manifest(manifest, InstallAction::Uninstall);
    uninstall_req.install_dir = Some(installed.install_dir.clone());
    let outcome = engine
        .execute(
            uninstall_req,
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("uninstall with locked file should succeed with reboot fallback warning");

    let locked_norm = locked_dll.to_string_lossy().replace('\\', "/");
    assert!(
        sys.reboot_delete_paths()
            .iter()
            .any(|p| p.to_string_lossy().replace('\\', "/") == locked_norm),
        "locked file should be scheduled for delete on reboot, got: {:?}",
        sys.reboot_delete_paths()
    );
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("locked.dll") && w.contains("reboot")),
        "expected reboot warning for locked.dll, got: {:?}",
        outcome.warnings
    );
}

#[test]
fn detect_existing_install_prefers_pe_version_over_stale_receipt() {
    let sys = MockSystemAdapter::new();
    let install_dir = PathBuf::from("/apps/Dunting");
    let exe_path = install_dir.join("bin/demo.exe");
    sys.write_file(&exe_path, b"updated-binary-0.1.30").unwrap();
    sys.set_executable_version(&exe_path, "0.1.30.0");

    // 模拟旧版自更新器未更新安装收据（收据停留在 0.1.26）
    let receipt = InstallReceipt {
        schema_version: CURRENT_SCHEMA_VERSION,
        app_id: "com.unbound.demo".to_owned(),
        app_name: "Demo App".to_owned(),
        version: "0.1.26".to_owned(),
        scope: InstallScope::PerUser,
        install_dir: install_dir.clone(),
        installed_components: vec!["core".to_owned()],
        installed_files: vec![exe_path],
        shortcuts: Vec::new(),
        shortcut_locations_offered: Vec::new(),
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
    receipt.save_to_adapter(&sys).unwrap();

    let manifest = build_sample_manifest("0.1.30");
    let engine = InstallEngine::new(&sys);
    let state = engine
        .detect_existing_install(&manifest, InstallScope::PerUser, Some(&install_dir))
        .expect("detect_existing_install should succeed");

    match state {
        ExistingInstallState::SameVersion { version, receipt } => {
            assert_eq!(version.to_string(), "0.1.30");
            assert_eq!(receipt.version, "0.1.30");
        }
        other => panic!("expected SameVersion(0.1.30) from PE version, got {other:?}"),
    }
}

#[test]
fn detect_existing_install_uses_cli_probe_when_pe_version_missing() {
    let sys = MockSystemAdapter::new();
    let install_dir = PathBuf::from("/apps/Dunting");
    let exe_path = install_dir.join("bin/demo.exe");
    sys.write_file(&exe_path, b"legacy-0.1.30-no-pe-version")
        .unwrap();
    sys.set_cli_version_probe(&exe_path, "dunting 0.1.30\n");

    let receipt = InstallReceipt {
        schema_version: CURRENT_SCHEMA_VERSION,
        app_id: "com.unbound.demo".to_owned(),
        app_name: "Demo App".to_owned(),
        version: "0.1.26".to_owned(),
        scope: InstallScope::PerUser,
        install_dir: install_dir.clone(),
        installed_components: vec!["core".to_owned()],
        installed_files: vec![exe_path],
        shortcuts: Vec::new(),
        shortcut_locations_offered: Vec::new(),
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
    receipt.save_to_adapter(&sys).unwrap();

    let mut manifest = build_sample_manifest("0.1.30");
    manifest.app.version_probe_args = vec!["--version".to_owned()];

    let engine = InstallEngine::new(&sys);
    let state = engine
        .detect_existing_install(&manifest, InstallScope::PerUser, Some(&install_dir))
        .expect("detect_existing_install should succeed");

    match state {
        ExistingInstallState::SameVersion { version, receipt } => {
            assert_eq!(version.to_string(), "0.1.30");
            assert_eq!(receipt.version, "0.1.30");
        }
        other => panic!("expected SameVersion(0.1.30) from CLI probe, got {other:?}"),
    }
}

#[test]
fn detect_existing_install_falls_back_to_newer_arp_display_version() {
    let sys = MockSystemAdapter::new();
    let install_dir = PathBuf::from("/apps/Dunting");
    let exe_path = install_dir.join("bin/demo.exe");
    sys.write_file(&exe_path, b"binary-without-pe-or-cli-probe")
        .unwrap();

    sys.register_arp(&unbound_installer_core::ArpEntry {
        app_id: "com.unbound.demo".to_owned(),
        display_name: "Demo App".to_owned(),
        display_version: "0.1.31".to_owned(),
        publisher: "Example".to_owned(),
        install_location: install_dir.clone(),
        uninstall_string: "uninstall.exe".to_owned(),
        quiet_uninstall_string: None,
        display_icon: None,
        url_info_about: None,
        help_link: None,
        estimated_size_kb: 1024,
        scope: InstallScope::PerUser,
    })
    .unwrap();

    let receipt = InstallReceipt {
        schema_version: CURRENT_SCHEMA_VERSION,
        app_id: "com.unbound.demo".to_owned(),
        app_name: "Demo App".to_owned(),
        version: "0.1.26".to_owned(),
        scope: InstallScope::PerUser,
        install_dir: install_dir.clone(),
        installed_components: vec!["core".to_owned()],
        installed_files: vec![exe_path],
        shortcuts: Vec::new(),
        shortcut_locations_offered: Vec::new(),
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
    receipt.save_to_adapter(&sys).unwrap();

    let manifest = build_sample_manifest("0.1.30");
    let engine = InstallEngine::new(&sys);
    let state = engine
        .detect_existing_install(&manifest, InstallScope::PerUser, Some(&install_dir))
        .expect("detect_existing_install should succeed");

    match state {
        ExistingInstallState::DowngradeDetected {
            current,
            target,
            receipt,
        } => {
            assert_eq!(current.to_string(), "0.1.31");
            assert_eq!(target.to_string(), "0.1.30");
            assert_eq!(receipt.version, "0.1.31");
        }
        other => panic!("expected DowngradeDetected(0.1.31 -> 0.1.30), got {other:?}"),
    }
}

#[test]
fn shortcut_create_preserves_aumid_icon_index_working_dir_and_refreshes_cache() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);
    let mut manifest = build_sample_manifest("1.0.0");
    // 桌面快捷方式保留默认派生 AUMID，设置非零 icon_index 与自定义 working_dir。
    manifest.shortcuts[0].icon_index = 2;
    manifest.shortcuts[0].working_dir = Some("{install_dir}/bin".to_owned());
    manifest.shortcuts[0].app_user_model_id = None;
    // 开始菜单快捷方式显式配置自定义 AUMID 与 icon_index。
    manifest.shortcuts[1].icon_index = 3;
    manifest.shortcuts[1].app_user_model_id = Some("Unbound.Demo.StartMenu".to_owned());

    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);
    let outcome = engine
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install should succeed");

    let shortcuts = sys.shortcuts();
    let desktop = shortcuts
        .values()
        .find(|s| s.location == ShortcutLocation::Desktop)
        .expect("desktop shortcut should exist");
    assert_eq!(desktop.icon_index, 2);
    assert_eq!(desktop.working_dir, outcome.install_dir.join("bin"));
    assert_eq!(
        desktop.app_user_model_id.as_deref(),
        Some("com.unbound.demo")
    );

    let start_menu = shortcuts
        .values()
        .find(|s| s.location == ShortcutLocation::StartMenuProgramFolder)
        .expect("start menu shortcut should exist");
    assert_eq!(start_menu.icon_index, 3);
    assert_eq!(
        start_menu.app_user_model_id.as_deref(),
        Some("Unbound.Demo.StartMenu")
    );
    assert_eq!(sys.shortcut_cache_refreshes(), vec![InstallScope::PerUser]);

    // 卸载后应再次触发快捷方式缓存刷新。
    engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Uninstall),
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("uninstall should succeed");
    assert_eq!(
        sys.shortcut_cache_refreshes(),
        vec![InstallScope::PerUser, InstallScope::PerUser]
    );
}

#[test]
fn upgrade_shortcut_overwrite_rolls_back_previous_shortcut_on_failure() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);

    let v1_manifest = build_sample_manifest("1.0.0");
    let v1_payload = InMemoryPayload::new(v1_manifest.clone(), build_v1_payload_files(), &sys);
    engine
        .execute(
            InstallRequest::for_manifest(v1_manifest, InstallAction::Install),
            Some(&v1_payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("v1 install should succeed");

    let desktop_lnk = sys
        .shortcuts()
        .iter()
        .find(|(_, req)| req.location == ShortcutLocation::Desktop)
        .map(|(p, _)| p.clone())
        .expect("v1 desktop shortcut should exist");
    let v1_bytes = sys
        .read_file(&desktop_lnk)
        .expect("v1 shortcut bytes should exist");

    // 升级到 v2 修改桌面快捷方式参数、图标索引与 AUMID，并在 ARP 阶段注入失败触发回滚。
    let mut v2_manifest = build_sample_manifest("2.0.0");
    v2_manifest.shortcuts[0].arguments = Some("--v2-updated".to_owned());
    v2_manifest.shortcuts[0].icon_index = 4;
    v2_manifest.shortcuts[0].app_user_model_id = Some("Unbound.Demo.V2".to_owned());
    let v2_payload = InMemoryPayload::new(v2_manifest.clone(), build_v2_payload_files(), &sys);
    sys.inject_fail_on_arp();

    let err = engine
        .execute(
            InstallRequest::for_manifest(v2_manifest, InstallAction::Upgrade),
            Some(&v2_payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect_err("upgrade should fail on injected ARP fault");
    assert!(matches!(
        err,
        InstallerError::System { ref operation, .. } if operation == "register_arp"
    ));

    // 回滚后原桌面 `.lnk` 字节内容必须完整复原为 v1 状态。
    let restored_bytes = sys
        .read_file(&desktop_lnk)
        .expect("v1 shortcut bytes should be restored after rollback");
    assert_eq!(restored_bytes, v1_bytes);
}

#[test]
fn per_user_cross_account_elevation_emits_diagnostic_warning() {
    let sys = MockSystemAdapter::new();
    let expected_warning =
        "Per-user installation is running elevated under a different Windows account".to_owned();
    sys.set_cross_account_elevation_warning(Some(expected_warning.clone()));

    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let outcome = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("per-user install should succeed with warning");

    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains(&expected_warning)),
        "expected cross-account elevation warning in {:?}",
        outcome.warnings
    );
}

#[test]
fn locked_shortcut_removal_falls_back_to_reboot_delete_or_warns() {
    // 场景 1：允许登记重启删除时，锁定的快捷方式应进入 reboot_delete_paths 且卸载成功。
    let sys_reboot = MockSystemAdapter::new();
    let engine_reboot = InstallEngine::new(&sys_reboot);
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys_reboot);
    engine_reboot
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install should succeed");

    let desktop_lnk = sys_reboot
        .shortcuts()
        .iter()
        .find(|(_, req)| req.location == ShortcutLocation::Desktop)
        .map(|(p, _)| p.clone())
        .expect("desktop shortcut should exist");
    sys_reboot.add_locked_path(&desktop_lnk);

    let uninst_reboot = engine_reboot
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Uninstall),
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("uninstall should succeed with reboot fallback");
    assert!(
        sys_reboot
            .reboot_delete_paths()
            .iter()
            .any(|p| p == &desktop_lnk),
        "locked shortcut should be scheduled for reboot deletion"
    );
    assert!(uninst_reboot.warnings.is_empty());

    // 场景 2：无管理员权限登记重启删除时，卸载不中断并记录告警。
    let sys_warn = MockSystemAdapter::new();
    let engine_warn = InstallEngine::new(&sys_warn);
    let payload_warn = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys_warn);
    engine_warn
        .execute(
            InstallRequest::for_manifest(manifest.clone(), InstallAction::Install),
            Some(&payload_warn),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install should succeed");

    let desktop_lnk_warn = sys_warn
        .shortcuts()
        .iter()
        .find(|(_, req)| req.location == ShortcutLocation::Desktop)
        .map(|(p, _)| p.clone())
        .expect("desktop shortcut should exist");
    sys_warn.add_locked_path(&desktop_lnk_warn);
    sys_warn.set_reboot_delete_access_denied(true);

    let uninst_warn = engine_warn
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Uninstall),
            None,
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("uninstall should succeed with warning when reboot delete denied");
    assert!(
        uninst_warn
            .warnings
            .iter()
            .any(|w| w.contains("failed to remove shortcut")),
        "expected shortcut removal warning, got {:?}",
        uninst_warn.warnings
    );
}

#[test]
fn artifact_registry_projects_only_declared_items_and_never_exposes_registry_entries() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let out = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install should succeed");

    // 确认清单确实写入了自定义注册表项，但维护协议严禁自动暴露。
    assert!(sys.registry_len() > 0);

    let registry = ArtifactRegistry::with_builtins();
    let resp = registry
        .query_install_dir(&sys, &out.install_dir)
        .expect("artifact query should succeed");

    assert_eq!(resp.protocol_version, ARTIFACTS_PROTOCOL_VERSION);
    assert_eq!(resp.app_id, "com.unbound.demo");
    assert_eq!(resp.scope, InstallScope::PerUser);
    assert!(!resp.elevation_required);
    assert!(resp.elevation_supported);

    let ids: Vec<&str> = resp.artifacts.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            ARTIFACT_ID_DESKTOP_SHORTCUT,
            ARTIFACT_ID_START_MENU_SHORTCUT,
            ARTIFACT_ID_PATH_ENTRY,
            ARTIFACT_ID_FILE_ASSOCIATIONS,
        ]
    );
    assert!(
        resp.artifacts
            .iter()
            .all(|a| a.state == ArtifactState::Present && a.kind == ArtifactKind::Toggle)
    );
    assert_eq!(resp.artifacts[0].category, ArtifactCategory::Shortcuts);
    assert_eq!(resp.artifacts[1].category, ArtifactCategory::Shortcuts);
    assert_eq!(
        resp.artifacts[2].category,
        ArtifactCategory::SystemIntegration
    );
    assert_eq!(
        resp.artifacts[3].category,
        ArtifactCategory::SystemIntegration
    );
    assert_eq!(
        resp.artifacts[0].builtin_i18n_key.as_deref(),
        Some("artifact.shortcut.desktop")
    );
    assert!(resp.artifacts[0].label.contains_key("en"));
    assert!(resp.artifacts[0].label.contains_key("zh-CN"));

    // 未声明 PATH 与文件关联、且无快照字段的旧收据应动态过滤或平滑降级为空列表。
    let mut receipt = InstallReceipt::load_from_adapter(&sys, &out.install_dir)
        .expect("load receipt")
        .expect("receipt exists");
    receipt.manifest_snapshot = None;
    let legacy_resp = registry
        .query(&sys, &receipt)
        .expect("legacy receipt without snapshot should degrade gracefully");
    assert!(legacy_resp.artifacts.is_empty());
}

#[test]
fn artifact_providers_handle_missing_drifted_repair_disable_and_enable_across_all_four_types() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let out = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install should succeed");

    let registry = ArtifactRegistry::with_builtins();

    // 1. 人为制造 4 类产物的缺失/漂移状态：
    // - 桌面快捷方式：删除（Missing）
    // - 开始菜单快捷方式：覆写为错误目标（Drifted）
    // - PATH 条目：从系统移除（Missing）
    // - 文件关联：改写 ProgID 使其漂移（Drifted）
    let desktop_lnk = sys
        .shortcuts()
        .iter()
        .find(|(_, req)| req.location == ShortcutLocation::Desktop)
        .map(|(p, _)| p.clone())
        .expect("desktop shortcut should exist");
    sys.remove_shortcut(&desktop_lnk)
        .expect("remove desktop shortcut");

    let mut drifted_start = sys
        .shortcuts()
        .iter()
        .find(|(_, req)| req.location == ShortcutLocation::StartMenuProgramFolder)
        .map(|(_, req)| req.clone())
        .expect("start menu shortcut should exist");
    drifted_start.target = PathBuf::from(r"C:\Wrong\other.exe");
    sys.create_shortcut(&drifted_start)
        .expect("overwrite start menu shortcut with drifted target");

    let bin_dir = out.install_dir.join("bin");
    sys.remove_from_path(&bin_dir, InstallScope::PerUser)
        .expect("remove bin from PATH");

    sys.register_file_association(&FileAssociationRequest {
        extension: ".udemo".to_owned(),
        prog_id: "Other.App.ProgId".to_owned(),
        description: Some("Hijacked".to_owned()),
        command: "\"C:\\Other\\app.exe\" \"%1\"".to_owned(),
        icon: None,
        scope: InstallScope::PerUser,
    })
    .expect("overwrite file association to drift");

    let probed = registry
        .query_install_dir(&sys, &out.install_dir)
        .expect("query drifted states");
    let state_of = |resp: &unbound_installer_core::ArtifactsQueryResponse, id: &str| {
        resp.artifacts
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.state)
            .expect("artifact descriptor should exist")
    };
    assert_eq!(
        state_of(&probed, ARTIFACT_ID_DESKTOP_SHORTCUT),
        ArtifactState::Missing
    );
    assert_eq!(
        state_of(&probed, ARTIFACT_ID_START_MENU_SHORTCUT),
        ArtifactState::Drifted
    );
    assert_eq!(
        state_of(&probed, ARTIFACT_ID_PATH_ENTRY),
        ArtifactState::Missing
    );
    assert_eq!(
        state_of(&probed, ARTIFACT_ID_FILE_ASSOCIATIONS),
        ArtifactState::Drifted
    );

    // 2. 批量执行 Repair，4 类产物全部恢复为 Present，且 AUMID 与图标回退正确。
    let repair_plan = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![
            ArtifactOperation {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                action: ArtifactAction::Repair,
            },
            ArtifactOperation {
                id: ARTIFACT_ID_START_MENU_SHORTCUT.to_owned(),
                action: ArtifactAction::Repair,
            },
            ArtifactOperation {
                id: ARTIFACT_ID_PATH_ENTRY.to_owned(),
                action: ArtifactAction::Repair,
            },
            ArtifactOperation {
                id: ARTIFACT_ID_FILE_ASSOCIATIONS.to_owned(),
                action: ArtifactAction::Repair,
            },
        ],
    };
    let repaired = registry
        .apply_install_dir(&sys, &out.install_dir, &repair_plan)
        .expect("repair plan should succeed");
    assert_eq!(repaired.status, ApplyOverallStatus::Ok);
    assert!(
        repaired
            .results
            .iter()
            .all(|r| r.outcome == ArtifactOperationOutcome::Applied
                && r.new_state == ArtifactState::Present
                && r.error.is_none())
    );
    assert!(
        repaired
            .snapshot
            .artifacts
            .iter()
            .all(|a| a.state == ArtifactState::Present)
    );
    let expected_aumid = derive_default_aumid("com.unbound.demo");
    let repaired_desktop = sys
        .shortcuts()
        .into_values()
        .find(|req| req.location == ShortcutLocation::Desktop)
        .expect("repaired desktop shortcut should exist");
    assert_eq!(
        repaired_desktop.app_user_model_id.as_deref(),
        Some(expected_aumid.as_str())
    );
    assert_eq!(
        repaired_desktop.arguments.as_deref(),
        Some("--from-shortcut")
    );

    // 3. 再次重复 Repair 应幂等返回 Unchanged。
    let idempotent = registry
        .apply_install_dir(&sys, &out.install_dir, &repair_plan)
        .expect("idempotent repair should succeed");
    assert_eq!(idempotent.status, ApplyOverallStatus::Ok);
    assert!(
        idempotent
            .results
            .iter()
            .all(|r| r.outcome == ArtifactOperationOutcome::Unchanged)
    );

    // 4. 批量禁用全部 4 类可选产物，核验磁盘、系统注册表与收据全部同步清空。
    let disable_plan = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![
            ArtifactOperation {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                action: ArtifactAction::Disable,
            },
            ArtifactOperation {
                id: ARTIFACT_ID_START_MENU_SHORTCUT.to_owned(),
                action: ArtifactAction::Disable,
            },
            ArtifactOperation {
                id: ARTIFACT_ID_PATH_ENTRY.to_owned(),
                action: ArtifactAction::Disable,
            },
            ArtifactOperation {
                id: ARTIFACT_ID_FILE_ASSOCIATIONS.to_owned(),
                action: ArtifactAction::Disable,
            },
        ],
    };
    let disabled = registry
        .apply_install_dir(&sys, &out.install_dir, &disable_plan)
        .expect("disable plan should succeed");
    assert_eq!(disabled.status, ApplyOverallStatus::Ok);
    assert!(
        disabled
            .results
            .iter()
            .all(|r| r.outcome == ArtifactOperationOutcome::Applied
                && r.new_state == ArtifactState::Missing)
    );
    assert!(sys.shortcuts().is_empty());
    assert!(sys.path_entries(InstallScope::PerUser).is_empty());
    assert!(sys.file_associations().is_empty());

    let receipt_after_disable = InstallReceipt::load_from_adapter(&sys, &out.install_dir)
        .expect("load receipt")
        .expect("receipt exists");
    assert!(receipt_after_disable.shortcuts.is_empty());
    assert!(
        receipt_after_disable
            .shortcut_locations_offered
            .contains(&ShortcutLocation::Desktop)
    );
    assert!(
        receipt_after_disable
            .shortcut_locations_offered
            .contains(&ShortcutLocation::StartMenuProgramFolder)
    );
    assert!(receipt_after_disable.path_entries.is_empty());
    assert!(receipt_after_disable.file_associations.is_empty());

    // 5. 重新启用全部 4 类产物，核验恢复并同步收据。
    let enable_plan = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![
            ArtifactOperation {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                action: ArtifactAction::Enable,
            },
            ArtifactOperation {
                id: ARTIFACT_ID_START_MENU_SHORTCUT.to_owned(),
                action: ArtifactAction::Enable,
            },
            ArtifactOperation {
                id: ARTIFACT_ID_PATH_ENTRY.to_owned(),
                action: ArtifactAction::Enable,
            },
            ArtifactOperation {
                id: ARTIFACT_ID_FILE_ASSOCIATIONS.to_owned(),
                action: ArtifactAction::Enable,
            },
        ],
    };
    let reenabled = registry
        .apply_install_dir(&sys, &out.install_dir, &enable_plan)
        .expect("re-enable plan should succeed");
    assert_eq!(reenabled.status, ApplyOverallStatus::Ok);
    assert!(
        reenabled
            .snapshot
            .artifacts
            .iter()
            .all(|a| a.state == ArtifactState::Present)
    );
    let receipt_after_enable = InstallReceipt::load_from_adapter(&sys, &out.install_dir)
        .expect("load receipt")
        .expect("receipt exists");
    assert_eq!(receipt_after_enable.shortcuts.len(), 2);
    assert_eq!(receipt_after_enable.path_entries.len(), 1);
    assert_eq!(receipt_after_enable.file_associations.len(), 1);
}

#[test]
fn artifact_registry_blocks_disabling_mandatory_artifacts_but_allows_repair() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);
    let mut manifest = build_sample_manifest("1.0.0");
    for sc in &mut manifest.shortcuts {
        if sc.location.is_desktop() {
            sc.optional = false;
        }
    }
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let out = engine
        .execute(
            InstallRequest::for_manifest(manifest, InstallAction::Install),
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install should succeed");

    let registry = ArtifactRegistry::with_builtins();
    let resp = registry
        .query_install_dir(&sys, &out.install_dir)
        .expect("query should succeed");
    let desktop_desc = resp
        .artifacts
        .iter()
        .find(|a| a.id == ARTIFACT_ID_DESKTOP_SHORTCUT)
        .expect("desktop descriptor should exist");
    assert!(desktop_desc.mandatory);

    // 尝试禁用必选产物必须被拦截且保持原快捷方式不受损。
    let disable_plan = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![ArtifactOperation {
            id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
            action: ArtifactAction::Disable,
        }],
    };
    let blocked = registry
        .apply_install_dir(&sys, &out.install_dir, &disable_plan)
        .expect("apply should return structured failure");
    assert_eq!(blocked.status, ApplyOverallStatus::Failed);
    assert_eq!(blocked.results.len(), 1);
    assert_eq!(blocked.results[0].outcome, ArtifactOperationOutcome::Failed);
    assert_eq!(blocked.results[0].new_state, ArtifactState::Present);
    assert!(
        blocked.results[0]
            .error
            .as_deref()
            .is_some_and(|msg| msg.contains("mandatory"))
    );

    // 删除该必选快捷方式后，允许执行 Repair 将其恢复。
    let desktop_lnk = sys
        .shortcuts()
        .iter()
        .find(|(_, req)| req.location == ShortcutLocation::Desktop)
        .map(|(p, _)| p.clone())
        .expect("desktop shortcut should still exist");
    sys.remove_shortcut(&desktop_lnk)
        .expect("simulate user deleting mandatory shortcut");

    let repair_plan = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![ArtifactOperation {
            id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
            action: ArtifactAction::Repair,
        }],
    };
    let repaired = registry
        .apply_install_dir(&sys, &out.install_dir, &repair_plan)
        .expect("repair mandatory artifact should succeed");
    assert_eq!(repaired.status, ApplyOverallStatus::Ok);
    assert_eq!(
        repaired.results[0].outcome,
        ArtifactOperationOutcome::Applied
    );
    assert_eq!(repaired.results[0].new_state, ArtifactState::Present);
}

#[test]
fn artifact_registry_aggregates_partial_failures_and_rolls_back_failed_operation() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);
    let mut manifest = build_sample_manifest("1.0.0");
    manifest.path_entries.push(PathEntrySpec {
        relative_dir: "tools".to_owned(),
        component: Some("cli".to_owned()),
    });
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let mut req = InstallRequest::for_manifest(manifest, InstallAction::Install);
    req.create_desktop_shortcuts = false;
    req.add_to_path = false;
    let out = engine
        .execute(
            req,
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("install should succeed");

    let registry = ArtifactRegistry::with_builtins();

    // 注入文件关联注册失败，而桌面快捷方式启用应成功 -> 整体返回 Partial 且收据仅同步成功项。
    sys.inject_fail_on_file_association();
    let mut receipt = InstallReceipt::load_from_adapter(&sys, &out.install_dir)
        .expect("load receipt")
        .expect("receipt exists");
    // 先将文件关联从系统移除以触发重新注册。
    sys.unregister_file_association(".udemo", "Unbound.Demo.Document", InstallScope::PerUser)
        .expect("unregister assoc");
    receipt.file_associations.clear();
    receipt.save_to_adapter(&sys).expect("save receipt");

    let batch = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![
            ArtifactOperation {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                action: ArtifactAction::Enable,
            },
            ArtifactOperation {
                id: ARTIFACT_ID_FILE_ASSOCIATIONS.to_owned(),
                action: ArtifactAction::Enable,
            },
        ],
    };
    let result = registry
        .apply_install_dir(&sys, &out.install_dir, &batch)
        .expect("batch apply should return partial result");
    assert_eq!(result.status, ApplyOverallStatus::Partial);
    assert_eq!(result.results.len(), 2);
    assert_eq!(result.results[0].outcome, ArtifactOperationOutcome::Applied);
    assert_eq!(result.results[0].new_state, ArtifactState::Present);
    assert_eq!(result.results[1].outcome, ArtifactOperationOutcome::Failed);
    assert_eq!(result.results[1].new_state, ArtifactState::Missing);
    assert!(result.results[1].error.is_some());

    // 核验成功项已持久化至收据，失败项未污染收据。
    let persisted = InstallReceipt::load_from_adapter(&sys, &out.install_dir)
        .expect("reload receipt")
        .expect("receipt exists");
    assert!(
        persisted
            .shortcuts
            .iter()
            .any(|p| p.to_string_lossy().contains("Desktop"))
    );
    assert!(persisted.file_associations.is_empty());

    // 验证当收据写回失败时，已提交的 PATH 变更经由 TransactionJournal LIFO 完整回滚。
    sys.inject_fail_on_write_path(".unbound-installer-receipt.json");
    let path_plan = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![ArtifactOperation {
            id: ARTIFACT_ID_PATH_ENTRY.to_owned(),
            action: ArtifactAction::Enable,
        }],
    };
    let save_err = registry
        .apply_install_dir(&sys, &out.install_dir, &path_plan)
        .expect_err("receipt write failure should abort and rollback");
    assert!(matches!(save_err, InstallerError::System { .. }));
    assert!(
        sys.path_entries(InstallScope::PerUser).is_empty(),
        "PATH entries must be rolled back when receipt persistence fails"
    );
}

#[test]
fn artifact_disable_optional_shortcut_prevents_resurrection_on_subsequent_upgrade_adr0004() {
    let sys = MockSystemAdapter::new();
    let engine = InstallEngine::new(&sys);
    let manifest_v1 = build_sample_manifest("1.0.0");
    let payload_v1 = InMemoryPayload::new(manifest_v1.clone(), build_v1_payload_files(), &sys);

    // 1. 首次安装 v1.0.0（桌面与开始菜单可选快捷方式均已创建）。
    let install_out = engine
        .execute(
            InstallRequest::for_manifest(manifest_v1, InstallAction::Install),
            Some(&payload_v1),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("v1 install should succeed");
    assert_eq!(sys.shortcuts().len(), 2);

    // 2. 通过维护代理禁用可选桌面快捷方式。
    let registry = ArtifactRegistry::with_builtins();
    let disable_desktop = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![ArtifactOperation {
            id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
            action: ArtifactAction::Disable,
        }],
    };
    let disabled = registry
        .apply_install_dir(&sys, &install_out.install_dir, &disable_desktop)
        .expect("disable desktop shortcut should succeed");
    assert_eq!(disabled.status, ApplyOverallStatus::Ok);

    let updated_receipt = InstallReceipt::load_from_adapter(&sys, &install_out.install_dir)
        .expect("load receipt")
        .expect("receipt exists");

    // 3. 核验 ADR-0004：无论 Interactive 还是 Silent 升级推导，桌面快捷方式均保持关闭（不复活）。
    let manifest_v2 = build_sample_manifest("2.0.0");
    let defaults_interactive = resolve_shortcut_defaults(
        &manifest_v2,
        InstallAction::Upgrade,
        Some(&updated_receipt),
        &sys,
        ShortcutResolveMode::Interactive,
    );
    let defaults_silent = resolve_shortcut_defaults(
        &manifest_v2,
        InstallAction::Upgrade,
        Some(&updated_receipt),
        &sys,
        ShortcutResolveMode::Silent,
    );
    assert!(!defaults_interactive.desktop);
    assert!(defaults_interactive.start_menu);
    assert!(!defaults_silent.desktop);
    assert!(defaults_silent.start_menu);

    // 4. 执行 v2.0.0 升级，核验桌面快捷方式未复活而开始菜单快捷方式完好保留。
    let payload_v2 = InMemoryPayload::new(manifest_v2.clone(), build_v2_payload_files(), &sys);
    let mut upgrade_req = InstallRequest::for_manifest(manifest_v2, InstallAction::Upgrade);
    upgrade_req.create_desktop_shortcuts = defaults_silent.desktop;
    upgrade_req.create_start_menu_shortcuts = defaults_silent.start_menu;

    let upgrade_out = engine
        .execute(
            upgrade_req,
            Some(&payload_v2),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("v2 upgrade should succeed");

    let shortcuts_after_upgrade = sys.shortcuts();
    assert!(
        !shortcuts_after_upgrade
            .values()
            .any(|req| req.location == ShortcutLocation::Desktop),
        "disabled optional desktop shortcut must NOT resurrect on Upgrade (ADR-0004)"
    );
    assert!(
        shortcuts_after_upgrade
            .values()
            .any(|req| req.location == ShortcutLocation::StartMenuProgramFolder),
        "active start menu shortcut should remain present after Upgrade"
    );

    let post_upgrade_query = registry
        .query_install_dir(&sys, &upgrade_out.install_dir)
        .expect("post-upgrade query should succeed");
    let desktop_state = post_upgrade_query
        .artifacts
        .iter()
        .find(|a| a.id == ARTIFACT_ID_DESKTOP_SHORTCUT)
        .map(|a| a.state);
    assert_eq!(desktop_state, Some(ArtifactState::Missing));
}

#[test]
fn artifact_registry_enforces_protocol_version_and_per_machine_elevation() {
    let sys = MockSystemAdapter::new();
    sys.set_elevated(true);
    let engine = InstallEngine::new(&sys);
    let manifest = build_sample_manifest("1.0.0");
    let payload = InMemoryPayload::new(manifest.clone(), build_v1_payload_files(), &sys);

    let mut req = InstallRequest::for_manifest(manifest, InstallAction::Install);
    req.scope = InstallScope::PerMachine;
    let out = engine
        .execute(
            req,
            Some(&payload),
            &NoopProgressSink,
            &CancellationToken::new(),
        )
        .expect("per-machine install should succeed");

    let registry = ArtifactRegistry::with_builtins();

    // 降权后查询应如实声明 elevation_required = true，且写操作返回 ElevationRequired。
    sys.set_elevated(false);
    let query = registry
        .query_install_dir(&sys, &out.install_dir)
        .expect("query should succeed without elevation");
    assert!(query.elevation_required);
    assert!(query.artifacts.iter().all(|a| a.requires_elevation));

    let plan = ArtifactsApplyPlan {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        operations: vec![ArtifactOperation {
            id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
            action: ArtifactAction::Disable,
        }],
    };
    let elev_err = registry
        .apply_install_dir(&sys, &out.install_dir, &plan)
        .expect_err("non-elevated per-machine apply must fail");
    assert!(matches!(elev_err, InstallerError::ElevationRequired));

    // 不支持的协议版本必须被拒绝。
    sys.set_elevated(true);
    let bad_version_plan = ArtifactsApplyPlan {
        protocol_version: 99,
        operations: Vec::new(),
    };
    let ver_err = registry
        .apply_install_dir(&sys, &out.install_dir, &bad_version_plan)
        .expect_err("unsupported protocol version must fail");
    assert!(matches!(ver_err, InstallerError::InvalidArguments(_)));
}
