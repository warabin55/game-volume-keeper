use std::sync::OnceLock;

use windows_sys::Win32::UI::WindowsAndMessaging::{HICON, IDI_APPLICATION, LoadIconW};

const ICO: &[u8] = include_bytes!("../../assets/icon.ico");

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateIconFromResourceEx(
        data: *const u8,
        length: u32,
        icon: i32,
        version: u32,
        width: i32,
        height: i32,
        flags: u32,
    ) -> HICON;
}

fn frame(data: &[u8], target: usize) -> Option<&[u8]> {
    if data.get(..4)? != [0, 0, 1, 0] {
        return None;
    }
    let count = u16::from_le_bytes(data.get(4..6)?.try_into().ok()?) as usize;
    let mut best = None;
    for index in 0..count {
        let base = 6 + 16 * index;
        let item = data.get(base..base + 16)?;
        let width = if item[0] == 0 { 256 } else { item[0] as usize };
        let height = if item[1] == 0 { 256 } else { item[1] as usize };
        if width != height {
            continue;
        }
        let len = u32::from_le_bytes(item[8..12].try_into().ok()?) as usize;
        let start = u32::from_le_bytes(item[12..16].try_into().ok()?) as usize;
        let Some(bytes) = start.checked_add(len).and_then(|end| data.get(start..end)) else {
            continue;
        };
        let rank = (width.abs_diff(target), width < target);
        if !bytes.is_empty() && best.as_ref().is_none_or(|(old, _)| rank < *old) {
            best = Some((rank, bytes));
        }
    }
    best.map(|(_, bytes)| bytes)
}

pub fn app_icon(size: i32) -> HICON {
    static SMALL: OnceLock<usize> = OnceLock::new();
    static LARGE: OnceLock<usize> = OnceLock::new();
    let (cache, size) = if size <= 16 {
        (&SMALL, 16)
    } else {
        (&LARGE, 32)
    };
    *cache.get_or_init(|| {
        let icon = frame(ICO, size as usize).map_or(std::ptr::null_mut(), |bytes| unsafe {
            let mut aligned = vec![0_u32; bytes.len().div_ceil(4)];
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), aligned.as_mut_ptr().cast(), bytes.len());
            CreateIconFromResourceEx(
                aligned.as_ptr().cast(),
                bytes.len() as u32,
                1,
                0x0003_0000,
                size,
                size,
                0,
            )
        });
        let icon = if icon.is_null() {
            unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) }
        } else {
            icon
        };
        icon as usize
    }) as HICON
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_frames_present() {
        assert!(frame(ICO, 16).is_some());
        assert!(frame(ICO, 32).is_some());
        assert!(frame(&[0, 0, 1, 0, 7, 0], 16).is_none());
    }
}
