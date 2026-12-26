use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use unbound_installer_core::{
    CancellationToken, FileExtractCallback, InstallerError, InstallerManifest, PayloadSource,
    Result,
};

use crate::format::{UPKG_FOOTER_SIZE, UpkgFooter, UpkgLayout};
use crate::security::{
    DEFAULT_MAX_EXTRACT_BYTES, DEFAULT_MAX_EXTRACT_ENTRIES, ExtractionQuota,
    ensure_entry_type_allowed, metadata_is_symlink_or_reparse_point, normalize_prefix,
    sanitize_archive_path, strip_component_prefix,
};

const STREAM_BUFFER_SIZE: usize = 64 * 1024;

const STREAM_OVERHEAD_ALLOWANCE: u64 = 64 * 1024;

const MAX_TEMP_PART_ATTEMPTS: u64 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpkgInspection {
    pub version: u16,
    pub flags: u16,
    pub manifest: InstallerManifest,
    pub stub_bytes: u64,
    pub manifest_bytes: u64,
    pub payload_bytes: u64,
    pub total_bytes: u64,
    pub sha256_hex: String,
}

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

#[derive(Debug, Clone)]
pub struct UpkgReader {
    path: PathBuf,
    footer: UpkgFooter,
    layout: UpkgLayout,
    manifest: InstallerManifest,
    max_extract_bytes: u64,
    max_extract_entries: u64,
}

impl UpkgReader {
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
        let manifest = read_manifest_from_file(&mut file, &layout)?;

