//! `unbound-installer-pack` 协议、打包、校验、安全解压与 `PayloadSource` 单元测试。

use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tempfile::TempDir;
use unbound_installer_core::{
    AppMetadata, CURRENT_SCHEMA_VERSION, CancellationToken, ComponentSpec, HooksSpec,
    InstallConfig, InstallerError, InstallerManifest, PayloadSource, ThemeSpec,
};

use crate::format::{
    MAX_MANIFEST_LEN, UPKG_FOOTER_MAGIC, UPKG_FOOTER_SIZE, UPKG_MAGIC, UPKG_VERSION, UpkgFooter,
};
use crate::packer::{UpkgPacker, pack_installer};
use crate::reader::{UpkgPayloadSource, UpkgReader, has_embedded_payload};
use crate::security::{ExtractionQuota, sanitize_archive_path};

/// 构造一个包含双组件的合法测试清单。
fn sample_manifest() -> InstallerManifest {
    InstallerManifest {
        schema_version: CURRENT_SCHEMA_VERSION,
        app: AppMetadata {
            id: "com.unbound.demo".to_owned(),
            name: "Unbound Demo".to_owned(),
            version: "1.2.3".to_owned(),
            publisher: "Unbound UI".to_owned(),
            description: Some("Demo package for UPKG tests".to_owned()),
            homepage: None,
            support_url: None,
            license_file: None,
            license_text: None,
            executable: "demo.exe".to_owned(),
            icon: None,
            version_probe_args: Vec::new(),
        },
        install: InstallConfig::default(),
        components: vec![
            ComponentSpec {
                id: "core".to_owned(),
                name: "Core Files".to_owned(),
                description: None,
                required: true,
                default_selected: true,
                size_bytes: 1024,
                depends_on: Vec::new(),
                payload_prefix: "core".to_owned(),
                parent: None,
            },
            ComponentSpec {
                id: "extras".to_owned(),
                name: "Extra Plugins".to_owned(),
                description: None,
                required: false,
                default_selected: false,
                size_bytes: 512,
                depends_on: vec!["core".to_owned()],
                payload_prefix: "extras".to_owned(),
                parent: None,
            },
        ],
        storage_paths: Vec::new(),
        shortcuts: Vec::new(),
        path_entries: Vec::new(),
        file_associations: Vec::new(),
        registry_entries: Vec::new(),
        hooks: HooksSpec::default(),
        theme: ThemeSpec::default(),
    }
}

/// 在临时目录下生成包含多组件文件的载荷源目录。
fn create_sample_source(dir: &Path) {
    fs::create_dir_all(dir.join("core/sub")).expect("create core dir");
    fs::create_dir_all(dir.join("extras")).expect("create extras dir");
    fs::write(dir.join("core/demo.exe"), b"MZ-demo-binary").expect("write demo.exe");
    fs::write(dir.join("core/sub/config.toml"), b"mode = \"default\"\n").expect("write config");
    fs::write(dir.join("extras/plugin.dll"), b"plugin-bytes-12345").expect("write plugin");
}

/// 手工构造包含原始 Tar 条目的 `UPKG` 测试包，用于验证恶意归档防护。
fn build_raw_upkg(output_path: &Path, manifest: &InstallerManifest, raw_tar_bytes: &[u8]) {
    let manifest_raw = manifest.to_toml_string().expect("serialize manifest");
    let manifest_bytes = manifest_raw.as_bytes();
    let compressed = zstd::stream::encode_all(raw_tar_bytes, 1).expect("zstd compress");

    let mut hasher = Sha256::new();
    hasher.update(manifest_bytes);
    hasher.update(&compressed);
    let provisional = UpkgFooter::new(
        manifest_bytes.len() as u64,
        compressed.len() as u64,
        [0; 32],
    );
    hasher.update(provisional.header_prefix_bytes());
    let sha256: [u8; 32] = hasher.finalize().into();

    let footer = UpkgFooter::new(manifest_bytes.len() as u64, compressed.len() as u64, sha256);

    let mut file = fs::File::create(output_path).expect("create raw upkg");
    file.write_all(manifest_bytes).expect("write manifest");
    file.write_all(&compressed).expect("write payload");
    file.write_all(&footer.to_bytes()).expect("write footer");
}

