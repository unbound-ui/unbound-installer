//! `UPKG` 零解压读取器、完整性校验、安全组件解压与 `PayloadSource` 实现。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use unbound_installer_core::{
    CancellationToken, FileExtractCallback, InstallerError, InstallerManifest, PayloadSource,
    Result,
};

use crate::format::{UPKG_FOOTER_SIZE, UpkgFooter, UpkgLayout};
use crate::security::{
    DEFAULT_MAX_EXTRACT_BYTES, ExtractionQuota, ensure_entry_type_allowed, normalize_prefix,
    sanitize_archive_path, strip_component_prefix,
};

/// 流式校验与解压使用的默认缓冲区大小（64 KiB）。
const STREAM_BUFFER_SIZE: usize = 64 * 1024;

/// `UPKG` 安装包的零解压检视结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpkgInspection {
    /// `UPKG` 协议版本号。
    pub version: u16,
    /// `UPKG` 协议标志位。
    pub flags: u16,
    /// 解析后的安装清单。
    pub manifest: InstallerManifest,
    /// 前置 Stub 字节数。
    pub stub_bytes: u64,
    /// 清单区段字节数。
    pub manifest_bytes: u64,
    /// 压缩载荷区段字节数。
    pub payload_bytes: u64,
    /// 整个安装文件总字节数。
    pub total_bytes: u64,
    /// 尾缀中记录的 SHA-256 十六进制摘要。
    pub sha256_hex: String,
}

/// O(1) 检测指定文件末尾是否挂载了合法的 `UPKG` 载荷尾缀。
pub fn has_embedded_payload(path: &Path) -> Result<bool> {
    let mut file = File::open(path)?;
    let total_len = file.metadata()?.len();
    if total_len < UPKG_FOOTER_SIZE as u64 {
        return Ok(false);
    }

    file.seek(SeekFrom::End(-(UPKG_FOOTER_SIZE as i64)))?;
    let mut buf = [0u8; UPKG_FOOTER_SIZE];
    file.read_exact(&mut buf)?;

    if !UpkgFooter::has_magic(&buf) {
        return Ok(false);
    }

    match UpkgFooter::from_bytes(&buf) {
        Ok(footer) => Ok(footer.compute_layout(total_len).is_ok()),
        Err(_) => Ok(false),
    }
}

/// `UPKG` 安装包读取器：O(1) 定位尾缀、零解压读取清单、流式校验与安全解压。
#[derive(Debug, Clone)]
pub struct UpkgReader {
    path: PathBuf,
    footer: UpkgFooter,
    layout: UpkgLayout,
    manifest: InstallerManifest,
    max_extract_bytes: u64,
}

impl UpkgReader {
    /// 打开指定 `UPKG` 文件，O(1) 读取 72 字节尾缀并零解压解析内嵌清单。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut file = File::open(&path)?;
        let total_len = file.metadata()?.len();
        if total_len < UPKG_FOOTER_SIZE as u64 {
            return Err(InstallerError::PayloadError(format!(
                "file '{}' is too small ({total_len} bytes) to contain a UPKG footer",
                path.display()
            )));
        }

        file.seek(SeekFrom::End(-(UPKG_FOOTER_SIZE as i64)))?;
        let mut footer_bytes = [0u8; UPKG_FOOTER_SIZE];
        file.read_exact(&mut footer_bytes)?;

        let footer = UpkgFooter::from_bytes(&footer_bytes)?;
        let layout = footer.compute_layout(total_len)?;

        // 零解压定位并读取 UTF-8 TOML 清单。
        file.seek(SeekFrom::Start(layout.manifest_offset))?;
        let manifest_len = usize::try_from(layout.manifest_len).map_err(|_| {
            InstallerError::PayloadError("manifest length exceeds addressable memory".to_owned())
        })?;
        let mut manifest_buf = vec![0u8; manifest_len];
        file.read_exact(&mut manifest_buf)?;

        let manifest_str = String::from_utf8(manifest_buf).map_err(|err| {
            InstallerError::ManifestParse(format!("embedded manifest is not valid UTF-8: {err}"))
        })?;
        let manifest = InstallerManifest::from_toml_str(&manifest_str)?;

