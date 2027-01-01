//! Windows system media controls and opt-in file-handler registration.
//!
//! A session belongs to the UI thread that created its window. Windows event
//! handlers only queue commands; the player applies them from its event loop.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaCommand {
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    Seek(Duration),
}

#[cfg(windows)]
pub use imp::{open_default_apps, MediaSession};

#[cfg(windows)]
mod imp {
    use super::MediaCommand;
    use anyhow::{anyhow, Context, Result};
    use std::marker::PhantomData;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{sync_channel, Receiver};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use windows::core::{factory, HRESULT, HSTRING};
    use windows::Foundation::{EventRegistrationToken, TimeSpan, TypedEventHandler};
    use windows::Media::{
        MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
        SystemMediaTransportControls, SystemMediaTransportControlsButton,
        SystemMediaTransportControlsButtonPressedEventArgs,
        SystemMediaTransportControlsDisplayUpdater, SystemMediaTransportControlsTimelineProperties,
    };
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::WinRT::{
        ISystemMediaTransportControlsInterop, RoInitialize, RoUninitialize, RO_INIT_SINGLETHREADED,
    };
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    const APP_NAME: &str = "MH3 Video Player";
    const PROG_ID: &str = "MH3VideoPlayer.Video";
    const CAPABILITIES: &str = r"Software\MH3 Video Player\Capabilities";
    const VIDEO_EXTENSIONS: &[&str] = &[
        ".mp4", ".mkv", ".avi", ".mov", ".webm", ".m4v", ".wmv", ".flv", ".ts", ".m2ts", ".mts",
        ".mpg", ".mpeg", ".vob", ".3gp", ".ogv",
    ];

    /// Balances successful RoInitialize calls, including S_FALSE, on this thread.
    struct Apartment {
        uninitialize: bool,
        _ui_thread: PhantomData<Rc<()>>,
    }

    impl Apartment {
        fn initialize() -> Result<Self> {
            let uninitialize = match unsafe { RoInitialize(RO_INIT_SINGLETHREADED) } {
                Ok(()) => true,
                // Another component may already have selected MTA for this thread.
                Err(error) if error.code() == HRESULT(0x80010106u32 as i32) => false,
                Err(error) => return Err(error).context("Initialize Windows Runtime"),
            };
            Ok(Self {
                uninitialize,
                _ui_thread: PhantomData,
            })
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.uninitialize {
                unsafe { RoUninitialize() };
            }
        }
    }

    pub struct MediaSession {
        controls: SystemMediaTransportControls,
        display: SystemMediaTransportControlsDisplayUpdater,
        timeline: SystemMediaTransportControlsTimelineProperties,
        button_token: Option<EventRegistrationToken>,
        position_token: Option<EventRegistrationToken>,
        commands: Receiver<MediaCommand>,
        enabled: Arc<AtomicBool>,
        title: String,
        duration: Duration,
        playing: Option<bool>,
        last_update: Option<Instant>,
        warned_update_failure: bool,
        // Fields are dropped in declaration order: release WinRT objects first.
        _apartment: Apartment,
    }

    impl MediaSession {
        /// Create a disabled session; enable it after applying the user preference.
        pub fn new(window: &winit::window::Window) -> Result<Self> {
            let handle = window
                .window_handle()
                .context("Read player window handle")?;
            let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                return Err(anyhow!("System media controls require a Win32 window"));
            };
            let apartment = Apartment::initialize()?;
            let interop: ISystemMediaTransportControlsInterop =
                factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
            let controls: SystemMediaTransportControls =
                unsafe { interop.GetForWindow(HWND(handle.hwnd.get())) }
                    .context("Create Windows system media controls")?;
            controls.SetIsEnabled(false)?;
            controls.SetIsPlayEnabled(true)?;
            controls.SetIsPauseEnabled(true)?;
            controls.SetIsStopEnabled(true)?;
            controls.SetIsNextEnabled(true)?;
            controls.SetIsPreviousEnabled(true)?;
            controls.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
            let display = controls.DisplayUpdater()?;
            display.SetType(MediaPlaybackType::Video)?;
            let timeline = SystemMediaTransportControlsTimelineProperties::new()?;
            let (sender, commands) = sync_channel(64);
            let enabled = Arc::new(AtomicBool::new(false));
            let mut session = Self {
                controls,
                display,
                timeline,
                button_token: None,
                position_token: None,
                commands,
                enabled,
                title: String::new(),
                duration: Duration::ZERO,
                playing: None,
                last_update: None,
                warned_update_failure: false,
                _apartment: apartment,
            };

