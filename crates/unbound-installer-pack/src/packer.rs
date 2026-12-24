//! `UPKG` 单文件自解压安装包打包器实现。

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use unbound_installer_core::{InstallerError, InstallerManifest, Result};

use crate::format::{MAX_MANIFEST_LEN, UPKG_FOOTER_SIZE, UpkgFooter};
use crate::icon::{PreparedIcon, load_icon_from_path, prepare_icon_bytes};
use crate::security::{normalize_prefix, sanitize_archive_path, strip_component_prefix};

/// 默认 Zstd 压缩级别。
pub const DEFAULT_COMPRESSION_LEVEL: i32 = 3;

/// 允许的最小 Zstd 压缩级别。
pub const MIN_COMPRESSION_LEVEL: i32 = 1;

/// 允许的最大 Zstd 压缩级别。
pub const MAX_COMPRESSION_LEVEL: i32 = 22;

/// 打包完成后的统计摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackSummary {
    /// 前置 Stub 可执行文件字节数（纯包模式为 0）。
    pub stub_bytes: u64,
    /// 内嵌清单 UTF-8 字节数。
    pub manifest_bytes: u64,
    /// Zstd 压缩后的 Tar 载荷字节数。
    pub payload_bytes: u64,
    /// 输出文件总字节数（包含 72 字节尾缀）。
    pub total_bytes: u64,
    /// 打包进归档的常规文件数量。
    pub file_count: u64,
    /// 完整载荷的 SHA-256 十六进制摘要。
    pub sha256_hex: String,
}

/// `UPKG` 安装包构建器，支持自定义 Zstd 压缩级别、应用图标嵌入/PE 注入以及带 Stub 或纯包两种模式。
#[derive(Debug, Clone)]
pub struct UpkgPacker {
    compression_level: i32,
    icon: Option<PreparedIcon>,
}

impl Default for UpkgPacker {
    fn default() -> Self {
        Self::new()
    }
}

impl UpkgPacker {
    /// 使用默认压缩级别（3）创建打包器。
    #[must_use]
    pub fn new() -> Self {
        Self {
            compression_level: DEFAULT_COMPRESSION_LEVEL,
            icon: None,
        }
    }

    /// 从磁盘文件（`.png` 或 `.ico`）配置应用图标，打包时内嵌 PNG 并在 Windows 上注入 PE Stub 资源。
    pub fn with_icon_path(mut self, icon_path: impl AsRef<Path>) -> Result<Self> {
        self.icon = Some(load_icon_from_path(icon_path.as_ref())?);
        Ok(self)
    }

    /// 从原始图标字节（`.png` 或 `.ico`）配置应用图标。
    pub fn with_icon_bytes(mut self, icon_bytes: &[u8]) -> Result<Self> {
        self.icon = Some(prepare_icon_bytes(icon_bytes)?);
        Ok(self)
    }

    /// 设置 Zstd 压缩级别（合法范围 `1..=22`）。
    pub fn with_compression_level(mut self, level: i32) -> Result<Self> {
        if !(MIN_COMPRESSION_LEVEL..=MAX_COMPRESSION_LEVEL).contains(&level) {
            return Err(InstallerError::InvalidArguments(format!(
                "compression level {level} is out of valid range {MIN_COMPRESSION_LEVEL}..={MAX_COMPRESSION_LEVEL}"
            )));
        }
        self.compression_level = level;
        Ok(self)
    }

    /// 返回当前配置的 Zstd 压缩级别。
    #[must_use]
    pub fn compression_level(&self) -> i32 {
        self.compression_level
    }