        Ok(Self {
            path,
            footer,
            layout,
            manifest,
            max_extract_bytes: DEFAULT_MAX_EXTRACT_BYTES,
        })
    }

    /// 配置解压总字节数上限（默认 4 GiB，可用于单元测试或受限环境）。
    #[must_use]
    pub fn with_max_extract_bytes(mut self, max_bytes: u64) -> Self {
        self.max_extract_bytes = max_bytes;
        self
    }

    /// 返回关联的包文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 返回解析后的 72 字节尾缀。
    #[must_use]
    pub fn footer(&self) -> &UpkgFooter {
        &self.footer
    }

    /// 返回计算出的文件区段布局。
    #[must_use]
    pub fn layout(&self) -> &UpkgLayout {
        &self.layout
    }

    /// 返回零解压读取的内嵌安装清单引用。
    #[must_use]
    pub fn manifest(&self) -> &InstallerManifest {
        &self.manifest
    }

    /// 零解压读取打包时内嵌的应用图标 PNG 字节（供 GUI 启动时直接加载窗口与欢迎页图标）。
    pub fn icon_png_bytes(&self) -> Result<Option<Vec<u8>>> {
        self.manifest.theme.icon_png_bytes()
    }

    /// 返回完整的安装包元数据检视快照。
    pub fn inspect(&self) -> Result<UpkgInspection> {
        Ok(UpkgInspection {
            version: self.footer.version,
            flags: self.footer.flags,
            manifest: self.manifest.clone(),
            stub_bytes: self.layout.stub_len,
            manifest_bytes: self.layout.manifest_len,
            payload_bytes: self.layout.payload_len,
            total_bytes: self.layout.total_len,
            sha256_hex: self.footer.sha256_hex(),
        })
    }

    /// 全量流式校验 `manifest_bytes || payload_bytes || footer[0..28]` 的 SHA-256 摘要。
    pub fn verify_integrity(&self) -> Result<()> {
        let mut file = File::open(&self.path)?;
        let current_len = file.metadata()?.len();
        if current_len != self.layout.total_len {
            return Err(InstallerError::IntegrityError(format!(
                "package size changed from {} to {current_len} bytes",
                self.layout.total_len
            )));
        }

        // 重新读取文件尾缀，防止打开后磁盘上的尾缀字节被篡改。
        file.seek(SeekFrom::End(-(UPKG_FOOTER_SIZE as i64)))?;
        let mut footer_bytes = [0u8; UPKG_FOOTER_SIZE];
        file.read_exact(&mut footer_bytes)?;
        let disk_footer = UpkgFooter::from_bytes(&footer_bytes).map_err(|err| {
            InstallerError::IntegrityError(format!("footer integrity check failed: {err}"))
        })?;
        if disk_footer != self.footer {
            return Err(InstallerError::IntegrityError(
                "package footer changed on disk since open".to_owned(),
            ));
        }

        file.seek(SeekFrom::Start(self.layout.manifest_offset))?;
        let mut remaining = self
            .layout
            .manifest_len
            .checked_add(self.layout.payload_len)
            .ok_or_else(|| {
                InstallerError::IntegrityError("manifest + payload length overflow".to_owned())
            })?;

        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; STREAM_BUFFER_SIZE];
        while remaining > 0 {
            let to_read = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
            let read_len = file.read(&mut buf[..to_read])?;
            if read_len == 0 {
                return Err(InstallerError::IntegrityError(
                    "unexpected EOF while verifying UPKG payload".to_owned(),
                ));
            }
            hasher.update(&buf[..read_len]);
            remaining -= read_len as u64;
        }

        hasher.update(self.footer.header_prefix_bytes());
        let actual: [u8; 32] = hasher.finalize().into();

        if actual != self.footer.sha256 {
            return Err(InstallerError::IntegrityError(format!(
                "SHA-256 mismatch: expected {}, got {}",
                self.footer.sha256_hex(),
                hex::encode(actual)
            )));
        }

        Ok(())
    }

    /// 预扫描指定组件归档条目，返回 `(relative_files, relative_dirs)`（目录按从外到内排序并去重）。
    pub fn preview_component_entries(
        &self,
        component_id: &str,
        payload_prefix: &str,
    ) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        let normalized_prefix = normalize_prefix(payload_prefix)?;

        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.layout.payload_offset))?;
        let limited = file.take(self.layout.payload_len);
        let reader = BufReader::new(limited);
        let decoder = zstd::stream::read::Decoder::new(reader).map_err(|err| {
            InstallerError::PayloadError(format!(
                "failed to initialize zstd decoder for component '{component_id}': {err}"
            ))
        })?;

        let mut archive = tar::Archive::new(decoder);
        let entries = archive.entries().map_err(|err| {
            InstallerError::PayloadError(format!(
                "failed to read tar entries for component '{component_id}': {err}"
            ))
        })?;

        let mut files = Vec::new();
        let mut seen_files: HashSet<PathBuf> = HashSet::new();
        let mut dirs = Vec::new();
        let mut seen_dirs: HashSet<PathBuf> = HashSet::new();

        for entry_res in entries {
            let entry = entry_res.map_err(|err| {
                InstallerError::PayloadError(format!(
                    "failed to decode tar entry for component '{component_id}': {err}"
                ))
            })?;

            let entry_type = entry.header().entry_type();
            let raw_path = entry
                .path()
                .map_err(|err| {
                    InstallerError::PayloadError(format!(
                        "failed to read tar entry path for component '{component_id}': {err}"
                    ))
                })?
                .into_owned();

            ensure_entry_type_allowed(entry_type, &raw_path)?;
            let clean_path = sanitize_archive_path(&raw_path)?;

            let Some(rel_dest) = strip_component_prefix(&clean_path, &normalized_prefix) else {
                continue;
            };

            if entry_type.is_dir() {
                push_relative_dirs(&rel_dest, &mut dirs, &mut seen_dirs);
            } else {
                if let Some(parent) = rel_dest.parent()
                    && !parent.as_os_str().is_empty()
                {
                    push_relative_dirs(parent, &mut dirs, &mut seen_dirs);
                }
                if seen_files.insert(rel_dest.clone()) {
                    files.push(rel_dest);
                }
            }
        }

        Ok((files, dirs))
    }

    /// 按 `payload_prefix` 过滤并安全解压对应组件文件至 `dest_dir`。
    ///
    /// 每个文件先写入同目录 `.unbound-part-<idx>` 临时文件并由 RAII 守卫兜底清理，
    /// 写完并关闭句柄后再原子重命名到目标路径；若解压中途失败则由内向外清理本次新建的空子目录。
    pub fn extract_component(
        &self,
        component_id: &str,
        payload_prefix: &str,
        dest_dir: &Path,
        cancel: &CancellationToken,
        on_file: &mut FileExtractCallback<'_>,
    ) -> Result<Vec<PathBuf>> {
        let mut created_dirs = Vec::new();
        let result = self.extract_component_inner(
            component_id,
            payload_prefix,
            dest_dir,
            cancel,
            on_file,
            &mut created_dirs,
        );
        if result.is_err() {
            // 解压中途失败或取消时，由内向外清理本次新建的空子目录，避免目录残留。
            for dir in created_dirs.iter().rev() {
                let _ = fs::remove_dir(dir);
            }
        }
        result
    }

    /// 组件安全解压内部执行体，配合外层目录回滚清理守卫使用。
    fn extract_component_inner(
        &self,
        component_id: &str,
        payload_prefix: &str,
        dest_dir: &Path,
        cancel: &CancellationToken,
        on_file: &mut FileExtractCallback<'_>,
        created_dirs: &mut Vec<PathBuf>,
    ) -> Result<Vec<PathBuf>> {
        cancel.check()?;
        let normalized_prefix = normalize_prefix(payload_prefix)?;

        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.layout.payload_offset))?;
        let limited = file.take(self.layout.payload_len);
        let reader = BufReader::new(limited);
        let decoder = zstd::stream::read::Decoder::new(reader).map_err(|err| {
            InstallerError::PayloadError(format!(
                "failed to initialize zstd decoder for component '{component_id}': {err}"
            ))
        })?;

        let mut archive = tar::Archive::new(decoder);
        let mut quota = ExtractionQuota::new(self.max_extract_bytes);
        let mut extracted_files = Vec::new();
        let mut copy_buf = vec![0u8; STREAM_BUFFER_SIZE];
        let mut part_idx: u64 = 0;

        let entries = archive.entries().map_err(|err| {
            InstallerError::PayloadError(format!(
                "failed to read tar entries for component '{component_id}': {err}"
            ))
        })?;

        for entry_res in entries {
            cancel.check()?;
            let mut entry = entry_res.map_err(|err| {
                InstallerError::PayloadError(format!(
                    "failed to decode tar entry for component '{component_id}': {err}"
                ))
            })?;

            let entry_type = entry.header().entry_type();
            #[cfg(unix)]
            let entry_mode = entry.header().mode().ok();
            let raw_path = entry
                .path()
                .map_err(|err| {
                    InstallerError::PayloadError(format!(
                        "failed to read tar entry path for component '{component_id}': {err}"
                    ))
                })?
                .into_owned();

            // 无论条目是否命中组件前缀，均拒绝危险条目类型与非法路径。
            ensure_entry_type_allowed(entry_type, &raw_path)?;
            let clean_path = sanitize_archive_path(&raw_path)?;

            let Some(rel_dest) = strip_component_prefix(&clean_path, &normalized_prefix) else {
                continue;
            };

            let target_path = dest_dir.join(&rel_dest);
            if entry_type.is_dir() {
                create_dir_all_tracked(&target_path, created_dirs)?;
                continue;
            }

            let parent_dir = target_path.parent().unwrap_or(dest_dir);
            create_dir_all_tracked(parent_dir, created_dirs)?;

            // 先写入同目录临时分片文件，写完刷盘并释放句柄后再原子重命名到目标路径。
            let part_path = parent_dir.join(format!(".unbound-part-{part_idx}"));
            part_idx += 1;
            let mut part_guard = TempPartGuard::new(part_path.clone());

            let mut file_bytes = 0u64;
            {
                let mut out_file = File::create(&part_path)?;
                loop {
                    cancel.check()?;
                    let read_len = entry.read(&mut copy_buf)?;
                    if read_len == 0 {
                        break;
                    }
                    quota.consume(read_len as u64)?;
                    out_file.write_all(&copy_buf[..read_len])?;
                    file_bytes += read_len as u64;
                }
                out_file.flush()?;
            }

            #[cfg(unix)]
            if let Some(mode) = entry_mode {
                use std::os::unix::fs::PermissionsExt;
                // 保留归档中的可执行位并确保当前用户至少拥有读写权限。
                let safe_mode = (mode & 0o777) | 0o600;
                fs::set_permissions(&part_path, fs::Permissions::from_mode(safe_mode))?;
            }

            cancel.check()?;
            fs::rename(&part_path, &target_path)?;
            part_guard.commit();

            on_file(&target_path, file_bytes)?;
            extracted_files.push(target_path);
        }

        Ok(extracted_files)
    }
}