/// 构造包含手工路径名（绕过 tar Builder 路径校验）的单条目 Tar 字节流。
fn build_malicious_tar_with_path(
    raw_path: &str,
    entry_type: tar::EntryType,
    content: &[u8],
) -> Vec<u8> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(entry_type);
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);

    // 直接写入原始名称字段，绕过 tar::Builder 对 `..` 或绝对路径的防御。
    let path_bytes = raw_path.as_bytes();
    let header_bytes = header.as_mut_bytes();
    header_bytes[..path_bytes.len()].copy_from_slice(path_bytes);
    if entry_type == tar::EntryType::Symlink || entry_type == tar::EntryType::Link {
        let link_target = b"/etc/passwd";
        header_bytes[157..157 + link_target.len()].copy_from_slice(link_target);
    }
    header.set_cksum();

    let mut tar_data = Vec::new();
    tar_data.extend_from_slice(header.as_bytes());
    tar_data.extend_from_slice(content);
    let rem = content.len() % 512;
    if rem != 0 {
        tar_data.resize(tar_data.len() + (512 - rem), 0);
    }
    // Tar 结束标记（两个 512 字节全零块）。
    tar_data.resize(tar_data.len() + 1024, 0);
    tar_data
}

#[test]
fn footer_roundtrip_and_layout() {
    let sha = [0xAB; 32];
    let footer = UpkgFooter::new(256, 4096, sha);
    let bytes = footer.to_bytes();
    assert_eq!(bytes.len(), UPKG_FOOTER_SIZE);
    assert_eq!(&bytes[0..8], &UPKG_MAGIC);
    assert_eq!(&bytes[64..72], &UPKG_FOOTER_MAGIC);
    assert_eq!(u16::from_le_bytes([bytes[8], bytes[9]]), UPKG_VERSION);
    assert!(UpkgFooter::has_magic(&bytes));

    let decoded = UpkgFooter::from_bytes(&bytes).expect("decode footer");
    assert_eq!(decoded, footer);

    let total_len = 1000 + 256 + 4096 + UPKG_FOOTER_SIZE as u64;
    let layout = decoded.compute_layout(total_len).expect("compute layout");
    assert_eq!(layout.stub_len, 1000);
    assert_eq!(layout.manifest_offset, 1000);
    assert_eq!(layout.manifest_len, 256);
    assert_eq!(layout.payload_offset, 1256);
    assert_eq!(layout.payload_len, 4096);
    assert_eq!(layout.footer_offset, 5352);
    assert_eq!(layout.total_len, total_len);
}

#[test]
fn footer_rejects_invalid_magic_version_and_bounds() {
    let valid = UpkgFooter::new(128, 512, [0x11; 32]).to_bytes();

    let mut bad_start = valid;
    bad_start[0] ^= 0xFF;
    assert!(UpkgFooter::from_bytes(&bad_start).is_err());

    let mut bad_end = valid;
    bad_end[71] ^= 0xFF;
    assert!(UpkgFooter::from_bytes(&bad_end).is_err());

    let mut bad_ver = valid;
    bad_ver[8..10].copy_from_slice(&2u16.to_le_bytes());
    assert!(UpkgFooter::from_bytes(&bad_ver).is_err());

    let mut huge_manifest = valid;
    huge_manifest[12..20].copy_from_slice(&(MAX_MANIFEST_LEN + 1).to_le_bytes());
    assert!(UpkgFooter::from_bytes(&huge_manifest).is_err());

    let mut bad_reserved = valid;
    bad_reserved[60] = 1;
    assert!(UpkgFooter::from_bytes(&bad_reserved).is_err());

    let footer = UpkgFooter::new(128, 512, [0; 32]);
    assert!(footer.compute_layout(100).is_err());
}

