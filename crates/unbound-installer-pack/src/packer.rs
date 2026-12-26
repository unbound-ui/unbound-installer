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

pub const DEFAULT_COMPRESSION_LEVEL: i32 = 3;

pub const MIN_COMPRESSION_LEVEL: i32 = 1;

pub const MAX_COMPRESSION_LEVEL: i32 = 22;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackSummary {
    pub stub_bytes: u64,
    pub manifest_bytes: u64,
    pub payload_bytes: u64,
    pub total_bytes: u64,
    pub file_count: u64,
    pub sha256_hex: String,
}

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
    #[must_use]
    pub fn new() -> Self {
        Self {
            compression_level: DEFAULT_COMPRESSION_LEVEL,
            icon: None,
        }
    }

    pub fn with_icon_path(mut self, icon_path: impl AsRef<Path>) -> Result<Self> {
        self.icon = Some(load_icon_from_path(icon_path.as_ref())?);
        Ok(self)
    }

    pub fn with_icon_bytes(mut self, icon_bytes: &[u8]) -> Result<Self> {
        self.icon = Some(prepare_icon_bytes(icon_bytes)?);
        Ok(self)
    }

    pub fn with_compression_level(mut self, level: i32) -> Result<Self> {
        if !(MIN_COMPRESSION_LEVEL..=MAX_COMPRESSION_LEVEL).contains(&level) {
            return Err(InstallerError::InvalidArguments(format!(
                "compression level {level} is out of valid range {MIN_COMPRESSION_LEVEL}..={MAX_COMPRESSION_LEVEL}"
            )));
        }
        self.compression_level = level;
        Ok(self)
    }

    #[must_use]
    pub fn compression_level(&self) -> i32 {
        self.compression_level
    }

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

    fn prepare_manifest_with_icon(&self, manifest: &InstallerManifest) -> InstallerManifest {
        let mut cloned = manifest.clone();
        if let Some(icon) = &self.icon
            && let Some(png_bytes) = &icon.png_bytes
        {
            cloned.theme.set_icon_png_bytes(png_bytes);
        }
        cloned
    }

    fn pack_with_stub_reader<R: io::Read>(
        &self,
        stub_reader: &mut R,
        mut effective_manifest: InstallerManifest,
        source_root: &Path,
        output_path: &Path,
    ) -> Result<PackSummary> {
        effective_manifest.validate()?;

        if !source_root.exists() || !source_root.is_dir() {
            return Err(InstallerError::PayloadError(format!(
                "source directory '{}' does not exist or is not a directory",
                source_root.display()
            )));
        }

        let mut entries = Vec::new();
        collect_source_files(source_root, source_root, &mut entries)?;
        entries.sort_by(|a, b| a.archive_path.cmp(&b.archive_path));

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

        let (temp_output_path, out_file) = create_unique_temp_output_file(output_path)?;
        let mut temp_guard = TempOutputGuard::new(temp_output_path.clone());
        let mut writer = BufWriter::new(out_file);

        let stub_bytes = io::copy(stub_reader, &mut writer)?;

        let mut hasher = Sha256::new();
        writer.write_all(manifest_raw)?;
        hasher.update(manifest_raw);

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

struct SourceFileEntry {
    disk_path: PathBuf,
    archive_path: String,
    clean_rel_path: PathBuf,
    file_size: u64,
}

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

static PACK_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

const MAX_PACK_TEMP_ATTEMPTS: u64 = 10_000;

struct TempOutputGuard {
    path: PathBuf,
    committed: bool,
}

impl TempOutputGuard {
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

impl Drop for TempOutputGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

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
