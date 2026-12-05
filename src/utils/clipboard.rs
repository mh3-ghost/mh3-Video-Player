//! Copying the current picture to the Windows clipboard.
//!
//! The clipboard takes a DIB, not a PNG: a 40-byte `BITMAPINFOHEADER` followed
//! by bottom-up rows of BGRA pixels. The bytes are built here and handed to the
//! system with a moveable global allocation, which transfers ownership.

/// `CF_DIB`, the clipboard format for a device-independent bitmap.
#[cfg(windows)]
const CF_DIB: u32 = 8;

/// Build the `CF_DIB` payload: a 40-byte `BITMAPINFOHEADER` and BGRA rows,
/// bottom-up, which is what a positive-height DIB expects.
pub fn dib_bytes(width: u32, height: u32, rgba: &[u8]) -> anyhow::Result<Vec<u8>> {
    if width == 0 || height == 0 {
        return Err(anyhow::anyhow!("the picture is empty"));
    }
    let pixels = width as usize * height as usize;
    if rgba.len() < pixels * 4 {
        return Err(anyhow::anyhow!("the picture buffer is too small"));
    }

    let stride = width as usize * 4;
    let mut dib = Vec::with_capacity(40 + stride * height as usize);
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(width as i32).to_le_bytes());
    dib.extend_from_slice(&(height as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&(stride as u32 * height).to_le_bytes());
    dib.extend_from_slice(&[0u8; 16]);
    for row in (0..height as usize).rev() {
        let start = row * stride;
        let row_pixels = &rgba[start..start + stride];
        for index in (0..row_pixels.len()).step_by(4) {
            dib.extend_from_slice(&[
                row_pixels[index + 2],
                row_pixels[index + 1],
                row_pixels[index],
                0xFF,
            ]);
        }
    }
    Ok(dib)
}

/// Put `rgba` (tightly packed, top-down) on the clipboard as a bitmap.
#[cfg(windows)]
pub fn copy_rgba(width: u32, height: u32, rgba: &[u8]) -> anyhow::Result<()> {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };

    let dib = dib_bytes(width, height, rgba)?;
    let total = dib.len();

    unsafe {
        if OpenClipboard(0) == 0 {
            return Err(anyhow::anyhow!("the clipboard is busy"));
        }
        let result = (|| {
            if EmptyClipboard() == 0 {
                return Err(anyhow::anyhow!("cannot empty the clipboard"));
            }
            let handle = GlobalAlloc(GMEM_MOVEABLE, total);
            if handle.is_null() {
                return Err(anyhow::anyhow!("out of memory for the clipboard"));
            }
            let target = GlobalLock(handle);
            if target.is_null() {
                GlobalFree(handle);
                return Err(anyhow::anyhow!("cannot lock the clipboard buffer"));
            }
            std::ptr::copy_nonoverlapping(dib.as_ptr(), target as *mut u8, total);
            GlobalUnlock(handle);
            if SetClipboardData(CF_DIB, handle as isize) == 0 {
                GlobalFree(handle);
                return Err(anyhow::anyhow!("windows refused the clipboard data"));
            }
            Ok(())
        })();
        CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
pub fn copy_rgba(_width: u32, _height: u32, _rgba: &[u8]) -> anyhow::Result<()> {
    Err(anyhow::anyhow!("the clipboard is only wired up on Windows"))
}

#[cfg(test)]
mod tests {
    use super::dib_bytes;

    #[test]
    fn a_dib_starts_with_the_header_and_flips_the_rows() {
        let rgba = [
            1, 2, 3, 255, 4, 5, 6, 255, // top row
            7, 8, 9, 255, 10, 11, 12, 255, // bottom row
        ];
        let dib = dib_bytes(2, 2, &rgba).unwrap();
        assert_eq!(dib.len(), 40 + 16);
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(dib[14..16].try_into().unwrap()), 32);
        // The bottom row comes first, in BGRA order.
        assert_eq!(&dib[40..44], &[9, 8, 7, 255]);
        assert_eq!(&dib[48..52], &[3, 2, 1, 255]);
    }

    #[test]
    fn a_short_buffer_is_refused() {
        assert!(dib_bytes(2, 2, &[0; 4]).is_err());
        assert!(dib_bytes(0, 2, &[]).is_err());
    }
}
