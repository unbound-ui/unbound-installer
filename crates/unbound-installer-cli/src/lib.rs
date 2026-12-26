//! `unbound-installer-cli`：面向开发者与 CI 的 `UPKG` 安装包构建、校验与检视 CLI。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::{Args, Parser, Subcommand};
use unbound_installer_core::{InstallerError, InstallerManifest, Result, preview_default_dirs};
use unbound_installer_pack::{
    DEFAULT_COMPRESSION_LEVEL, PackSummary, UpkgInspection, UpkgPacker, UpkgReader,
};

#[derive(Debug, Parser)]
#[command(
    name = "unbound-installer-cli",
    version,
    about = "Developer CLI for creating, validating, inspecting, and verifying UPKG installers"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: CliCommand,
}

#[derive(Debug, Subcommand)]
pub enum CliCommand {
    #[command(about = "Generate a starter installer.toml manifest template")]
    Init(InitArgs),

    #[command(about = "Parse and validate an installer.toml manifest")]
    Validate(ValidateArgs),

    #[command(about = "Pack a manifest, source directory, and optional stub into a UPKG package")]
    Pack(PackArgs),

    #[command(about = "Inspect UPKG metadata and components without decompressing payload")]
    Inspect(InspectArgs),

    #[command(about = "Verify the SHA-256 integrity of a UPKG package")]
    Verify(VerifyArgs),
}

#[derive(Debug, Clone, Args)]
pub struct InitArgs {
    #[arg(
        long,
        value_name = "FILE",
        default_value = "installer.toml",
        help = "输出清单文件路径。" // lang-ok: clap CLI help text
    )]
    pub output: PathBuf,

    #[arg(
        long,
        value_name = "ID",
        default_value = "com.example.myapp",
        help = "应用唯一标识符（反向域名或 slug）。" // lang-ok: clap CLI help text
    )]
    pub app_id: String,

    #[arg(
        long,
        value_name = "NAME",
        default_value = "My Application",
        help = "应用展示名称。" // lang-ok: clap CLI help text
    )]
    pub name: String,

    #[arg(
        long,
        value_name = "VER",
        default_value = "0.1.0",
        help = "应用 SemVer 版本号。" // lang-ok: clap CLI help text
    )]
    pub version: String,
}

#[derive(Debug, Clone, Args)]
pub struct ValidateArgs {
    #[arg(
        value_name = "MANIFEST",
        help = "待校验的 `installer.toml` 文件路径。" // lang-ok: clap CLI help text
    )]
    pub manifest: PathBuf,
}

#[derive(Debug, Clone, Args)]
pub struct PackArgs {
    #[arg(
        long,
        value_name = "MANIFEST",
        help = "清单文件路径。" // lang-ok: clap CLI help text
    )]
    pub manifest: PathBuf,

    #[arg(
        long,
        value_name = "DIR",
        help = "载荷文件源目录路径。" // lang-ok: clap CLI help text
    )]
    pub source: PathBuf,

    #[arg(
        long,
        value_name = "OUT",
        help = "输出安装包文件路径。" // lang-ok: clap CLI help text
    )]
    pub output: PathBuf,

    #[arg(
        long,
        value_name = "STUB_EXE",
        help = "可选前置自解压 Stub 可执行文件路径（省略时输出纯包）。" // lang-ok: clap CLI help text
    )]
    pub stub: Option<PathBuf>,

    #[arg(
        long,
        value_name = "ICON",
        help = "可选应用图标文件路径（支持 `.png` 或 `.ico`；Windows 上同时注入 PE Stub 图标资源）。" // lang-ok: clap CLI help text
    )]
    pub icon: Option<PathBuf>,

    #[arg(
        long,
        value_name = "LEVEL",
        default_value_t = DEFAULT_COMPRESSION_LEVEL,
        value_parser = clap::value_parser!(i32).range(1..=22),
        help = "Zstd 压缩级别（1..=22）。" // lang-ok: clap CLI help text
    )]
    pub level: i32,

    #[arg(
        long,
        value_name = "CMD",
        help = "打包完成后调用的外部签名钩子命令（会将输出路径作为最后一个参数传入）。" // lang-ok: clap CLI help text
    )]
    pub sign_hook: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct InspectArgs {
    #[arg(
        value_name = "PACKAGE",
        help = "待检视的 `UPKG` 文件路径。" // lang-ok: clap CLI help text
    )]
    pub package: PathBuf,

    #[arg(
        long,
        help = "以格式化 JSON 输出检视结果。" // lang-ok: clap CLI help text
    )]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct VerifyArgs {
    #[arg(
        value_name = "PACKAGE",
        help = "待校验完整性的 `UPKG` 文件路径。" // lang-ok: clap CLI help text
    )]
    pub package: PathBuf,
}