            let button_sender = sender.clone();
            let button_enabled = Arc::clone(&session.enabled);
            session.button_token =
                Some(session.controls.ButtonPressed(&TypedEventHandler::<
                    SystemMediaTransportControls,
                    SystemMediaTransportControlsButtonPressedEventArgs,
                >::new(move |_, args| {
                    if button_enabled.load(Ordering::Acquire) {
                        if let Some(args) = args {
                            let command = match args.Button()? {
                                SystemMediaTransportControlsButton::Play => {
                                    Some(MediaCommand::Play)
                                }
                                SystemMediaTransportControlsButton::Pause => {
                                    Some(MediaCommand::Pause)
                                }
                                SystemMediaTransportControlsButton::Stop => {
                                    Some(MediaCommand::Stop)
                                }
                                SystemMediaTransportControlsButton::Next => {
                                    Some(MediaCommand::Next)
                                }
                                SystemMediaTransportControlsButton::Previous => {
                                    Some(MediaCommand::Previous)
                                }
                                _ => None,
                            };
                            if let Some(command) = command {
                                let _ = button_sender.try_send(command);
                            }
                        }
                    }
                    Ok(())
                }))?);
            let position_enabled = Arc::clone(&session.enabled);
            session.position_token = Some(session.controls.PlaybackPositionChangeRequested(
                &TypedEventHandler::<
                    SystemMediaTransportControls,
                    PlaybackPositionChangeRequestedEventArgs,
                >::new(move |_, args| {
                    if position_enabled.load(Ordering::Acquire) {
                        if let Some(args) = args {
                            let ticks = args.RequestedPlaybackPosition()?.Duration.max(0) as u64;
                            let position = Duration::new(
                                ticks / 10_000_000,
                                ((ticks % 10_000_000) * 100) as u32,
                            );
                            let _ = sender.try_send(MediaCommand::Seek(position));
                        }
                    }
                    Ok(())
                }),
            )?);
            Ok(session)
        }

        /// Enable media controls, or release them when the preference is disabled.
        pub fn set_enabled(&mut self, enabled: bool) {
            if enabled == self.is_enabled() {
                return;
            }
            // Ignore in-flight callbacks as soon as the user disables integration.
            if !enabled {
                self.enabled.store(false, Ordering::Release);
                let _ = self.controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
                self.commands.try_iter().for_each(drop);
            }
            match self.controls.SetIsEnabled(enabled) {
                Ok(()) => {
                    self.enabled.store(enabled, Ordering::Release);
                    self.playing = None;
                    self.last_update = None;
                }
                Err(error) => crate::utils::logger::warn(&format!(
                    "Windows media controls could not change availability: {error}"
                )),
            }
        }

        pub fn is_enabled(&self) -> bool {
            self.enabled.load(Ordering::Acquire)
        }

        pub fn poll(&mut self) -> Vec<MediaCommand> {
            let commands: Vec<_> = self.commands.try_iter().collect();
            if self.is_enabled() {
                commands
            } else {
                Vec::new()
            }
        }

        /// Publish metadata changes and keep the seek bar current at most twice a second.
        pub fn update(
            &mut self,
            title: &str,
            position: Duration,
            duration: Duration,
            playing: bool,
        ) {
            if !self.is_enabled() {
                return;
            }
            let metadata_changed = self.title != title || self.duration != duration;
            let status_changed =
                self.playing != Some(playing) || self.title.is_empty() != title.is_empty();
            if !metadata_changed
                && !status_changed
                && self
                    .last_update
                    .is_some_and(|last| last.elapsed() < Duration::from_millis(500))
            {
                return;
            }
            self.last_update = Some(Instant::now());
            let result = self.publish(
                title,
                position,
                duration,
                playing,
                metadata_changed,
                status_changed,
            );
            match result {
                Ok(()) => {
                    self.title.clear();
                    self.title.push_str(title);
                    self.duration = duration;
                    self.playing = Some(playing);
                    self.warned_update_failure = false;
                }
                Err(error) if !self.warned_update_failure => {
                    crate::utils::logger::warn(&format!(
                        "Windows media controls update failed: {error}"
                    ));
                    self.warned_update_failure = true;
                }
                Err(_) => {}
            }
        }