#[test]
fn pack_inspect_verify_and_extract_with_stub() {
    let tmp = TempDir::new().expect("tempdir");
    let source = tmp.path().join("src");
    create_sample_source(&source);

    let stub_path = tmp.path().join("stub.exe");
    let stub_content = b"MZ-fake-windows-stub-binary-0123456789";
    fs::write(&stub_path, stub_content).expect("write stub");
    assert!(!has_embedded_payload(&stub_path).expect("check plain stub"));

    let output = tmp.path().join("demo-setup.exe");
    let manifest = sample_manifest();
    let summary = pack_installer(Some(&stub_path), &manifest, &source, &output, Some(3))
        .expect("pack installer");

    assert_eq!(summary.stub_bytes, stub_content.len() as u64);
    assert_eq!(summary.file_count, 3);
    assert_eq!(
        summary.total_bytes,
        summary.stub_bytes
            + summary.manifest_bytes
            + summary.payload_bytes
            + UPKG_FOOTER_SIZE as u64
    );
    assert!(has_embedded_payload(&output).expect("check packed exe"));

    let reader = UpkgReader::open(&output).expect("open reader");
    let inspection = reader.inspect().expect("inspect");
    assert_eq!(inspection.version, UPKG_VERSION);
    assert_eq!(inspection.manifest.app.id, "com.unbound.demo");
    assert_eq!(inspection.stub_bytes, stub_content.len() as u64);
    assert_eq!(inspection.sha256_hex, summary.sha256_hex);

    reader.verify_integrity().expect("verify integrity");

    // 仅解压 core 组件，验证前缀过滤与回调。
    let dest = tmp.path().join("installed");
    let cancel = CancellationToken::new();
    let mut callback_count = 0usize;
    let mut on_file = |_path: &Path, _bytes: u64| {
        callback_count += 1;
        Ok(())
    };
    let extracted = reader
        .extract_component("core", "core", &dest, &cancel, &mut on_file)
        .expect("extract core");

    assert_eq!(extracted.len(), 2);
    assert_eq!(callback_count, 2);
    assert_eq!(
        fs::read(dest.join("demo.exe")).expect("read demo.exe"),
        b"MZ-demo-binary"
    );
    assert_eq!(
        fs::read(dest.join("sub/config.toml")).expect("read config"),
        b"mode = \"default\"\n"
    );
    assert!(!dest.join("plugin.dll").exists());
}

#[test]
fn pure_package_mode_and_payload_source_trait() {
    let tmp = TempDir::new().expect("tempdir");
    let source = tmp.path().join("src");
    create_sample_source(&source);

    let output = tmp.path().join("demo.upkg");
    let manifest = sample_manifest();
    let summary = UpkgPacker::new()
        .pack(None, &manifest, &source, &output)
        .expect("pack pure package");
    assert_eq!(summary.stub_bytes, 0);

    let payload_source = UpkgPayloadSource::from_path(&output).expect("open payload source");
    fn assert_send_sync<T: Send + Sync + PayloadSource>() {}
    assert_send_sync::<UpkgPayloadSource>();

    assert_eq!(payload_source.manifest().expect("manifest"), manifest);
    payload_source.verify_integrity().expect("verify");

    let dest = tmp.path().join("out");
    let cancel = CancellationToken::new();
    let mut on_file = |_path: &Path, _bytes: u64| Ok(());
    let files = payload_source
        .extract_component("extras", "extras", &dest, &cancel, &mut on_file)
        .expect("extract extras");
    assert_eq!(files, vec![dest.join("plugin.dll")]);
}

#[test]
fn tamper_detection_and_zero_decompression_inspect() {
    let tmp = TempDir::new().expect("tempdir");
    let source = tmp.path().join("src");
    create_sample_source(&source);

    let output = tmp.path().join("tamper.upkg");
    let manifest = sample_manifest();
    UpkgPacker::new()
        .pack(None, &manifest, &source, &output)
        .expect("pack");

    let layout = *UpkgReader::open(&output).expect("open").layout();

    // 篡改压缩载荷区的单个字节：零解压 inspect 仍可读出清单，但 verify_integrity 必须报错。
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&output)
            .expect("open rw");
        f.seek(SeekFrom::Start(layout.payload_offset))
            .expect("seek");
        let mut byte = [0u8; 1];
        std::io::Read::read_exact(&mut f, &mut byte).expect("read");
        byte[0] ^= 0x01;
        f.seek(SeekFrom::Start(layout.payload_offset))
            .expect("seek back");
        f.write_all(&byte).expect("write flipped byte");
    }

    let reader = UpkgReader::open(&output).expect("open succeeds without decompressing payload");
    assert_eq!(reader.manifest().app.id, "com.unbound.demo");

    let err = reader
        .verify_integrity()
        .expect_err("tampered payload must fail integrity check");
    assert!(matches!(err, InstallerError::IntegrityError(_)));
}

#[test]
fn extraction_respects_cancellation_token() {
    let tmp = TempDir::new().expect("tempdir");
    let source = tmp.path().join("src");
    create_sample_source(&source);
    let output = tmp.path().join("cancel.upkg");
    UpkgPacker::new()
        .pack(None, &sample_manifest(), &source, &output)
        .expect("pack");

    let reader = UpkgReader::open(&output).expect("open");
    let cancel = CancellationToken::new();
    cancel.cancel();

    let mut on_file = |_path: &Path, _bytes: u64| Ok(());
    let err = reader
        .extract_component(
            "core",
            "core",
            &tmp.path().join("dest"),
            &cancel,
            &mut on_file,
        )
        .expect_err("cancelled extraction must fail");
    assert!(matches!(err, InstallerError::Cancelled));
}