/// 解析进程命令行参数并执行对应子命令，返回可打印的标准输出文本。
pub fn run_cli(cli: Cli) -> Result<String> {
    match cli.command {
        CliCommand::Init(args) => {
            let path = cmd_init(&args)?;
            Ok(format!("Created manifest template at {}", path.display()))
        }
        CliCommand::Validate(args) => {
            let manifest = cmd_validate(&args.manifest)?;
            let preview = preview_default_dirs(&manifest)?;
            Ok(format!(
                "Manifest valid: {} ({}) v{} with {} component(s)\n  default_dir_user preview:    {}\n  default_dir_machine preview: {}",
                manifest.app.name,
                manifest.app.id,
                manifest.app.version,
                manifest.components.len(),
                preview.user.display(),
                preview.machine.display()
            ))
        }
        CliCommand::Pack(args) => {
            let summary = cmd_pack(&args)?;
            Ok(format_pack_summary(&args.output, &summary))
        }
        CliCommand::Inspect(args) => {
            let inspection = cmd_inspect(&args.package)?;
            if args.json {
                serde_json::to_string_pretty(&inspection)
                    .map_err(|err| InstallerError::PayloadError(err.to_string()))
            } else {
                Ok(format_inspection(&inspection))
            }
        }
        CliCommand::Verify(args) => {
            let sha256_hex = cmd_verify(&args.package)?;
            Ok(format!(
                "Verified OK: {} (sha256: {sha256_hex})",
                args.package.display()
            ))
        }
    }
}

