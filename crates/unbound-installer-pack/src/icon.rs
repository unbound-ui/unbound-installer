//! 跨平台应用图标封装（PNG-in-ICO）与 Windows PE 可执行文件图标资源注入。
//!
//! - 支持 `.png` 与 `.ico` 两种输入格式，零额外重量级图像库依赖；
//! - `.png` 自动封装为标准单帧 PNG-in-ICO 字节流，并保留原始 PNG 字节以供 GUI 零解压加载；
//! - 在 Windows 平台上对 `MZ` 魔数开头的 PE Stub 调用 Win32 `BeginUpdateResourceW` /
//!   `UpdateResourceW` / `EndUpdateResourceW` 写入 `RT_ICON` 与 `RT_GROUP_ICON` 资源；
//! - 在非 Windows 平台上平滑跳过 PE 资源注入，仍保留内嵌 PNG 图标数据。

use std::fs;
use std::path::Path;

use unbound_installer_core::{InstallerError, Result};

/// 标准 PNG 文件头魔数（8 字节）。
pub const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// 标准 ICO 文件头长度（`ICONDIR`，6 字节）。
const ICO_HEADER_SIZE: usize = 6;

/// 标准 ICO 单个目录项长度（`ICONDIRENTRY`，16 字节）。
const ICO_DIR_ENTRY_SIZE: usize = 16;

/// Windows PE 资源内 `GRPICONDIRENTRY` 固定长度（14 字节）。
const GRP_ICON_DIR_ENTRY_SIZE: usize = 14;

/// 合法 PNG 包含 IHDR 宽高所需的最小字节数（8B 魔数 + 4B 长度 + 4B "IHDR" + 4B 宽 + 4B 高）。
const MIN_PNG_IHDR_LEN: usize = 24;

/// 图标文件读取体积上限（16 MiB），防止误传大文件或特殊文件导致 OOM。
const MAX_ICON_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// ICO 解码后所有帧累计拷贝字节上限（32 MiB），防范重叠帧放大攻击。
const MAX_ICO_TOTAL_FRAME_BYTES: usize = 32 * 1024 * 1024;

/// 预处理完成的应用图标数据，同时面向 Windows PE 资源注入与 GUI 零解压加载。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedIcon {
    /// 标准 `.ico` 字节流（用于 Windows PE `RT_ICON` / `RT_GROUP_ICON` 注入）。
    pub ico_bytes: Vec<u8>,
    /// 原始 PNG 字节（当输入为 `.png` 或 `.ico` 内含 PNG 帧时存在，供 GUI 零解压内嵌）。
    pub png_bytes: Option<Vec<u8>>,
}

/// 解析后的单帧 ICO 图像条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcoFrame {
    /// 图标宽度（0 表示 256 像素）。
    pub width: u8,
    /// 图标高度（0 表示 256 像素）。
    pub height: u8,
    /// 调色板颜色数（真彩色或 PNG 帧为 0）。
    pub color_count: u8,
    /// 保留字节（通常为 0）。
    pub reserved: u8,
    /// 色彩平面数。
    pub planes: u16,
    /// 每像素位数。
    pub bit_count: u16,
    /// 该帧的原始图像字节（PNG 或 DIB/BMP）。
    pub data: Vec<u8>,
}

/// 判断给定字节切片是否以 Windows PE 可执行文件 `MZ` 魔数开头。
#[must_use]
pub fn is_pe_executable(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == b'M' && bytes[1] == b'Z'
}

/// 从磁盘文件路径加载并预处理 `.png` 或 `.ico` 图标。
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
    // 使用 take(MAX_ICON_FILE_BYTES + 1) 防止打开后文件增长导致 TOCTOU 内存耗尽。
    file.take(MAX_ICON_FILE_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_ICON_FILE_BYTES {
        return Err(InstallerError::InvalidArguments(format!(
            "icon file '{}' exceeds maximum allowed size of {MAX_ICON_FILE_BYTES} bytes",
            path.display()
        )));
    }
    prepare_icon_bytes(&raw)
}