#[test]
fn security_rejects_traversal_drive_unc_and_reserved_names() {
    let forbidden = [
        "../evil.exe",
        "core/../../evil.exe",
        r"core\..\evil.exe",
        "/etc/passwd",
        r"\Windows\System32\evil.dll",
        r"\\server\share\evil.exe",
        "//server/share/evil.exe",
        r"C:\evil.exe",
        "C:evil.exe",
        "core/file.txt:ads",
        "CON",
        "core/con.txt",
        "PRN.exe",
        "AUX",
        "NUL.dat",
        "COM1",
        "core/com9.log",
        "LPT1",
        "lpt9.txt",
        "...",
        "core/..../file.txt",
        "core/trailing.",
        "core/trailing ",
        "core/bad<name>.txt",
        "core/bad>name.txt",
        "core/bad\"name.txt",
        "core/bad|name.txt",
        "core/bad?name.txt",
        "core/bad*name.txt",
        "core/ctrl\x01.txt",
        "core/ctrl\x1f.txt",
    ];
    for candidate in forbidden {
        assert!(
            sanitize_archive_path(Path::new(candidate)).is_err(),
            "expected '{candidate}' to be rejected"
        );
    }

    let ok = sanitize_archive_path(Path::new("core/sub/app.exe")).expect("valid path");
    assert_eq!(ok, PathBuf::from("core").join("sub").join("app.exe"));
}

#[test]
fn extraction_rejects_malicious_tar_traversal_symlink_and_bomb() {
    let tmp = TempDir::new().expect("tempdir");
    let manifest = sample_manifest();
    let cancel = CancellationToken::new();

    // 1. 路径遍历攻击包。
    let traversal_pkg = tmp.path().join("traversal.upkg");
    let traversal_tar =
        build_malicious_tar_with_path("../escape.txt", tar::EntryType::Regular, b"boom");
    build_raw_upkg(&traversal_pkg, &manifest, &traversal_tar);
    let reader = UpkgReader::open(&traversal_pkg).expect("open traversal pkg");
    let mut on_file = |_p: &Path, _b: u64| Ok(());
    let err = reader
        .extract_component("core", "", &tmp.path().join("d1"), &cancel, &mut on_file)
        .expect_err("traversal must be rejected");
    assert!(matches!(err, InstallerError::PayloadError(_)));

    // 2. 符号链接攻击包。
    let symlink_pkg = tmp.path().join("symlink.upkg");
    let symlink_tar = build_malicious_tar_with_path("core/link", tar::EntryType::Symlink, b"");
    build_raw_upkg(&symlink_pkg, &manifest, &symlink_tar);
    let reader = UpkgReader::open(&symlink_pkg).expect("open symlink pkg");
    let mut on_file = |_p: &Path, _b: u64| Ok(());
    let err = reader
        .extract_component(
            "core",
            "core",
            &tmp.path().join("d2"),
            &cancel,
            &mut on_file,
        )
        .expect_err("symlink must be rejected");
    assert!(matches!(err, InstallerError::PayloadError(_)));

    // 3. 解压炸弹配额超限保护。
    let bomb_pkg = tmp.path().join("bomb.upkg");
    let payload = vec![b'A'; 4096];
    let bomb_tar =
        build_malicious_tar_with_path("core/large.bin", tar::EntryType::Regular, &payload);
    build_raw_upkg(&bomb_pkg, &manifest, &bomb_tar);
    let reader = UpkgReader::open(&bomb_pkg)
        .expect("open bomb pkg")
        .with_max_extract_bytes(1024);
    let mut on_file = |_p: &Path, _b: u64| Ok(());
    let err = reader
        .extract_component(
            "core",
            "core",
            &tmp.path().join("d3"),
            &cancel,
            &mut on_file,
        )
        .expect_err("oversized extraction must be rejected");
    assert!(matches!(err, InstallerError::PayloadError(_)));

    // 配额超限时不应残留任何 `.unbound-part-*` 临时文件或新建空子目录。
    let d3 = tmp.path().join("d3");
    assert!(!d3.join("large.bin").exists());
    assert!(!d3.exists());

    let mut quota = ExtractionQuota::new(10);
    quota.consume(6).expect("within quota");
    assert_eq!(quota.extracted_bytes(), 6);
    assert!(quota.consume(5).is_err());
}