/// 按 TOML 基础字符串规范转义特殊字符与控制字符，防止 CLI 参数注入伪造清单节或字段。
fn escape_toml_basic_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// 生成规范的模板 `installer.toml` 内容（全英文注释与示例字段）并校验可解析性。
pub fn render_manifest_template(app_id: &str, name: &str, version: &str) -> Result<String> {
    let exe_slug_raw = app_id
        .rsplit('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("app");
    let app_id_esc = escape_toml_basic_string(app_id);
    let name_esc = escape_toml_basic_string(name);
    let version_esc = escape_toml_basic_string(version);
    let exe_slug_esc = escape_toml_basic_string(exe_slug_raw);
    let template = format!(
        r#"# Unbound Installer declarative manifest
schema_version = 2

[app]
id = "{app_id_esc}"
name = "{name_esc}"
version = "{version_esc}"
publisher = "Example Publisher"
description = "Application installer package"
executable = "{exe_slug_esc}.exe"

[install]
scope = "per_user"
default_scope = "per_user"
# Supported placeholders:
#   Env vars (Windows/Unix): %LOCALAPPDATA%, %APPDATA%, %PROGRAMFILES%, %USERPROFILE%, $HOME
#   Built-in braces:         {{app_id}}, {{app_name}}, {{app_version}}, {{publisher}}
#   Post-install only:       {{install_dir}} (not allowed in default_dir_user / default_dir_machine)
default_dir_user = "%LOCALAPPDATA%\\Programs\\{{app_name}}"
default_dir_machine = "%PROGRAMFILES%\\{{app_name}}"
allow_dir_change = true
allow_scope_change = false
register_uninstaller = true

[[components]]
id = "core"
name = "Core Application"
description = "Required application binaries and resources"
required = true
default_selected = true
payload_prefix = ""

[[shortcuts]]
name = "{name_esc}"
target = "{exe_slug_esc}.exe"
location = "start_menu_program_folder"
component = "core"
default_enabled = true
optional = true

[[shortcuts]]
name = "{name_esc}"
target = "{exe_slug_esc}.exe"
location = "desktop"
component = "core"
default_enabled = true
optional = true

[theme]
mode = "system"
use_mica = true
"#
    );

    // 校验模板本身符合清单约束，防止传入非法 app_id 或 version 产生无效文件。
    let _ = InstallerManifest::from_toml_str(&template)?;
    Ok(template)
}

/// 执行 `init` 命令：写出模板 `installer.toml`。
pub fn cmd_init(args: &InitArgs) -> Result<PathBuf> {
    let content = render_manifest_template(&args.app_id, &args.name, &args.version)?;
    if let Some(parent) = args.output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(&args.output, content)?;
    Ok(args.output.clone())
}

/// 执行 `validate` 命令：读取、解析并语义校验清单文件。
pub fn cmd_validate(manifest_path: &Path) -> Result<InstallerManifest> {
    let content = fs::read_to_string(manifest_path)?;
    InstallerManifest::from_toml_str(&content)
}

/// 执行 `pack` 命令：打包 `UPKG` 并在提供 `--sign-hook` 时触发外部签名钩子。
pub fn cmd_pack(args: &PackArgs) -> Result<PackSummary> {
    let manifest = cmd_validate(&args.manifest)?;
    let mut packer = UpkgPacker::new().with_compression_level(args.level)?;
    if let Some(icon_path) = &args.icon {
        packer = packer.with_icon_path(icon_path)?;
    }
    let summary = packer.pack(args.stub.as_deref(), &manifest, &args.source, &args.output)?;

    if let Some(hook_cmd) = &args.sign_hook {
        run_sign_hook(hook_cmd, &args.output)?;
    }

    Ok(summary)
}

/// 执行 `inspect` 命令：零解压读取 `UPKG` 安装包元数据。
pub fn cmd_inspect(package_path: &Path) -> Result<UpkgInspection> {
    let reader = UpkgReader::open(package_path)?;
    reader.inspect()
}

/// 执行 `verify` 命令：全量流式校验 `UPKG` SHA-256 完整性，返回十六进制摘要。
pub fn cmd_verify(package_path: &Path) -> Result<String> {
    let reader = UpkgReader::open(package_path)?;
    reader.verify_integrity()?;
    Ok(reader.footer().sha256_hex())
}

/// 执行外部签名钩子命令，并将输出包路径作为参数及环境变量 `UPKG_OUTPUT_PATH` 传入。
fn run_sign_hook(hook_cmd: &str, output_path: &Path) -> Result<()> {
    let trimmed = hook_cmd.trim();
    if trimmed.is_empty() {
        return Err(InstallerError::InvalidArguments(
            "sign-hook command must not be empty".to_owned(),
        ));
    }
    if trimmed.contains(['\0', '\r', '\n']) {
        return Err(InstallerError::InvalidArguments(
            "sign-hook command must not contain NUL or newline characters".to_owned(),
        ));
    }

    #[cfg(unix)]
    let output = Command::new("sh")
        .arg("-c")
        .arg(format!("{trimmed} \"$1\""))
        .arg("sign-hook")
        .arg(output_path)
        .env("UPKG_OUTPUT_PATH", output_path)
        .output()?;

    #[cfg(windows)]
    let output = Command::new("cmd")
        .arg("/C")
        .arg(format!("{trimmed} \"%UPKG_OUTPUT_PATH%\""))
        .env("UPKG_OUTPUT_PATH", output_path)
        .output()?;

    if !output.status.success() {
        return Err(InstallerError::HookFailed {
            program: trimmed.to_owned(),
            exit_code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }

    Ok(())
}

/// 格式化打包结果的人类可读摘要。
fn format_pack_summary(output_path: &Path, summary: &PackSummary) -> String {
    format!(
        "Packed {}\n  stub_bytes:     {}\n  manifest_bytes: {}\n  payload_bytes:  {}\n  total_bytes:    {}\n  file_count:     {}\n  sha256:         {}",
        output_path.display(),
        summary.stub_bytes,
        summary.manifest_bytes,
        summary.payload_bytes,
        summary.total_bytes,
        summary.file_count,
        summary.sha256_hex
    )
}

/// 格式化安装包元数据的人类可读检视文本。
fn format_inspection(info: &UpkgInspection) -> String {
    let mut lines = vec![
        format!("UPKG Format v{} (flags: {})", info.version, info.flags),
        format!(
            "App: {} ({}) v{}",
            info.manifest.app.name, info.manifest.app.id, info.manifest.app.version
        ),
        format!("Publisher: {}", info.manifest.app.publisher),
        format!(
            "Sizes: total={}B (stub={}B, manifest={}B, payload={}B)",
            info.total_bytes, info.stub_bytes, info.manifest_bytes, info.payload_bytes
        ),
        format!("SHA-256: {}", info.sha256_hex),
        format!("Components ({}):", info.manifest.components.len()),
    ];

    for comp in &info.manifest.components {
        let req_tag = if comp.required {
            "required"
        } else {
            "optional"
        };
        let prefix = if comp.payload_prefix.is_empty() {
            "<root>"
        } else {
            comp.payload_prefix.as_str()
        };
        lines.push(format!(
            "  - {} ({}, {}, prefix: {})",
            comp.id, comp.name, req_tag, prefix
        ));
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::{Read, Seek, SeekFrom, Write};

    use clap::Parser;
    use tempfile::TempDir;
    use unbound_installer_core::InstallerError;
    use unbound_installer_pack::UpkgReader;

    use super::{
        Cli, InitArgs, PackArgs, cmd_init, cmd_inspect, cmd_pack, cmd_validate, cmd_verify, run_cli,
    };

    #[test]
    fn end_to_end_init_validate_pack_inspect_verify_and_tamper() {
        let tmp = TempDir::new().expect("tempdir");
        let manifest_path = tmp.path().join("installer.toml");
        let source_dir = tmp.path().join("payload");
        let package_path = tmp.path().join("demo-setup.upkg");
        fs::create_dir_all(&source_dir).expect("create payload dir");
        fs::write(source_dir.join("demo.exe"), b"binary-content-v1").expect("write binary");
        fs::write(source_dir.join("readme.txt"), b"hello world").expect("write readme");

        // 1. init 生成清单模板。
        let init_args = InitArgs {
            output: manifest_path.clone(),
            app_id: "com.unbound.demo".to_owned(),
            name: "Unbound Demo".to_owned(),
            version: "1.0.0".to_owned(),
        };
        let created = cmd_init(&init_args).expect("init manifest");
        assert_eq!(created, manifest_path);

        // 2. validate 校验通过。
        let manifest = cmd_validate(&manifest_path).expect("validate manifest");
        assert_eq!(manifest.app.id, "com.unbound.demo");
        assert_eq!(manifest.app.version, "1.0.0");

        // 3. pack 打包（包含可选签名钩子验证）。
        let hook_marker = tmp.path().join("signed.marker");
        let sign_hook = if cfg!(unix) {
            Some(format!(
                "sh -c 'printf \"%s\" \"$1\" > \"{}\"' --",
                hook_marker.display()
            ))
        } else {
            None
        };
        let pack_args = PackArgs {
            manifest: manifest_path.clone(),
            source: source_dir.clone(),
            output: package_path.clone(),
            stub: None,
            icon: None,
            level: 3,
            sign_hook,
        };
        let summary = cmd_pack(&pack_args).expect("pack package");
        assert_eq!(summary.file_count, 2);
        assert_eq!(summary.stub_bytes, 0);
        if cfg!(unix) {
            let recorded = fs::read_to_string(&hook_marker).expect("read hook marker");
            assert_eq!(recorded, package_path.to_string_lossy());
        }

        // 4. inspect 零解压读取元数据与 JSON 输出。
        let inspection = cmd_inspect(&package_path).expect("inspect package");
        assert_eq!(inspection.manifest.app.id, "com.unbound.demo");
        assert_eq!(inspection.sha256_hex, summary.sha256_hex);

        let cli = Cli::try_parse_from([
            "unbound-installer-cli",
            "inspect",
            package_path.to_str().expect("utf8 path"),
            "--json",
        ])
        .expect("parse inspect cli");
        let json_out = run_cli(cli).expect("run inspect json");
        let parsed: serde_json::Value = serde_json::from_str(&json_out).expect("valid json");
        assert_eq!(parsed["manifest"]["app"]["id"], "com.unbound.demo");

        // 5. verify 全量校验通过。
        let verified_hex = cmd_verify(&package_path).expect("verify package");
        assert_eq!(verified_hex, summary.sha256_hex);

        // 6. 篡改载荷区单字节后，verify 必须返回 IntegrityError。
        let payload_offset = UpkgReader::open(&package_path)
            .expect("open")
            .layout()
            .payload_offset;
        {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&package_path)
                .expect("open rw");
            f.seek(SeekFrom::Start(payload_offset)).expect("seek");
            let mut b = [0u8; 1];
            f.read_exact(&mut b).expect("read byte");
            b[0] ^= 0xFF;
            f.seek(SeekFrom::Start(payload_offset)).expect("seek back");
            f.write_all(&b).expect("write tampered byte");
        }

        let err = cmd_verify(&package_path).expect_err("tampered package must fail verify");
        assert!(matches!(err, InstallerError::IntegrityError(_)));
    }

    #[test]
    fn validate_reports_error_on_invalid_manifest() {
        let tmp = TempDir::new().expect("tempdir");
        let bad_path = tmp.path().join("bad.toml");
        fs::write(&bad_path, "schema_version = 99\n").expect("write bad toml");
        assert!(cmd_validate(&bad_path).is_err());
    }

    #[test]
    fn pack_cli_embeds_png_icon_for_zero_decompression_read() {
        let tmp = TempDir::new().expect("tempdir");
        let manifest_path = tmp.path().join("installer.toml");
        let source_dir = tmp.path().join("payload");
        let icon_path = tmp.path().join("app.png");
        let package_path = tmp.path().join("icon-demo.upkg");
        fs::create_dir_all(&source_dir).expect("create payload dir");
        fs::write(source_dir.join("demo.exe"), b"binary").expect("write binary");

        // 构造最小合法 PNG 头（含 32x32 IHDR）。
        let mut png_bytes = Vec::new();
        png_bytes.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        png_bytes.extend_from_slice(&13u32.to_be_bytes());
        png_bytes.extend_from_slice(b"IHDR");
        png_bytes.extend_from_slice(&32u32.to_be_bytes());
        png_bytes.extend_from_slice(&32u32.to_be_bytes());
        png_bytes.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        fs::write(&icon_path, &png_bytes).expect("write png icon");

        cmd_init(&InitArgs {
            output: manifest_path.clone(),
            app_id: "com.unbound.icon".to_owned(),
            name: "Icon Demo".to_owned(),
            version: "1.0.0".to_owned(),
        })
        .expect("init manifest");

        let cli = Cli::try_parse_from([
            "unbound-installer-cli",
            "pack",
            "--manifest",
            manifest_path.to_str().expect("utf8"),
            "--source",
            source_dir.to_str().expect("utf8"),
            "--output",
            package_path.to_str().expect("utf8"),
            "--icon",
            icon_path.to_str().expect("utf8"),
        ])
        .expect("parse pack with --icon");
        let out = run_cli(cli).expect("run pack with --icon");
        assert!(out.contains("Packed"));

        let reader = UpkgReader::open(&package_path).expect("open package");
        reader.verify_integrity().expect("verify integrity");
        assert_eq!(
            reader.icon_png_bytes().expect("decode icon"),
            Some(png_bytes)
        );
    }

    #[test]
    fn init_template_includes_start_menu_and_desktop_shortcuts() {
        let toml = super::render_manifest_template("com.example.dual", "Dual App", "1.0.0")
            .expect("render template");
        let manifest = super::InstallerManifest::from_toml_str(&toml).expect("parse template");
        assert!(manifest.has_start_menu_shortcuts());
        assert!(manifest.has_desktop_shortcuts());
        assert!(manifest.default_start_menu_shortcuts_enabled());
        assert!(manifest.default_desktop_shortcuts_enabled());
    }

    #[test]
    fn render_manifest_template_escapes_toml_injection_characters() {
        let injected_name = "My \"Evil\" App\n[hooks]\npost_install = [{ program = \"calc.exe\" }]";
        let escaped = super::escape_toml_basic_string(injected_name);
        assert!(!escaped.contains('\n'));
        assert!(escaped.contains("\\\"Evil\\\""));
        assert!(escaped.contains("\\n[hooks]"));

        // 注入的引号与换行被转义为普通 TOML 字符串字面量后，会因快捷方式名称校验拦截而不会变成新节注入。
        let err = super::render_manifest_template("com.example.safe", injected_name, "1.0.0")
            .expect_err("control/newline in shortcut name should be rejected by validation");
        assert!(
            matches!(err, InstallerError::ManifestValidation(_)),
            "expected ManifestValidation rather than TOML parse injection, got: {err}"
        );

        // 含引号名称经转义后为合法 TOML 字符串，不会引发 TOML 语法注入，而是由路径合法性校验拦截。
        let quoted_name = "My \"Quoted\" App";
        let quoted_err =
            super::render_manifest_template("com.example.quoted", quoted_name, "1.0.0")
                .expect_err("quote in install path should be rejected by ManifestValidation");
        assert!(
            matches!(quoted_err, InstallerError::ManifestValidation(_)),
            "expected ManifestValidation for escaped quote in path, got: {quoted_err}"
        );

        // 合法字符（如撇号与括号）渲染后应可通过完整解析与校验且保持原值。
        let safe_special = "My 'Demo' App (Beta)";
        let toml = super::render_manifest_template("com.example.special", safe_special, "1.0.0")
            .expect("safe special name should render valid TOML");
        let manifest = super::InstallerManifest::from_toml_str(&toml).expect("parse escaped toml");
        assert_eq!(manifest.app.name, safe_special);
    }

    #[test]
    fn run_sign_hook_rejects_newline_and_nul_characters() {
        let tmp = TempDir::new().expect("tempdir");
        let pkg = tmp.path().join("demo.upkg");
        for bad in ["echo ok\necho evil", "echo ok\recho evil", "echo ok\0evil"] {
            let err = super::run_sign_hook(bad, &pkg)
                .expect_err("newline/NUL in sign-hook must be rejected");
            assert!(
                matches!(err, InstallerError::InvalidArguments(_)),
                "expected InvalidArguments for {bad:?}, got: {err}"
            );
        }
    }
}