        Ok(Self {
            path,
            footer,
            layout,
            manifest,
            max_extract_bytes: DEFAULT_MAX_EXTRACT_BYTES,
            max_extract_entries: DEFAULT_MAX_EXTRACT_ENTRIES,
        })
    }

    pub fn try_open(path: impl AsRef<Path>) -> Result<Option<Self>> {
        let path = path.as_ref().to_path_buf();
        let mut file = File::open(&path)?;
        let total_len = file.metadata()?.len();
        if total_len < UPKG_FOOTER_SIZE as u64 {
            return Ok(None);
        }

        file.seek(SeekFrom::End(-(UPKG_FOOTER_SIZE as i64)))?;
        let mut footer_bytes = [0u8; UPKG_FOOTER_SIZE];
        file.read_exact(&mut footer_bytes)?;

        if !UpkgFooter::has_magic(&footer_bytes) {
            return Ok(None);
        }

        let Ok(footer) = UpkgFooter::from_bytes(&footer_bytes) else {
            return Ok(None);
        };
        let Ok(layout) = footer.compute_layout(total_len) else {
            return Ok(None);
        };

        let manifest = read_manifest_from_file(&mut file, &layout)?;
        Ok(Some(Self {
            path,
            footer,
            layout,
            manifest,
            max_extract_bytes: DEFAULT_MAX_EXTRACT_BYTES,
            max_extract_entries: DEFAULT_MAX_EXTRACT_ENTRIES,
        }))
    }

    #[must_use]
    pub fn with_max_extract_bytes(mut self, max_bytes: u64) -> Self {
        self.max_extract_bytes = max_bytes;
        self
    }

    #[must_use]
    pub fn with_max_extract_entries(mut self, max_entries: u64) -> Self {
        self.max_extract_entries = max_entries;
        self
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn footer(&self) -> &UpkgFooter {
        &self.footer
    }

    #[must_use]
    pub fn layout(&self) -> &UpkgLayout {
        &self.layout
    }

    #[must_use]
    pub fn manifest(&self) -> &InstallerManifest {
        &self.manifest
    }

    pub fn icon_png_bytes(&self) -> Result<Option<Vec<u8>>> {
        self.manifest.theme.icon_png_bytes()
    }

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

    pub fn verify_integrity(&self) -> Result<()> {
        let mut file = File::open(&self.path)?;
        let current_len = file.metadata()?.len();
        if current_len != self.layout.total_len {
            return Err(InstallerError::IntegrityError(format!(
                "package size changed from {} to {current_len} bytes",
                self.layout.total_len
            )));
        }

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
        let limited_decoder =
            LimitedDecompressReader::new(decoder, stream_limit_for_quota(self.max_extract_bytes));

        let mut archive = tar::Archive::new(limited_decoder);
        let entries = archive.entries().map_err(|err| {
            InstallerError::PayloadError(format!(
                "failed to read tar entries for component '{component_id}': {err}"
            ))
        })?;

        let mut preview_quota =
            ExtractionQuota::new(self.max_extract_bytes).with_max_entries(self.max_extract_entries);
        let mut files = Vec::new();
        let mut seen_files: HashSet<PathBuf> = HashSet::new();
        let mut dirs = Vec::new();
        let mut seen_dirs: HashSet<PathBuf> = HashSet::new();

        for entry_res in entries {
            preview_quota.consume_entry()?;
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
            if entry_type.is_file() {
                let declared_size = entry.header().size().map_err(|err| {
                    InstallerError::PayloadError(format!(
                        "failed to read tar entry size for component '{component_id}': {err}"
                    ))
                })?;
                preview_quota.consume(declared_size)?;
            }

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

    pub fn extract_component(
        &self,
        component_id: &str,
        payload_prefix: &str,
        dest_dir: &Path,
        cancel: &CancellationToken,
        on_file: &mut FileExtractCallback<'_>,
    ) -> Result<Vec<PathBuf>> {
        let mut created_files = Vec::new();
        let mut created_dirs = Vec::new();
        let result = self.extract_component_inner(
            component_id,
            payload_prefix,
            dest_dir,
            cancel,
            on_file,
            &mut created_files,
            &mut created_dirs,
        );
        if result.is_err() {
            for file_path in created_files.iter().rev() {
                let _ = fs::remove_file(file_path);
            }
            for dir in created_dirs.iter().rev() {
                let _ = fs::remove_dir(dir);
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_component_inner(
        &self,
        component_id: &str,
        payload_prefix: &str,
        dest_dir: &Path,
        cancel: &CancellationToken,
        on_file: &mut FileExtractCallback<'_>,
        created_files: &mut Vec<PathBuf>,
        created_dirs: &mut Vec<PathBuf>,
    ) -> Result<Vec<PathBuf>> {
        cancel.check()?;
        let normalized_prefix = normalize_prefix(payload_prefix)?;

        match fs::symlink_metadata(dest_dir) {
            Ok(meta) => {
                if metadata_is_symlink_or_reparse_point(&meta) {
                    return Err(InstallerError::PayloadError(format!(
                        "extraction destination '{}' must not be a symlink or reparse point",
                        dest_dir.display()
                    )));
                }
                if !meta.is_dir() {
                    return Err(InstallerError::PayloadError(format!(
                        "extraction destination '{}' is not a directory",
                        dest_dir.display()
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }

        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.layout.payload_offset))?;
        let limited = file.take(self.layout.payload_len);
        let reader = BufReader::new(limited);
        let decoder = zstd::stream::read::Decoder::new(reader).map_err(|err| {
            InstallerError::PayloadError(format!(
                "failed to initialize zstd decoder for component '{component_id}': {err}"
            ))
        })?;
        let limited_decoder =
            LimitedDecompressReader::new(decoder, stream_limit_for_quota(self.max_extract_bytes));

        let mut archive = tar::Archive::new(limited_decoder);
        let mut quota =
            ExtractionQuota::new(self.max_extract_bytes).with_max_entries(self.max_extract_entries);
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
            quota.consume_entry()?;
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

            ensure_entry_type_allowed(entry_type, &raw_path)?;
            let clean_path = sanitize_archive_path(&raw_path)?;

            let Some(rel_dest) = strip_component_prefix(&clean_path, &normalized_prefix) else {
                continue;
            };

            ensure_no_symlink_components(dest_dir, &rel_dest, entry_type.is_dir())?;

            let target_path = dest_dir.join(&rel_dest);
            if entry_type.is_dir() {
                create_dir_all_tracked(&target_path, created_dirs)?;
                continue;
            }

            let parent_dir = target_path.parent().unwrap_or(dest_dir);
            create_dir_all_tracked(parent_dir, created_dirs)?;

            let (part_path, mut out_file) =
                create_unique_temp_part_file(parent_dir, &mut part_idx)?;
            let mut part_guard = TempPartGuard::new(part_path.clone());

            let mut file_bytes = 0u64;
            {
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
                drop(out_file);
            }

            #[cfg(unix)]
            if let Some(mode) = entry_mode {
                use std::os::unix::fs::PermissionsExt;
                let safe_mode = (mode & 0o777) | 0o600;
                fs::set_permissions(&part_path, fs::Permissions::from_mode(safe_mode))?;
            }

            cancel.check()?;
            ensure_no_symlink_components(dest_dir, &rel_dest, false)?;
            let target_existed_before = fs::symlink_metadata(&target_path).is_ok();
            fs::rename(&part_path, &target_path)?;
            part_guard.commit();
            if !target_existed_before {
                created_files.push(target_path.clone());
            }

            on_file(&target_path, file_bytes)?;
            extracted_files.push(target_path);
        }

        Ok(extracted_files)
    }
}

struct TempPartGuard {
    path: PathBuf,
    committed: bool,
}

impl TempPartGuard {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            committed: false,
        }
    }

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

fn stream_limit_for_quota(max_extract_bytes: u64) -> u64 {
    max_extract_bytes
        .saturating_mul(2)
        .saturating_add(STREAM_OVERHEAD_ALLOWANCE)
}

struct LimitedDecompressReader<R> {
    inner: R,
    bytes_read: u64,
    max_bytes: u64,
}

impl<R> LimitedDecompressReader<R> {
    fn new(inner: R, max_bytes: u64) -> Self {
        Self {
            inner,
            bytes_read: 0,
            max_bytes,
        }
    }
}

impl<R: Read> Read for LimitedDecompressReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n == 0 {
            return Ok(0);
        }
        let next = self
            .bytes_read
            .checked_add(n as u64)
            .ok_or_else(|| io::Error::other("decompressed archive stream size overflowed u64"))?;
        if next > self.max_bytes {
            return Err(io::Error::other(format!(
                "decompressed archive stream exceeded safety limit of {} bytes",
                self.max_bytes
            )));
        }
        self.bytes_read = next;
        Ok(n)
    }
}

fn ensure_no_symlink_components(dest_dir: &Path, rel_path: &Path, expect_dir: bool) -> Result<()> {
    let mut segments = rel_path
        .components()
        .filter_map(|comp| match comp {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .peekable();
    let mut current = dest_dir.to_path_buf();
    while let Some(seg) = segments.next() {
        current.push(seg);
        let is_last = segments.peek().is_none();
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if metadata_is_symlink_or_reparse_point(&meta) {
                    return Err(InstallerError::PayloadError(format!(
                        "extraction target '{}' traverses or targets forbidden symlink '{}'",
                        rel_path.display(),
                        current.display()
                    )));
                }
                if (!is_last || expect_dir) && !meta.is_dir() {
                    return Err(InstallerError::PayloadError(format!(
                        "extraction target '{}' conflicts with existing non-directory '{}'",
                        rel_path.display(),
                        current.display()
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn create_unique_temp_part_file(
    parent_dir: &Path,
    part_idx: &mut u64,
) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    for _ in 0..MAX_TEMP_PART_ATTEMPTS {
        let idx = *part_idx;
        *part_idx = part_idx.wrapping_add(1);
        let part_path = parent_dir.join(format!(".unbound-part-{pid}-{idx}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part_path)
        {
            Ok(file) => return Ok((part_path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "failed to allocate unique temporary part file in '{}' after {} attempts",
            parent_dir.display(),
            MAX_TEMP_PART_ATTEMPTS
        ),
    ))
}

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

fn read_manifest_from_file(file: &mut File, layout: &UpkgLayout) -> Result<InstallerManifest> {
    file.seek(SeekFrom::Start(layout.manifest_offset))?;
    let manifest_len = usize::try_from(layout.manifest_len).map_err(|_| {
        InstallerError::PayloadError("manifest length exceeds addressable memory".to_owned())
    })?;
    let mut manifest_buf = vec![0u8; manifest_len];
    file.read_exact(&mut manifest_buf)?;

    let manifest_str = String::from_utf8(manifest_buf).map_err(|err| {
        InstallerError::ManifestParse(format!("embedded manifest is not valid UTF-8: {err}"))
    })?;
    InstallerManifest::from_toml_str(&manifest_str)
}

#[derive(Debug, Clone)]
pub struct UpkgPayloadSource {
    reader: UpkgReader,
}

impl UpkgPayloadSource {
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            reader: UpkgReader::open(path)?,
        })
    }

    pub fn try_from_path(path: impl AsRef<Path>) -> Result<Option<Self>> {
        Ok(UpkgReader::try_open(path)?.map(Self::from_reader))
    }

    #[must_use]
    pub fn from_reader(reader: UpkgReader) -> Self {
        Self { reader }
    }

    #[must_use]
    pub fn with_max_extract_bytes(mut self, max_bytes: u64) -> Self {
        self.reader = self.reader.with_max_extract_bytes(max_bytes);
        self
    }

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

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use unbound_installer_core::{
        AppMetadata, CURRENT_SCHEMA_VERSION, ComponentSpec, InstallConfig, InstallScope,
        InstallerManifest, ScopePolicy, ThemeSpec,
    };

    use super::{UpkgPayloadSource, UpkgReader};
    use crate::format::{UPKG_FOOTER_MAGIC, UPKG_FOOTER_SIZE, UPKG_MAGIC, UpkgFooter};
    use crate::packer::UpkgPacker;

    fn sample_manifest() -> InstallerManifest {
        InstallerManifest {
            schema_version: CURRENT_SCHEMA_VERSION,
            app: AppMetadata {
                id: "com.unbound.try-open-test".to_owned(),
                name: "Try Open Test".to_owned(),
                version: "1.0.0".to_owned(),
                publisher: "Unbound".to_owned(),
                description: None,
                homepage: None,
                support_url: None,
                license_file: None,
                license_text: None,
                executable: "app.exe".to_owned(),
                icon: None,
                version_probe_args: Vec::new(),
            },
            install: InstallConfig {
                scope: ScopePolicy::PerUser,
                default_scope: InstallScope::PerUser,
                ..InstallConfig::default()
            },
            components: vec![ComponentSpec {
                id: "core".to_owned(),
                name: "Core".to_owned(),
                description: None,
                required: true,
                default_selected: true,
                size_bytes: 16,
                depends_on: Vec::new(),
                payload_prefix: String::new(),
                parent: None,
            }],
            storage_paths: Vec::new(),
            shortcuts: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            hooks: Default::default(),
            theme: ThemeSpec::default(),
        }
    }

    #[test]
    fn try_open_returns_none_for_plain_stub() {
        let tmp = TempDir::new().expect("tempdir");

        let tiny_stub = tmp.path().join("tiny_stub.exe");
        std::fs::write(&tiny_stub, b"PLAIN_STUB").expect("write tiny stub");
        assert!(
            UpkgReader::try_open(&tiny_stub)
                .expect("tiny stub should not error")
                .is_none()
        );
        assert!(
            UpkgPayloadSource::try_from_path(&tiny_stub)
                .expect("tiny stub payload source should not error")
                .is_none()
        );

        let large_stub = tmp.path().join("large_stub.exe");
        std::fs::write(&large_stub, vec![0x41u8; UPKG_FOOTER_SIZE + 128])
            .expect("write large stub");
        assert!(
            UpkgReader::try_open(&large_stub)
                .expect("large stub should not error")
                .is_none()
        );
    }

    #[test]
    fn try_open_returns_none_for_corrupted_footer() {
        let tmp = TempDir::new().expect("tempdir");

        let bad_layout_path = tmp.path().join("corrupted_layout.exe");
        let footer = UpkgFooter::new(1024, 512, [0xAAu8; 32]);
        let mut bytes = vec![0u8; 16];
        bytes.extend_from_slice(&footer.to_bytes());
        std::fs::write(&bad_layout_path, &bytes).expect("write corrupted layout file");
        assert!(
            UpkgReader::try_open(&bad_layout_path)
                .expect("corrupted layout should return Ok(None)")
                .is_none()
        );

        let bad_reserved_path = tmp.path().join("corrupted_reserved.exe");
        let mut footer_bytes = [0u8; UPKG_FOOTER_SIZE];
        footer_bytes[0..8].copy_from_slice(&UPKG_MAGIC);
        footer_bytes[8..10].copy_from_slice(&1u16.to_le_bytes());
        footer_bytes[12..20].copy_from_slice(&16u64.to_le_bytes());
        footer_bytes[60..64].copy_from_slice(&[1, 2, 3, 4]);
        footer_bytes[64..72].copy_from_slice(&UPKG_FOOTER_MAGIC);
        std::fs::write(&bad_reserved_path, footer_bytes).expect("write corrupted reserved file");
        assert!(
            UpkgReader::try_open(&bad_reserved_path)
                .expect("corrupted reserved footer should return Ok(None)")
                .is_none()
        );
    }

    #[test]
    fn try_open_returns_some_for_valid_upkg_and_err_for_missing_file() {
        let tmp = TempDir::new().expect("tempdir");
        let payload_dir = tmp.path().join("payload");
        std::fs::create_dir_all(&payload_dir).expect("create payload dir");
        std::fs::write(payload_dir.join("app.exe"), b"binary-content").expect("write app");

        let manifest = sample_manifest();
        let pkg_path = tmp.path().join("installer.exe");
        UpkgPacker::new()
            .pack_with_stub_bytes(b"STUB", &manifest, &payload_dir, &pkg_path)
            .expect("pack valid UPKG");

        let reader = UpkgReader::try_open(&pkg_path)
            .expect("valid UPKG try_open should succeed")
            .expect("valid UPKG should return Some(reader)");
        assert_eq!(reader.manifest().app.id, manifest.app.id);

        let source = UpkgPayloadSource::try_from_path(&pkg_path)
            .expect("valid UPKG try_from_path should succeed")
            .expect("valid UPKG should return Some(source)");
        assert_eq!(source.reader().manifest().app.version, "1.0.0");

        let missing_path = tmp.path().join("does_not_exist.exe");
        assert!(
            UpkgReader::try_open(&missing_path).is_err(),
            "missing file must surface real I/O error"
        );
    }
}