#[test]
fn failed_extraction_cleans_temp_part_files_and_created_subdirs() {
    let tmp = TempDir::new().expect("tempdir");
    let manifest = sample_manifest();
    let cancel = CancellationToken::new();

    let pkg_path = tmp.path().join("nested_bomb.upkg");
    let payload = vec![b'Z'; 4096];
    let tar_bytes = build_malicious_tar_with_path(
        "core/deep/nested/huge.bin",
        tar::EntryType::Regular,
        &payload,
    );
    build_raw_upkg(&pkg_path, &manifest, &tar_bytes);

    let dest_dir = tmp.path().join("install_root");
    fs::create_dir_all(&dest_dir).expect("create install_root");

    let reader = UpkgReader::open(&pkg_path)
        .expect("open nested_bomb")
        .with_max_extract_bytes(512);
    let mut on_file = |_p: &Path, _b: u64| Ok(());
    let err = reader
        .extract_component("core", "core", &dest_dir, &cancel, &mut on_file)
        .expect_err("extraction exceeding quota must fail");
    assert!(matches!(err, InstallerError::PayloadError(_)));

    // 确认新建的 `deep/nested` 子目录以及 `.unbound-part-*` 临时文件已全部清理。
    assert!(!dest_dir.join("deep").exists());
    let remaining: Vec<_> = fs::read_dir(&dest_dir)
        .expect("read dest_dir")
        .filter_map(std::result::Result::ok)
        .collect();
    assert!(
        remaining.is_empty(),
        "unexpected leftover entries: {remaining:?}"
    );
}

/// 构造包含指定宽高的最小合法 PNG 字节流（用于图标封装与注入测试）。
fn sample_png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(&crate::icon::PNG_MAGIC);
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    png.extend_from_slice(&0u32.to_be_bytes());
    png
}

#[test]
fn png_to_ico_and_group_icon_resource_layout_valid() {
    let png_256 = sample_png_bytes(256, 256);
    let ico = crate::icon::png_to_ico(&png_256).expect("encode 256x256 png-in-ico");
    assert_eq!(ico.len(), 6 + 16 + png_256.len());

    let frames = crate::icon::parse_ico_frames(&ico).expect("parse encoded ico");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].width, 0);
    assert_eq!(frames[0].height, 0);
    assert_eq!(frames[0].bit_count, 32);
    assert_eq!(frames[0].data, png_256);

    let group_res = crate::icon::build_group_icon_resource(&frames).expect("build group icon");
    assert_eq!(group_res.len(), 6 + 14);
    assert_eq!(u16::from_le_bytes([group_res[4], group_res[5]]), 1);
    // 最后一个 u16 字段为 nID，应为 1。
    assert_eq!(u16::from_le_bytes([group_res[18], group_res[19]]), 1);

    // 传入 ICO 字节流时也能提取内嵌 PNG 帧。
    let prepared_from_ico = crate::icon::prepare_icon_bytes(&ico).expect("prepare ico");
    assert_eq!(prepared_from_ico.png_bytes, Some(png_256));

    // 非法格式应报错。
    let err = crate::icon::prepare_icon_bytes(b"not-an-icon").expect_err("invalid icon must fail");
    assert!(matches!(err, InstallerError::InvalidArguments(_)));
}

#[test]
fn pack_with_png_icon_embeds_zero_decompression_icon_and_verifies() {
    let tmp = TempDir::new().expect("tempdir");
    let src_dir = tmp.path().join("src");
    fs::create_dir_all(src_dir.join("core")).expect("create src");
    fs::write(src_dir.join("core/app.bin"), b"hello-icon-pack").expect("write app.bin");

    let png = sample_png_bytes(64, 64);
    let out_pkg = tmp.path().join("with-icon.upkg");
    let manifest = sample_manifest();
    let packer = UpkgPacker::new()
        .with_icon_bytes(&png)
        .expect("configure png icon");
    packer
        .pack_with_stub_bytes(b"NON_PE_STUB_HEADER", &manifest, &src_dir, &out_pkg)
        .expect("pack with icon");

    let reader = UpkgReader::open(&out_pkg).expect("open packed file");
    reader.verify_integrity().expect("verify integrity");
    assert_eq!(
        reader.icon_png_bytes().expect("read embedded png"),
        Some(png)
    );
}

