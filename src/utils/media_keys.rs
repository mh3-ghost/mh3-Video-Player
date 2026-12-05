//! The media buttons on a keyboard as system-wide hotkeys.
//!
//! Windows normally sends a media button to whichever window has focus, so a
//! player sitting in the background never hears it. `RegisterHotKey` with the
//! media virtual keys gets them regardless of focus, but registration belongs
//! to the thread that asked for it and the presses arrive as window messages.
//! A small worker thread therefore owns the hotkeys, pumps its own queue and
//! forwards each press to the UI over a channel.

use std::sync::mpsc::{channel, Receiver};

/// What a media button asked the player to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKey {
    PlayPause,
    Next,
    Previous,
    Stop,
}

const VK_MEDIA_NEXT_TRACK: u32 = 0xB0;
const VK_MEDIA_PREV_TRACK: u32 = 0xB1;
const VK_MEDIA_STOP: u32 = 0xB2;
const VK_MEDIA_PLAY_PAUSE: u32 = 0xB3;

/// Hotkey ids and the virtual key each one listens for.
const HOTKEYS: [(i32, u32); 4] = [
    (1, VK_MEDIA_PLAY_PAUSE),
    (2, VK_MEDIA_NEXT_TRACK),
    (3, VK_MEDIA_PREV_TRACK),
    (4, VK_MEDIA_STOP),
];

fn key_for(id: i32) -> Option<MediaKey> {
    match id {
        1 => Some(MediaKey::PlayPause),
        2 => Some(MediaKey::Next),
        3 => Some(MediaKey::Previous),
        4 => Some(MediaKey::Stop),
        _ => None,
    }
}

pub struct MediaKeys {
    presses: Receiver<MediaKey>,
    /// The worker thread's id, used to post enable/disable requests.
    #[cfg(windows)]
    thread: Option<u32>,
    enabled: bool,
}

impl MediaKeys {
    /// Start the worker; it idles until `set_enabled(true)`.
    pub fn new() -> Self {
        let (sender, presses) = channel();
        #[cfg(windows)]
        let thread = imp::spawn(sender);
        #[cfg(not(windows))]
        let _ = sender;
        Self {
            presses,
            #[cfg(windows)]
            thread,
            enabled: false,
        }
    }

    /// Claim or release the media buttons. Repeating the current state is a
    /// no-op, so calling it every frame is cheap.
    pub fn set_enabled(&mut self, on: bool) {
        if on == self.enabled {
            return;
        }
        self.enabled = on;
        #[cfg(windows)]
        if let Some(thread) = self.thread {
            imp::post_enable(thread, on);
        }
    }

    /// The button pressed since the last call, if any.
    pub fn pressed(&self) -> Option<MediaKey> {
        self.presses.try_recv().ok()
    }
}

impl Default for MediaKeys {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
mod imp {
    use super::{key_for, MediaKey, HOTKEYS};
    use std::sync::mpsc::{channel, Sender};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetMessageW, PostThreadMessageW, MSG, WM_HOTKEY,
    };

    /// `WM_APP + 1`: a thread message asking the worker to claim (wParam 1) or
    /// release (wParam 0) the hotkeys.
    const CONTROL: u32 = 0x8001;

    /// Start the worker and wait for its thread id, so the first toggle can be
    /// delivered without racing the spawn.
    pub fn spawn(presses: Sender<MediaKey>) -> Option<u32> {
        let (id_sender, id_receiver) = channel();
        let spawned = std::thread::Builder::new()
            .name("media-keys".into())
            .spawn(move || {
                let id = unsafe { GetCurrentThreadId() };
                let _ = id_sender.send(id);
                pump(presses);
            });
        match spawned {
            Ok(_) => id_receiver
                .recv_timeout(std::time::Duration::from_secs(2))
                .ok(),
            Err(error) => {
                crate::utils::logger::warn(&format!("media keys unavailable: {error}"));
                None
            }
        }
    }

    pub fn post_enable(thread: u32, on: bool) {
        unsafe {
            PostThreadMessageW(thread, CONTROL, usize::from(on), 0);
        }
    }

    fn pump(presses: Sender<MediaKey>) {
        let mut message: MSG = unsafe { std::mem::zeroed() };
        loop {
            let got = unsafe { GetMessageW(&mut message, 0, 0, 0) };
            if got <= 0 {
                return;
            }
            match message.message {
                WM_HOTKEY => {
                    if let Some(key) = key_for(message.wParam as i32) {
                        let _ = presses.send(key);
                    }
                }
                CONTROL => {
                    if message.wParam == 1 {
                        claim();
                    } else {
                        release();
                    }
                }
                _ => {}
            }
        }
    }

    fn claim() {
        for (id, virtual_key) in HOTKEYS {
            let registered = unsafe { RegisterHotKey(0, id, MOD_NOREPEAT, virtual_key) };
            if registered == 0 {
                crate::utils::logger::warn(&format!(
                    "media key 0x{virtual_key:02X} is held by another program"
                ));
                release();
                return;
            }
        }
    }

    fn release() {
        for (id, _) in HOTKEYS {
            unsafe {
                UnregisterHotKey(0, id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{key_for, MediaKey, HOTKEYS};

    #[test]
    fn every_hotkey_maps_to_one_action() {
        let actions: Vec<MediaKey> = HOTKEYS.iter().filter_map(|(id, _)| key_for(*id)).collect();
        assert_eq!(
            actions,
            vec![
                MediaKey::PlayPause,
                MediaKey::Next,
                MediaKey::Previous,
                MediaKey::Stop
            ]
        );
        assert_eq!(key_for(99), None);
    }
}