/// 解析原始 `.png` 或 `.ico` 字节，生成统一 [`PreparedIcon`]。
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
        // 若 `.ico` 内包含 PNG 帧，挑选像素宽度最大（0 代表 256）的一帧供 GUI 零解压使用。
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

/// 将原始 PNG 字节流封装为标准单帧 PNG-in-ICO（Vista+ 规范）字节流。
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

    // ICO 规范约定：256 像素及以上在 ICONDIRENTRY 宽高字节中写 0。
    let ico_width = if width >= 256 { 0u8 } else { width as u8 };
    let ico_height = if height >= 256 { 0u8 } else { height as u8 };
    let data_offset = (ICO_HEADER_SIZE + ICO_DIR_ENTRY_SIZE) as u32;

    let mut out = Vec::with_capacity(ICO_HEADER_SIZE + ICO_DIR_ENTRY_SIZE + png_bytes.len());
    // ICONDIR (6 bytes): idReserved=0, idType=1 (icon), idCount=1
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    // ICONDIRENTRY (16 bytes)
    out.push(ico_width);
    out.push(ico_height);
    out.push(0u8); // bColorCount
    out.push(0u8); // bReserved
    out.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
    out.extend_from_slice(&png_len.to_le_bytes()); // dwBytesInRes
    out.extend_from_slice(&data_offset.to_le_bytes()); // dwImageOffset
    // 原始 PNG 字节
    out.extend_from_slice(png_bytes);
    Ok(out)
}

/// 解析标准 `.ico` 字节流为有序帧列表并校验所有偏移边界。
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

/// 根据解析后的 ICO 帧列表构造 Windows PE `RT_GROUP_ICON` 资源字节流（`GRPICONDIR` + N * 14B）。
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
    // GRPICONDIR (6 bytes)
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());

    // GRPICONDIRENTRY (14 bytes each, nID starts at 1)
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

/// 将标准 `.ico` 图标注入目标 Windows PE 可执行文件（`MZ` 魔数开头）。
///
/// - 在 Windows 平台且目标文件为有效 PE 头时，调用 `BeginUpdateResourceW` / `UpdateResourceW`
///   （依次写入 `RT_ICON` id=1..=N 与 `RT_GROUP_ICON` id=1）/ `EndUpdateResourceW` 并返回 `Ok(true)`；
/// - 若目标文件不是 PE 文件或当前为非 Windows 平台，则平滑跳过并返回 `Ok(false)`。
pub fn inject_pe_icon(exe_path: &Path, ico_bytes: &[u8]) -> Result<bool> {
    // 无论平台均先校验 ICO 字节合法性，保证跨平台行为一致。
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

/// Windows 平台原生 PE 图标资源写入实现。
#[cfg(windows)]
fn inject_pe_icon_windows(exe_path: &Path, frames: &[IcoFrame], group_dir: &[u8]) -> Result<bool> {
    use std::ffi::c_void;
    use std::io::Read;
    use std::os::windows::ffi::OsStrExt;

    use windows::Win32::System::LibraryLoader::{
        BeginUpdateResourceW, EndUpdateResourceW, UpdateResourceW,
    };
    use windows::core::PCWSTR;

    /// Win32 预定义资源类型 `RT_ICON`（MAKEINTRESOURCEW(3)）。
    const RT_ICON_TYPE: usize = 3;
    /// Win32 预定义资源类型 `RT_GROUP_ICON`（MAKEINTRESOURCEW(14)）。
    const RT_GROUP_ICON_TYPE: usize = 14;
    /// 资源语言标识：中性语言（LANG_NEUTRAL / SUBLANG_NEUTRAL）。
    const LANG_NEUTRAL_ID: u16 = 0;

    // 仅对 MZ 魔数开头的 PE 可执行文件注入资源，避免误操作普通占位 Stub。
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