#[cfg(windows)]
#[test]
fn windows_pe_icon_injection_preserves_upkg_integrity_and_writes_resources() {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{
        FindResourceW, LOAD_LIBRARY_AS_DATAFILE, LoadLibraryExW,
    };
    use windows::core::PCWSTR;

    let tmp = TempDir::new().expect("tempdir");
    let src_dir = tmp.path().join("src");
    fs::create_dir_all(src_dir.join("core")).expect("create src");
    fs::write(src_dir.join("core/app.bin"), b"windows-pe-payload").expect("write payload");

    let current_exe = std::env::current_exe().expect("current test exe");
    let out_exe = tmp.path().join("setup-with-icon.exe");
    let png = sample_png_bytes(128, 128);
    let manifest = sample_manifest();

    let packer = UpkgPacker::new()
        .with_icon_bytes(&png)
        .expect("configure png icon");
    let summary = packer
        .pack(Some(&current_exe), &manifest, &src_dir, &out_exe)
        .expect("pack windows PE stub with icon");
    assert!(summary.stub_bytes > 0);

    // 1. 验证 UPKG 零解压读取与全量 SHA-256 校验 100% 通过。
    let reader = UpkgReader::open(&out_exe).expect("open icon-injected setup.exe");
    reader
        .verify_integrity()
        .expect("UPKG integrity must pass after PE icon injection");
    assert_eq!(
        reader.icon_png_bytes().expect("read embedded icon png"),
        Some(png)
    );

    // 2. 验证 Windows PE 资源表确实包含 RT_ICON(id=1) 与 RT_GROUP_ICON(id=1)。
    let wide_out: Vec<u16> = out_exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: 以纯数据文件方式加载刚生成的 PE 安装包，仅查询资源表后立即释放。
    unsafe {
        let module = LoadLibraryExW(PCWSTR(wide_out.as_ptr()), None, LOAD_LIBRARY_AS_DATAFILE)
            .expect("LoadLibraryExW on packed exe");
        let icon_res = FindResourceW(
            Some(module),
            PCWSTR(std::ptr::without_provenance(1)),
            PCWSTR(std::ptr::without_provenance(3)),
        );
        let group_res = FindResourceW(
            Some(module),
            PCWSTR(std::ptr::without_provenance(1)),
            PCWSTR(std::ptr::without_provenance(14)),
        );
        let _ = FreeLibrary(module);
        assert!(!icon_res.is_invalid(), "RT_ICON id=1 must exist in PE");
        assert!(
            !group_res.is_invalid(),
            "RT_GROUP_ICON id=1 must exist in PE"
        );
    }
}

#[test]
fn packer_backfills_zero_component_sizes_from_payload_prefix() {
    let tmp = TempDir::new().expect("create tempdir");
    let src_dir = tmp.path().join("src");
    create_sample_source(&src_dir);

    let mut manifest = sample_manifest();
    manifest.components[0].size_bytes = 0;
    manifest.components[1].size_bytes = 0;

    let out_path = tmp.path().join("auto_size.exe");
    UpkgPacker::new()
        .pack_with_stub_bytes(b"FAKE-STUB-BYTES", &manifest, &src_dir, &out_path)
        .expect("pack installer with zero component sizes");

    let reader = UpkgReader::open(&out_path).expect("open packed installer");
    let inspection = reader.inspect().expect("inspect package");

    let expected_core = ("MZ-demo-binary".len() + "mode = \"default\"\n".len()) as u64;
    let expected_extras = "plugin-bytes-12345".len() as u64;
    assert_eq!(inspection.manifest.components[0].size_bytes, expected_core);
    assert_eq!(
        inspection.manifest.components[1].size_bytes,
        expected_extras
    );

    let payload_source = UpkgPayloadSource::from_reader(reader);
    assert_eq!(payload_source.stub_size_bytes(), Some(15));
}