    /// 从可选 Stub 文件路径、`InstallerManifest` 与载荷源目录打包生成 `UPKG` 文件。
    ///
    /// 当 `stub_path` 为 `None` 时以纯包模式输出（`stub_bytes = 0`）。
    /// 若配置了图标且运行在 Windows 平台，则先复制 Stub 至临时文件执行 PE 图标资源注入，
    /// 再将 `[Manifest][Zstd+Tar][72B Footer]` 追加在修改后的 Stub 末尾。
    pub fn pack(
        &self,
        stub_path: Option<&Path>,
        manifest: &InstallerManifest,
        source_root: &Path,
        output_path: &Path,
    ) -> Result<PackSummary> {
        let effective_manifest = self.prepare_manifest_with_icon(manifest);
        if let Some(stub) = stub_path {
            #[cfg(windows)]
            if let Some(icon) = &self.icon {
                let tmp_dir = tempfile::tempdir()?;
                let staged_stub = tmp_dir.path().join("stub.exe");
                fs::copy(stub, &staged_stub)?;
                let _ = crate::icon::inject_pe_icon(&staged_stub, &icon.ico_bytes)?;
                let mut stub_file = File::open(&staged_stub)?;
                return self.pack_with_stub_reader(
                    &mut stub_file,
                    effective_manifest,
                    source_root,
                    output_path,
                );
            }

            let mut stub_file = File::open(stub)?;
            self.pack_with_stub_reader(&mut stub_file, effective_manifest, source_root, output_path)
        } else {
            let mut cursor = io::Cursor::new(&[][..]);
            self.pack_with_stub_reader(&mut cursor, effective_manifest, source_root, output_path)
        }
    }

    /// 使用内存中的 Stub 字节切片打包生成 `UPKG` 文件。
    ///
    /// 传入空切片时以纯包模式输出（`stub_bytes = 0`）。
    pub fn pack_with_stub_bytes(
        &self,
        stub_bytes: &[u8],
        manifest: &InstallerManifest,
        source_root: &Path,
        output_path: &Path,
    ) -> Result<PackSummary> {
        let effective_manifest = self.prepare_manifest_with_icon(manifest);

        #[cfg(windows)]
        if !stub_bytes.is_empty()
            && crate::icon::is_pe_executable(stub_bytes)
            && let Some(icon) = &self.icon
        {
            let tmp_dir = tempfile::tempdir()?;
            let staged_stub = tmp_dir.path().join("stub.exe");
            fs::write(&staged_stub, stub_bytes)?;
            let _ = crate::icon::inject_pe_icon(&staged_stub, &icon.ico_bytes)?;
            let mut stub_file = File::open(&staged_stub)?;
            return self.pack_with_stub_reader(
                &mut stub_file,
                effective_manifest,
                source_root,
                output_path,
            );
        }

        let mut cursor = io::Cursor::new(stub_bytes);
        self.pack_with_stub_reader(&mut cursor, effective_manifest, source_root, output_path)
    }

    /// 若配置了含 PNG 字节的应用图标，则将其零解压内嵌到清单的 `theme.icon_png_base64`。
    fn prepare_manifest_with_icon(&self, manifest: &InstallerManifest) -> InstallerManifest {
        let mut cloned = manifest.clone();
        if let Some(icon) = &self.icon
            && let Some(png_bytes) = &icon.png_bytes
        {
            cloned.theme.set_icon_png_bytes(png_bytes);
        }
        cloned
    }

