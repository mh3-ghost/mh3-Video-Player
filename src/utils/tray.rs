//! System tray icon with a small menu (show window, play/pause, exit),
//! built directly on Shell_NotifyIconW so no new dependency is needed.

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DispatchMessageW, GetCursorPos, GetMessageW, PostMessageW,
        RegisterClassW, SetForegroundWindow, TrackPopupMenu, TranslateMessage, LR_DEFAULTCOLOR,
        MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, WM_APP, WM_COMMAND, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
        WS_OVERLAPPED,
    };

    const WM_APP_TRAY: u32 = WM_APP + 1;
    const TRAY_ID: u32 = 1;
    const CMD_SHOW: usize = 1;
    const CMD_TOGGLE: usize = 2;
    const CMD_EXIT: usize = 3;

    static TRAY_WINDOW: AtomicIsize = AtomicIsize::new(0);
    static COMMAND: AtomicUsize = AtomicUsize::new(0);

    thread_local! {
        static WAKER: RefCell<Option<winit::event_loop::EventLoopProxy<()>>> =
            const { RefCell::new(None) };
    }

    pub struct TrayIcon;

    pub fn install(waker: winit::event_loop::EventLoopProxy<()>) -> Option<TrayIcon> {
        if TRAY_WINDOW.load(Ordering::SeqCst) != 0 {
            return None;
        }
        std::thread::Builder::new()
            .name("tray".into())
            .spawn(move || unsafe { tray_thread(waker) })
            .ok()?;
        for _ in 0..200 {
            if TRAY_WINDOW.load(Ordering::SeqCst) != 0 {
                return Some(TrayIcon);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }

    pub fn poll() -> Option<super::TrayCommand> {
        match COMMAND.swap(0, Ordering::SeqCst) {
            CMD_SHOW => Some(super::TrayCommand::Show),
            CMD_TOGGLE => Some(super::TrayCommand::TogglePlay),
            CMD_EXIT => Some(super::TrayCommand::Exit),
            _ => None,
        }
    }

    impl Drop for TrayIcon {
        fn drop(&mut self) {
            let hwnd = TRAY_WINDOW.swap(0, Ordering::SeqCst);
            if hwnd != 0 {
                let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = TRAY_ID;
                unsafe {
                    Shell_NotifyIconW(NIM_DELETE, &nid);
                }
            }
        }
    }

    /// Store a menu choice and wake the player's event loop so it acts on it
    /// within a frame instead of at the next heartbeat.
    fn note(command: usize) {
        COMMAND.store(command, Ordering::SeqCst);
        WAKER.with(|waker| {
            if let Some(waker) = waker.borrow().as_ref() {
                let _ = waker.send_event(());
            }
        });
    }

    unsafe fn tray_thread(waker: winit::event_loop::EventLoopProxy<()>) {
        WAKER.with(|slot| *slot.borrow_mut() = Some(waker));
        let class = wide("MH3VideoPlayerTray");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&wc) == 0 {
            return;
        }
        let title = wide("mh3 Video Player tray");
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            std::ptr::null(),
        );
        if hwnd == 0 {
            return;
        }
        let hicon =
            icon_from_ico(include_bytes!("../../assets/mh3-video-player-icon.ico")).unwrap_or(0);
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = hicon;
        for (i, unit) in "mh3 Video Player".encode_utf16().take(127).enumerate() {
            nid.szTip[i] = unit;
        }
        if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
            if hicon != 0 {
                DestroyIcon(hicon);
            }
            return;
        }
        TRAY_WINDOW.store(hwnd, Ordering::SeqCst);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    fn icon_from_ico(data: &'static [u8]) -> Option<isize> {
        if data.len() < 6 || u16::from_le_bytes([data[2], data[3]]) != 1 {
            return None;
        }
        let count = u16::from_le_bytes([data[4], data[5]]) as usize;
        let mut best: Option<(usize, &'static [u8])> = None;
        for i in 0..count {
            let entry = data.get(6 + i * 16..6 + (i + 1) * 16)?;
            let size = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
            let offset = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
            let end = offset.checked_add(size)?;
            if end > data.len() {
                return None;
            }
            let width = if entry[0] == 0 {
                256
            } else {
                entry[0] as usize
            };
            if best.as_ref().is_none_or(|(w, _)| width > *w) {
                best = Some((width, &data[offset..end]));
            }
        }
        let (_, image) = best?;
        // fIcon = TRUE, dwVer = 0x00030000, size 0 = natural, LR_DEFAULTCOLOR.
        unsafe {
            Some(CreateIconFromResourceEx(
                image.as_ptr(),
                image.len() as u32,
                1,
                0x0003_0000,
                0,
                0,
                LR_DEFAULTCOLOR,
            ))
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        std::ffi::OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    unsafe fn show_menu(hwnd: HWND) {
        let menu = CreatePopupMenu();
        if menu == 0 {
            return;
        }
        let show = wide("Show");
        let toggle = wide("Play / Pause");
        let exit = wide("Exit");
        AppendMenuW(menu, MF_STRING, CMD_SHOW, show.as_ptr());
        AppendMenuW(menu, MF_STRING, CMD_TOGGLE, toggle.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, CMD_EXIT, exit.as_ptr());
        let mut point = POINT { x: 0, y: 0 };
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RETURNCMD,
            point.x,
            point.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        DestroyMenu(menu);
        if chosen > 0 {
            note(chosen as usize);
        }
        PostMessageW(hwnd, WM_NULL, 0, 0);
    }

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> isize {
        if msg == WM_APP_TRAY {
            let low = (lparam & 0xFFFF) as u32;
            if low == WM_LBUTTONUP {
                note(CMD_SHOW);
            } else if low == WM_RBUTTONUP {
                show_menu(hwnd);
            }
            0
        } else if msg == WM_COMMAND {
            match wparam & 0xFFFF {
                CMD_SHOW | CMD_TOGGLE | CMD_EXIT => note(wparam & 0xFFFF),
                _ => {}
            }
            0
        } else {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

#[cfg(windows)]
pub use imp::*;

#[cfg(not(windows))]
mod imp {
    pub struct TrayIcon;
    pub fn install(_waker: winit::event_loop::EventLoopProxy<()>) -> Option<TrayIcon> {
        None
    }
    pub fn poll() -> Option<TrayCommand> {
        None
    }
}

#[cfg(not(windows))]
pub use imp::*;

/// Action requested from the tray menu or icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    TogglePlay,
    Exit,
}
