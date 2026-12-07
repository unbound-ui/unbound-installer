//! `unbound-installer-pack`：`UPKG` 单文件自解压打包协议、安全解压与 `PayloadSource` 实现。

pub mod format;
pub mod packer;
pub mod reader;
pub mod security;

#[cfg(test)]
mod tests;

pub use crate::format::{
    MAX_MANIFEST_LEN, UPKG_DEFAULT_FLAGS, UPKG_FOOTER_MAGIC, UPKG_FOOTER_SIZE,
    UPKG_HASH_PREFIX_LEN, UPKG_MAGIC, UPKG_VERSION, UpkgFooter, UpkgLayout,
};
pub use crate::packer::{
    DEFAULT_COMPRESSION_LEVEL, MAX_COMPRESSION_LEVEL, MIN_COMPRESSION_LEVEL, PackSummary,
    UpkgPacker, pack_installer,
};
pub use crate::reader::{UpkgInspection, UpkgPayloadSource, UpkgReader, has_embedded_payload};
pub use crate::security::{
    DEFAULT_MAX_EXTRACT_BYTES, ExtractionQuota, ensure_entry_type_allowed, normalize_prefix,
    sanitize_archive_path, strip_component_prefix,
};