    /// 内部核心流式打包实现：按 `[Stub][Manifest][Zstd+Tar][72B Footer]` 顺序写出文件。
    fn pack_with_stub_reader<R: io::Read>(
        &self,
        stub_reader: &mut R,
        mut effective_manifest: InstallerManifest,
        source_root: &Path,
        output_path: &Path,
    ) -> Result<PackSummary> {
        // 打包前先严格校验清单合法性。
        effective_manifest.validate()?;

        if !source_root.exists() || !source_root.is_dir() {
            return Err(InstallerError::PayloadError(format!(
                "source directory '{}' does not exist or is not a directory",
                source_root.display()
            )));
        }

        // 递归收集并按 POSIX 相对路径排序，确保打包结果确定性。
        let mut entries = Vec::new();
        collect_source_files(source_root, source_root, &mut entries)?;
        entries.sort_by(|a, b| a.archive_path.cmp(&b.archive_path));

        // 对 size_bytes == 0 的组件按 payload_prefix 精确回填未压缩真实字节数。
        backfill_component_sizes(&mut effective_manifest, &entries)?;

        let manifest_toml = effective_manifest.to_toml_string()?;
        let manifest_raw = manifest_toml.as_bytes();
        let manifest_len = manifest_raw.len() as u64;
        if manifest_len == 0 || manifest_len > MAX_MANIFEST_LEN {
            return Err(InstallerError::PayloadError(format!(
                "serialized manifest length {manifest_len} exceeds limit {MAX_MANIFEST_LEN}"
            )));
        }

        if let Some(parent) = output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        // 先独占写入同目录临时文件并由 RAII 守卫兜底清理，完整刷盘后再原子重命名至 output_path。
        let (temp_output_path, out_file) = create_unique_temp_output_file(output_path)?;
        let mut temp_guard = TempOutputGuard::new(temp_output_path.clone());
        let mut writer = BufWriter::new(out_file);

        // 1. 写入前置 Stub 字节。
        let stub_bytes = io::copy(stub_reader, &mut writer)?;

        // 2. 写入清单 UTF-8 字节并计入 SHA-256。
        let mut hasher = Sha256::new();
        writer.write_all(manifest_raw)?;
        hasher.update(manifest_raw);

        // 3. 流式归档 Tar 并经 Zstd 压缩，同时计算载荷字节数与 SHA-256。
        let hashing_writer = HashingCountingWriter {
            inner: writer,
            hasher,
            bytes_written: 0,
        };
        let zstd_encoder = zstd::stream::write::Encoder::new(
            hashing_writer,
            self.compression_level,
        )
        .map_err(|err| {
            InstallerError::PayloadError(format!("failed to initialize zstd encoder: {err}"))
        })?;
        let mut tar_builder = tar::Builder::new(zstd_encoder);

        let mut file_count = 0u64;
        for entry in &entries {
            tar_builder
                .append_path_with_name(&entry.disk_path, &entry.archive_path)
                .map_err(|err| {
                    InstallerError::PayloadError(format!(
                        "failed to append '{}' to tar archive: {err}",
                        entry.disk_path.display()
                    ))
                })?;
            file_count += 1;
        }

        tar_builder.finish().map_err(|err| {
            InstallerError::PayloadError(format!("failed to finalize tar archive: {err}"))
        })?;
        let zstd_encoder = tar_builder.into_inner().map_err(|err| {
            InstallerError::PayloadError(format!("failed to recover zstd encoder: {err}"))
        })?;
        let hashing_writer = zstd_encoder.finish().map_err(|err| {
            InstallerError::PayloadError(format!("failed to finalize zstd stream: {err}"))
        })?;

        let payload_bytes = hashing_writer.bytes_written;
        let mut hasher = hashing_writer.hasher;
        let mut writer = hashing_writer.inner;

        // 4. 将 footer[0..28] 纳入 SHA-256 摘要，随后写出完整 72 字节尾缀。
        let provisional_footer = UpkgFooter::new(manifest_len, payload_bytes, [0u8; 32]);
        hasher.update(provisional_footer.header_prefix_bytes());
        let sha256: [u8; 32] = hasher.finalize().into();

        let footer = UpkgFooter::new(manifest_len, payload_bytes, sha256);
        writer.write_all(&footer.to_bytes())?;
        writer.flush()?;
        drop(writer);

        #[cfg(unix)]
        if stub_bytes > 0 {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temp_output_path, fs::Permissions::from_mode(0o755))?;
        }

        fs::rename(&temp_output_path, output_path)?;
        temp_guard.commit();

        let total_bytes = stub_bytes
            .checked_add(manifest_len)
            .and_then(|v| v.checked_add(payload_bytes))
            .and_then(|v| v.checked_add(UPKG_FOOTER_SIZE as u64))
            .ok_or_else(|| {
                InstallerError::PayloadError("total package size overflowed u64".to_owned())
            })?;

        Ok(PackSummary {
            stub_bytes,
            manifest_bytes: manifest_len,
            payload_bytes,
            total_bytes,
            file_count,
            sha256_hex: footer.sha256_hex(),
        })
    }
}

/// 便捷打包入口函数，按给定参数构建单文件 `UPKG` 安装程序。
pub fn pack_installer(
    stub_path: Option<&Path>,
    manifest: &InstallerManifest,
    source_root: &Path,
    output_path: &Path,
    compression_level: Option<i32>,
) -> Result<PackSummary> {
    let packer = match compression_level {
        Some(level) => UpkgPacker::new().with_compression_level(level)?,
        None => UpkgPacker::new(),
    };
    packer.pack(stub_path, manifest, source_root, output_path)
}

