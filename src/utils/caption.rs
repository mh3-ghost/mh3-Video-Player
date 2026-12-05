//! The title bar with the close, minimise and maximise buttons is painted by
//! Windows, not by egui, so a theme only reaches it through the window manager:
//! dark or light mode on every supported build, and the exact caption, text and
//! frame colours where the system offers them (Windows 11).

use egui::Color32;
use winit::window::Window;

/// Repaint the standard title bar to match a palette. Older Windows versions
/// keep only the dark/light choice and ignore the colour attributes, so every
/// call is best-effort.
pub fn apply(window: &Window, panel: Color32, text: Color32, border: Color32, dark: bool) {
    #[cfg(target_os = "windows")]
    unsafe {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let hwnd = win32.hwnd.get();
        let immersive: i32 = i32::from(dark);
        // 20 since Windows 10 2004, 19 on the builds before it; the attribute a
        // build does not know is refused and changes nothing.
        set(hwnd, 20, &immersive);
        set(hwnd, 19, &immersive);
        // DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR and DWMWA_TEXT_COLOR (Windows 11).
        set(hwnd, 34, &colorref(border));
        set(hwnd, 35, &colorref(panel));
        set(hwnd, 36, &colorref(text));
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (window, panel, text, border, dark);
}

#[cfg(target_os = "windows")]
#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: isize,
        attribute: u32,
        value: *const std::ffi::c_void,
        size: u32,
    ) -> i32;
}

/// DWM takes colours as a `COLORREF`: 0x00BBGGRR.
#[cfg(target_os = "windows")]
fn colorref(color: Color32) -> u32 {
    let [r, g, b, _] = color.to_array();
    (b as u32) << 16 | (g as u32) << 8 | r as u32
}

#[cfg(target_os = "windows")]
unsafe fn set<T>(hwnd: isize, attribute: u32, value: &T) {
    DwmSetWindowAttribute(
        hwnd,
        attribute,
        value as *const T as *const std::ffi::c_void,
        std::mem::size_of::<T>() as u32,
    );
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn colorref_packs_channels_in_dwm_order() {
        assert_eq!(colorref(Color32::from_rgb(0x12, 0x34, 0x56)), 0x0056_3412);
        assert_eq!(colorref(Color32::BLACK), 0);
        assert_eq!(colorref(Color32::WHITE), 0x00FF_FFFF);
    }
}