        fn publish(
            &self,
            title: &str,
            position: Duration,
            duration: Duration,
            playing: bool,
            metadata_changed: bool,
            status_changed: bool,
        ) -> windows::core::Result<()> {
            if metadata_changed {
                self.display
                    .VideoProperties()?
                    .SetTitle(&HSTRING::from(title))?;
                self.display.Update()?;
            }
            if status_changed {
                self.controls.SetPlaybackStatus(if title.is_empty() {
                    MediaPlaybackStatus::Closed
                } else if playing {
                    MediaPlaybackStatus::Playing
                } else {
                    MediaPlaybackStatus::Paused
                })?;
            }
            let zero = TimeSpan { Duration: 0 };
            let end = time_span(duration);
            self.timeline.SetStartTime(zero)?;
            self.timeline.SetMinSeekTime(zero)?;
            self.timeline.SetEndTime(end)?;
            self.timeline.SetMaxSeekTime(end)?;
            self.timeline
                .SetPosition(time_span(position.min(duration)))?;
            self.controls.UpdateTimelineProperties(&self.timeline)
        }
    }

    impl Drop for MediaSession {
        fn drop(&mut self) {
            self.enabled.store(false, Ordering::Release);
            if let Some(token) = self.button_token.take() {
                let _ = self.controls.RemoveButtonPressed(token);
            }
            if let Some(token) = self.position_token.take() {
                let _ = self.controls.RemovePlaybackPositionChangeRequested(token);
            }
            let _ = self.controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
            let _ = self.controls.SetIsEnabled(false);
        }
    }

    fn time_span(duration: Duration) -> TimeSpan {
        TimeSpan {
            Duration: (duration.as_nanos() / 100).min(i64::MAX as u128) as i64,
        }
    }

    struct RegistryValue {
        key: String,
        name: String,
        data: Vec<u16>,
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// Build all writes before touching the registry. Never writes UserChoice or
    /// a file extension default: Windows asks the user to choose the association.
    fn registration_plan(executable: &Path) -> Result<Vec<RegistryValue>> {
        let executable: Vec<u16> = executable.as_os_str().encode_wide().collect();
        if executable.is_empty() || executable.iter().any(|c| *c == 0 || *c == b'"' as u16) {
            return Err(anyhow!("The player executable path cannot be registered"));
        }
        let mut quoted = vec![b'"' as u16];
        quoted.extend_from_slice(&executable);
        quoted.push(b'"' as u16);
        let mut command = quoted.clone();
        command.extend(wide(r#" "%1""#));
        let mut icon = quoted;
        icon.extend(wide(",0"));
        let classes = format!(r"Software\Classes\{PROG_ID}");
        let mut plan = Vec::new();
        let mut add = |key: &str, name: &str, data: Vec<u16>| {
            plan.push(RegistryValue {
                key: key.into(),
                name: name.into(),
                data,
            });
        };
        add(CAPABILITIES, "ApplicationName", wide(APP_NAME));
        add(
            CAPABILITIES,
            "ApplicationDescription",
            wide("Play video files with MH3 Video Player"),
        );
        add(CAPABILITIES, "ApplicationIcon", icon.clone());
        add(
            r"Software\RegisteredApplications",
            APP_NAME,
            wide(CAPABILITIES),
        );
        add(&classes, "", wide("MH3 Video Player video"));
        add(&classes, "FriendlyTypeName", wide("MH3 Video Player video"));
        add(&format!(r"{classes}\DefaultIcon"), "", icon);
        add(&format!(r"{classes}\shell\open\command"), "", command);
        for extension in VIDEO_EXTENSIONS {
            add(
                &format!(r"{CAPABILITIES}\FileAssociations"),
                extension,
                wide(PROG_ID),
            );
            add(
                &format!(r"Software\Classes\{extension}\OpenWithProgids"),
                PROG_ID,
                wide(""),
            );
        }
        Ok(plan)
    }

    struct RegistryKey(HKEY);

    impl Drop for RegistryKey {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn write_registration(plan: &[RegistryValue]) -> Result<()> {
        for value in plan {
            let key_path = wide(&value.key);
            let name = wide(&value.name);
            let mut key = 0;
            let result = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    key_path.as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_WRITE,
                    std::ptr::null(),
                    &mut key,
                    std::ptr::null_mut(),
                )
            };
            if result != 0 {
                return Err(std::io::Error::from_raw_os_error(result as i32))
                    .with_context(|| format!("Register player file handler: {}", value.key));
            }
            let key = RegistryKey(key);
            let result = unsafe {
                RegSetValueExW(
                    key.0,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    value.data.as_ptr().cast(),
                    (value.data.len() * std::mem::size_of::<u16>()) as u32,
                )
            };
            if result != 0 {
                return Err(std::io::Error::from_raw_os_error(result as i32)).with_context(|| {
                    format!("Register player file handler value: {}", value.name)
                });
            }
        }
        Ok(())
    }

    /// Register this executable for this user and let Windows confirm defaults.
    /// Called only from the explicit Default apps action; requires no elevation.
    pub fn open_default_apps() -> Result<()> {
        let executable = std::env::current_exe().context("Locate the player executable")?;
        write_registration(&registration_plan(&executable)?)?;
        let operation = wide("open");
        let uri = wide("ms-settings:defaultapps?registeredAppUser=MH3%20Video%20Player");
        let result = unsafe {
            ShellExecuteW(
                0,
                operation.as_ptr(),
                uri.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if result <= 32 {
            return Err(anyhow!(
                "Windows could not open Default apps (shell error {result})"
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::{
            registration_plan, time_span, APP_NAME, CAPABILITIES, PROG_ID, VIDEO_EXTENSIONS,
        };
        use std::path::Path;
        use std::time::Duration;

        fn decoded(data: &[u16]) -> String {
            String::from_utf16(&data[..data.len() - 1]).unwrap()
        }

        #[test]
        fn registration_quotes_executable_and_file_argument() {
            let plan =
                registration_plan(Path::new(r"C:\Users\A User\پخش کننده\player.exe")).unwrap();
            let command = plan
                .iter()
                .find(|entry| {
                    entry.key == r"Software\Classes\MH3VideoPlayer.Video\shell\open\command"
                })
                .unwrap();
            assert_eq!(
                decoded(&command.data),
                r#""C:\Users\A User\پخش کننده\player.exe" "%1""#
            );
            let registered = plan
                .iter()
                .find(|entry| entry.key == r"Software\RegisteredApplications")
                .unwrap();
            assert_eq!(registered.name, APP_NAME);
            assert_eq!(
                decoded(&registered.data),
                r"Software\MH3 Video Player\Capabilities"
            );
        }

        #[test]
        fn registration_only_advertises_handlers_without_choosing_defaults() {
            let plan = registration_plan(Path::new(r"C:\Player\player.exe")).unwrap();
            assert!(plan.iter().all(|entry| !entry.key.contains("UserChoice")));
            for extension in VIDEO_EXTENSIONS {
                let open_with = format!(r"Software\Classes\{extension}\OpenWithProgids");
                assert!(plan
                    .iter()
                    .any(|entry| entry.key == open_with && entry.name == PROG_ID));
                assert!(!plan
                    .iter()
                    .any(|entry| entry.key == format!(r"Software\Classes\{extension}")));
                assert!(plan.iter().any(|entry| entry.key
                    == format!(r"{CAPABILITIES}\FileAssociations")
                    && entry.name == *extension
                    && decoded(&entry.data) == PROG_ID));
            }
        }

        #[test]
        fn registration_rejects_invalid_executable_and_terminates_values() {
            assert!(registration_plan(Path::new("")).is_err());
            assert!(registration_plan(Path::new("C:\\Player\\bad\"name.exe")).is_err());
            let plan = registration_plan(Path::new(r"C:\Player\player.exe")).unwrap();
            assert!(plan.iter().all(|entry| entry.data.last() == Some(&0)));
            assert!(plan
                .iter()
                .all(|entry| !entry.data[..entry.data.len() - 1].contains(&0)));
            let icon = plan
                .iter()
                .find(|entry| entry.key == r"Software\Classes\MH3VideoPlayer.Video\DefaultIcon")
                .unwrap();
            assert_eq!(decoded(&icon.data), r#""C:\Player\player.exe",0"#);
        }

        #[test]
        fn timeline_conversion_preserves_ticks_and_saturates() {
            assert_eq!(time_span(Duration::from_millis(1250)).Duration, 12_500_000);
            assert_eq!(time_span(Duration::MAX).Duration, i64::MAX);
        }
    }
}

#[cfg(not(windows))]
pub struct MediaSession;

#[cfg(not(windows))]
impl MediaSession {
    pub fn new(_window: &winit::window::Window) -> anyhow::Result<Self> {
        anyhow::bail!("System media controls are available on Windows")
    }

    pub fn set_enabled(&mut self, _enabled: bool) {}

    pub fn is_enabled(&self) -> bool {
        false
    }

    pub fn poll(&mut self) -> Vec<MediaCommand> {
        Vec::new()
    }

    pub fn update(
        &mut self,
        _title: &str,
        _position: Duration,
        _duration: Duration,
        _playing: bool,
    ) {
    }
}

#[cfg(not(windows))]
pub fn open_default_apps() -> anyhow::Result<()> {
    anyhow::bail!("Default app settings are available on Windows")
}