#[cfg(unix)]
#[test]
fn extraction_blocks_preexisting_symlink_directory_and_target_escape() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().expect("create tempdir");
    let src_dir = tmp.path().join("src");
    create_sample_source(&src_dir);

    let pkg_path = tmp.path().join("symlink_defense.upkg");
    let manifest = sample_manifest();
    UpkgPacker::new()
        .pack_with_stub_bytes(&[], &manifest, &src_dir, &pkg_path)
        .expect("pack sample archive");
    let reader = UpkgReader::open(&pkg_path).expect("open reader");

    // 场景 1：dest_dir 下已存在指向外部目录的符号链接子目录（core/sub -> outside）。
    let outside_dir = tmp.path().join("outside");
    std::fs::create_dir_all(&outside_dir).expect("create outside dir");
    let dest_dir_1 = tmp.path().join("dest_symlink_dir");
    std::fs::create_dir_all(&dest_dir_1).expect("create dest_dir_1");
    symlink(&outside_dir, dest_dir_1.join("sub")).expect("create dir symlink");

    let mut noop = |_p: &std::path::Path, _n: u64| Ok(());
    let err1 = reader
        .extract_component(
            "core",
            "core",
            &dest_dir_1,
            &CancellationToken::new(),
            &mut noop,
        )
        .expect_err("extraction through symlinked subdirectory must fail");
    assert!(
        err1.to_string().contains("symlink"),
        "expected symlink error, got: {err1}"
    );
    assert!(
        !outside_dir.join("config.toml").exists(),
        "file must never be written outside dest_dir via symlink"
    );

    // 场景 2：dest_dir 下已存在指向外部文件的符号链接目标文件（demo.exe -> outside/secret.txt）。
    let secret_file = outside_dir.join("secret.txt");
    std::fs::write(&secret_file, b"original-secret").expect("write secret");
    let dest_dir_2 = tmp.path().join("dest_symlink_file");
    std::fs::create_dir_all(&dest_dir_2).expect("create dest_dir_2");
    symlink(&secret_file, dest_dir_2.join("demo.exe")).expect("create file symlink");

    let err2 = reader
        .extract_component(
            "core",
            "core",
            &dest_dir_2,
            &CancellationToken::new(),
            &mut noop,
        )
        .expect_err("extraction targeting existing symlink must fail");
    assert!(
        err2.to_string().contains("symlink"),
        "expected symlink error, got: {err2}"
    );
    assert_eq!(
        std::fs::read(&secret_file).expect("read secret"),
        b"original-secret"
    );
}

#[test]
fn preview_and_skipped_entries_enforce_decompression_quota() {
    let tmp = TempDir::new().expect("create tempdir");
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(src_dir.join("core")).expect("create core dir");
    std::fs::create_dir_all(src_dir.join("extras")).expect("create extras dir");
    std::fs::write(src_dir.join("core/demo.exe"), b"small-core").expect("write core");
    // 在非目标组件前缀下写入 128 KiB 数据，验证预览与跳过条目均受解压上限保护。
    std::fs::write(src_dir.join("extras/big.bin"), vec![0x55u8; 128 * 1024])
        .expect("write large skipped file");

    let pkg_path = tmp.path().join("quota_skipped.upkg");
    let manifest = sample_manifest();
    UpkgPacker::new()
        .pack_with_stub_bytes(&[], &manifest, &src_dir, &pkg_path)
        .expect("pack archive");

    let reader = UpkgReader::open(&pkg_path)
        .expect("open reader")
        .with_max_extract_bytes(1024);

    assert!(
        reader.preview_component_entries("core", "core").is_err(),
        "preview_component_entries must reject archives exceeding extraction quota"
    );

    let dest_dir = tmp.path().join("dest");
    std::fs::create_dir_all(&dest_dir).expect("create dest");
    let mut noop = |_p: &std::path::Path, _n: u64| Ok(());
    assert!(
        reader
            .extract_component(
                "core",
                "core",
                &dest_dir,
                &CancellationToken::new(),
                &mut noop,
            )
            .is_err(),
        "extract_component must enforce decompression stream limit even on skipped entries"
    );
}

#[test]
fn packer_writes_atomically_and_preserves_existing_output_on_failure() {
    let tmp = TempDir::new().expect("create tempdir");
    let src_dir = tmp.path().join("src");
    create_sample_source(&src_dir);

    let out_path = tmp.path().join("existing.upkg");
    std::fs::write(&out_path, b"EXISTING_VALID_INSTALLER").expect("write sentinel output");

    // 传入非法清单（空 app.id）或不存在的源目录，确保既有输出文件不受破坏且无临时文件残留。
    let mut bad_manifest = sample_manifest();
    bad_manifest.app.id.clear();
    assert!(
        UpkgPacker::new()
            .pack_with_stub_bytes(&[], &bad_manifest, &src_dir, &out_path)
            .is_err()
    );
    assert_eq!(
        std::fs::read(&out_path).expect("read existing output"),
        b"EXISTING_VALID_INSTALLER"
    );

    let leftover_temps: Vec<_> = std::fs::read_dir(tmp.path())
        .expect("read tmp dir")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".unbound-pack-"))
        .collect();
    assert!(
        leftover_temps.is_empty(),
        "no temporary pack files should remain on failure: {leftover_temps:?}"
    );
}

