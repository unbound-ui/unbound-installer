//! `UPKG` 固定 72 字节小端尾缀协议定义、编解码与布局校验。

use unbound_installer_core::{InstallerError, Result};

/// `UPKG` 尾缀固定字节长度。
pub const UPKG_FOOTER_SIZE: usize = 72;

/// `UPKG` 尾缀起始魔数（8 字节）。
pub const UPKG_MAGIC: [u8; 8] = *b"UPKG\r\n\x1a\n";

/// `UPKG` 尾缀结束魔数（8 字节）。
pub const UPKG_FOOTER_MAGIC: [u8; 8] = *b"UPKGEND!";

/// 当前支持的 `UPKG` 协议版本号。
pub const UPKG_VERSION: u16 = 1;

/// 默认标志位。
pub const UPKG_DEFAULT_FLAGS: u16 = 0;

/// 清单 UTF-8 字节长度上限（4 MiB）。
pub const MAX_MANIFEST_LEN: u64 = 4 * 1024 * 1024;

/// 参与 SHA-256 摘要计算的尾缀前缀字节数（`footer[0..28]`）。
pub const UPKG_HASH_PREFIX_LEN: usize = 28;

/// `UPKG` 72 字节尾缀元数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpkgFooter {
    /// 协议版本号（当前固定为 1）。
    pub version: u16,
    /// 协议标志位（当前固定为 0）。
    pub flags: u16,
    /// 清单 UTF-8 字节长度（上限 4 MiB）。
    pub manifest_len: u64,
    /// Zstd 压缩后的 Tar 载荷字节长度。
    pub payload_len: u64,
    /// 覆盖 `manifest_bytes || payload_bytes || footer[0..28]` 的 SHA-256 摘要。
    pub sha256: [u8; 32],
    /// 保留字节（当前固定为全 0）。
    pub reserved: [u8; 4],
}

/// 根据文件总长度与 `UpkgFooter` 计算出的各区段偏移与长度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpkgLayout {
    /// 前置 Stub 可执行文件字节长度（纯包模式为 0）。
    pub stub_len: u64,
    /// 清单区段起始偏移。
    pub manifest_offset: u64,
    /// 清单区段字节长度。
    pub manifest_len: u64,
    /// 压缩载荷区段起始偏移。
    pub payload_offset: u64,
    /// 压缩载荷区段字节长度。
    pub payload_len: u64,
    /// 72 字节尾缀起始偏移。
    pub footer_offset: u64,
    /// 整个安装文件总字节长度。
    pub total_len: u64,
}

impl UpkgFooter {
    /// 构造默认版本与标志位的 `UpkgFooter`。
    #[must_use]
    pub fn new(manifest_len: u64, payload_len: u64, sha256: [u8; 32]) -> Self {
        Self {
            version: UPKG_VERSION,
            flags: UPKG_DEFAULT_FLAGS,
            manifest_len,
            payload_len,
            sha256,
            reserved: [0; 4],
        }
    }

    /// 编码参与 SHA-256 摘要计算的前 28 字节（`magic || version || flags || manifest_len || payload_len`）。
    #[must_use]
    pub fn header_prefix_bytes(&self) -> [u8; UPKG_HASH_PREFIX_LEN] {
        let mut prefix = [0u8; UPKG_HASH_PREFIX_LEN];
        prefix[0..8].copy_from_slice(&UPKG_MAGIC);
        prefix[8..10].copy_from_slice(&self.version.to_le_bytes());
        prefix[10..12].copy_from_slice(&self.flags.to_le_bytes());
        prefix[12..20].copy_from_slice(&self.manifest_len.to_le_bytes());
        prefix[20..28].copy_from_slice(&self.payload_len.to_le_bytes());
        prefix
    }

    /// 将尾缀编码为固定 72 字节小端序数组。
    #[must_use]
    pub fn to_bytes(&self) -> [u8; UPKG_FOOTER_SIZE] {
        let mut buf = [0u8; UPKG_FOOTER_SIZE];
        buf[0..UPKG_HASH_PREFIX_LEN].copy_from_slice(&self.header_prefix_bytes());
        buf[28..60].copy_from_slice(&self.sha256);
        buf[60..64].copy_from_slice(&self.reserved);
        buf[64..72].copy_from_slice(&UPKG_FOOTER_MAGIC);
        buf
    }

