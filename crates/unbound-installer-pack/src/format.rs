use unbound_installer_core::{InstallerError, Result};

pub const UPKG_FOOTER_SIZE: usize = 72;

pub const UPKG_MAGIC: [u8; 8] = *b"UPKG\r\n\x1a\n";

pub const UPKG_FOOTER_MAGIC: [u8; 8] = *b"UPKGEND!";

pub const UPKG_VERSION: u16 = 1;

pub const UPKG_DEFAULT_FLAGS: u16 = 0;

pub const MAX_MANIFEST_LEN: u64 = 4 * 1024 * 1024;

pub const UPKG_HASH_PREFIX_LEN: usize = 28;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpkgFooter {
    pub version: u16,
    pub flags: u16,
    pub manifest_len: u64,
    pub payload_len: u64,
    pub sha256: [u8; 32],
    pub reserved: [u8; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpkgLayout {
    pub stub_len: u64,
    pub manifest_offset: u64,
    pub manifest_len: u64,
    pub payload_offset: u64,
    pub payload_len: u64,
    pub footer_offset: u64,
    pub total_len: u64,
}

impl UpkgFooter {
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

    #[must_use]
    pub fn to_bytes(&self) -> [u8; UPKG_FOOTER_SIZE] {
        let mut buf = [0u8; UPKG_FOOTER_SIZE];
        buf[0..UPKG_HASH_PREFIX_LEN].copy_from_slice(&self.header_prefix_bytes());
        buf[28..60].copy_from_slice(&self.sha256);
        buf[60..64].copy_from_slice(&self.reserved);
        buf[64..72].copy_from_slice(&UPKG_FOOTER_MAGIC);
        buf
    }

    #[must_use]
    pub fn has_magic(bytes: &[u8; UPKG_FOOTER_SIZE]) -> bool {
        bytes[0..8] == UPKG_MAGIC && bytes[64..72] == UPKG_FOOTER_MAGIC
    }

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

    #[must_use]
    pub fn sha256_hex(&self) -> String {
        hex::encode(self.sha256)
    }
}