/// 解压临时分片文件的 RAII 清理守卫，在未提交前离开作用域自动删除残留文件。
struct TempPartGuard {
    path: PathBuf,
    committed: bool,
}

impl TempPartGuard {
    /// 绑定指定临时分片文件路径。
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            committed: false,
        }
    }

    /// 标记临时文件已成功原子重命名，无需在 Drop 时删除。
    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for TempPartGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 递归创建目录并按从外到内顺序记录本次实际新建的目录路径。
fn create_dir_all_tracked(dir: &Path, created_dirs: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if dir.as_os_str().is_empty() || dir.is_dir() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut cursor = Some(dir);
    while let Some(path) = cursor {
        if path.as_os_str().is_empty() || path.exists() {
            break;
        }
        missing.push(path.to_path_buf());
        cursor = path.parent();
    }
    for path in missing.into_iter().rev() {
        match fs::create_dir(&path) {
            Ok(()) => created_dirs.push(path),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// 将相对目录路径及其所有非空祖先按从外到内顺序追加至结果列表并去重。
fn push_relative_dirs(rel_dir: &Path, dirs: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>) {
    let mut chain = Vec::new();
    let mut cursor = Some(rel_dir);
    while let Some(path) = cursor {
        if path.as_os_str().is_empty() {
            break;
        }
        chain.push(path.to_path_buf());
        cursor = path.parent();
    }
    for path in chain.into_iter().rev() {
        if seen.insert(path.clone()) {
            dirs.push(path);
        }
    }
}

/// 基于 `UpkgReader` 的 `PayloadSource` 标准实现，可直接注入 `InstallEngine`。
#[derive(Debug, Clone)]
pub struct UpkgPayloadSource {
    reader: UpkgReader,
}

impl UpkgPayloadSource {
    /// 从文件路径打开 `UPKG` 安装包并构建 `PayloadSource`。
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            reader: UpkgReader::open(path)?,
        })
    }

    /// 从已打开的 `UpkgReader` 包装构建 `PayloadSource`。
    #[must_use]
    pub fn from_reader(reader: UpkgReader) -> Self {
        Self { reader }
    }

    /// 配置解压总字节数上限。
    #[must_use]
    pub fn with_max_extract_bytes(mut self, max_bytes: u64) -> Self {
        self.reader = self.reader.with_max_extract_bytes(max_bytes);
        self
    }

    /// 获取底层 `UpkgReader` 引用。
    #[must_use]
    pub fn reader(&self) -> &UpkgReader {
        &self.reader
    }
}

impl PayloadSource for UpkgPayloadSource {
    fn manifest(&self) -> Result<InstallerManifest> {
        Ok(self.reader.manifest().clone())
    }

    fn verify_integrity(&self) -> Result<()> {
        self.reader.verify_integrity()
    }

    fn extract_component(
        &self,
        component_id: &str,
        payload_prefix: &str,
        dest_dir: &Path,
        cancel: &CancellationToken,
        on_file: &mut FileExtractCallback<'_>,
    ) -> Result<Vec<PathBuf>> {
        self.reader
            .extract_component(component_id, payload_prefix, dest_dir, cancel, on_file)
    }

    fn preview_component_entries(
        &self,
        component_id: &str,
        payload_prefix: &str,
    ) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        self.reader
            .preview_component_entries(component_id, payload_prefix)
    }

    fn stub_size_bytes(&self) -> Option<u64> {
        Some(self.reader.layout().stub_len)
    }
}