/// 待归档的单个源文件记录。
struct SourceFileEntry {
    disk_path: PathBuf,
    archive_path: String,
    clean_rel_path: PathBuf,
    file_size: u64,
}

/// 按组件 `payload_prefix` 实算源文件未压缩真实字节数，当 `ComponentSpec::size_bytes == 0` 时强制自动回填。
fn backfill_component_sizes(
    manifest: &mut InstallerManifest,
    entries: &[SourceFileEntry],
) -> Result<()> {
    for comp in &mut manifest.components {
        if comp.size_bytes > 0 {
            continue;
        }
        let normalized_prefix = normalize_prefix(&comp.payload_prefix)?;
        let mut total = 0u64;
        for entry in entries {
            if strip_component_prefix(&entry.clean_rel_path, &normalized_prefix).is_some() {
                total = total.saturating_add(entry.file_size);
            }
        }
        comp.size_bytes = total;
    }
    Ok(())
}

/// 递归扫描源目录中的所有常规文件，拒绝符号链接并执行安全路径校验。
fn collect_source_files(root: &Path, dir: &Path, out: &mut Vec<SourceFileEntry>) -> Result<()> {
    let mut read_entries = Vec::new();
    for item in fs::read_dir(dir)? {
        read_entries.push(item?.path());
    }
    read_entries.sort();

    for path in read_entries {
        let meta = fs::symlink_metadata(&path)?;
        let file_type = meta.file_type();
        if crate::security::metadata_is_symlink_or_reparse_point(&meta) {
            return Err(InstallerError::PayloadError(format!(
                "source directory contains forbidden symlink or reparse point '{}'",
                path.display()
            )));
        }
        if file_type.is_dir() {
            collect_source_files(root, &path, out)?;
        } else if file_type.is_file() {
            let rel = path.strip_prefix(root).map_err(|err| {
                InstallerError::PayloadError(format!(
                    "failed to compute relative path for '{}': {err}",
                    path.display()
                ))
            })?;
            let clean = sanitize_archive_path(rel)?;
            let mut archive_path = String::with_capacity(clean.as_os_str().len());
            for comp in clean.components() {
                if !archive_path.is_empty() {
                    archive_path.push('/');
                }
                archive_path.push_str(&comp.as_os_str().to_string_lossy());
            }
            out.push(SourceFileEntry {
                disk_path: path,
                archive_path,
                clean_rel_path: clean,
                file_size: meta.len(),
            });
        }
    }
    Ok(())
}

/// 透传写入的同时同步统计字节数并更新 SHA-256 摘要的写入适配器。
struct HashingCountingWriter<W: Write> {
    inner: W,
    hasher: Sha256,
    bytes_written: u64,
}

impl<W: Write> Write for HashingCountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hasher.update(&buf[..written]);
        self.bytes_written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// 打包临时文件命名序号计数器（保障同进程并发打包命名唯一）。
static PACK_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 打包输出临时文件创建的最大冲突重试次数。
const MAX_PACK_TEMP_ATTEMPTS: u64 = 10_000;

/// 打包临时文件的 RAII 清理守卫，失败或提前返回时自动删除半成品临时文件。
struct TempOutputGuard {
    path: PathBuf,
    committed: bool,
}

impl TempOutputGuard {
    /// 绑定指定临时输出文件路径。
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            committed: false,
        }
    }

    /// 标记临时文件已原子重命名为最终产物，退出作用域时无需清理。
    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for TempOutputGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 在 `output_path` 同目录下以 `create_new(true)` 独占创建临时打包输出文件。
fn create_unique_temp_output_file(output_path: &Path) -> io::Result<(PathBuf, File)> {
    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base_name = output_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("package");
    let pid = std::process::id();

    for _ in 0..MAX_PACK_TEMP_ATTEMPTS {
        let seq = PACK_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(".{base_name}.unbound-pack-{pid}-{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => return Ok((temp_path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "failed to allocate unique temporary pack output file in '{}' after {} attempts",
            parent.display(),
            MAX_PACK_TEMP_ATTEMPTS
        ),
    ))
}
