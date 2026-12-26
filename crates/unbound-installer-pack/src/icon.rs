use std::fs;
use std::path::Path;

use unbound_installer_core::{InstallerError, Result};

pub const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

const ICO_HEADER_SIZE: usize = 6;

const ICO_DIR_ENTRY_SIZE: usize = 16;

const GRP_ICON_DIR_ENTRY_SIZE: usize = 14;

const MIN_PNG_IHDR_LEN: usize = 24;

const MAX_ICON_FILE_BYTES: u64 = 16 * 1024 * 1024;

const MAX_ICO_TOTAL_FRAME_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedIcon {
    pub ico_bytes: Vec<u8>,
    pub png_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcoFrame {
    pub width: u8,
    pub height: u8,
    pub color_count: u8,
    pub reserved: u8,
    pub planes: u16,
    pub bit_count: u16,
    pub data: Vec<u8>,
}

#[must_use]
pub fn is_pe_executable(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == b'M' && bytes[1] == b'Z'
}

pub fn load_icon_from_path(path: &Path) -> Result<PreparedIcon> {
    use std::io::Read;

    let file = fs::File::open(path)?;
    let meta = file.metadata()?;
    if meta.len() > MAX_ICON_FILE_BYTES {
        return Err(InstallerError::InvalidArguments(format!(
            "icon file '{}' exceeds maximum allowed size of {MAX_ICON_FILE_BYTES} bytes",
            path.display()
        )));
    }
    let mut raw = Vec::new();
    file.take(MAX_ICON_FILE_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_ICON_FILE_BYTES {
        return Err(InstallerError::InvalidArguments(format!(
            "icon file '{}' exceeds maximum allowed size of {MAX_ICON_FILE_BYTES} bytes",
            path.display()
        )));
    }
    prepare_icon_bytes(&raw)
}

pub fn prepare_icon_bytes(raw: &[u8]) -> Result<PreparedIcon> {
    if raw.starts_with(&PNG_MAGIC) {
        let ico_bytes = png_to_ico(raw)?;
        return Ok(PreparedIcon {
            ico_bytes,
            png_bytes: Some(raw.to_vec()),
        });
    }

    if raw.len() >= ICO_HEADER_SIZE && raw[0] == 0 && raw[1] == 0 && raw[2] == 1 && raw[3] == 0 {
        let frames = parse_ico_frames(raw)?;
        let png_bytes = frames
            .iter()
            .filter(|frame| frame.data.starts_with(&PNG_MAGIC))
            .max_by_key(|frame| {
                let w = if frame.width == 0 {
                    256u32
                } else {
                    u32::from(frame.width)
                };
                (w, frame.data.len())
            })
            .map(|frame| frame.data.clone());
        return Ok(PreparedIcon {
            ico_bytes: raw.to_vec(),
            png_bytes,
        });
    }

    Err(InstallerError::InvalidArguments(
        "unsupported icon format: expected a valid PNG or ICO file".to_owned(),
    ))
}

pub fn png_to_ico(png_bytes: &[u8]) -> Result<Vec<u8>> {
    if png_bytes.len() < MIN_PNG_IHDR_LEN || !png_bytes.starts_with(&PNG_MAGIC) {
        return Err(InstallerError::InvalidArguments(
            "invalid PNG icon: missing PNG signature or truncated header".to_owned(),
        ));
    }
    if &png_bytes[12..16] != b"IHDR" {
        return Err(InstallerError::InvalidArguments(
            "invalid PNG icon: first chunk must be IHDR".to_owned(),
        ));
    }

    let width = u32::from_be_bytes([png_bytes[16], png_bytes[17], png_bytes[18], png_bytes[19]]);
    let height = u32::from_be_bytes([png_bytes[20], png_bytes[21], png_bytes[22], png_bytes[23]]);
    if width == 0 || height == 0 {
        return Err(InstallerError::InvalidArguments(
            "invalid PNG icon: width and height must be positive".to_owned(),
        ));
    }

    let png_len = u32::try_from(png_bytes.len()).map_err(|_| {
        InstallerError::InvalidArguments(
            "PNG icon exceeds maximum ICO entry size (4 GiB)".to_owned(),
        )
    })?;

    let ico_width = if width >= 256 { 0u8 } else { width as u8 };
    let ico_height = if height >= 256 { 0u8 } else { height as u8 };
    let data_offset = (ICO_HEADER_SIZE + ICO_DIR_ENTRY_SIZE) as u32;

    let mut out = Vec::with_capacity(ICO_HEADER_SIZE + ICO_DIR_ENTRY_SIZE + png_bytes.len());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(ico_width);
    out.push(ico_height);
    out.push(0u8);
    out.push(0u8);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&png_len.to_le_bytes());
    out.extend_from_slice(&data_offset.to_le_bytes());
    out.extend_from_slice(png_bytes);
    Ok(out)
}

pub fn parse_ico_frames(ico_bytes: &[u8]) -> Result<Vec<IcoFrame>> {
    if ico_bytes.len() < ICO_HEADER_SIZE {
        return Err(InstallerError::InvalidArguments(
            "invalid ICO data: truncated ICONDIR header".to_owned(),
        ));
    }
    let reserved = u16::from_le_bytes([ico_bytes[0], ico_bytes[1]]);
    let icon_type = u16::from_le_bytes([ico_bytes[2], ico_bytes[3]]);
    let count = u16::from_le_bytes([ico_bytes[4], ico_bytes[5]]);
    if reserved != 0 || icon_type != 1 || count == 0 {
        return Err(InstallerError::InvalidArguments(format!(
            "invalid ICO header: reserved={reserved}, type={icon_type}, count={count}"
        )));
    }

    let table_bytes = usize::from(count)
        .checked_mul(ICO_DIR_ENTRY_SIZE)
        .ok_or_else(|| {
            InstallerError::InvalidArguments("ICO directory table size overflow".to_owned())
        })?;
    let dir_end = ICO_HEADER_SIZE.checked_add(table_bytes).ok_or_else(|| {
        InstallerError::InvalidArguments("ICO directory table size overflow".to_owned())
    })?;
    if ico_bytes.len() < dir_end {
        return Err(InstallerError::InvalidArguments(
            "invalid ICO data: truncated ICONDIRENTRY table".to_owned(),
        ));
    }

    let max_total_bytes = ico_bytes
        .len()
        .saturating_mul(2)
        .min(MAX_ICO_TOTAL_FRAME_BYTES);
    let mut total_frame_bytes: usize = 0;
    let mut frames = Vec::with_capacity(usize::from(count));
    for idx in 0..usize::from(count) {
        let base = ICO_HEADER_SIZE + idx * ICO_DIR_ENTRY_SIZE;
        let entry = &ico_bytes[base..base + ICO_DIR_ENTRY_SIZE];
        let width = entry[0];
        let height = entry[1];
        let color_count = entry[2];
        let entry_reserved = entry[3];
        let planes = u16::from_le_bytes([entry[4], entry[5]]);
        let bit_count = u16::from_le_bytes([entry[6], entry[7]]);
        let bytes_in_res = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let image_offset =
            u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;

        let end = image_offset.checked_add(bytes_in_res).ok_or_else(|| {
            InstallerError::InvalidArguments("ICO frame offset overflow".to_owned())
        })?;
        if bytes_in_res == 0 || end > ico_bytes.len() {
            return Err(InstallerError::InvalidArguments(format!(
                "invalid ICO frame {idx}: slice {image_offset}..{end} out of bounds (len {})",
                ico_bytes.len()
            )));
        }
        total_frame_bytes = total_frame_bytes.checked_add(bytes_in_res).ok_or_else(|| {
            InstallerError::InvalidArguments("ICO total frame size overflow".to_owned())
        })?;
        if total_frame_bytes > max_total_bytes {
            return Err(InstallerError::InvalidArguments(format!(
                "ICO total frame payload ({total_frame_bytes} bytes) exceeds amplification limit ({max_total_bytes} bytes)"
            )));
        }

        frames.push(IcoFrame {
            width,
            height,
            color_count,
            reserved: entry_reserved,
            planes,
            bit_count,
            data: ico_bytes[image_offset..end].to_vec(),
        });
    }

    Ok(frames)
}

pub fn build_group_icon_resource(frames: &[IcoFrame]) -> Result<Vec<u8>> {
    if frames.is_empty() {
        return Err(InstallerError::InvalidArguments(
            "cannot build RT_GROUP_ICON resource from empty frame list".to_owned(),
        ));
    }
    let count = u16::try_from(frames.len()).map_err(|_| {
        InstallerError::InvalidArguments("too many ICO frames for RT_GROUP_ICON".to_owned())
    })?;

    let mut out = Vec::with_capacity(ICO_HEADER_SIZE + frames.len() * GRP_ICON_DIR_ENTRY_SIZE);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());

    for (idx, frame) in frames.iter().enumerate() {
        let icon_id = u16::try_from(idx + 1).map_err(|_| {
            InstallerError::InvalidArguments("ICO resource ID overflowed u16".to_owned())
        })?;
        let bytes_in_res = u32::try_from(frame.data.len()).map_err(|_| {
            InstallerError::InvalidArguments("ICO frame size overflowed u32".to_owned())
        })?;

        out.push(frame.width);
        out.push(frame.height);
        out.push(frame.color_count);
        out.push(frame.reserved);
        out.extend_from_slice(&frame.planes.to_le_bytes());
        out.extend_from_slice(&frame.bit_count.to_le_bytes());
        out.extend_from_slice(&bytes_in_res.to_le_bytes());
        out.extend_from_slice(&icon_id.to_le_bytes());
    }

    Ok(out)
}