    /// 快速检查 72 字节缓冲区是否包含合法的起止魔数。
    #[must_use]
    pub fn has_magic(bytes: &[u8; UPKG_FOOTER_SIZE]) -> bool {
        bytes[0..8] == UPKG_MAGIC && bytes[64..72] == UPKG_FOOTER_MAGIC
    }

    /// 从固定 72 字节小端序数组解码并校验 `UpkgFooter`。
    pub fn from_bytes(bytes: &[u8; UPKG_FOOTER_SIZE]) -> Result<Self> {
        if bytes[0..8] != UPKG_MAGIC {
            return Err(InstallerError::PayloadError(
                "invalid UPKG footer start magic".to_owned(),
            ));
        }
        if bytes[64..72] != UPKG_FOOTER_MAGIC {
            return Err(InstallerError::PayloadError(
                "invalid UPKG footer end magic".to_owned(),
            ));
        }

        let version = u16::from_le_bytes([bytes[8], bytes[9]]);
        if version != UPKG_VERSION {
            return Err(InstallerError::PayloadError(format!(
                "unsupported UPKG version {version}, expected {UPKG_VERSION}"
            )));
        }

        let flags = u16::from_le_bytes([bytes[10], bytes[11]]);
        let manifest_len = u64::from_le_bytes([
            bytes[12], bytes[13], bytes[14], bytes[15], bytes[16], bytes[17], bytes[18], bytes[19],
        ]);
        let payload_len = u64::from_le_bytes([
            bytes[20], bytes[21], bytes[22], bytes[23], bytes[24], bytes[25], bytes[26], bytes[27],
        ]);

        if manifest_len == 0 {
            return Err(InstallerError::PayloadError(
                "UPKG manifest length must be greater than zero".to_owned(),
            ));
        }
        if manifest_len > MAX_MANIFEST_LEN {
            return Err(InstallerError::PayloadError(format!(
                "UPKG manifest length {manifest_len} exceeds maximum allowed {MAX_MANIFEST_LEN} bytes"
            )));
        }

        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(&bytes[28..60]);

        let mut reserved = [0u8; 4];
        reserved.copy_from_slice(&bytes[60..64]);
        if reserved != [0; 4] {
            return Err(InstallerError::PayloadError(
                "UPKG footer reserved bytes must be zero".to_owned(),
            ));
        }

        Ok(Self {
            version,
            flags,
            manifest_len,
            payload_len,
            sha256,
            reserved,
        })
    }

    /// 结合文件总大小计算各区段偏移，并校验边界无溢出或越界。
    pub fn compute_layout(&self, total_len: u64) -> Result<UpkgLayout> {
        if self.manifest_len == 0 || self.manifest_len > MAX_MANIFEST_LEN {
            return Err(InstallerError::PayloadError(format!(
                "UPKG manifest length {} is out of valid range 1..={MAX_MANIFEST_LEN}",
                self.manifest_len
            )));
        }

        let footer_size = UPKG_FOOTER_SIZE as u64;
        let footer_offset = total_len.checked_sub(footer_size).ok_or_else(|| {
            InstallerError::PayloadError(format!(
                "file length {total_len} is smaller than UPKG footer size {footer_size}"
            ))
        })?;

        let payload_offset = footer_offset.checked_sub(self.payload_len).ok_or_else(|| {
            InstallerError::PayloadError(format!(
                "UPKG payload length {} exceeds available file length {footer_offset}",
                self.payload_len
            ))
        })?;

        let manifest_offset = payload_offset
            .checked_sub(self.manifest_len)
            .ok_or_else(|| {
                InstallerError::PayloadError(format!(
                    "UPKG manifest length {} exceeds available offset {payload_offset}",
                    self.manifest_len
                ))
            })?;

        Ok(UpkgLayout {
            stub_len: manifest_offset,
            manifest_offset,
            manifest_len: self.manifest_len,
            payload_offset,
            payload_len: self.payload_len,
            footer_offset,
            total_len,
        })
    }

    /// 返回小写十六进制格式的 SHA-256 摘要字符串。
    #[must_use]
    pub fn sha256_hex(&self) -> String {
        hex::encode(self.sha256)
    }
}