#[test]
fn preview_and_extract_enforce_max_entry_count_quota() {
    let tmp = TempDir::new().expect("create tempdir");
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(src_dir.join("core")).expect("create core dir");
    std::fs::write(src_dir.join("core/a.txt"), b"a").expect("write a");
    std::fs::write(src_dir.join("core/b.txt"), b"b").expect("write b");
    std::fs::write(src_dir.join("core/c.txt"), b"c").expect("write c");

    let pkg_path = tmp.path().join("entry_quota.upkg");
    let manifest = sample_manifest();
    UpkgPacker::new()
        .pack_with_stub_bytes(&[], &manifest, &src_dir, &pkg_path)
        .expect("pack archive");

    let reader = UpkgReader::open(&pkg_path)
        .expect("open reader")
        .with_max_extract_entries(2);

    let err_preview = reader
        .preview_component_entries("core", "core")
        .expect_err("preview must reject archive exceeding entry count quota");
    assert!(
        err_preview.to_string().contains("entry count limit"),
        "expected entry count limit error, got: {err_preview}"
    );

    let dest_dir = tmp.path().join("dest");
    std::fs::create_dir_all(&dest_dir).expect("create dest");
    let mut noop = |_p: &std::path::Path, _n: u64| Ok(());
    let err_extract = reader
        .extract_component(
            "core",
            "core",
            &dest_dir,
            &CancellationToken::new(),
            &mut noop,
        )
        .expect_err("extract must reject archive exceeding entry count quota");
    assert!(
        err_extract.to_string().contains("entry count limit"),
        "expected entry count limit error, got: {err_extract}"
    );
    // 失败后应自动回滚本次已新建的文件，避免部分落盘残留。
    assert!(
        !dest_dir.join("a.txt").exists() && !dest_dir.join("b.txt").exists(),
        "partial extracted files must be rolled back on failure"
    );
}

#[cfg(unix)]
#[test]
fn extract_rejects_symlink_dest_dir_and_rolls_back_partial_files() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().expect("create tempdir");
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(src_dir.join("core/sub")).expect("create core/sub");
    std::fs::write(src_dir.join("core/sub/one.txt"), b"one").expect("write one");
    std::fs::write(src_dir.join("core/sub/two.txt"), b"two").expect("write two");

    let pkg_path = tmp.path().join("rollback.upkg");
    let manifest = sample_manifest();
    UpkgPacker::new()
        .pack_with_stub_bytes(&[], &manifest, &src_dir, &pkg_path)
        .expect("pack archive");

    let real_outside = tmp.path().join("outside");
    std::fs::create_dir_all(&real_outside).expect("create outside");
    let symlink_dest = tmp.path().join("symlink_dest");
    symlink(&real_outside, &symlink_dest).expect("create symlink dest");

    let reader = UpkgReader::open(&pkg_path).expect("open reader");
    let mut noop = |_p: &std::path::Path, _n: u64| Ok(());
    let err = reader
        .extract_component(
            "core",
            "core",
            &symlink_dest,
            &CancellationToken::new(),
            &mut noop,
        )
        .expect_err("symlink dest_dir must be rejected");
    assert!(
        err.to_string().contains("symlink"),
        "expected symlink error, got: {err}"
    );
    assert!(
        !real_outside.join("sub").exists(),
        "outside target must remain untouched"
    );

    // 验证中途取消时，已落盘的新建文件与空子目录均被完整回滚。
    let dest_dir = tmp.path().join("dest_cancel");
    std::fs::create_dir_all(&dest_dir).expect("create dest_cancel");
    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    let mut count = 0usize;
    let mut cancel_after_first = |_p: &std::path::Path, _n: u64| {
        count += 1;
        if count == 1 {
            cancel_clone.cancel();
        }
        Ok(())
    };
    let cancel_err = reader
        .extract_component("core", "core", &dest_dir, &cancel, &mut cancel_after_first)
        .expect_err("extract must abort after cancel");
    assert!(
        matches!(
            cancel_err,
            unbound_installer_core::InstallerError::Cancelled
        ),
        "expected Cancelled, got: {cancel_err}"
    );
    assert!(
        !dest_dir.join("sub/one.txt").exists() && !dest_dir.join("sub").exists(),
        "created file and empty directory should be rolled back on cancellation"
    );
}