pub fn inject_pe_icon(exe_path: &Path, ico_bytes: &[u8]) -> Result<bool> {
    let frames = parse_ico_frames(ico_bytes)?;
    let _group_dir = build_group_icon_resource(&frames)?;

    #[cfg(windows)]
    {
        inject_pe_icon_windows(exe_path, &frames, &_group_dir)
    }
    #[cfg(not(windows))]
    {
        let _ = exe_path;
        Ok(false)
    }
}

#[cfg(windows)]
fn inject_pe_icon_windows(exe_path: &Path, frames: &[IcoFrame], group_dir: &[u8]) -> Result<bool> {
    use std::ffi::c_void;
    use std::io::Read;
    use std::os::windows::ffi::OsStrExt;

    use windows::Win32::System::LibraryLoader::{
        BeginUpdateResourceW, EndUpdateResourceW, UpdateResourceW,
    };
    use windows::core::PCWSTR;

    const RT_ICON_TYPE: usize = 3;
    const RT_GROUP_ICON_TYPE: usize = 14;
    const LANG_NEUTRAL_ID: u16 = 0;

    let mut magic = [0u8; 2];
    {
        let mut f = fs::File::open(exe_path)?;
        if f.read_exact(&mut magic).is_err() || !is_pe_executable(&magic) {
            return Ok(false);
        }
    }

    let wide_path: Vec<u16> = exe_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: wide_path 为以 NUL 结尾的有效 UTF-16 路径指针，在调用期间保持存活。
    let handle =
        unsafe { BeginUpdateResourceW(PCWSTR(wide_path.as_ptr()), false) }.map_err(|err| {
            InstallerError::PayloadError(format!(
                "BeginUpdateResourceW failed for '{}': {err}",
                exe_path.display()
            ))
        })?;

    let update_res: Result<()> = (|| {
        for (idx, frame) in frames.iter().enumerate() {
            let icon_id = idx + 1;
            let data_len = u32::try_from(frame.data.len()).map_err(|_| {
                InstallerError::PayloadError("ICO frame size overflowed u32".to_owned())
            })?;
            // SAFETY: handle 为 BeginUpdateResourceW 返回的有效句柄，指针与长度与 frame.data 一致。
            unsafe {
                UpdateResourceW(
                    handle,
                    PCWSTR(std::ptr::without_provenance(RT_ICON_TYPE)),
                    PCWSTR(std::ptr::without_provenance(icon_id)),
                    LANG_NEUTRAL_ID,
                    Some(frame.data.as_ptr().cast::<c_void>()),
                    data_len,
                )
            }
            .map_err(|err| {
                InstallerError::PayloadError(format!(
                    "UpdateResourceW(RT_ICON, id={icon_id}) failed: {err}"
                ))
            })?;
        }

        let group_len = u32::try_from(group_dir.len()).map_err(|_| {
            InstallerError::PayloadError("RT_GROUP_ICON size overflowed u32".to_owned())
        })?;
        // SAFETY: handle 有效且 group_dir 在本次调用期间完整存活。
        unsafe {
            UpdateResourceW(
                handle,
                PCWSTR(std::ptr::without_provenance(RT_GROUP_ICON_TYPE)),
                PCWSTR(std::ptr::without_provenance(1)),
                LANG_NEUTRAL_ID,
                Some(group_dir.as_ptr().cast::<c_void>()),
                group_len,
            )
        }
        .map_err(|err| {
            InstallerError::PayloadError(format!(
                "UpdateResourceW(RT_GROUP_ICON, id=1) failed: {err}"
            ))
        })?;

        Ok(())
    })();

    match update_res {
        Ok(()) => {
            // SAFETY: 提交已写入的资源更新并释放更新句柄。
            unsafe { EndUpdateResourceW(handle, false) }.map_err(|err| {
                InstallerError::PayloadError(format!(
                    "EndUpdateResourceW commit failed for '{}': {err}",
                    exe_path.display()
                ))
            })?;
            Ok(true)
        }
        Err(err) => {
            // SAFETY: 写入失败时放弃本次资源变更并释放更新句柄。
            let _ = unsafe { EndUpdateResourceW(handle, true) };
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ico_frames_rejects_overlapping_amplification_bomb() {
        let payload_len = 256usize;
        let count = 32u16;
        let data_offset = (ICO_HEADER_SIZE + usize::from(count) * ICO_DIR_ENTRY_SIZE) as u32;
        let mut ico = Vec::new();
        ico.extend_from_slice(&0u16.to_le_bytes());
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&count.to_le_bytes());
        for _ in 0..count {
            ico.push(16);
            ico.push(16);
            ico.push(0);
            ico.push(0);
            ico.extend_from_slice(&1u16.to_le_bytes());
            ico.extend_from_slice(&32u16.to_le_bytes());
            ico.extend_from_slice(&(payload_len as u32).to_le_bytes());
            ico.extend_from_slice(&data_offset.to_le_bytes());
        }
        ico.resize(ico.len() + payload_len, 0xAB);

        let err = parse_ico_frames(&ico).expect_err("overlapping ICO frame bomb must be rejected");
        assert!(matches!(err, InstallerError::InvalidArguments(_)));
    }
}
