//! Window, event loop and the egui UI.

pub mod controls;
mod library;
mod subtitle_tools;

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

use winit::event::{ElementState, Event, WindowEvent};
use winit::event_loop::ControlFlow;
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowLevel};

use crate::player::clip;
use crate::player::clip_mp4;
use crate::player::engine::Player;
use crate::player::preview::PreviewManager;
use crate::player::video::VideoTexture;
use crate::tr;
use crate::utils::caption;
use crate::utils::color;
use crate::utils::format::{
    file_name, format_bytes, format_size, format_time, is_remote_source, parse_time, source_name,
};
use crate::utils::i18n::Language;
use crate::utils::logger;
use crate::utils::media_keys::{MediaKey, MediaKeys};
use crate::utils::preferences::{language_matches, FilePreferences, Preferences, SubtitleChoice};
use crate::utils::screenshot;
use crate::utils::settings::{ChannelMode, Equalizer, Settings, VideoFit};
use crate::utils::shortcuts::{Action, Bindings, Chord, Editor};
use crate::utils::subtitle::Subtitles;
use crate::utils::theme::{self, Theme};
use controls::{ControlAction, ControlBar, ControlState, RtlMenu};

pub const NORMAL_MIN_WINDOW_SIZE: winit::dpi::LogicalSize<u32> = winit::dpi::LogicalSize {
    width: 640,
    height: 400,
};
const MINI_WINDOW_SIZE: winit::dpi::LogicalSize<u32> = winit::dpi::LogicalSize {
    width: 420,
    height: 260,
};

/// Neon swatches offered next to the free color picker in the Appearance
/// window. They are plain accents, so the same hue tints the whole chrome.
const NEON_COLORS: [(&str, [u8; 4]); 8] = [
    ("Neon cyan", [0, 255, 255, 255]),
    ("Neon magenta", [255, 0, 255, 255]),
    ("Neon lime", [57, 255, 20, 255]),
    ("Neon pink", [255, 20, 147, 255]),
    ("Neon violet", [155, 48, 255, 255]),
    ("Neon amber", [255, 191, 0, 255]),
    ("Neon emerald", [0, 255, 160, 255]),
    ("Neon ice", [0, 200, 255, 255]),
];

/// A burst capture in progress: pictures left and when the next one is due.
struct BurstCapture {
    remaining: u32,
    interval: std::time::Duration,
    next: std::time::Instant,
}

/// The clip container the A-B range is written to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClipFormat {
    Gif,
    Mp4,
}

impl ClipFormat {
    fn extension(self) -> &'static str {
        match self {
            ClipFormat::Gif => "gif",
            ClipFormat::Mp4 => "mp4",
        }
    }

    fn filter_name(self) -> &'static str {
        match self {
            ClipFormat::Gif => "GIF",
            ClipFormat::Mp4 => "MP4 video",
        }
    }
}

/// wgpu graphics state + egui renderer.
struct Gfx {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    size: (u32, u32),
    egui_renderer: egui_wgpu::Renderer,
}

impl Gfx {
    fn new(window: &Arc<Window>) -> anyhow::Result<Self> {
        // D3D12 first: it is the best-supported path on Windows and the Vulkan
        // driver can wedge after a GPU reset. Fall back to whatever else exists.
        Self::new_with_backends(window, wgpu::Backends::DX12).or_else(|error| {
            logger::warn(&format!(
                "D3D12 unavailable ({error}); trying every backend"
            ));
            Self::new_with_backends(window, wgpu::Backends::all())
        })
    }

    fn new_with_backends(window: &Arc<Window>, backends: wgpu::Backends) -> anyhow::Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            ..Default::default()
        });
        let surface = instance.create_surface(window.clone())?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
        }))
        .ok_or_else(|| anyhow::anyhow!("no suitable GPU adapter"))?;

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("video-player-device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
            },
            None,
        ))?;

        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or_else(|| anyhow::anyhow!("failed to get surface config"))?;
        // Block on the display: without vsync the redraw loop presents frames as
        // fast as the GPU can take them, which pegs the card for no visible gain.
        config.present_mode = wgpu::PresentMode::Fifo;
        surface.configure(&device, &config);

        let egui_renderer = egui_wgpu::Renderer::new(&device, config.format, None, 1);

        Ok(Self {
            surface,
            device,
            queue,
            config,
            size: (size.width, size.height),
            egui_renderer,
        })
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.size = (width, height);
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }

    fn present(
        &mut self,
        paint_jobs: &[egui::ClippedPrimitive],
        pixels_per_point: f32,
    ) -> Result<(), wgpu::SurfaceError> {
        if self.size.0 == 0 || self.size.1 == 0 {
            return Ok(());
        }
        let frame = self.surface.get_current_texture()?;
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let screen_descriptor = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.size.0, self.size.1],
            pixels_per_point,
        };
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("encoder"),
            });
        let cmd_buffers = self.egui_renderer.update_buffers(
            &self.device,
            &self.queue,
            &mut encoder,
            paint_jobs,
            &screen_descriptor,
        );

        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            self.egui_renderer
                .render(&mut rpass, paint_jobs, &screen_descriptor);
        }

        self.queue.submit(
            cmd_buffers
                .into_iter()
                .chain(std::iter::once(encoder.finish())),
        );
        frame.present();
        Ok(())
    }
}

/// Keyboard/mouse interaction state for the video surface.
#[derive(Default)]
struct Interaction {
    /// Seconds of "controls visible" time left after the last mouse move.
    controls_until: f64,
    fullscreen: bool,
    fullscreen_was_maximized: bool,
    last_cursor: Option<egui::Pos2>,
}

/// Placement to return to when the temporary mini layout is closed.
struct MiniRestore {
    size: winit::dpi::PhysicalSize<u32>,
    fullscreen: Option<Fullscreen>,
    maximized: bool,
}

/// A deferred change from the playlist panel, applied after the rows are drawn.
enum PlaylistAction {
    Play(usize),
    Remove(usize),
    MoveUp(usize),
    MoveDown(usize),
    Add,
    Save,
    Load,
    Clear,
}

type BitmapCue = (
    Duration,
    Duration,
    Arc<crate::player::decoder::SubtitleImage>,
);
type BitmapTexture = Option<(usize, egui::TextureHandle)>;

enum PrimarySubtitleSource {
    Off,
    Internal(usize),
    External(Subtitles),
}

fn shortcut_label(bindings: &Bindings, label: &str, action: Action) -> String {
    bindings.hint(action, label)
}

fn text_input_focused(ctx: &egui::Context) -> bool {
    // egui also gives buttons keyboard focus. Only text editors should reserve
    // every key: keeping button focus must not disable player shortcuts.
    ctx.memory(|memory| memory.focused())
        .is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
}

fn player_shortcut(
    ctx: &egui::Context,
    bindings: &Bindings,
    code: KeyCode,
    modifiers: egui::Modifiers,
) -> Option<Action> {
    if text_input_focused(ctx) {
        return None;
    }
    Chord::from_key(code, modifiers).and_then(|chord| bindings.event_action(&chord))
}

/// The top-level application.
pub struct App {
    window: Option<Arc<Window>>,
    gfx: Option<Gfx>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    player: Player,
    audio_devices: Vec<crate::player::audio::OutputDevice>,
    /// Latest picture (RGBA), kept so it can be saved without decoding again.
    source_frame: Option<crate::player::engine::Frame>,
    /// Scratch buffer for the current picture with colour adjustments applied;
    /// only filled when the user changed brightness/contrast/saturation/gamma.
    adjusted: Vec<u8>,
    applied_adjustments: [f32; 4],
    settings: Settings,
    preferences: Preferences,
    bindings: Bindings,
    shortcut_editor: Editor,
    show_preferences: bool,
    library: library::LibraryWindow,
    subtitle_tools: subtitle_tools::SubtitleTools,
    media_session: Option<crate::utils::windows_integration::MediaSession>,
    selected_audio_track: Option<usize>,
    keyboard_modifiers: egui::Modifiers,
    subtitles: Subtitles,
    /// Bitmap subtitle images (PGS, VobSub) waiting to be shown, by media time.
    bitmap_cues: Vec<BitmapCue>,
    /// Texture of the bitmap subtitle currently on screen, keyed by image.
    bitmap_texture: BitmapTexture,
    /// Timeline epoch represented by the cached bitmap cues.
    last_bitmap_generation: u64,
    /// Last time the second-instance queue file was polled.
    forward_poll: std::time::Instant,
    /// Whether the display is currently held awake for playback.
    awake: bool,
    /// Files opened together; next/previous and auto-advance walk this list.
    queue: Vec<PathBuf>,
    queue_index: usize,
    /// The file we already auto-advanced away from, so it happens once.
    advanced_from: Option<String>,
    /// Ordinal of the internal subtitle track being read, if any.
    sub_source: Option<usize>,
    /// Height of the bars drawn over the bottom of the picture, so subtitles
    /// can sit above them instead of behind them.
    bottom_inset: f32,
    /// Same as `bottom_inset` but measured during the *previous* frame: the
    /// bars are laid out after the video panel is drawn, so the picture and
    /// the subtitle overlay read the height one frame behind. Converges on
    /// the first repaint after any bar size change.
    last_bottom_inset: f32,
    /// Extra lift for subtitles, as a fraction of the video height.
    subtitle_offset: f32,
    /// Subtitle timing offset in milliseconds (positive = show later).
    subtitle_delay_ms: i32,
    /// Subtitle text scale relative to the default size.
    subtitle_scale: f32,
    /// A second subtitle file drawn above the primary one (e.g. translation).
    secondary_subtitles: Subtitles,
    secondary_delay_ms: i32,
    /// How the picture fits the window.
    video_fit: VideoFit,
    /// Keep window above others.
    always_on_top: bool,
    /// Audio timing offset in milliseconds (positive = audio later).
    audio_delay_ms: i32,
    /// Prefer D3D11VA hardware decoding (falls back to software automatically).
    hardware_decoding: bool,
    /// Picture adjustments.
    brightness: f32,
    contrast: f32,
    saturation: f32,
    rotation: u16,
    flip_h: bool,
    flip_v: bool,
    zoom: f32,
    /// Visible-window offset in texture units, moved by dragging the picture.
    pan: egui::Vec2,
    /// A-B loop points.
    ab_a: Option<std::time::Duration>,
    ab_b: Option<std::time::Duration>,
    /// Bookmarks for the current file.
    bookmarks: Vec<std::time::Duration>,
    /// URL input dialog.
    show_open_url: bool,
    open_url_text: String,
    texture: VideoTexture,
    control_bar: ControlBar,
    previews: PreviewManager,
    status: String,
    show_about: bool,
    show_stats: bool,
    show_shortcuts: bool,
    /// The appearance window (accent color picker) is open. It is a window
    /// rather than a menu entry because egui closes a menu as soon as the
    /// color popup takes the click.
    show_appearance: bool,
    /// Theme and accent last handed to egui; styling only reruns on change.
    style_key: Option<(Theme, egui::Color32)>,
    /// Theme last painted into the Windows title bar. It follows the skin, not
    /// the animated accent, so it is a separate key and reruns rarely.
    caption_theme: Option<Theme>,
    show_bookmarks: bool,
    show_media_info: bool,
    /// Playlist side panel.
    show_playlist: bool,
    /// A running burst capture: how many pictures are left and when the next
    /// one is due.
    burst: Option<BurstCapture>,
    /// System-wide media buttons: play/pause, next, previous, stop.
    media_keys: MediaKeys,
    /// Notification-area icon. While it is present the window's close button
    /// hides the player instead of quitting.
    tray: Option<crate::utils::tray::TrayIcon>,
    /// Where that panel ended up last frame, so the mouse wheel over it scrolls
    /// the list instead of turning the volume down.
    playlist_rect: egui::Rect,
    /// "Go to time" dialog and its typed text.
    show_jump: bool,
    jump_text: String,
    jump_focus: bool,
    show_history: bool,
    /// Windows Manage: the compact always-on-top layout and the size to
    /// restore when it is switched off.
    mini: bool,
    mini_restore: Option<MiniRestore>,
    /// Last ordinary window size; temporary mini/fullscreen sizes are not saved.
    windowed_size: winit::dpi::PhysicalSize<u32>,
    /// Wall-clock moment the sleep timer pauses playback.
    sleep_at: Option<std::time::Instant>,
    /// Pause when the current file ends instead of at a set time.
    sleep_end_of_file: bool,
    /// Advance the playlist in random order.
    shuffle: bool,
    /// Wrap around at the end of the playlist.
    repeat_all: bool,
    /// Blend interlaced lines.
    deinterlace: bool,
    /// Level out loudness.
    normalize_audio: bool,
    equalizer: Equalizer,
    night_mode: bool,
    /// Which channels reach the speakers.
    channel_mode: ChannelMode,
    exit_requested: bool,
    /// Started from the command line with nothing else queued: close the
    /// window when that playback ends, the way a command-line player does.
    close_when_finished: bool,
    interaction: Interaction,
    last_repaint: std::time::Instant,
    /// The window is fully covered or minimised, so presenting a frame spends
    /// GPU time nobody can see.
    occluded: bool,
    /// Delay egui asked for before its next frame (menu settling, animations,
    /// text cursor). The event loop uses it alongside the video cadence, so an
    /// idle player still reacts to the UI immediately.
    ui_repaint_delay: Duration,
    started: std::time::Instant,
    last_history_save: std::time::Instant,
    /// Position of the last periodic save, so a paused player stops writing.
    last_history_position: Duration,
    appearance_settings_dirty: bool,
    /// Text for the on-screen display (volume, speed, ...) and when it was set.
    osd_text: String,
    osd_until: std::time::Instant,
    /// Receiver for a GIF export running on a worker thread.
    clip_export: Option<Receiver<anyhow::Result<clip::GifInfo>>>,
    /// A subtitle file being downloaded on a worker thread.
    subtitle_fetch: Option<Receiver<anyhow::Result<PathBuf>>>,
    show_subtitle_url: bool,
    subtitle_url_text: String,
    /// Pending OpenSubtitles search on a worker thread.
    show_opensubtitles: bool,
    opensubtitles_language: String,
    /// The latest release tag being fetched from GitHub.
    update_check: Option<Receiver<anyhow::Result<String>>>,
    show_update: bool,
    update_message: Option<String>,
}

impl App {
    pub fn new(
        files: Vec<String>,
        window: Arc<Window>,
        waker: winit::event_loop::EventLoopProxy<()>,
    ) -> anyhow::Result<Self> {
        let gfx = Gfx::new(&window)?;
        let settings = Settings::load();
        crate::utils::i18n::set(settings.language);
        let (
            volume,
            muted,
            speed,
            looping,
            subtitle_offset,
            subtitle_delay_ms,
            subtitle_scale,
            video_fit,
            always_on_top,
            audio_delay_ms,
            brightness,
            contrast,
            saturation,
            rotation,
            flip_h,
            flip_v,
            zoom,
        ) = (
            settings.volume,
            settings.muted,
            settings.speed,
            settings.looping,
            settings.subtitle_offset,
            settings.subtitle_delay_ms,
            settings.subtitle_scale,
            settings.video_fit,
            settings.always_on_top,
            settings.audio_delay_ms,
            settings.brightness,
            settings.contrast,
            settings.saturation,
            settings.rotation,
            settings.flip_h,
            settings.flip_v,
            settings.zoom,
        );
        let pan = egui::Vec2::ZERO;
        let recent = settings.recent.clone();
        let window_size = settings.window;
        let hardware_decoding = settings.hardware_decoding;
        let playlist_panel = settings.playlist_panel;
        let shuffle = settings.shuffle;
        let repeat_all = settings.repeat_all;
        let deinterlace = settings.deinterlace;
        let normalize_audio = settings.normalize_audio;
        let equalizer = settings.equalizer;
        let night_mode = settings.night_mode;
        let channel_mode = settings.channel_mode;
        // A file handed over on the command line is a one-shot session; opening
        // anything from inside the window clears this.
        let launched_with_files = !files.is_empty();
        let player = Player::new_with_device(settings.audio_device.clone());
        let mut settings = settings;
        if settings.audio_device.is_some()
            && settings.audio_device.as_deref() != player.audio_device_id()
        {
            logger::warn("saved audio output is unavailable; using the system default");
            settings.audio_device = None;
        }
        let egui_ctx = egui::Context::default();
        theme::apply(&egui_ctx, settings.theme, accent_of(&settings));
        install_subtitle_font(&egui_ctx);

        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            window.as_ref(),
            Some(window.scale_factor() as f32),
            None,
        );

        let mut app = Self {
            window: Some(window.clone()),
            gfx: Some(gfx),
            egui_ctx,
            egui_state: Some(egui_state),
            player,
            audio_devices: Vec::new(),
            source_frame: None,
            adjusted: Vec::new(),
            applied_adjustments: [0.0, 1.0, 1.0, 1.0],
            settings,
            preferences: Preferences::load(),
            bindings: Bindings::load(),
            shortcut_editor: Editor::default(),
            show_preferences: false,
            library: library::LibraryWindow::new(),
            subtitle_tools: subtitle_tools::SubtitleTools::default(),
            media_session: crate::utils::windows_integration::MediaSession::new(&window).ok(),
            selected_audio_track: None,
            keyboard_modifiers: egui::Modifiers::default(),
            subtitles: Subtitles::empty(),
            bitmap_cues: Vec::new(),
            bitmap_texture: None,
            last_bitmap_generation: 0,
            forward_poll: std::time::Instant::now(),
            awake: false,
            queue: Vec::new(),
            queue_index: 0,
            advanced_from: None,
            sub_source: None,
            bottom_inset: 0.0,
            last_bottom_inset: 0.0,
            subtitle_offset,
            subtitle_delay_ms,
            subtitle_scale,
            secondary_subtitles: Subtitles::empty(),
            secondary_delay_ms: 0,
            video_fit,
            always_on_top,
            audio_delay_ms,
            hardware_decoding,
            brightness,
            contrast,
            saturation,
            rotation,
            flip_h,
            flip_v,
            zoom,
            pan,
            ab_a: None,
            ab_b: None,
            bookmarks: Vec::new(),
            show_open_url: false,
            open_url_text: String::new(),
            texture: VideoTexture::new(),
            control_bar: ControlBar::new(),
            previews: PreviewManager::new(),
            status: "Open a video file, or drop one onto the window".to_string(),
            show_about: false,
            show_stats: false,
            show_shortcuts: false,
            show_appearance: false,
            style_key: None,
            caption_theme: None,
            show_bookmarks: false,
            show_jump: false,
            jump_text: String::new(),
            jump_focus: false,
            show_history: false,
            mini: false,
            mini_restore: None,
            windowed_size: window_size
                .map(|(w, h)| winit::dpi::PhysicalSize::new(w, h))
                .unwrap_or_else(|| window.inner_size()),
            show_media_info: false,
            show_playlist: playlist_panel,
            burst: None,
            media_keys: MediaKeys::new(),
            tray: crate::utils::tray::install(waker.clone()),
            playlist_rect: egui::Rect::NOTHING,
            sleep_at: None,
            sleep_end_of_file: false,
            shuffle,
            repeat_all,
            deinterlace,
            normalize_audio,
            equalizer,
            night_mode,
            channel_mode,
            exit_requested: false,
            close_when_finished: launched_with_files,
            interaction: Interaction::default(),
            last_repaint: std::time::Instant::now(),
            ui_repaint_delay: Duration::from_millis(16),
            started: std::time::Instant::now(),
            last_history_save: std::time::Instant::now(),
            last_history_position: Duration::ZERO,
            appearance_settings_dirty: false,
            osd_text: String::new(),
            osd_until: std::time::Instant::now(),
            clip_export: None,
            subtitle_fetch: None,
            show_subtitle_url: false,
            subtitle_url_text: String::new(),
            show_opensubtitles: false,
            opensubtitles_language: String::new(),
            update_check: None,
            show_update: false,
            update_message: None,
            occluded: false,
        };

        // Restore the session: level, rate, looping, recents, window size.
        app.player.set_volume(volume);
        app.player.set_muted(muted);
        app.player.set_speed(speed);
        app.player.sync().set_looping(looping);
        app.player.sync().set_audio_delay(audio_delay_ms);
        app.player.set_hardware_decoding(hardware_decoding);
        app.player.set_fps_limit(app.settings.fps_limit);
        app.player.set_deinterlace(app.settings.deinterlace);
        app.player.set_normalize(app.settings.normalize_audio);
        app.player.set_equalizer(app.settings.equalizer);
        app.player.set_night_mode(app.settings.night_mode);
        app.player.set_channel_mode(app.settings.channel_mode);
        app.player.set_waker(waker);
        app.update_media_controls();
        app.player.set_recent(recent);
        app.apply_network_options();
        if let Some(window) = app.window.as_ref() {
            window.set_window_level(if always_on_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
            if let Some((w, h)) = window_size {
                let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(w, h));
            }
        }

        // Bring back the last playlist without starting it. Missing files are
        // dropped so a deleted or unplugged entry cannot break the panel.
        app.queue = app
            .settings
            .playlist
            .iter()
            .filter(|path| is_remote_source(path) || path.is_file())
            .cloned()
            .collect();
        app.queue_index = app
            .settings
            .playlist_index
            .min(app.queue.len().saturating_sub(1));
        if app.queue.len() > 1 && files.is_empty() {
            app.status = format!(
                "Playlist: {} file(s)  -  double-click an entry to play",
                app.queue.len()
            );
        }

        // Each argument is a playlist entry; the first one starts playing.
        let mut rest = files.into_iter().map(PathBuf::from);
        if let Some(first) = rest.next() {
            app.open_path(first);
            // open_path clears the flag; the command line still wants the
            // one-shot behaviour.
            app.close_when_finished = launched_with_files;
            app.queue.extend(rest);
            if app.queue.len() > 1 {
                app.status = format!("Playlist: {} file(s)", app.queue.len());
            }
        }

        // What the session actually ended up as (useful when a saved setting
        // does not do what the file says it should).
        logger::info(&format!(
            "session: volume {:.2} speed {:.2} loop {}",
            app.player.volume(),
            app.player.sync().speed(),
            app.player.sync().is_looping()
        ));
        Ok(app)
    }

    // ---------------------------------------------------------------- events

    pub fn handle_event(
        &mut self,
        elwt: &winit::event_loop::EventLoopWindowTarget<()>,
        control_flow: &mut ControlFlow,
        event: Event<()>,
    ) {
        match event {
            Event::WindowEvent { event, .. } => {
                // A player shortcut must not also activate the focused button
                // through egui (Space could otherwise perform two actions).
                let player_key = match &event {
                    WindowEvent::KeyboardInput { event, .. } => {
                        self.shortcut_editor.capture.is_some()
                            || match event.physical_key {
                                PhysicalKey::Code(code) => player_shortcut(
                                    &self.egui_ctx,
                                    &self.bindings,
                                    code,
                                    self.keyboard_modifiers,
                                )
                                .is_some(),
                                _ => false,
                            }
                    }
                    _ => false,
                };
                let mut repaint_now = player_key;
                if !player_key {
                    if let (Some(window), Some(state)) = (&self.window, &mut self.egui_state) {
                        repaint_now = state.on_window_event(window.as_ref(), &event).repaint;
                    }
                }
                // egui asks for a frame on every pointer and key event. Honour
                // that immediately: the idle player's heartbeat is deliberately
                // slow, and waiting for it makes menus feel sticky.
                if repaint_now && !matches!(&event, WindowEvent::RedrawRequested) {
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
                match event {
                    WindowEvent::CloseRequested => {
                        if self.tray.is_some() {
                            // The icon keeps the app reachable: close hides it.
                            if let Some(window) = &self.window {
                                window.set_visible(false);
                            }
                        } else {
                            self.exit_requested = true;
                        }
                        elwt.set_control_flow(ControlFlow::Wait);
                    }
                    WindowEvent::Resized(size) => {
                        if let Some(gfx) = &mut self.gfx {
                            gfx.resize(size.width, size.height);
                        }
                        if let Some(window) = &self.window {
                            let minimum: winit::dpi::PhysicalSize<u32> =
                                NORMAL_MIN_WINDOW_SIZE.to_physical(window.scale_factor());
                            if !self.mini
                                && !self.interaction.fullscreen
                                && !window.is_maximized()
                                && size.width >= minimum.width
                                && size.height >= minimum.height
                            {
                                self.windowed_size = size;
                            }
                            window.request_redraw();
                        }
                    }
                    WindowEvent::RedrawRequested => self.render(),
                    WindowEvent::Occluded(occluded) => {
                        self.occluded = occluded;
                        if !occluded {
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                        }
                    }
                    WindowEvent::DroppedFile(path) => self.open_dropped(path),
                    WindowEvent::ModifiersChanged(modifiers) => {
                        let state = modifiers.state();
                        self.keyboard_modifiers = egui::Modifiers {
                            alt: state.alt_key(),
                            ctrl: state.control_key(),
                            shift: state.shift_key(),
                            mac_cmd: state.super_key(),
                            command: state.control_key() || state.super_key(),
                        };
                    }
                    WindowEvent::Focused(false) => {
                        self.keyboard_modifiers = egui::Modifiers::default();
                    }
                    WindowEvent::KeyboardInput { event, .. } => {
                        if event.state == ElementState::Pressed {
                            // While a text field owns the keyboard, shortcuts
                            // must not fire:
                            // typing a path containing "p" would save a frame.
                            if let PhysicalKey::Code(code) = event.physical_key {
                                self.on_key(code);
                            }
                        }
                    }
                    WindowEvent::MouseWheel { delta, .. } => {
                        let dy = match delta {
                            winit::event::MouseScrollDelta::LineDelta(_, y) => y as f64,
                            winit::event::MouseScrollDelta::PixelDelta(p) => p.y / 60.0,
                        };
                        // The wheel turns the volume, except where a list of the
                        // player wants it: an open window, a menu or the playlist.
                        if dy.abs() > 0.01 && !self.wheel_belongs_to_panel() {
                            let v = volume_after_wheel(self.player.volume(), dy);
                            self.player.set_volume(v);
                            self.flash(volume_label(self.player.muted(), v));
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::UserEvent(()) => {
                // The decode thread queued a picture. Drain it here so the
                // channel never backs up, and repaint only for a visible
                // window; the heartbeat in `repaint_interval` covers the rest.
                self.player.poll();
                if !self.occluded {
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            Event::AboutToWait => {
                if self.exit_requested {
                    // winit 0.29 exits through the event loop target.
                    elwt.exit();
                    return;
                }
                self.player.poll();
                self.poll_media_session();
                if let Some(path) = self.player.take_opened_path() {
                    self.finish_open(path);
                }
                self.poll_forwarded_files();
                if let Some(command) = crate::utils::tray::poll() {
                    match command {
                        crate::utils::tray::TrayCommand::Show => {
                            if let Some(window) = &self.window {
                                window.set_visible(true);
                                window.focus_window();
                                window.request_redraw();
                            }
                        }
                        crate::utils::tray::TrayCommand::TogglePlay => self.player.toggle_play(),
                        crate::utils::tray::TrayCommand::Exit => self.exit_requested = true,
                    }
                }
                // Repaint at the rate the picture actually changes. Waiting
                // with `WaitUntil` lets the loop sleep instead of spinning
                // through `AboutToWait` and presenting thousands of identical
                // frames per second.
                let now = std::time::Instant::now();
                let interval = self.repaint_interval();
                *control_flow = ControlFlow::WaitUntil(now + interval);
                if now.duration_since(self.last_repaint) >= interval {
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
                // A background GIF export reports progress through the status
                // line; keep the loop awake until it finishes.
                if self.poll_clip_export() {
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
                if self.poll_burst() {
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
                if self.poll_subtitle_fetch() {
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
                if self.poll_update_check() {
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
                while let Some(key) = self.media_keys.pressed() {
                    match key {
                        MediaKey::PlayPause => self.player.toggle_play(),
                        MediaKey::Stop => self.player.stop(),
                        MediaKey::Next => self.next_file(),
                        MediaKey::Previous => self.previous_file(),
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            _ => {}
        }
    }

    fn on_key(&mut self, code: KeyCode) {
        let modifiers = self.keyboard_modifiers;
        if self.shortcut_editor.capture.is_some() {
            self.shortcut_editor
                .capture_key(code, modifiers, &mut self.bindings);
            return;
        }
        let Some(action) = player_shortcut(&self.egui_ctx, &self.bindings, code, modifiers) else {
            return;
        };
        match action {
            Action::PlayPause => self.player.toggle_play(),
            Action::Stop => self.player.stop(),
            Action::SeekForward | Action::SeekBackward => {
                let sign = if action == Action::SeekForward {
                    1.0
                } else {
                    -1.0
                };
                self.player.seek_relative(sign * self.seek_step());
                self.flash(format!(
                    "Seek {}",
                    format_time(self.player.sync().position())
                ));
            }
            Action::VolumeUp | Action::VolumeDown => {
                let step = if action == Action::VolumeUp {
                    0.05
                } else {
                    -0.05
                };
                let v = (self.player.volume() + step).clamp(0.0, 3.0);
                self.player.set_volume(v);
                self.flash(volume_label(self.player.muted(), v));
            }
            Action::Mute => {
                self.player.toggle_mute();
                self.flash(volume_label(self.player.muted(), self.player.volume()));
            }
            Action::Fullscreen => self.toggle_fullscreen(),
            Action::ExitFullscreen => {
                if self.interaction.fullscreen {
                    self.toggle_fullscreen();
                }
            }
            Action::Start => self.player.seek(Duration::ZERO),
            Action::End => self.player.seek(self.player.sync().duration()),
            Action::OpenFile => self.pick_file(),
            Action::SpeedDown => self.change_speed(-1),
            Action::SpeedUp => self.change_speed(1),
            Action::FrameBackward => self.step_frames(-1),
            Action::FrameForward => self.step_frames(1),
            Action::Loop => self.toggle_loop(),
            Action::LoopA => self.set_ab_a(),
            Action::LoopB => self.set_ab_b(),
            Action::Screenshot => self.save_frame(),
            Action::CopyFrame => self.copy_frame(),
            Action::Subtitles => self.toggle_subtitles(),
            Action::SubtitleUp => self.set_subtitle_offset(self.subtitle_offset + 0.03),
            Action::SubtitleDown => self.set_subtitle_offset(self.subtitle_offset - 0.03),
            Action::SubtitleEarlier => self.set_subtitle_delay(self.subtitle_delay_ms - 100),
            Action::SubtitleLater => self.set_subtitle_delay(self.subtitle_delay_ms + 100),
            Action::SubtitleSmaller => self.set_subtitle_scale(self.subtitle_scale - 0.1),
            Action::SubtitleLarger => self.set_subtitle_scale(self.subtitle_scale + 0.1),
            Action::Next => self.next_file(),
            Action::Previous => self.previous_file(),
            Action::Playlist => self.show_playlist = !self.show_playlist,
            Action::ChapterNext => self.jump_chapter(true),
            Action::ChapterPrevious => self.jump_chapter(false),
            Action::Statistics => self.show_stats = !self.show_stats,
            Action::Shortcuts => self.show_shortcuts = !self.show_shortcuts,
            Action::Mini => self.toggle_mini(),
            Action::Jump => self.open_jump(),
        }
    }

    /// Whether the mouse wheel is over something in the window that scrolls on
    /// its own — an open popup or menu, or the playlist — so it must not turn
    /// the volume.
    fn wheel_belongs_to_panel(&self) -> bool {
        if controls::pointer_over_floating(&self.egui_ctx) {
            return true;
        }
        self.show_playlist
            && self
                .egui_ctx
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|pos| self.playlist_rect.contains(pos))
    }

    /// Show a short on-screen message (volume, speed, ...) for a moment.
    fn flash(&mut self, text: impl Into<String>) {
        self.osd_text = text.into();
        self.osd_until = std::time::Instant::now() + std::time::Duration::from_millis(1200);
    }

    fn toggle_fullscreen(&mut self) {
        // Fullscreen is a full-player mode, not a fullscreen mini layout.
        if self.mini {
            self.restore_from_mini(false);
        }
        let Some(window) = &self.window else { return };
        if self.interaction.fullscreen {
            window.set_fullscreen(None);
            self.interaction.fullscreen = false;
            self.flash(tr!("Fullscreen off"));
        } else {
            self.interaction.fullscreen_was_maximized = window.is_maximized();
            if !window.is_maximized() {
                self.windowed_size = window.inner_size();
            }
            window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            self.interaction.fullscreen = true;
            self.flash(tr!("Fullscreen on"));
        }
    }

    /// Shrink the window into a small always-on-top player, or restore it.
    fn toggle_mini(&mut self) {
        if self.mini {
            self.restore_from_mini(true);
            self.flash(tr!("Mini player off"));
        } else {
            let Some(window) = &self.window else { return };
            let fullscreen = window.fullscreen();
            let maximized = if fullscreen.is_some() {
                self.interaction.fullscreen_was_maximized
            } else {
                window.is_maximized()
            };
            if fullscreen.is_none() && !maximized {
                self.windowed_size = window.inner_size();
            }
            self.mini_restore = Some(MiniRestore {
                size: self.windowed_size,
                fullscreen,
                maximized,
            });
            self.mini = true;
            self.interaction.fullscreen = false;
            window.set_fullscreen(None);
            window.set_maximized(false);
            // The ordinary 640x400 minimum would otherwise prevent shrinking.
            window.set_min_inner_size(Some(MINI_WINDOW_SIZE));
            window.set_window_level(WindowLevel::AlwaysOnTop);
            let _ = window.request_inner_size(MINI_WINDOW_SIZE);
            self.flash(tr!("Mini player: click Restore to return"));
        }
    }

    fn restore_from_mini(&mut self, restore_fullscreen: bool) {
        let Some(window) = &self.window else { return };
        self.mini = false;
        window.set_min_inner_size(Some(NORMAL_MIN_WINDOW_SIZE));
        if let Some(restore) = self.mini_restore.take() {
            let _ = window.request_inner_size(restore.size);
            window.set_maximized(restore.maximized);
            self.interaction.fullscreen_was_maximized = restore.maximized;
            let fullscreen = restore.fullscreen.filter(|_| restore_fullscreen);
            self.interaction.fullscreen = fullscreen.is_some();
            window.set_fullscreen(fullscreen);
        }
        window.set_window_level(if self.always_on_top {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        });
    }

    /// Nudge the playback rate up or down the preset list.
    fn change_speed(&mut self, direction: i32) {
        let current = self.player.sync().speed();
        // A rate that is not a preset is treated as 1x, the nearest common case.
        let index = SPEEDS
            .iter()
            .position(|s| (s - current).abs() < 0.001)
            .unwrap_or(3);
        let next = (index as i32 + direction).clamp(0, SPEEDS.len() as i32 - 1) as usize;
        if next != index {
            let speed = SPEEDS[next];
            self.player.set_speed(speed);
            self.settings.speed = speed;
            self.flash(crate::utils::i18n::fill(
                "Speed {}x",
                &[&format!("{:.2}", speed)],
            ));
        }
    }

    /// Step the picture by frames; stepping always leaves the player paused.
    fn step_frames(&mut self, frames: i32) {
        if self.player.sync().is_playing() {
            self.player.toggle_play();
        }
        self.player.step(frames);
        self.flash(crate::utils::i18n::fill(
            "Step {} frame(s)",
            &[&if frames > 0 {
                format!("+{frames}")
            } else {
                format!("{frames}")
            }],
        ));
    }

    fn toggle_loop(&mut self) {
        let sync = self.player.sync();
        let looping = !sync.is_looping();
        sync.set_looping(looping);
        self.settings.looping = looping;
        let label = if looping {
            tr!("Loop on")
        } else {
            tr!("Loop off")
        };
        self.status = label.clone();
        self.flash(label);
    }

    /// Save the picture currently on screen next to the video.
    fn save_frame(&mut self) {
        if self.source_frame.is_none() {
            self.status = tr!("No picture to save yet");
            return;
        }
        let info = self.player.info();
        let stem = info
            .as_ref()
            .and_then(|i| {
                let name = source_name(std::path::Path::new(&i.path));
                std::path::Path::new(&name)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "frame".to_string());
        let dir = self
            .settings
            .screenshot_dir
            .clone()
            .filter(|dir| dir.is_dir())
            .or_else(|| {
                info.as_ref()
                    .filter(|info| !is_remote_source(std::path::Path::new(&info.path)))
                    .and_then(|i| {
                        std::path::Path::new(&i.path)
                            .parent()
                            .map(|p| p.to_path_buf())
                    })
            })
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let fps = info.as_ref().map(|i| i.frame_rate).unwrap_or(0.0);
        let note = match (self.player.sync().frame_pts(), fps) {
            (Some(pts), fps) if fps > 0.5 => crate::utils::i18n::fill(
                " at frame {} pts {}s",
                &[
                    &((pts.as_secs_f64() * fps).round() as u64).to_string(),
                    &format!("{:.3}", pts.as_secs_f64()),
                ],
            ),
            (Some(pts), _) => {
                crate::utils::i18n::fill(" at pts {}s", &[&format!("{:.3}", pts.as_secs_f64())])
            }
            _ => String::new(),
        };
        let outcome = {
            // The adjusted copy is what the viewer sees, so save that.
            let (width, height, rgba) = self.displayed_pixels().expect("frame checked above");
            screenshot::save_frame(&dir, &stem, width, height, rgba)
        };
        match outcome {
            Ok(path) => {
                logger::info(&format!("saved frame {}{note}", path.display()));
                self.status = crate::utils::i18n::fill("Saved {}", &[&path.display().to_string()]);
            }
            Err(e) => {
                logger::error(&format!("save frame failed: {e}"));
                self.status = crate::utils::i18n::fill("Cannot save frame: {}", &[&e.to_string()]);
            }
        }
    }

    /// Seconds the arrow keys jump: the configured step, times four with Shift.
    fn seek_step(&self) -> f64 {
        let shift = self.keyboard_modifiers.shift;
        if shift {
            (self.settings.seek_step * 4.0).min(120.0) as f64
        } else {
            self.settings.seek_step as f64
        }
    }

    /// Put the picture on screen on the clipboard, ready to paste elsewhere.
    fn copy_frame(&mut self) {
        let Some((width, height, rgba)) = self.displayed_pixels() else {
            self.status = tr!("Open a video first");
            return;
        };
        match crate::utils::clipboard::copy_rgba(width, height, rgba) {
            Ok(()) => {
                let label = tr!("Frame copied to the clipboard");
                self.status = label.clone();
                self.flash(label);
            }
            Err(e) => {
                logger::error(&format!("copy frame failed: {e}"));
                self.status = crate::utils::i18n::fill("Cannot copy frame: {}", &[&e.to_string()]);
            }
        }
    }

    /// Save ten pictures, two seconds apart, starting with the current one.
    fn start_burst(&mut self) {
        if self.displayed_pixels().is_none() {
            self.status = tr!("Open a video first");
            return;
        }
        self.burst = Some(BurstCapture {
            remaining: 10,
            interval: std::time::Duration::from_secs(2),
            next: std::time::Instant::now(),
        });
        self.status = tr!("Burst capture started");
    }

    /// Save the next burst picture when it is due; true while one is running.
    fn poll_burst(&mut self) -> bool {
        let Some(burst) = self.burst.as_mut() else {
            return false;
        };
        if std::time::Instant::now() < burst.next {
            return true;
        }
        burst.remaining = burst.remaining.saturating_sub(1);
        burst.next = std::time::Instant::now() + burst.interval;
        let finished = burst.remaining == 0;
        self.save_frame();
        if finished {
            self.burst = None;
            self.status = tr!("Burst capture finished");
            return false;
        }
        true
    }

    /// Export the marked A-B range as a GIF or an MP4, off the UI thread.
    fn export_clip(&mut self, format: ClipFormat) {
        let Some(info) = self.player.info() else {
            self.status = tr!("Open a video first");
            return;
        };
        let (Some(a), Some(b)) = (self.ab_a, self.ab_b) else {
            self.status = tr!("Mark A and B first (A and B keys)");
            return;
        };
        let (start, end) = (a.min(b), a.max(b));
        if is_remote_source(std::path::Path::new(&info.path)) {
            self.status = tr!("Clips need a local file");
            return;
        }
        let extension = format.extension();
        let stem = std::path::Path::new(&source_name(std::path::Path::new(&info.path)))
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "clip".to_string());
        let dir = std::path::Path::new(&info.path)
            .parent()
            .map(|p| p.to_path_buf())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let suggested = format!(
            "{stem} {} - {}.{extension}",
            format_time(start),
            format_time(end)
        )
        .replace(':', "-");
        let Some(mut path) = rfd::FileDialog::new()
            .set_file_name(suggested)
            .add_filter(format.filter_name(), &[extension])
            .set_directory(&dir)
            .save_file()
        else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension(extension);
        }
        let input = info.path.clone();
        let out = path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = match format {
                ClipFormat::Gif => clip::export_range(&input, &out, start, end),
                ClipFormat::Mp4 => clip_mp4::export_mp4(&input, &out, start, end),
            };
            let _ = tx.send(result);
        });
        self.clip_export = Some(rx);
        self.status = match format {
            ClipFormat::Gif => {
                crate::utils::i18n::fill("Exporting GIF {} …", &[&path.display().to_string()])
            }
            ClipFormat::Mp4 => {
                crate::utils::i18n::fill("Exporting MP4 {} …", &[&path.display().to_string()])
            }
        };
    }

    /// Pick up the result of a background GIF export, if it finished.
    fn poll_clip_export(&mut self) -> bool {
        let Some(rx) = self.clip_export.as_ref() else {
            return false;
        };
        let outcome = match rx.try_recv() {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) => return true,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("cancelled")),
        };
        self.clip_export = None;
        match outcome {
            Ok(info) => {
                logger::info(&format!(
                    "exported {} frames to {}",
                    info.frames,
                    info.path.display()
                ));
                self.status = crate::utils::i18n::fill(
                    "Saved {} ({} frames, {}x{})",
                    &[
                        &info.path.display().to_string(),
                        &info.frames.to_string(),
                        &info.width.to_string(),
                        &info.height.to_string(),
                    ],
                );
            }
            Err(error) => {
                logger::warn(&format!("clip export failed: {error}"));
                self.status =
                    crate::utils::i18n::fill("Clip export failed: {}", &[&error.to_string()]);
            }
        }
        false
    }

    // ------------------------------------------------------- online extras

    /// Fetch an `.srt`/`.vtt` from a URL and play it next to the video.
    fn download_subtitle(&mut self) {
        let url = self.subtitle_url_text.trim().to_string();
        if url.is_empty() {
            return;
        }
        let video = self
            .player
            .info()
            .map(|info| PathBuf::from(&info.path))
            .filter(|path| !is_remote_source(path));
        let dir = match &video {
            Some(path) => path.parent().map(|p| p.to_path_buf()),
            None => self.settings.last_dir.clone(),
        }
        .unwrap_or_else(std::env::temp_dir);
        let stem = video
            .as_deref()
            .and_then(|path| path.file_stem())
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "subtitle".to_string());
        let target = dir.join(format!("{stem}.downloaded.srt"));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let outcome = (|| -> anyhow::Result<PathBuf> {
                let bytes = crate::utils::net::download(&url)?;
                std::fs::write(&target, &bytes)?;
                Ok(target)
            })();
            let _ = tx.send(outcome);
        });
        self.subtitle_fetch = Some(rx);
        self.status = tr!("Downloading subtitles…").to_string();
    }

    /// Search OpenSubtitles for the current file and load the first hit.
    fn search_opensubtitles(&mut self) {
        if self.subtitle_fetch.is_some() {
            return;
        }
        let key = self.settings.opensubtitles_api_key.trim().to_string();
        if key.is_empty() {
            self.status = tr!("Needs an OpenSubtitles API key").to_string();
            return;
        }
        let Some(info) = self.player.info() else {
            self.status = tr!("Online search needs a local video file").to_string();
            return;
        };
        let video = PathBuf::from(&info.path);
        let Some(stem) = video
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
        else {
            self.status = tr!("Online search needs a local video file").to_string();
            return;
        };
        if is_remote_source(&video) {
            self.status = tr!("Online search needs a local video file").to_string();
            return;
        }
        let query = stem.replace(['.', '_'], " ");
        let dir = video
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(std::env::temp_dir);
        let target = dir.join(format!("{stem}.opensubtitles.srt"));
        let language = if self.opensubtitles_language.trim().is_empty() {
            self.settings.language.tag().to_string()
        } else {
            self.opensubtitles_language.trim().to_string()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let outcome = (|| -> anyhow::Result<PathBuf> {
                let id = crate::utils::opensubtitles::find(&key, &query, &language)?;
                let bytes = crate::utils::opensubtitles::fetch(&key, id)?;
                std::fs::write(&target, &bytes)?;
                Ok(target)
            })();
            let _ = tx.send(outcome);
        });
        self.subtitle_fetch = Some(rx);
        self.status = tr!("Searching subtitles…").to_string();
    }

    /// Pick up a finished subtitle download, if there is one.
    fn poll_subtitle_fetch(&mut self) -> bool {
        let Some(rx) = self.subtitle_fetch.as_ref() else {
            return false;
        };
        let outcome = match rx.try_recv() {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) => return true,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("cancelled")),
        };
        self.subtitle_fetch = None;
        match outcome {
            Ok(path) => {
                self.load_subtitles(&path);
                self.show_subtitle_url = false;
                self.show_opensubtitles = false;
            }
            Err(error) => {
                logger::warn(&format!("subtitle download failed: {error}"));
                self.status = crate::utils::i18n::fill(
                    "Cannot download subtitles: {}",
                    &[&error.to_string()],
                );
            }
        }
        false
    }

    /// Ask GitHub for the newest release tag.
    fn check_updates(&mut self) {
        self.show_update = true;
        if self.update_check.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let outcome = (|| -> anyhow::Result<String> {
                let url = "https://api.github.com/repos/mh3-ghost/mh3-Video-Player/releases/latest";
                let bytes = crate::utils::net::download(url)?;
                Ok(String::from_utf8_lossy(&bytes).into_owned())
            })();
            let _ = tx.send(outcome);
        });
        self.update_check = Some(rx);
        self.update_message = Some(tr!("Checking for updates…").to_string());
    }

    /// Pick up the finished update check, if there is one.
    fn poll_update_check(&mut self) -> bool {
        let Some(rx) = self.update_check.as_ref() else {
            return false;
        };
        let outcome = match rx.try_recv() {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) => return true,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("cancelled")),
        };
        self.update_check = None;
        self.update_message = Some(match outcome {
            Ok(json) => match crate::utils::net::release_tag(&json) {
                Some(tag) if crate::utils::net::is_newer(&tag, env!("CARGO_PKG_VERSION")) => {
                    crate::utils::i18n::fill("A newer release is available: {}", &[&tag])
                }
                Some(tag) => crate::utils::i18n::fill("You are up to date ({}).", &[&tag]),
                None => tr!("Cannot read the release information").to_string(),
            },
            Err(error) => {
                crate::utils::i18n::fill("Update check failed: {}", &[&error.to_string()])
            }
        });
        false
    }

    fn open_library(&mut self) {
        self.library.open = true;
    }

    // ------------------------------------------------------------- open file

    /// Choose where saved frames go, or fall back to the video's folder.
    fn pick_screenshot_dir(&mut self) {
        let mut dialog = rfd::FileDialog::new();
        if let Some(dir) = self.settings.screenshot_dir.clone().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(dir) = dialog.pick_folder() else {
            return;
        };
        self.settings.screenshot_dir = Some(dir.clone());
        self.settings.save();
        self.status = crate::utils::i18n::fill("Screenshots: {}", &[&dir.display().to_string()]);
        let message = self.status.clone();
        self.flash(message);
    }

    fn reset_screenshot_dir(&mut self) {
        self.settings.screenshot_dir = None;
        self.settings.save();
        self.status = tr!("Screenshots: next to the video").to_string();
        let message = self.status.clone();
        self.flash(message);
    }

    fn pick_file(&mut self) {
        let mut dialog = rfd::FileDialog::new().add_filter("Video", VIDEO_EXTENSIONS);
        // Start where the last file came from, when that folder still exists.
        if let Some(dir) = self.settings.last_dir.clone().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        if let Some(path) = dialog.pick_file() {
            self.open_path(path);
        }
    }

    // ------------------------------------------------------------- subtitles

    /// Load the `.srt` that sits next to a video, if there is one.
    fn load_sibling_subtitles(&mut self, video: &std::path::Path) {
        match Subtitles::sibling_for(video) {
            Some(path) => self.load_subtitles(&path),
            None => self.switch_primary_subtitles(PrimarySubtitleSource::Off),
        }
    }

    /// Every primary-source change invalidates both kinds of rendered cues and
    /// the decoder/backfill work that belonged to the previous selection.
    fn switch_primary_subtitles(&mut self, source: PrimarySubtitleSource) {
        self.subtitle_tools.reset_track();
        // A completed URL/search request must not undo a later manual choice.
        self.subtitle_fetch = None;
        replace_primary_subtitles(
            source,
            &mut self.subtitles,
            &mut self.sub_source,
            &mut self.bitmap_cues,
            &mut self.bitmap_texture,
        );
        self.player.set_subtitle_track(self.sub_source);
        self.last_bitmap_generation = self.player.subtitle_generation();
    }

    fn refresh_bitmap_generation(&mut self, generation: u64) {
        if self.last_bitmap_generation != generation {
            self.bitmap_cues.clear();
            self.bitmap_texture = None;
            self.last_bitmap_generation = generation;
        }
    }

    fn load_subtitles(&mut self, path: &std::path::Path) {
        match Subtitles::load(path) {
            Ok(subtitles) => {
                logger::info(&format!(
                    "subtitles: {} lines from {}",
                    subtitles.len(),
                    path.display()
                ));
                self.status = crate::utils::i18n::fill("Subtitles: {}", &[&file_name(path)]);
                self.switch_primary_subtitles(PrimarySubtitleSource::External(subtitles));
            }
            Err(e) => {
                logger::warn(&format!("subtitles {}: {e}", path.display()));
                self.status =
                    crate::utils::i18n::fill("Cannot load subtitles: {}", &[&e.to_string()]);
                self.switch_primary_subtitles(PrimarySubtitleSource::Off);
            }
        }
    }

    fn pick_subtitles(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .add_filter("SubRip (.srt)", &["srt"])
            .add_filter("ASS/SSA (.ass, .ssa)", &["ass", "ssa"])
            .add_filter("WebVTT (.vtt)", &["vtt"]);
        if let Some(dir) = self.settings.last_dir.clone().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        if let Some(path) = dialog.pick_file() {
            self.load_subtitles(&path);
        }
    }

    /// Load a second subtitle file shown above the main one, so a translation
    /// and the original can be read together.
    fn pick_secondary_subtitles(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .add_filter("SubRip (.srt)", &["srt"])
            .add_filter("ASS/SSA (.ass, .ssa)", &["ass", "ssa"])
            .add_filter("WebVTT (.vtt)", &["vtt"]);
        if let Some(dir) = self.settings.last_dir.clone().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.pick_file() else {
            return;
        };
        match Subtitles::load(&path) {
            Ok(subs) => {
                let mut subs = subs;
                subs.enabled = true;
                self.secondary_subtitles = subs;
                self.status =
                    crate::utils::i18n::fill("Second subtitles: {}", &[&file_name(&path)]);
                self.flash(self.status.clone());
            }
            Err(error) => {
                self.secondary_subtitles = Subtitles::empty();
                self.status = crate::utils::i18n::fill(
                    "Cannot load second subtitles: {}",
                    &[&error.to_string()],
                );
                self.flash(self.status.clone());
            }
        }
    }

    fn toggle_subtitles(&mut self) {
        if self.subtitles.is_empty() && self.sub_source.is_none() {
            self.status = tr!("No subtitles loaded");
            self.flash(tr!("No subtitles loaded"));
            return;
        }
        self.subtitles.enabled = !self.subtitles.enabled;
        self.status = if self.subtitles.enabled {
            tr!("Subtitles on")
        } else {
            tr!("Subtitles off")
        };
        let message = self.status.clone();
        self.flash(message);
    }

    /// Move subtitles up or down (0.0 = default, higher lifts them up).
    fn set_subtitle_offset(&mut self, offset: f32) {
        self.subtitle_offset = offset.clamp(0.0, 0.7);
        self.settings.subtitle_offset = self.subtitle_offset;
        self.settings.save();
        self.status = crate::utils::i18n::fill(
            "Subtitle position: {}%",
            &[&format!("{:.0}", self.subtitle_offset * 100.0)],
        );
        let message = self.status.clone();
        self.flash(message);
    }

    /// Shift subtitle timing (positive = show later).
    fn set_subtitle_delay(&mut self, delay_ms: i32) {
        self.subtitle_delay_ms = delay_ms.clamp(-20_000, 20_000);
        self.settings.subtitle_delay_ms = self.subtitle_delay_ms;
        self.settings.save();
        let sign = if self.subtitle_delay_ms >= 0 { "+" } else { "" };
        self.status = crate::utils::i18n::fill(
            "Subtitle delay: {} ms",
            &[&format!("{sign}{}", self.subtitle_delay_ms)],
        );
        let message = self.status.clone();
        self.flash(message);
    }

    /// Scale subtitle text relative to the default size.
    fn set_subtitle_scale(&mut self, scale: f32) {
        self.subtitle_scale = scale.clamp(0.5, 2.5);
        self.settings.subtitle_scale = self.subtitle_scale;
        self.settings.save();
        self.status = crate::utils::i18n::fill(
            "Subtitle size: {}%",
            &[&format!("{:.0}", self.subtitle_scale * 100.0)],
        );
        let message = self.status.clone();
        self.flash(message);
    }

    /// How the picture fits inside the window.
    fn set_video_fit(&mut self, fit: VideoFit) {
        self.video_fit = fit;
        self.settings.video_fit = fit;
        self.settings.save();
        self.status = crate::utils::i18n::fill(
            "Video: {}",
            &[crate::utils::i18n::raw(match fit {
                VideoFit::Fit => "Fit",
                VideoFit::Stretch => "Stretch",
                VideoFit::Fill => "Fill",
            })],
        );
        self.flash(self.status.clone());
    }

    /// Turn the picture by `degrees` (90, 180, 270) without leaving the menu.
    fn rotate_by(&mut self, degrees: u16) {
        self.rotation = (self.rotation + degrees) % 360;
        self.settings.rotation = self.rotation;
        self.settings.save();
        self.flash(crate::utils::i18n::fill(
            "Rotation {}°",
            &[&self.rotation.to_string()],
        ));
    }

    fn reset_orientation(&mut self) {
        self.rotation = 0;
        self.flip_h = false;
        self.flip_v = false;
        self.settings.rotation = 0;
        self.settings.flip_h = false;
        self.settings.flip_v = false;
        self.settings.save();
        self.flash("Picture orientation reset");
    }

    /// Shared by the View menu and the context menu: orientation controls.
    fn orientation_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button(tr!("Rotate 90°")).clicked() {
            self.rotate_by(90);
        }
        if ui.button(tr!("Rotate 180°")).clicked() {
            self.rotate_by(180);
        }
        if ui.button(tr!("Rotate 270°")).clicked() {
            self.rotate_by(270);
        }
        ui.separator();
        if ui
            .checkbox(&mut self.flip_h, tr!("Flip horizontal"))
            .changed()
        {
            self.settings.flip_h = self.flip_h;
            self.settings.save();
            self.flash(if self.flip_h {
                tr!("Flip horizontal on")
            } else {
                tr!("Flip horizontal off")
            });
        }
        if ui
            .checkbox(&mut self.flip_v, tr!("Flip vertical"))
            .changed()
        {
            self.settings.flip_v = self.flip_v;
            self.settings.save();
            self.flash(if self.flip_v {
                tr!("Flip vertical on")
            } else {
                tr!("Flip vertical off")
            });
        }
        if ui.button(tr!("Reset")).clicked() {
            self.reset_orientation();
        }
    }

    /// Shared by the View menu and the context menu: picture sliders.
    fn adjustments_menu(&mut self, ui: &mut egui::Ui) {
        let brightness =
            ui.add(egui::Slider::new(&mut self.brightness, -0.5..=0.5).text(tr!("Brightness")));
        let contrast =
            ui.add(egui::Slider::new(&mut self.contrast, 0.5..=2.0).text(tr!("Contrast")));
        let saturation =
            ui.add(egui::Slider::new(&mut self.saturation, 0.0..=2.0).text(tr!("Saturation")));
        let gamma =
            ui.add(egui::Slider::new(&mut self.settings.gamma, 0.4..=3.0).text(tr!("Gamma")));
        let zoom = ui.add(egui::Slider::new(&mut self.zoom, 0.5..=4.0).text(tr!("Zoom")));
        if brightness.changed()
            || contrast.changed()
            || saturation.changed()
            || gamma.changed()
            || zoom.changed()
        {
            self.flash(tr!("Picture adjustments updated"));
        }
        if ui.button(tr!("Reset")).clicked() {
            self.brightness = 0.0;
            self.contrast = 1.0;
            self.saturation = 1.0;
            self.settings.gamma = 1.0;
            self.zoom = 1.0;
            self.pan = egui::Vec2::ZERO;
            self.flash(tr!("Picture adjustments reset"));
        }
        self.settings.brightness = self.brightness;
        self.settings.contrast = self.contrast;
        self.settings.saturation = self.saturation;
        self.settings.zoom = self.zoom;
    }

    /// Shared by the Playback menu and the context menu: the fps cap list.
    fn fps_limit_menu(&mut self, ui: &mut egui::Ui, source_fps: Option<f64>) {
        if let Some(fps) = source_fps {
            ui.label(crate::utils::i18n::fill(
                "Source: {} fps",
                &[&format!("{fps:.2}")],
            ));
        }
        if ui
            .selectable_label(self.settings.fps_limit == 0, tr!("Unlimited"))
            .clicked()
        {
            self.set_fps_limit(0);
        }
        for limit in [15u32, 24, 30, 48, 60, 90, 120, 144, 240] {
            if ui
                .selectable_label(self.settings.fps_limit == limit, format!("{limit} fps"))
                .clicked()
            {
                self.set_fps_limit(limit);
            }
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(tr!("Custom"));
            let mut custom = if self.settings.fps_limit == 0 {
                60
            } else {
                self.settings.fps_limit
            };
            if ui
                .add(
                    egui::DragValue::new(&mut custom)
                        .range(1..=360)
                        .suffix(" fps"),
                )
                .changed()
            {
                self.set_fps_limit(custom);
            }
        });
    }

    fn set_always_on_top(&mut self, on: bool) {
        self.always_on_top = on;
        self.settings.always_on_top = on;
        self.settings.save();
        if let Some(w) = &self.window {
            w.set_window_level(if on || self.mini {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
        }
        self.status = if on {
            tr!("Always on top: on")
        } else {
            tr!("Always on top: off")
        };
    }

    fn set_audio_delay(&mut self, delay_ms: i32) {
        self.audio_delay_ms = delay_ms.clamp(-20_000, 20_000);
        self.settings.audio_delay_ms = self.audio_delay_ms;
        self.settings.save();
        self.player.sync().set_audio_delay(self.audio_delay_ms);
        let sign = if self.audio_delay_ms >= 0 { "+" } else { "" };
        self.status = crate::utils::i18n::fill(
            "Audio delay: {} ms",
            &[&format!("{sign}{}", self.audio_delay_ms)],
        );
    }

    /// Limit how many pictures per second are presented; 0 means unlimited.
    fn set_fps_limit(&mut self, limit: u32) {
        let limit = limit.min(360);
        self.settings.fps_limit = limit;
        self.settings.save();
        self.player.set_fps_limit(limit);
        self.status = if limit == 0 {
            tr!("Frame rate: unlimited")
        } else {
            crate::utils::i18n::fill("Frame rate limit: {} fps", &[&limit.to_string()])
        };
    }

    /// Right-click menu on the picture. Kept to actions that are useful in the
    /// moment; the menu bar still holds the full set.
    fn video_context_menu(&mut self, response: &egui::Response, has_file: bool, playing: bool) {
        response.context_menu(|ui| {
            ui.set_min_width(280.0);
            ui.spacing_mut().item_spacing.y = 4.0;

            if ui
                .button(shortcut_label(
                    &self.bindings,
                    "Open file",
                    Action::OpenFile,
                ))
                .clicked()
            {
                ui.close_menu();
                self.pick_file();
            }
            if has_file {
                ui.separator();
                let play_label = if playing {
                    shortcut_label(&self.bindings, "Pause", Action::PlayPause)
                } else {
                    shortcut_label(&self.bindings, "Play", Action::PlayPause)
                };
                if ui.button(play_label).clicked() {
                    ui.close_menu();
                    self.player.toggle_play();
                }
                if ui.button(tr!("Stop")).clicked() {
                    ui.close_menu();
                    self.player.stop();
                }
                if ui
                    .button(shortcut_label(
                        &self.bindings,
                        "Save frame as image",
                        Action::Screenshot,
                    ))
                    .clicked()
                {
                    ui.close_menu();
                    self.save_frame();
                }
                if ui
                    .button(shortcut_label(
                        &self.bindings,
                        "Copy frame",
                        Action::CopyFrame,
                    ))
                    .clicked()
                {
                    ui.close_menu();
                    self.copy_frame();
                }
                if ui.button(tr!("Burst: 10 frames every 2 s")).clicked() {
                    ui.close_menu();
                    self.start_burst();
                }
                let media_label = if self.settings.media_keys {
                    tr!("Keyboard media keys: on")
                } else {
                    tr!("Keyboard media keys: off")
                };
                if ui.button(media_label).clicked() {
                    ui.close_menu();
                    self.settings.media_keys = !self.settings.media_keys;
                    self.update_media_controls();
                    self.settings.save();
                }
                ui.rtl_menu(tr!("Seek step"), |ui| {
                    for step in [2.0f32, 5.0, 10.0, 30.0] {
                        let label = format!("{} s", step as u32);
                        let current = (self.settings.seek_step - step).abs() < 0.01;
                        if ui.selectable_label(current, label).clicked() {
                            ui.close_menu();
                            self.settings.seek_step = step;
                            self.settings.save();
                        }
                    }
                });
                if ui.button(tr!("Export A-B range as GIF…")).clicked() {
                    ui.close_menu();
                    self.export_clip(ClipFormat::Gif);
                }
                if ui.button(tr!("Export A-B range as MP4…")).clicked() {
                    ui.close_menu();
                    self.export_clip(ClipFormat::Mp4);
                }
                if let Some(info) = self.player.info() {
                    if !info.chapters.is_empty() {
                        ui.rtl_menu(tr!("Chapters"), |ui| {
                            let position = self.player.sync().position();
                            for chapter in &info.chapters {
                                let title = if chapter.title.is_empty() {
                                    format_time(chapter.start)
                                } else {
                                    crate::utils::text::for_ui(&chapter.title)
                                };
                                let current = position >= chapter.start
                                    && (chapter.end.is_zero() || position < chapter.end);
                                if ui.selectable_label(current, title).clicked() {
                                    self.player.seek(chapter.start);
                                    ui.close_menu();
                                }
                            }
                        });
                    }
                }
            }

            ui.separator();
            self.playlist_context_menu(ui);
            if has_file {
                ui.rtl_menu(tr!("Video"), |ui| self.picture_context_menu(ui));
                ui.rtl_menu(tr!("Playback"), |ui| self.playback_context_menu(ui));
            } else if ui
                .button(shortcut_label(
                    &self.bindings,
                    "Fullscreen",
                    Action::Fullscreen,
                ))
                .clicked()
            {
                ui.close_menu();
                self.toggle_fullscreen();
            }
            ui.rtl_menu(tr!("More"), |ui| self.more_context_menu(ui, has_file));
        });
    }

    fn playlist_context_menu(&mut self, ui: &mut egui::Ui) {
        ui.rtl_menu(tr!("Playlist"), |ui| {
            ui.checkbox(
                &mut self.show_playlist,
                shortcut_label(&self.bindings, "Playlist panel", Action::Playlist),
            );
            if ui.button(tr!("Add files...")).clicked() {
                ui.close_menu();
                self.add_files();
            }
            ui.separator();
            let mut shuffle = self.shuffle;
            if ui.checkbox(&mut shuffle, tr!("Shuffle playlist")).changed() {
                self.set_shuffle(shuffle);
            }
            let mut repeat = self.repeat_all;
            if ui.checkbox(&mut repeat, tr!("Repeat playlist")).changed() {
                self.set_repeat_all(repeat);
            }
        });
    }

    fn picture_context_menu(&mut self, ui: &mut egui::Ui) {
        ui.rtl_menu(tr!("Video fit"), |ui| {
            for (label, fit) in [
                ("Fit (keep aspect)", VideoFit::Fit),
                ("Stretch", VideoFit::Stretch),
                ("Fill (crop)", VideoFit::Fill),
            ] {
                if ui
                    .selectable_label(self.video_fit == fit, tr!(label))
                    .clicked()
                {
                    self.set_video_fit(fit);
                    ui.close_menu();
                }
            }
        });
        ui.rtl_menu(tr!("Rotation / Flip"), |ui| self.orientation_menu(ui));
        ui.rtl_menu(tr!("Adjustments"), |ui| self.adjustments_menu(ui));
        ui.rtl_menu(tr!("Frame rate limit"), |ui| self.fps_limit_menu(ui, None));

        let mut deinterlace = self.deinterlace;
        if ui.checkbox(&mut deinterlace, tr!("Deinterlace")).changed() {
            self.deinterlace = deinterlace;
            self.player.set_deinterlace(deinterlace);
            self.settings.deinterlace = deinterlace;
            self.settings.save();
            self.flash(if deinterlace {
                tr!("Deinterlace on")
            } else {
                tr!("Deinterlace off")
            });
        }
    }

    fn playback_context_menu(&mut self, ui: &mut egui::Ui) {
        let mut normalize = self.normalize_audio;
        if ui
            .checkbox(&mut normalize, tr!("Audio normalization"))
            .changed()
        {
            self.normalize_audio = normalize;
            self.player.set_normalize(normalize);
            self.settings.normalize_audio = normalize;
            self.settings.save();
            self.flash(if normalize {
                tr!("Audio normalization on")
            } else {
                tr!("Audio normalization off")
            });
        }
        ui.rtl_menu(tr!("Audio tone"), |ui| {
            for preset in Equalizer::ALL {
                if ui
                    .radio(self.equalizer == preset, tr!(preset.label()))
                    .clicked()
                {
                    self.set_equalizer(preset);
                }
            }
            ui.separator();
            let mut night = self.night_mode;
            if ui
                .checkbox(&mut night, tr!("Night mode"))
                .on_hover_text(tr!("Compress loud peaks so quiet dialogue stays audible"))
                .changed()
            {
                self.set_night_mode(night);
            }
        });
        if ui
            .button(shortcut_label(&self.bindings, "Go to time…", Action::Jump))
            .clicked()
        {
            self.open_jump();
            ui.close_menu();
        }
        ui.rtl_menu(tr!("Sleep timer"), |ui| {
            for minutes in [15u32, 30, 45, 60, 90] {
                if ui
                    .button(format!("{} {}", minutes, tr!("minutes")))
                    .clicked()
                {
                    self.set_sleep_minutes(minutes);
                    ui.close_menu();
                }
            }
            if ui.button(tr!("At end of file")).clicked() {
                self.sleep_at_end_of_file();
                ui.close_menu();
            }
            if ui
                .add_enabled(
                    self.sleep_at.is_some() || self.sleep_end_of_file,
                    egui::Button::new(tr!("Off")),
                )
                .clicked()
            {
                self.cancel_sleep_timer();
                ui.close_menu();
            }
        });
    }

    fn more_context_menu(&mut self, ui: &mut egui::Ui, has_file: bool) {
        if ui.button(tr!("Open URL...")).clicked() {
            ui.close_menu();
            self.open_url_dialog();
        }
        if has_file && ui.button(tr!("Add bookmark")).clicked() {
            ui.close_menu();
            self.add_bookmark();
        }
        ui.rtl_menu(tr!("Screenshots"), |ui| {
            if ui.button(tr!("Choose folder...")).clicked() {
                ui.close_menu();
                self.pick_screenshot_dir();
            }
            if ui
                .add_enabled(
                    self.settings.screenshot_dir.is_some(),
                    egui::Button::new(tr!("Save next to the video")),
                )
                .clicked()
            {
                ui.close_menu();
                self.reset_screenshot_dir();
            }
        });
        if has_file {
            if ui
                .button(shortcut_label(
                    &self.bindings,
                    "Subtitles on / off",
                    Action::Subtitles,
                ))
                .clicked()
            {
                ui.close_menu();
                self.toggle_subtitles();
            }
            if ui
                .button(shortcut_label(
                    &self.bindings,
                    "Fullscreen",
                    Action::Fullscreen,
                ))
                .clicked()
            {
                ui.close_menu();
                self.toggle_fullscreen();
            }
        }
        let mut aot = self.always_on_top;
        if ui.checkbox(&mut aot, tr!("Always on top")).changed() {
            self.set_always_on_top(aot);
        }
        ui.separator();
        ui.checkbox(
            &mut self.show_stats,
            shortcut_label(&self.bindings, "Playback statistics", Action::Statistics),
        );
        ui.checkbox(&mut self.show_media_info, tr!("Media information"));
        if ui
            .button(shortcut_label(
                &self.bindings,
                "Keyboard shortcuts",
                Action::Shortcuts,
            ))
            .clicked()
        {
            ui.close_menu();
            self.show_shortcuts = true;
        }
    }

    fn set_sleep_minutes(&mut self, minutes: u32) {
        self.sleep_at =
            Some(std::time::Instant::now() + Duration::from_secs(u64::from(minutes) * 60));
        self.sleep_end_of_file = false;
        self.flash(format!("Sleep timer: {minutes} min"));
    }

    fn set_equalizer(&mut self, preset: Equalizer) {
        self.equalizer = preset;
        self.player.set_equalizer(preset);
        self.settings.equalizer = preset;
        self.settings.save();
        self.flash(crate::utils::i18n::fill(
            "Audio tone: {}",
            &[crate::utils::i18n::raw(preset.label())],
        ));
    }

    /// Route the decoded channels and remember the choice.
    fn set_channel_mode(&mut self, mode: ChannelMode) {
        self.channel_mode = mode;
        self.player.set_channel_mode(mode);
        self.settings.channel_mode = mode;
        self.settings.save();
        self.flash(crate::utils::i18n::fill(
            "Audio channels: {}",
            &[crate::utils::i18n::raw(mode.label())],
        ));
    }

    /// Draw a bitmap subtitle image over the video, scaled to the picture.
    fn draw_bitmap_subtitle(
        &mut self,
        ui: &egui::Ui,
        video: egui::Rect,
        image: &std::sync::Arc<crate::player::decoder::SubtitleImage>,
    ) {
        let key = std::sync::Arc::as_ptr(image) as usize;
        let texture = match &self.bitmap_texture {
            Some((cached, texture)) if *cached == key => texture.clone(),
            _ => {
                let pixels = egui::ColorImage::from_rgba_unmultiplied(
                    [image.width as usize, image.height as usize],
                    &image.rgba,
                );
                let texture =
                    ui.ctx()
                        .load_texture("bitmap_subtitle", pixels, egui::TextureOptions::LINEAR);
                self.bitmap_texture = Some((key, texture.clone()));
                texture
            }
        };
        let scale_x = video.width() / image.video_width.max(1) as f32;
        let scale_y = video.height() / image.video_height.max(1) as f32;
        let rect = egui::Rect::from_min_size(
            egui::pos2(
                video.min.x + image.x as f32 * scale_x,
                video.min.y + image.y as f32 * scale_y,
            ),
            egui::vec2(image.width as f32 * scale_x, image.height as f32 * scale_y),
        );
        ui.painter().image(
            texture.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }

    /// Put the current file's path on the clipboard.
    fn copy_current_path(&mut self) {
        let Some(path) = self.queue.get(self.queue_index) else {
            return;
        };
        let text = path.display().to_string();
        self.egui_ctx.copy_text(text.clone());
        self.flash(crate::utils::i18n::fill(
            "Copied path: {}",
            &[crate::utils::i18n::raw(&text)],
        ));
    }

    fn open_jump(&mut self) {
        self.jump_text = format_time(self.player.sync().position());
        self.show_jump = true;
        self.jump_focus = true;
    }

    fn jump_to_typed_time(&mut self) {
        let Some(position) = parse_time(&self.jump_text) else {
            self.flash(tr!("Type a time like 1:23 or 0:01:23"));
            self.jump_focus = true;
            return;
        };
        let duration = self
            .player
            .info()
            .map(|info| info.duration)
            .unwrap_or_default();
        let target = if duration.is_zero() {
            position
        } else {
            position.min(duration)
        };
        self.player.seek(target);
        self.show_jump = false;
        self.flash(crate::utils::i18n::fill(
            "Jump to {}",
            &[&format_time(target)],
        ));
    }

    fn set_language(&mut self, language: Language) {
        self.settings.language = language;
        crate::utils::i18n::set(language);
        self.settings.save();
        self.flash(crate::utils::i18n::fill(
            "Language: {}",
            &[language.native()],
        ));
    }

    fn set_night_mode(&mut self, on: bool) {
        self.night_mode = on;
        self.player.set_night_mode(on);
        self.settings.night_mode = on;
        self.settings.save();
        self.flash(if on {
            tr!("Night mode on")
        } else {
            tr!("Night mode off")
        });
    }

    fn sleep_at_end_of_file(&mut self) {
        self.sleep_at = None;
        self.sleep_end_of_file = true;
        self.flash(tr!("Sleep timer: pause at end of file"));
    }

    fn cancel_sleep_timer(&mut self) {
        self.sleep_at = None;
        self.sleep_end_of_file = false;
        self.status = tr!("Sleep timer off");
        let message = self.status.clone();
        self.flash(message);
    }

    fn set_shuffle(&mut self, on: bool) {
        self.shuffle = on;
        self.settings.shuffle = on;
        self.settings.save();
        self.flash(if on {
            tr!("Playlist shuffle on")
        } else {
            tr!("Playlist shuffle off")
        });
    }

    fn set_repeat_all(&mut self, on: bool) {
        self.repeat_all = on;
        self.settings.repeat_all = on;
        self.settings.save();
        self.flash(if on {
            tr!("Repeat all on")
        } else {
            tr!("Repeat all off")
        });
    }

    /// Jump to the next or previous chapter start.
    fn jump_chapter(&mut self, forward: bool) {
        let Some(info) = self.player.info() else {
            return;
        };
        if info.chapters.is_empty() {
            self.status = tr!("No chapters in this file");
            return;
        }
        let position = self.player.sync().position();
        let margin = Duration::from_millis(500);
        let target = if forward {
            info.chapters
                .iter()
                .map(|chapter| chapter.start)
                .find(|start| *start > position + margin)
        } else {
            info.chapters
                .iter()
                .rev()
                .map(|chapter| chapter.start)
                .find(|start| *start + margin < position)
        };
        match target {
            Some(start) => {
                self.player.seek(start);
                self.flash(format!("Chapter {}", format_time(start)));
            }
            None => {
                self.status = if forward {
                    tr!("Last chapter")
                } else {
                    tr!("First chapter")
                }
                .to_string();
            }
        }
    }

    fn set_audio_device(&mut self, device: Option<String>) {
        match self.player.set_audio_device(device.clone()) {
            Ok(()) => {
                self.settings.audio_device = device;
                self.settings.save();
                let name = self
                    .player
                    .audio_device_name()
                    .map(str::to_string)
                    .unwrap_or_else(|| tr!("System default"));
                self.status = crate::utils::i18n::fill("Audio output: {}", &[&name]);
                logger::info(&self.status);
            }
            Err(error) => {
                logger::warn(&format!("audio output: {error}"));
                self.status = crate::utils::i18n::fill(
                    "Cannot change audio output: {}",
                    &[&error.to_string()],
                );
            }
        }
        self.flash(self.status.clone());
    }

    fn set_ab_a(&mut self) {
        let pos = self.player.sync().position();
        self.ab_a = Some(pos);
        // Keep the decode thread's window in sync the moment both points exist.
        if let Some(b) = self.ab_b {
            self.player.set_ab_loop(Some((pos.min(b), pos.max(b))));
        }
        self.status = crate::utils::i18n::fill("A-B: point A set ({})", &[&format_time(pos)]);
        self.flash(self.status.clone());
    }
    fn set_ab_b(&mut self) {
        let pos = self.player.sync().position();
        self.ab_b = Some(pos);
        if let Some(a) = self.ab_a {
            self.player.set_ab_loop(Some((a.min(pos), a.max(pos))));
        }
        self.status = crate::utils::i18n::fill("A-B: point B set ({})", &[&format_time(pos)]);
        self.flash(self.status.clone());
    }
    fn clear_ab(&mut self) {
        self.ab_a = None;
        self.ab_b = None;
        self.player.set_ab_loop(None);
        self.status = tr!("A-B loop cleared");
        self.flash(self.status.clone());
    }

    fn add_bookmark(&mut self) {
        let pos = self.player.sync().position();
        if !self.bookmarks.contains(&pos) {
            self.bookmarks.push(pos);
            self.bookmarks.sort();
        }
        self.status = crate::utils::i18n::fill("Bookmark added at {}", &[&format_time(pos)]);
        self.save_current_playback_history();
    }

    fn clear_bookmarks(&mut self) {
        self.bookmarks.clear();
        self.save_current_playback_history();
        self.status = tr!("Bookmarks cleared for this file");
        self.flash(self.status.clone());
    }

    fn save_current_playback_history(&mut self) {
        let Some(info) = self.player.info() else {
            return;
        };
        let path = PathBuf::from(&info.path);
        self.remember_file_preferences(&path, info.audio_track);
        // A finished file starts over next time: storing the end position would
        // reopen it at a point where nothing is left to play.
        let mut position = self.player.sync().position();
        let watched = self.player.sync().ended()
            || (!info.duration.is_zero() && position >= info.duration.mul_f64(0.95));
        if watched {
            self.library.mark_finished(&path);
        }
        if self.player.sync().ended()
            || (!info.duration.is_zero() && position + Duration::from_secs(2) >= info.duration)
        {
            position = Duration::ZERO;
        }
        self.last_history_position = position;
        self.settings.set_playback_history(
            &path,
            position,
            &self.bookmarks,
            self.player.playback_speed(),
            self.player.volume(),
        );
        self.settings.resume_path = Some(path);
        self.settings.resume_secs = position.as_secs_f64();
        self.settings.save();
        self.last_history_save = std::time::Instant::now();
    }

    fn open_url_dialog(&mut self) {
        self.show_open_url = true;
    }

    fn open_url(&mut self) {
        let url = self.open_url_text.trim().to_string();
        if url.is_empty() {
            return;
        }
        self.show_open_url = false;
        self.open_path(PathBuf::from(url));
    }

    fn save_playlist(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Playlist", &["m3u"])
            .save_file()
        {
            if let Ok(mut f) = std::fs::File::create(&path) {
                use std::io::Write;
                for p in &self.queue {
                    let _ = writeln!(f, "{}", p.display());
                }
                self.status = crate::utils::i18n::fill("Playlist saved: {}", &[&file_name(&path)]);
            }
        }
    }

    fn load_playlist(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Playlist", &["m3u", "m3u8", "pls", "xspf", "cue"])
            .pick_file()
        {
            let Ok(content) = std::fs::read_to_string(&path) else {
                return;
            };
            let Some(playlist) = crate::utils::playlist::parse(&path, &content) else {
                self.status =
                    crate::utils::i18n::fill("Unknown playlist format: {}", &[&file_name(&path)]);
                return;
            };
            let files: Vec<PathBuf> = playlist
                .entries
                .into_iter()
                .filter(|p| is_remote_source(p) || p.is_file())
                .collect();
            if !files.is_empty() {
                self.queue = files;
                self.queue_index = 0;
                if let Some(first) = self.queue.first().cloned() {
                    self.load_path(first);
                }
                self.status = crate::utils::i18n::fill(
                    "Playlist: {} file(s)",
                    &[&self.queue.len().to_string()],
                );
            }
        }
    }

    // -------------------------------------------------------------- playlist

    /// Receive interactive opens even while the window is hidden in the tray.
    fn poll_forwarded_files(&mut self) {
        if self.forward_poll.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.forward_poll = std::time::Instant::now();
        let forwarded = crate::utils::instance::take_forwarded();
        let Some(first) =
            append_forwarded_sources(&mut self.queue, &mut self.queue_index, forwarded)
        else {
            return;
        };
        self.close_when_finished = false;
        self.pan = egui::Vec2::ZERO;
        self.secondary_subtitles = Subtitles::empty();
        self.occluded = false;
        if let Some(window) = &self.window {
            window.set_visible(true);
            window.set_minimized(false);
            window.focus_window();
            window.request_redraw();
        }
        self.load_path(first);
    }

    fn add_files(&mut self) {
        let mut dialog = rfd::FileDialog::new().add_filter("Video", VIDEO_EXTENSIONS);
        if let Some(dir) = self.settings.last_dir.clone().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(paths) = dialog.pick_files() else {
            return;
        };
        let was_empty = self.queue.is_empty();
        for path in paths {
            if !self.queue.contains(&path) {
                self.queue.push(path);
            }
        }
        if was_empty {
            self.queue_index = 0;
            if let Some(first) = self.queue.first().cloned() {
                self.load_path(first);
                return;
            }
        }
        self.status =
            crate::utils::i18n::fill("Playlist: {} file(s)", &[&self.queue.len().to_string()]);
    }

    fn next_file(&mut self) {
        if self.queue.is_empty() {
            self.status = tr!("End of playlist").to_string();
            return;
        }
        let next = if self.shuffle && self.queue.len() > 1 {
            Some(self.random_other_index())
        } else if self.queue_index + 1 < self.queue.len() {
            Some(self.queue_index + 1)
        } else if self.repeat_all {
            Some(0)
        } else {
            None
        };
        match next {
            Some(index) => {
                self.queue_index = index;
                let path = self.queue[index].clone();
                self.load_path(path);
            }
            None => self.status = tr!("End of playlist").to_string(),
        }
    }

    fn previous_file(&mut self) {
        if self.queue.is_empty() {
            self.status = tr!("Start of playlist").to_string();
            return;
        }
        let previous = if self.shuffle && self.queue.len() > 1 {
            Some(self.random_other_index())
        } else if self.queue_index > 0 {
            Some(self.queue_index - 1)
        } else if self.repeat_all {
            Some(self.queue.len() - 1)
        } else {
            None
        };
        match previous {
            Some(index) => {
                self.queue_index = index;
                let path = self.queue[index].clone();
                self.load_path(path);
            }
            None => self.status = tr!("Start of playlist").to_string(),
        }
    }

    /// A random row that is not the current one.
    fn random_other_index(&self) -> usize {
        if self.queue.len() <= 1 {
            return self.queue_index;
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.subsec_nanos() as usize)
            .unwrap_or(0);
        let mut index = nanos % self.queue.len();
        if index == self.queue_index {
            index = (index + 1) % self.queue.len();
        }
        index
    }

    /// Drop a playlist row. Removing the row that is playing moves on to the
    /// next one so the player does not keep a file the list no longer has.
    fn remove_queue_entry(&mut self, index: usize) {
        if index >= self.queue.len() {
            return;
        }
        let was_current = index == self.queue_index;
        self.queue.remove(index);
        if self.queue.is_empty() {
            self.queue_index = 0;
        } else if index < self.queue_index {
            self.queue_index -= 1;
        } else if was_current {
            self.queue_index = self.queue_index.min(self.queue.len() - 1);
            let path = self.queue[self.queue_index].clone();
            self.load_path(path);
            return;
        }
        self.status =
            crate::utils::i18n::fill("Playlist: {} file(s)", &[&self.queue.len().to_string()]);
    }

    /// Move a row, keeping the marker on the loaded file.
    fn move_queue_entry(&mut self, from: usize, to: usize) {
        if from >= self.queue.len() || to >= self.queue.len() || from == to {
            return;
        }
        let item = self.queue.remove(from);
        self.queue.insert(to, item);
        if self.queue_index == from {
            self.queue_index = to;
        } else if from < self.queue_index && to >= self.queue_index {
            self.queue_index -= 1;
        } else if from > self.queue_index && to <= self.queue_index {
            self.queue_index += 1;
        }
    }

    fn apply_playlist_action(&mut self, action: PlaylistAction) {
        match action {
            PlaylistAction::Play(index) => {
                if let Some(path) = self.queue.get(index).cloned() {
                    self.queue_index = index;
                    self.load_path(path);
                }
            }
            PlaylistAction::Remove(index) => self.remove_queue_entry(index),
            PlaylistAction::MoveUp(index) => {
                if index > 0 {
                    self.move_queue_entry(index, index - 1);
                }
            }
            PlaylistAction::MoveDown(index) => self.move_queue_entry(index, index + 1),
            PlaylistAction::Add => self.add_files(),
            PlaylistAction::Save => self.save_playlist(),
            PlaylistAction::Load => self.load_playlist(),
            PlaylistAction::Clear => {
                self.queue.clear();
                self.queue_index = 0;
                self.status = tr!("Playlist cleared").to_string();
            }
        }
    }

    /// The playlist side panel. Every change is deferred so the rows can borrow
    /// the queue while they are drawn.
    fn playlist_panel(&mut self, ctx: &egui::Context) {
        if !self.show_playlist || self.mini {
            return;
        }
        let entries = self.queue.clone();
        let accent = self.accent();
        let mut actions: Vec<PlaylistAction> = Vec::new();
        let mut close = false;
        let mut drop_move: Option<(usize, usize)> = None;
        let panel = egui::SidePanel::right("playlist_panel")
            .resizable(true)
            .default_width(280.0)
            .min_width(210.0)
            .frame(egui::Frame::none().fill(theme::panel()).inner_margin(8.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(format!("{} ({})", tr!("Playlist"), entries.len()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button(tr!("Close")).clicked() {
                            close = true;
                        }
                    });
                });
                ui.separator();
                if entries.is_empty() {
                    ui.label(
                        egui::RichText::new(tr!("No files in the playlist.")).color(theme::muted()),
                    );
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let mut rows: Vec<egui::Rect> = Vec::new();
                        let (_, dropped) =
                            ui.dnd_drop_zone::<usize, _>(egui::Frame::none(), |ui| {
                                for (index, path) in entries.iter().enumerate() {
                                    let id = ui.id().with(("playlist_row", index));
                                    let response = ui.dnd_drag_source(id, index, |ui| {
                                        ui.horizontal(|ui| {
                                            let name =
                                                crate::utils::text::for_ui(&source_name(path));
                                            let row = ui
                                                .selectable_label(
                                                    index == self.queue_index,
                                                    format!("{}. {name}", index + 1),
                                                )
                                                .on_hover_text(path.display().to_string());
                                            if row.clicked() {
                                                actions.push(PlaylistAction::Play(index));
                                            }
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .small_button("✕")
                                                        .on_hover_text(tr!("Remove"))
                                                        .clicked()
                                                    {
                                                        actions.push(PlaylistAction::Remove(index));
                                                    }
                                                    if ui
                                                        .add_enabled(
                                                            index + 1 < entries.len(),
                                                            egui::Button::new("↓").small(),
                                                        )
                                                        .on_hover_text(tr!("Move down"))
                                                        .clicked()
                                                    {
                                                        actions
                                                            .push(PlaylistAction::MoveDown(index));
                                                    }
                                                    if ui
                                                        .add_enabled(
                                                            index > 0,
                                                            egui::Button::new("↑").small(),
                                                        )
                                                        .on_hover_text(tr!("Move up"))
                                                        .clicked()
                                                    {
                                                        actions.push(PlaylistAction::MoveUp(index));
                                                    }
                                                },
                                            );
                                        });
                                    });
                                    rows.push(response.response.rect);
                                }
                                if egui::DragAndDrop::has_any_payload(ui.ctx()) {
                                    if let Some(pos) = ui.ctx().pointer_interact_pos() {
                                        let y = rows
                                            .iter()
                                            .find(|rect| pos.y < rect.center().y)
                                            .map(|rect| rect.top())
                                            .or_else(|| rows.last().map(|rect| rect.bottom()))
                                            .unwrap_or(0.0);
                                        let left = rows.first().map(|r| r.left()).unwrap_or(0.0);
                                        let right = rows.first().map(|r| r.right()).unwrap_or(0.0);
                                        ui.painter().hline(
                                            left..=right,
                                            y,
                                            egui::Stroke::new(2.0_f32, accent),
                                        );
                                    }
                                }
                            });
                        if let (Some(dragged), Some(pos)) =
                            (dropped, ui.ctx().pointer_interact_pos())
                        {
                            let mut target = rows.len();
                            for (index, rect) in rows.iter().enumerate() {
                                if pos.y < rect.center().y {
                                    target = index;
                                    break;
                                }
                            }
                            if target > *dragged {
                                target -= 1;
                            }
                            if target != *dragged {
                                drop_move = Some((*dragged, target));
                            }
                        }
                    });
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(self.shuffle, tr!("Shuffle"))
                        .on_hover_text(tr!("Play the list in random order"))
                        .clicked()
                    {
                        let shuffle = !self.shuffle;
                        self.set_shuffle(shuffle);
                    }
                    if ui
                        .selectable_label(self.repeat_all, tr!("Repeat all"))
                        .on_hover_text(tr!("Wrap around instead of stopping"))
                        .clicked()
                    {
                        let repeat = !self.repeat_all;
                        self.set_repeat_all(repeat);
                    }
                    if ui.small_button(tr!("Add files...")).clicked() {
                        actions.push(PlaylistAction::Add);
                    }
                    if ui.small_button(tr!("Save...")).clicked() {
                        actions.push(PlaylistAction::Save);
                    }
                    if ui.small_button(tr!("Load...")).clicked() {
                        actions.push(PlaylistAction::Load);
                    }
                    if ui
                        .add_enabled(!entries.is_empty(), egui::Button::new(tr!("Clear")).small())
                        .clicked()
                    {
                        actions.push(PlaylistAction::Clear);
                    }
                });
            });
        self.playlist_rect = panel.response.rect;
        if close {
            self.show_playlist = false;
        }
        for action in actions {
            self.apply_playlist_action(action);
        }
        if let Some((from, to)) = drop_move {
            self.move_queue_entry(from, to);
        }
    }

    /// Open a file or folder dropped onto the window.
    fn open_dropped(&mut self, path: PathBuf) {
        self.close_when_finished = false;
        if path.is_dir() {
            let mut files = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&path) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .map(|e| VIDEO_EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
                            .unwrap_or(false)
                    {
                        files.push(p);
                    }
                }
            }
            files.sort();
            if files.is_empty() {
                self.status = format!("No video files in {}", path.display());
                return;
            }
            self.queue = files;
            self.queue_index = 0;
            if let Some(first) = self.queue.first().cloned() {
                self.load_path(first);
            }
            self.status =
                crate::utils::i18n::fill("Playlist: {} file(s)", &[&self.queue.len().to_string()]);
            return;
        }
        self.open_path(path);
    }

    /// Open a file picked or dropped by hand: it becomes the playlist.
    fn open_path(&mut self, path: PathBuf) {
        // Anything opened from inside the window is an interactive session: it
        // keeps the window open when the file ends.
        self.close_when_finished = false;
        self.pan = egui::Vec2::ZERO;
        self.secondary_subtitles = Subtitles::empty();
        match self.queue.iter().position(|queued| *queued == path) {
            Some(index) => self.queue_index = index,
            None => {
                self.queue = vec![path.clone()];
                self.queue_index = 0;
            }
        }
        self.load_path(path);
    }

    fn load_path(&mut self, path: PathBuf) {
        self.save_current_playback_history();
        logger::info(&format!("opening {}", path.display()));
        match self.player.open(path.clone()) {
            Ok(()) => {
                self.selected_audio_track = None;
                self.switch_primary_subtitles(PrimarySubtitleSource::Off);
                if let Some(gfx) = self.gfx.as_mut() {
                    self.texture.clear(&mut gfx.egui_renderer);
                }
                self.source_frame = None;
                self.adjusted.clear();
                if self.player.is_opening() {
                    self.status = tr!("Connecting...");
                } else {
                    self.finish_open(path);
                }
            }
            Err(e) => {
                logger::error(&format!("open failed: {e}"));
                self.status = crate::utils::i18n::fill("Cannot open file: {}", &[&e.to_string()]);
            }
        }
    }

    fn apply_network_options(&mut self) {
        let options = crate::player::network::NetworkOptions {
            auto_reconnect: self.preferences.auto_reconnect,
            buffer_seconds: self.preferences.buffer_seconds,
            timeout_seconds: self.preferences.timeout_seconds,
        };
        if self.player.network_options() != options {
            self.player.set_network_options(options);
        }
    }

    fn update_media_controls(&mut self) {
        if let Some(session) = &mut self.media_session {
            session.set_enabled(self.settings.media_keys);
        }
        let smtc = self
            .media_session
            .as_ref()
            .is_some_and(|session| session.is_enabled());
        self.media_keys
            .set_enabled(self.settings.media_keys && !smtc);
    }

    fn poll_media_session(&mut self) {
        use crate::utils::windows_integration::MediaCommand;
        let commands = self
            .media_session
            .as_mut()
            .map(|session| session.poll())
            .unwrap_or_default();
        for command in commands {
            match command {
                MediaCommand::Play => {
                    if !self.player.sync().is_playing() {
                        self.player.toggle_play();
                    }
                }
                MediaCommand::Pause => self.player.pause(),
                MediaCommand::Stop => self.player.stop(),
                MediaCommand::Next => self.next_file(),
                MediaCommand::Previous => self.previous_file(),
                MediaCommand::Seek(position) => self.player.seek(position),
            }
        }
        let info = self.player.info();
        if let Some(session) = &mut self.media_session {
            let title = info
                .as_ref()
                .map(|info| source_name(std::path::Path::new(&info.path)))
                .unwrap_or_default();
            session.update(
                &title,
                self.player.sync().position(),
                self.player.sync().duration(),
                self.player.sync().is_playing(),
            );
        }
    }

    fn network_label(&self) -> Option<String> {
        use crate::player::network::NetworkStatus;
        match self.player.network_status() {
            NetworkStatus::Idle | NetworkStatus::Playing { .. } => None,
            NetworkStatus::Connecting => Some(tr!("Connecting...")),
            NetworkStatus::Buffering {
                buffered_seconds,
                target_seconds,
            } => Some(format!(
                "{} {:.1} / {} s",
                tr!("Buffering"),
                buffered_seconds,
                target_seconds
            )),
            NetworkStatus::Reconnecting {
                attempt,
                max_attempts,
                delay_seconds,
                error,
            } => Some(format!(
                "{} {}/{} ({} s): {}",
                tr!("Reconnecting"),
                attempt,
                max_attempts,
                delay_seconds,
                error
            )),
            NetworkStatus::Failed(error) => {
                Some(format!("{}: {}", tr!("Network playback failed"), error))
            }
        }
    }

    fn preferences_window(&mut self, ctx: &egui::Context) {
        if !self.show_preferences {
            return;
        }
        let mut open = self.show_preferences;
        let mut changed = false;
        let mut defaults = false;
        egui::Window::new(tr!("Playback preferences"))
            .open(&mut open)
            .default_width(440.0)
            .show(ctx, |ui| {
                ui.label(tr!("Preferred audio languages"));
                changed |= ui
                    .text_edit_singleline(&mut self.preferences.preferred_audio)
                    .changed();
                ui.label(tr!("Preferred subtitle languages"));
                changed |= ui
                    .text_edit_singleline(&mut self.preferences.preferred_subtitle)
                    .changed();
                ui.label(tr!(
                    "Language codes in priority order, e.g. fa,en. Used for new videos."
                ));
                ui.separator();
                changed |= ui
                    .checkbox(
                        &mut self.preferences.auto_reconnect,
                        tr!("Reconnect network streams"),
                    )
                    .changed();
                ui.horizontal(|ui| {
                    ui.label(tr!("Network buffer (seconds)"));
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.preferences.buffer_seconds)
                                .range(1..=30),
                        )
                        .changed();
                });
                ui.horizontal(|ui| {
                    ui.label(tr!("Network timeout (seconds)"));
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.preferences.timeout_seconds)
                                .range(2..=60),
                        )
                        .changed();
                });
                if ui.button(tr!("Default apps...")).clicked() {
                    defaults = true;
                }
            });
        self.show_preferences = open;
        if changed {
            self.preferences.save();
            self.apply_network_options();
        }
        if defaults {
            self.status = match crate::utils::windows_integration::open_default_apps() {
                Ok(()) => tr!(
                    "File associations registered. Choose MH3 Video Player in Windows Settings."
                ),
                Err(error) => error.to_string(),
            };
        }
    }

    fn remember_file_preferences(&mut self, path: &std::path::Path, audio_track: usize) {
        let subtitle = if let Some(ordinal) = self.sub_source {
            SubtitleChoice::Internal(ordinal)
        } else if let Some(path) = &self.subtitles.path {
            SubtitleChoice::External(path.clone())
        } else {
            SubtitleChoice::Off
        };
        self.preferences.remember(
            path.to_path_buf(),
            FilePreferences {
                audio_track: self.selected_audio_track.unwrap_or(audio_track),
                subtitle,
                subtitle_delay_ms: self.subtitle_delay_ms,
                audio_delay_ms: self.audio_delay_ms,
            },
        );
    }

    fn restore_file_preferences(&mut self, path: &std::path::Path) {
        let saved = self.preferences.files.get(path).cloned();
        let Some(info) = self.player.info() else {
            return;
        };
        let audio_track = saved
            .as_ref()
            .map(|file| file.audio_track)
            .filter(|ordinal| {
                info.audio_tracks
                    .iter()
                    .any(|track| track.ordinal == *ordinal)
            })
            .or_else(|| {
                self.preferences
                    .preferred_audio
                    .split(',')
                    .find_map(|language| {
                        info.audio_tracks
                            .iter()
                            .find(|track| language_matches(language, &track.language))
                            .map(|track| track.ordinal)
                    })
            });
        self.selected_audio_track = audio_track;
        if let Some(ordinal) = audio_track {
            self.player.set_audio_track(ordinal);
        }
        self.subtitle_delay_ms = saved
            .as_ref()
            .map(|file| file.subtitle_delay_ms)
            .unwrap_or(self.settings.subtitle_delay_ms);
        self.audio_delay_ms = saved
            .as_ref()
            .map(|file| file.audio_delay_ms)
            .unwrap_or(self.settings.audio_delay_ms);
        self.player.sync().set_audio_delay(self.audio_delay_ms);
        if let Some(file) = saved {
            match file.subtitle {
                SubtitleChoice::Off => {
                    self.switch_primary_subtitles(PrimarySubtitleSource::Off);
                    return;
                }
                SubtitleChoice::Internal(ordinal)
                    if info
                        .subtitle_tracks
                        .iter()
                        .any(|track| track.ordinal == ordinal && track.supported) =>
                {
                    self.switch_primary_subtitles(PrimarySubtitleSource::Internal(ordinal));
                    return;
                }
                SubtitleChoice::External(path) if path.is_file() => {
                    self.load_subtitles(&path);
                    return;
                }
                _ => {}
            }
        }
        if let Some(ordinal) = self
            .preferences
            .preferred_subtitle
            .split(',')
            .find_map(|language| {
                info.subtitle_tracks
                    .iter()
                    .find(|track| track.supported && language_matches(language, &track.language))
                    .map(|track| track.ordinal)
            })
        {
            self.switch_primary_subtitles(PrimarySubtitleSource::Internal(ordinal));
            return;
        }
        if !is_remote_source(path) {
            self.load_sibling_subtitles(path);
        }
        if self.subtitles.is_empty() {
            if let Some(track) = info.subtitle_tracks.iter().find(|track| track.supported) {
                self.switch_primary_subtitles(PrimarySubtitleSource::Internal(track.ordinal));
            }
        }
    }

    fn finish_open(&mut self, path: PathBuf) {
        if let Some(info) = self.player.info() {
            logger::info(&format!(
                "{}: {}x{} {}, {} audio track(s) {}, {} subtitle track(s), {:.2} fps",
                source_name(&path),
                info.width,
                info.height,
                info.video_codec,
                info.audio_tracks.len(),
                info.audio_codec,
                info.subtitle_tracks.len(),
                info.frame_rate
            ));
        }
        let info = self.player.info();
        if let Some(info) = info {
            self.status = format!(
                "{} * {} * {} * {}",
                format_size(info.width, info.height),
                format_time(info.duration),
                if info.video_codec.is_empty() {
                    info.audio_codec.clone()
                } else {
                    info.video_codec.clone()
                },
                if is_remote_source(&path) {
                    "Network stream".to_string()
                } else {
                    format_bytes(std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0))
                },
            );
        } else {
            self.status = crate::utils::i18n::fill("Opened: {}", &[&path.display().to_string()]);
        }
        if let Some(window) = &self.window {
            window.set_title(&format!("{} - MH3 Video Player", source_name(&path)));
        }
        self.settings.push_recent(&path);
        self.settings.save();
        self.advanced_from = None;
        self.restore_file_preferences(&path);
        // Resume from last position for this file.
        self.ab_a = None;
        self.ab_b = None;
        self.player.set_ab_loop(None);
        let history = self.settings.playback_history_for(&path);
        self.bookmarks = history
            .as_ref()
            .map(|entry| entry.bookmarks.clone())
            .unwrap_or_default();
        // Restore how this file was last watched before resuming.
        if let Some(entry) = history.as_ref() {
            if (entry.speed - 1.0).abs() > 0.001 {
                self.player.set_speed(entry.speed);
                logger::info(&format!("file speed {:.2}x", entry.speed));
            }
            if (entry.volume - self.player.volume()).abs() > 0.001 {
                self.player.set_volume(entry.volume);
                logger::info(&format!("file volume {:.0}%", entry.volume * 100.0));
            }
        }
        let resume_position = history.map(|entry| entry.position).or_else(|| {
            (self.settings.resume_path.as_ref() == Some(&path)
                && self.settings.resume_secs.is_finite()
                && self.settings.resume_secs > 1.0)
                .then(|| std::time::Duration::from_secs_f64(self.settings.resume_secs))
        });
        let duration = self
            .player
            .info()
            .map(|info| info.duration)
            .unwrap_or_default();
        // Skip the last two seconds: resuming there would show only the
        // closing frames and immediately end the file again.
        if let Some(pos) = resume_position.filter(|position| {
            *position > Duration::from_secs(1)
                && (duration.is_zero() || *position + Duration::from_secs(2) < duration)
        }) {
            self.player.seek(pos);
            logger::info(&format!("resumed at {}", format_time(pos)));
            self.status = crate::utils::i18n::fill("{} (resumed)", &[&self.status]);
        }
        self.last_history_save = std::time::Instant::now();
    }

    // ------------------------------------------------------------------- UI

    /// The picked accent, shared by the waveform, seek bar, slider fill, menu
    /// highlights and accent text so one choice retints the whole surface.
    fn accent(&self) -> egui::Color32 {
        if self.settings.rgb_cycle {
            return color::cycle_accent(
                self.started.elapsed().as_secs_f64(),
                self.settings.rgb_speed,
            );
        }
        let [r, g, b, a] = self.settings.waveform_color;
        egui::Color32::from_rgba_unmultiplied(r, g, b, a)
    }

    fn build_ui(&mut self, ctx: &egui::Context) {
        // The theme and accent drive every widget; restyle only when they move.
        let accent = self.accent();
        if self.style_key != Some((self.settings.theme, accent)) {
            theme::apply(ctx, self.settings.theme, accent);
            self.style_key = Some((self.settings.theme, accent));
        }
        // Windows paints the caption above the client area, so the skin reaches
        // it through the window manager rather than through egui.
        if self.caption_theme != Some(self.settings.theme) {
            if let Some(window) = &self.window {
                let palette = self.settings.theme.palette();
                caption::apply(
                    window,
                    palette.panel,
                    palette.text,
                    palette.border,
                    palette.dark,
                );
            }
            self.caption_theme = Some(self.settings.theme);
        }
        if self.settings.rgb_cycle {
            // Keep the hue moving even when a paused video asks for no frames.
            ctx.request_repaint();
        }
        // A seek/loop invalidates images whose duration was inferred on the old
        // timeline. The engine also filters events from previous sources.
        self.refresh_bitmap_generation(self.player.subtitle_generation());
        for event in self.player.drain_subtitles() {
            match event.image {
                Some(image) => {
                    // A seek can finish between the epoch read and the drain.
                    self.refresh_bitmap_generation(event.timeline);
                    cache_bitmap_cue(&mut self.bitmap_cues, (event.start, event.end, image));
                }
                None => self.subtitles.push_cue(event.start, event.end, event.text),
            }
        }
        // Rebuilt below from the bars that are actually drawn this frame; the
        // subtitle overlay uses `last_bottom_inset` (measured on the previous
        // frame) because the bars have not been laid out yet at this point.
        self.last_bottom_inset = std::mem::replace(&mut self.bottom_inset, 0.0);
        let sync = self.player.sync();
        let snapshot = sync.snapshot();
        let info = self.player.info();
        let has_file = info.is_some();
        let playing = snapshot.playing;

        // Sleep timer: pause at the deadline or when the file ends.
        if let Some(at) = self.sleep_at {
            if std::time::Instant::now() >= at {
                self.sleep_at = None;
                self.player.pause();
                // If the file happened to end at the same moment, remember it so
                // the playlist does not start the next one after the timer fired.
                if snapshot.ended {
                    self.advanced_from = info.as_ref().map(|entry| entry.path.clone());
                }
                self.flash("Sleep timer: paused");
            }
        }
        if self.sleep_end_of_file && snapshot.ended {
            self.sleep_end_of_file = false;
            self.player.pause();
            // Keep the queue where it is: "at end of file" means stop here.
            self.advanced_from = info.as_ref().map(|entry| entry.path.clone());
            self.flash("Sleep timer: paused");
        }

        // Keep the display awake while a video actually plays.
        let active = has_file && playing;
        if active != self.awake {
            crate::utils::instance::keep_awake(active);
            self.awake = active;
        }

        // Periodic checkpoint: only while something actually moves, so a paused
        // player stops rewriting the settings file.
        if has_file
            && self.last_history_save.elapsed() >= Duration::from_secs(10)
            && snapshot.position.abs_diff(self.last_history_position) >= Duration::from_secs(1)
        {
            self.save_current_playback_history();
        }

        // Subtitle line for this position, owned so the closures below can still
        // borrow `self` mutably.
        let subtitle_line = self
            .subtitles
            .text_at(snapshot.position, self.subtitle_delay_ms)
            .map(|line| line.to_string());
        // The translation track sits above the primary line.
        let secondary_line = self
            .secondary_subtitles
            .text_at(snapshot.position, self.secondary_delay_ms)
            .map(|line| line.to_string());
        // Bitmap subtitle (PGS, VobSub) covering this position, if any.
        let bitmap_at = subtitle_position(snapshot.position, self.subtitle_delay_ms);
        self.bitmap_cues
            .retain(|(_, end, _)| end.saturating_add(Duration::from_secs(5)) > bitmap_at);
        let bitmap_line = bitmap_subtitle_at(&self.bitmap_cues, bitmap_at, self.subtitles.enabled);

        let preview_time = self.control_bar.preview_position(snapshot.duration);
        let preview_path = info.as_ref().map(|entry| entry.path.clone());
        let preview_frame = match (preview_path, preview_time) {
            (Some(path), Some(time)) => self.previews.frame_at(&path, time),
            _ => None,
        };
        self.control_bar.set_preview(ctx, preview_frame);

        // Walk the playlist when a file ends. Looping one file is the decode
        // thread's job, so only advance when looping is off.
        if snapshot.ended && !sync.is_looping() {
            let current = info.as_ref().map(|entry| entry.path.clone());
            if current.is_some() && self.advanced_from != current {
                self.advanced_from = current;
                if self.repeat_all && self.queue.len() == 1 {
                    // Repeat-all with a single row restarts that file.
                    if let Some(path) = self.queue.first().cloned() {
                        self.load_path(path);
                    }
                } else if self.queue.len() > 1 {
                    self.next_file();
                } else if self.close_when_finished {
                    // Nothing follows the command-line file: close like a
                    // command-line player instead of leaving an idle window.
                    self.exit_requested = true;
                }
            }
        }

        // In fullscreen the chrome hides with the control bar and comes back on
        // pointer motion, like other players; windowed mode keeps it always on.
        let chrome_visible = !self.interaction.fullscreen
            || controls_visible(
                ctx,
                playing,
                self.started.elapsed().as_secs_f64(),
                self.interaction.controls_until,
                self.control_bar.is_interacting(),
            );

        // ---- menu bar ----
        // The mini layout drops the menu bar entirely; only the video and a
        // slim control strip remain.
        let chrome_visible = chrome_visible && !self.mini;
        let _ = egui::TopBottomPanel::top("menu_bar")
            .frame(egui::Frame::none().fill(theme::panel()).inner_margin(6.0))
            .show_animated(ctx, chrome_visible, |ui| {
                egui::menu::bar(ui, |ui| {
                    ui.rtl_menu(tr!("File"), |ui| {
                        if ui.button(shortcut_label(&self.bindings, "Open file", Action::OpenFile)).clicked() {
                            ui.close_menu();
                            self.pick_file();
                        }
                        if ui.button(tr!("Open URL...")).clicked() {
                            ui.close_menu();
                            self.open_url_dialog();
                        }
                        let has_current = self.queue.get(self.queue_index).is_some();
                        if ui
                            .add_enabled(has_current, egui::Button::new(tr!("Copy file path")))
                            .clicked()
                        {
                            ui.close_menu();
                            self.copy_current_path();
                        }
                        ui.rtl_menu(tr!("Screenshots"), |ui| {
                            if ui.button(tr!("Choose folder...")).clicked() {
                                ui.close_menu();
                                self.pick_screenshot_dir();
                            }
                            if ui
                                .add_enabled(
                                    self.settings.screenshot_dir.is_some(),
                                    egui::Button::new(tr!("Save next to the video")),
                                )
                                .clicked()
                            {
                                ui.close_menu();
                                self.reset_screenshot_dir();
                            }
                            if let Some(dir) = &self.settings.screenshot_dir {
                                ui.label(
                                    egui::RichText::new(dir.display().to_string())
                                        .color(theme::muted())
                                        .small(),
                                );
                            }
                        });
                        if ui.button(tr!("Add files to playlist...")).clicked() {
                            ui.close_menu();
                            self.add_files();
                        }
                        if ui.button(tr!("Save playlist...")).clicked() {
                            ui.close_menu();
                            self.save_playlist();
                        }
                        if ui.button(tr!("Load playlist...")).clicked() {
                            ui.close_menu();
                            self.load_playlist();
                        }
                        ui.separator();
                        let recent: Vec<PathBuf> = self.player.playlist().to_vec();
                        if recent.is_empty() {
                            ui.add_enabled(false, egui::Button::new(tr!("No recent files")));
                        } else {
                            ui.rtl_menu(tr!("Recent"), |ui| {
                                for path in recent.iter().rev().take(10) {
                                    if ui
                                        .button(crate::utils::text::for_ui(&source_name(path)))
                                        .clicked()
                                    {
                                        ui.close_menu();
                                        self.open_path(path.clone());
                                    }
                                }
                            });
                        }
                        ui.separator();
                        let in_queue = self.queue.len() > 1;
                        if ui
                            .add_enabled(in_queue, egui::Button::new(shortcut_label(&self.bindings, "Previous file", Action::Previous)))
                            .clicked()
                        {
                            ui.close_menu();
                            self.previous_file();
                        }
                        if ui
                            .add_enabled(in_queue, egui::Button::new(shortcut_label(&self.bindings, "Next file", Action::Next)))
                            .clicked()
                        {
                            ui.close_menu();
                            self.next_file();
                        }
                        if in_queue && ui.button(tr!("Clear playlist")).clicked() {
                            self.queue.truncate(self.queue_index + 1);
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui.button(tr!("Exit")).clicked() {
                            self.exit_requested = true;
                            ui.close_menu();
                        }
                    });

                    ui.rtl_menu(tr!("Playback"), |ui| {
                        let label = if playing {
                            shortcut_label(&self.bindings, "Pause", Action::PlayPause)
                        } else {
                            shortcut_label(&self.bindings, "Play", Action::PlayPause)
                        };
                        if ui.button(label).clicked() {
                            self.player.toggle_play();
                            ui.close_menu();
                        }
                        if ui.button(tr!("Stop")).clicked() {
                            self.player.stop();
                            ui.close_menu();
                        }
                        let mut looping = sync.is_looping();
                        if ui.checkbox(&mut looping, shortcut_label(&self.bindings, "Loop", Action::Loop)).changed() {
                            self.player.sync().set_looping(looping);
                            self.settings.looping = looping;
                        }
                        ui.separator();
                        ui.rtl_menu(tr!("A-B loop"), |ui| {
                            if ui.button(tr!("Set point A")).clicked() {
                                self.set_ab_a();
                                ui.close_menu();
                            }
                            if ui.button(tr!("Set point B")).clicked() {
                                self.set_ab_b();
                                ui.close_menu();
                            }
                            if ui.button(tr!("Clear")).clicked() {
                                self.clear_ab();
                                ui.close_menu();
                            }
                            if let (Some(a), Some(b)) = (self.ab_a, self.ab_b) {
                                ui.label(crate::utils::i18n::fill(
                                    "A {}  B {}",
                                    &[&format_time(a), &format_time(b)],
                                ));
                            }
                        });
                        ui.separator();
                        for (label, delta) in [
                            ("Back 10s", -10.0),
                            ("Forward 10s", 10.0),
                        ] {
                            if ui.button(tr!(label)).clicked() {
                                self.player.seek_relative(delta);
                                ui.close_menu();
                            }
                        }
                        ui.rtl_menu(tr!("Speed"), |ui| {
                            for s in [0.25f32, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0] {
                                if ui
                                    .selectable_label(
                                        (self.player.sync().speed() - s).abs() < 0.001,
                                        format!("{s:.2}x"),
                                    )
                                    .clicked()
                                {
                                    self.player.set_speed(s);
                                    ui.close_menu();
                                }
                            }
                        });
                        ui.separator();
                        let has_chapters =
                            info.as_ref().is_some_and(|info| !info.chapters.is_empty());
                        ui.rtl_menu(tr!("Chapters"), |ui| {
                            if !has_chapters {
                                ui.label(tr!("No chapters in this file"));
                            }
                            if let Some(info) = info.as_ref() {
                                let position = snapshot.position;
                                for chapter in &info.chapters {
                                    let title = if chapter.title.is_empty() {
                                        format_time(chapter.start)
                                    } else {
                                        crate::utils::text::for_ui(&chapter.title)
                                    };
                                    let current = position >= chapter.start
                                        && (chapter.end.is_zero() || position < chapter.end);
                                    if ui.selectable_label(current, title).clicked() {
                                        self.player.seek(chapter.start);
                                        ui.close_menu();
                                    }
                                }
                            }
                        });
                        ui.rtl_menu(tr!("Sleep timer"), |ui| {
                            for minutes in [15u32, 30, 45, 60, 90] {
                                if ui.button(format!("{minutes} minutes")).clicked() {
                                    self.set_sleep_minutes(minutes);
                                    ui.close_menu();
                                }
                            }
                            if ui.button(tr!("At end of file")).clicked() {
                                self.sleep_at_end_of_file();
                                ui.close_menu();
                            }
                            if ui
                                .add_enabled(
                                    self.sleep_at.is_some() || self.sleep_end_of_file,
                                    egui::Button::new(tr!("Off")),
                                )
                                .clicked()
                            {
                                self.cancel_sleep_timer();
                                ui.close_menu();
                            }
                        });
                        ui.separator();
                        if ui.button(tr!("Add bookmark")).clicked() {
                            self.add_bookmark();
                            ui.close_menu();
                        }
                        ui.checkbox(&mut self.show_bookmarks, tr!("Bookmarks window"));
                        ui.separator();
                        let mut shuffle = self.shuffle;
                        if ui
                            .checkbox(&mut shuffle, tr!("Shuffle playlist"))
                            .on_hover_text(tr!("Play the list in random order"))
                            .changed()
                        {
                            self.set_shuffle(shuffle);
                        }
                        let mut repeat = self.repeat_all;
                        if ui
                            .checkbox(&mut repeat, tr!("Repeat playlist"))
                            .on_hover_text(tr!("Wrap around instead of stopping"))
                            .changed()
                        {
                            self.set_repeat_all(repeat);
                        }
                    });

                    ui.rtl_menu(tr!("Video"), |ui| {
                        ui.rtl_menu(tr!("Video fit"), |ui| {
                            for (label, fit) in [
                                ("Fit (keep aspect)", VideoFit::Fit),
                                ("Stretch", VideoFit::Stretch),
                                ("Fill (crop)", VideoFit::Fill),
                            ] {
                                if ui
                                    .selectable_label(self.video_fit == fit, tr!(label))
                                    .clicked()
                                {
                                    self.set_video_fit(fit);
                                    ui.close_menu();
                                }
                            }
                        });
                        ui.rtl_menu(tr!("Rotation / Flip"), |ui| self.orientation_menu(ui));
                        ui.rtl_menu(tr!("Adjustments"), |ui| self.adjustments_menu(ui));
                        ui.separator();
                        ui.rtl_menu(tr!("Frame rate limit"), |ui| {
                            self.fps_limit_menu(ui, info.as_ref().map(|i| i.frame_rate))
                        });
                        let mut hardware = self.hardware_decoding;
                        if ui
                            .checkbox(&mut hardware, tr!("Hardware decoding (D3D11)"))
                            .on_hover_text(tr!(
                                "Applies to the next file. Falls back to software when the GPU or codec is unsupported."
                            ))
                            .changed()
                        {
                            self.hardware_decoding = hardware;
                            self.player.set_hardware_decoding(hardware);
                            self.settings.hardware_decoding = hardware;
                            self.settings.save();
                            self.flash(if hardware {
                                "Hardware decoding: on (next file)"
                            } else {
                                "Hardware decoding: off (next file)"
                            });
                        }
                        let mut deinterlace = self.deinterlace;
                        if ui
                            .checkbox(&mut deinterlace, tr!("Deinterlace"))
                            .on_hover_text(
                                "Blend interlaced lines. Useful for DVD, TS and other \
                                 interlaced sources; leave off for progressive video.",
                            )
                            .changed()
                        {
                            self.deinterlace = deinterlace;
                            self.player.set_deinterlace(deinterlace);
                            self.settings.deinterlace = deinterlace;
                            self.settings.save();
                            self.flash(if deinterlace {
                                "Deinterlace on"
                            } else {
                                "Deinterlace off"
                            });
                        }
                        ui.separator();
                        if ui.button(shortcut_label(&self.bindings, "Save frame as image", Action::Screenshot)).clicked() {
                            ui.close_menu();
                            self.save_frame();
                        }
                    });

                    ui.rtl_menu(tr!("Audio"), |ui| {
                        if ui.button(shortcut_label(&self.bindings, "Mute", Action::Mute)).clicked() {
                            self.player.toggle_mute();
                            ui.close_menu();
                        }
                        if let Some(info) = info.as_ref() {
                            if info.audio_tracks.len() > 1 {
                                ui.rtl_menu(tr!("Audio track"), |ui| {
                                    for track in &info.audio_tracks {
                                        if ui
                                            .selectable_label(
                                                info.audio_track == track.ordinal,
                                                track_label(track),
                                            )
                                            .clicked()
                                        {
                                            self.selected_audio_track = Some(track.ordinal);
                self.player.set_audio_track(track.ordinal);
                                            ui.close_menu();
                                        }
                                    }
                                });
                            }
                        }
                        let output_menu = ui.rtl_menu(tr!("Audio output"), |ui| {
                            if ui
                                .selectable_label(
                                    self.settings.audio_device.is_none(),
                                    tr!("System default"),
                                )
                                .clicked()
                            {
                                self.set_audio_device(None);
                                ui.close_menu();
                            }
                            for device in self.audio_devices.clone() {
                                let response = ui.selectable_label(
                                    self.settings.audio_device.as_deref() == Some(&device.id),
                                    crate::utils::text::for_ui(&device.name),
                                );
                                if response.clone().on_hover_text(&device.id).clicked() {
                                    self.set_audio_device(Some(device.id));
                                    ui.close_menu();
                                }
                            }
                            ui.separator();
                            if ui.button(tr!("Refresh devices")).clicked() {
                                self.audio_devices = Player::output_devices();
                            }
                            if !self.player.has_audio_device() {
                                ui.label(tr!("No audio output is active"));
                            }
                        });
                        if output_menu.response.clicked() {
                            self.audio_devices = Player::output_devices();
                        }
                        ui.rtl_menu(tr!("Channel layout"), |ui| {
                            for mode in ChannelMode::ALL {
                                if ui
                                    .radio(self.channel_mode == mode, tr!(mode.label()))
                                    .clicked()
                                {
                                    self.set_channel_mode(mode);
                                    ui.close_menu();
                                }
                            }
                        });
                        ui.rtl_menu(tr!("Audio delay"), |ui| {
                            if ui.button("-100 ms").clicked() {
                                self.set_audio_delay(self.audio_delay_ms - 100);
                            }
                            if ui.button("+100 ms").clicked() {
                                self.set_audio_delay(self.audio_delay_ms + 100);
                            }
                            if ui.button(tr!("Reset")).clicked() {
                                self.set_audio_delay(0);
                            }
                            let sign = if self.audio_delay_ms >= 0 { "+" } else { "" };
                            ui.label(format!("{sign}{} ms", self.audio_delay_ms));
                        });
                        ui.separator();
                        ui.rtl_menu(tr!("Audio tone"), |ui| {
                            for preset in Equalizer::ALL {
                                if ui
                                    .radio(self.equalizer == preset, tr!(preset.label()))
                                    .clicked()
                                {
                                    self.set_equalizer(preset);
                                }
                            }
                            ui.separator();
                            let mut night = self.night_mode;
                            if ui
                                .checkbox(&mut night, tr!("Night mode"))
                                .on_hover_text(tr!(
                                    "Compress loud peaks so quiet dialogue stays audible"
                                ))
                                .changed()
                            {
                                self.set_night_mode(night);
                            }
                        });
                        let mut normalize = self.normalize_audio;
                        if ui
                            .checkbox(&mut normalize, tr!("Audio normalization"))
                            .on_hover_text(
                                "Even out quiet dialogue and loud passages. Takes a \
                                 moment to settle after switching.",
                            )
                            .changed()
                        {
                            self.normalize_audio = normalize;
                            self.player.set_normalize(normalize);
                            self.settings.normalize_audio = normalize;
                            self.settings.save();
                            self.flash(if normalize {
                                "Audio normalization on"
                            } else {
                                "Audio normalization off"
                            });
                        }
                    });

                    ui.rtl_menu(tr!("Subtitles"), |ui| {
                        if ui.button(tr!("Subtitle transcript")).clicked() {
                            self.subtitle_tools.transcript_open = true; ui.close_menu();
                        }
                        if ui.button(tr!("Synchronize subtitles...")).clicked() {
                            self.subtitle_tools.sync_open = true; ui.close_menu();
                        }
                        if ui.button(tr!("Generate subtitles locally...")).clicked() {
                            self.subtitle_tools.transcription_open = true; ui.close_menu();
                        }
                        ui.separator();
                        if ui.button(tr!("Load subtitles...")).clicked() {
                            ui.close_menu();
                            self.pick_subtitles();
                        }
                        if ui.button(tr!("Load second subtitles...")).clicked() {
                            ui.close_menu();
                            self.pick_secondary_subtitles();
                        }
                        if ui.button(tr!("Download subtitles from URL...")).clicked() {
                            ui.close_menu();
                            self.show_subtitle_url = true;
                        }
                        if ui.button(tr!("Search subtitles online…")).clicked() {
                            ui.close_menu();
                            self.show_opensubtitles = true;
                        }
                        if ui
                            .add_enabled(
                                !self.secondary_subtitles.is_empty(),
                                egui::Button::new(tr!("Clear second subtitles")),
                            )
                            .clicked()
                        {
                            self.secondary_subtitles = Subtitles::empty();
                            ui.close_menu();
                        }
                        let mut enabled = self.subtitles.enabled;
                        let loaded = !self.subtitles.is_empty() || self.sub_source.is_some();
                        if ui
                            .add_enabled(
                                loaded,
                                egui::Checkbox::new(&mut enabled, shortcut_label(&self.bindings, "Show subtitles", Action::Subtitles)),
                            )
                            .changed()
                        {
                            self.subtitles.enabled = enabled;
                        }
                        ui.separator();
                        ui.label(tr!("Position"));
                        ui.horizontal(|ui| {
                            if ui.button(tr!("Lower")).clicked() {
                                self.set_subtitle_offset(self.subtitle_offset - 0.03);
                            }
                            if ui.button(tr!("Higher")).clicked() {
                                self.set_subtitle_offset(self.subtitle_offset + 0.03);
                            }
                            if ui.button(tr!("Reset")).clicked() {
                                self.set_subtitle_offset(0.0);
                            }
                        });
                        let offset_keys = [Action::SubtitleUp, Action::SubtitleDown]
                            .into_iter()
                            .map(|action| self.bindings.label(action))
                            .filter(|keys| !keys.is_empty())
                            .collect::<Vec<_>>()
                            .join(" / ");
                        ui.label(
                            egui::RichText::new(format!("{}   {}", crate::utils::i18n::fill(
                                "Offset: {}%",
                                &[&format!("{:.0}", self.subtitle_offset * 100.0)],
                            ), offset_keys))
                            .color(theme::muted())
                            .small(),
                        );
                        ui.separator();
                        ui.label(tr!("Timing"));
                        ui.horizontal(|ui| {
                            if ui.button("−100 ms").clicked() {
                                self.set_subtitle_delay(self.subtitle_delay_ms - 100);
                            }
                            if ui.button("+100 ms").clicked() {
                                self.set_subtitle_delay(self.subtitle_delay_ms + 100);
                            }
                            if ui.button(tr!("Reset")).clicked() {
                                self.set_subtitle_delay(0);
                            }
                        });
                        let sign = if self.subtitle_delay_ms >= 0 { "+" } else { "" };
                        ui.label(
                            egui::RichText::new(crate::utils::i18n::fill(
                                "Delay: {} ms  (G / H)",
                                &[&format!("{sign}{}", self.subtitle_delay_ms)],
                            ))
                            .color(theme::muted())
                            .small(),
                        );
                        ui.separator();
                        ui.label(tr!("Size"));
                        ui.horizontal(|ui| {
                            if ui.button(tr!("Smaller")).clicked() {
                                self.set_subtitle_scale(self.subtitle_scale - 0.1);
                            }
                            if ui.button(tr!("Larger")).clicked() {
                                self.set_subtitle_scale(self.subtitle_scale + 0.1);
                            }
                            if ui.button(tr!("Reset")).clicked() {
                                self.set_subtitle_scale(1.0);
                            }
                        });
                        ui.label(
                            egui::RichText::new(crate::utils::i18n::fill(
                                "Scale: {}%  (Z / X)",
                                &[&format!("{:.0}", self.subtitle_scale * 100.0)],
                            ))
                            .color(theme::muted())
                            .small(),
                        );
                        ui.separator();
                        ui.rtl_menu(tr!("Appearance"), |ui| {
                            let mut changed = false;
                            ui.horizontal(|ui| {
                                ui.label(tr!("Text color"));
                                changed |= ui
                                    .color_edit_button_srgba_unmultiplied(
                                        &mut self.settings.subtitle_color,
                                    )
                                    .changed();
                            });
                            changed |= ui
                                .add(
                                    egui::Slider::new(
                                        &mut self.settings.subtitle_background,
                                        0.0..=1.0,
                                    )
                                    .text(tr!("Background opacity")),
                                )
                                .changed();
                            changed |= ui
                                .checkbox(&mut self.settings.subtitle_outline, tr!("Text outline"))
                                .changed();
                            if ui.button(tr!("Reset appearance")).clicked() {
                                self.settings.subtitle_color = [255; 4];
                                self.settings.subtitle_background = 0.65;
                                self.settings.subtitle_outline = true;
                                changed = true;
                            }
                            if changed {
                                self.appearance_settings_dirty = true;
                            }
                        });
                        if let Some(info) = info.as_ref() {
                            if !info.subtitle_tracks.is_empty() {
                                ui.rtl_menu(tr!("Internal tracks"), |ui| {
                                    for track in &info.subtitle_tracks {
                                        let mut name = subtitle_track_label(track);
                                        if !track.supported {
                                            name.push_str(&tr!("  (bitmap, unsupported)"));
                                        }
                                        let active = self.sub_source == Some(track.ordinal);
                                        if ui.selectable_label(active, name).clicked() {
                                            self.switch_primary_subtitles(
                                                PrimarySubtitleSource::Internal(track.ordinal),
                                            );
                                            self.status = crate::utils::i18n::fill(
                                                "Subtitles: track {}",
                                                &[&(track.ordinal + 1).to_string()],
                                            );
                                            ui.close_menu();
                                        }
                                    }
                                    if ui
                                        .selectable_label(
                                            self.sub_source.is_none() && self.subtitles.is_empty(),
                                            tr!("Off"),
                                        )
                                        .clicked()
                                    {
                                        self.switch_primary_subtitles(PrimarySubtitleSource::Off);
                                        ui.close_menu();
                                    }
                                });
                            }
                        }
                        let label = match (self.subtitles.path.as_ref(), self.sub_source) {
                            (Some(path), _) => crate::utils::i18n::raw_fill(
                                "{} ({} lines)",
                                &[&file_name(path), &self.subtitles.len().to_string()],
                            ),
                            (None, Some(ordinal)) => crate::utils::i18n::raw_fill(
                                "internal track {} ({} cues)",
                                &[
                                    &(ordinal + 1).to_string(),
                                    &self.subtitles.len().to_string(),
                                ],
                            ),
                            (None, None) => crate::utils::i18n::raw("no subtitles").to_string(),
                        };
                        ui.label(
                            egui::RichText::new(crate::utils::text::for_ui(&label))
                                .color(theme::muted())
                                .small(),
                        );
                    });

                    ui.rtl_menu(tr!("View"), |ui| {
                        if ui.button(shortcut_label(&self.bindings, "Fullscreen", Action::Fullscreen)).clicked() {
                            self.toggle_fullscreen();
                            ui.close_menu();
                        }
                        let mut aot = self.always_on_top;
                        if ui.checkbox(&mut aot, tr!("Always on top")).changed() {
                            self.set_always_on_top(aot);
                        }
                        if ui.button(shortcut_label(&self.bindings, "Mini player", Action::Mini)).clicked() {
                            self.toggle_mini();
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui.button(tr!("Go to time…")).clicked() {
                            self.open_jump();
                            ui.close_menu();
                        }
                        if ui.button(tr!("Watch history…")).clicked() {
                            self.show_history = true;
                            ui.close_menu();
                        }
                        if ui.button(tr!("Playback preferences")).clicked() {
                            self.show_preferences = true; ui.close_menu();
                        }
                        if ui.button(tr!("Media library...")).clicked() {
                            self.open_library();
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui
                            .button(tr!("Appearance & themes..."))
                            .on_hover_text(tr!(
                                "Accent color, RGB lighting and the shape of every button"
                            ))
                            .clicked()
                        {
                            ui.close_menu();
                            self.show_appearance = true;
                        }
                        ui.rtl_menu(tr!("Language"), |ui| {
                            let mut chosen = self.settings.language;
                            for language in crate::utils::i18n::Language::ALL {
                                if ui
                                    .radio(chosen == language, language.native_shaped())
                                    .clicked()
                                {
                                    chosen = language;
                                    ui.close_menu();
                                }
                            }
                            if chosen != self.settings.language {
                                self.set_language(chosen);
                            }
                        });
                        ui.separator();
                        ui.checkbox(&mut self.show_stats, shortcut_label(&self.bindings, "Playback statistics", Action::Statistics));
                        ui.checkbox(&mut self.show_media_info, tr!("Media information"));
                        if ui
                            .checkbox(&mut self.show_playlist, shortcut_label(&self.bindings, "Playlist panel", Action::Playlist))
                            .changed()
                        {
                            self.status = crate::utils::i18n::fill("Playlist: {} file(s)", &[&self.queue.len().to_string()]);
                        }
                    });

                    ui.rtl_menu(tr!("Help"), |ui| {
                        ui.checkbox(&mut self.show_shortcuts, shortcut_label(&self.bindings, "Keyboard shortcuts", Action::Shortcuts));
                        if ui.button(tr!("Check for updates...")).clicked() {
                            self.check_updates();
                            ui.close_menu();
                        }
                        if ui.button(tr!("About")).clicked() {
                            self.show_about = true;
                            ui.close_menu();
                        }
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new("MH3 Video Player")
                                .color(theme::muted())
                                .small(),
                        );
                    });
                });
            });

        // ---- playlist panel ----
        self.playlist_panel(ctx);

        // ---- video area ----
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(theme::video_bg()))
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                let mut picture_rect: Option<egui::Rect> = None;
                let mut drag_uv =
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                let mut drag_rect = rect;
                if let Some(tex) = self.texture.id() {
                    let (vw, vh) = self.texture.size();
                    if vw > 0 && vh > 0 {
                        let avail = rect.size();
                        let rotated = self.rotation == 90 || self.rotation == 270;
                        let (cw, ch) = if rotated {
                            (vh as f32, vw as f32)
                        } else {
                            (vw as f32, vh as f32)
                        };
                        let (image_rect, mut uv) = match self.video_fit {
                            VideoFit::Fit => {
                                let scale = (avail.x / cw).min(avail.y / ch).max(0.0001);
                                let size = egui::vec2(cw * scale, ch * scale);
                                (
                                    egui::Rect::from_center_size(rect.center(), size),
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                )
                            }
                            VideoFit::Stretch => (
                                rect,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                            ),
                            VideoFit::Fill => {
                                let scale = (avail.x / cw).max(avail.y / ch).max(0.0001);
                                let draw = egui::vec2(cw * scale, ch * scale);
                                let uv_w = (avail.x / draw.x).clamp(0.0, 1.0);
                                let uv_h = (avail.y / draw.y).clamp(0.0, 1.0);
                                (
                                    rect,
                                    egui::Rect::from_center_size(
                                        egui::pos2(0.5, 0.5),
                                        egui::vec2(uv_w, uv_h),
                                    ),
                                )
                            }
                        };
                        // Zoom: show a smaller UV window.
                        let z = self.zoom.clamp(0.25, 8.0);
                        if (z - 1.0).abs() > 0.001 {
                            uv = egui::Rect::from_center_size(
                                uv.center(),
                                egui::vec2(uv.width() / z, uv.height() / z),
                            );
                        }
                        // Pan: slide the visible window inside the frame.
                        if self.pan != egui::Vec2::ZERO {
                            uv = uv.translate(self.pan);
                        }
                        uv = clamp_uv(uv);
                        drag_uv = uv;
                        drag_rect = image_rect;
                        picture_rect = Some(image_rect);
                        draw_video_textured(
                            ui.painter(),
                            tex,
                            image_rect,
                            uv,
                            self.rotation,
                            self.flip_h,
                            self.flip_v,
                        );
                    }
                } else if let Some(status) = self.network_label() {
                    controls::empty_state(ui, "Network stream", &status);
                } else if has_file {
                    controls::empty_state(ui, "Loading...", "Decoding the first frame");
                } else {
                    controls::empty_state(
                        ui,
                        "Drop a video here",
                        &shortcut_label(&self.bindings, "Open file", Action::OpenFile),
                    );
                }

                // Buffering remains visible when fullscreen chrome is hidden.
                if self.source_frame.is_some() {
                    if let Some(status) = self.network_label() {
                        controls::overlay_badge(ui.painter(), rect, &status);
                    }
                }
                // Overlays
                let painter = ui.painter();
                if has_file && !playing && !snapshot.ended {
                    controls::overlay_badge(painter, rect, "Paused");
                }
                if snapshot.ended {
                    controls::overlay_badge(painter, rect, "End of file");
                }

                // Bitmap subtitles draw first, as images over the picture.
                if let (Some(video), Some(image)) = (picture_rect, bitmap_line) {
                    self.draw_bitmap_subtitle(ui, video, &image);
                }

                // Subtitles sit on the picture itself, not on the letterbox.
                if let (Some(video), Some(line)) = (picture_rect, secondary_line.as_deref()) {
                    controls::subtitle_overlay(
                        ui.painter(),
                        video,
                        self.last_bottom_inset,
                        (self.subtitle_offset + 0.15).min(0.85),
                        self.subtitle_scale * 0.9,
                        controls::SubtitleStyle {
                            color: self.settings.subtitle_color,
                            background: self.settings.subtitle_background,
                            outline: self.settings.subtitle_outline,
                        },
                        line,
                    );
                }
                if let (Some(video), Some(line)) = (picture_rect, subtitle_line.as_deref()) {
                    controls::subtitle_overlay(
                        ui.painter(),
                        video,
                        self.last_bottom_inset,
                        self.subtitle_offset,
                        self.subtitle_scale,
                        controls::SubtitleStyle {
                            color: self.settings.subtitle_color,
                            background: self.settings.subtitle_background,
                            outline: self.settings.subtitle_outline,
                        },
                        line,
                    );
                }

                // On-screen display (volume, speed, ...) fading out in the
                // top-left corner over the picture.
                if let Some(video) = picture_rect {
                    let now = std::time::Instant::now();
                    if now < self.osd_until && !self.osd_text.is_empty() {
                        let left = (self.osd_until - now).as_millis() as f32 / 1200.0;
                        controls::osd_overlay(ui.painter(), video, &self.osd_text, left);
                    }
                }

                // Click on the picture toggles play/pause (single click).
                let response = ui.interact(
                    rect,
                    ui.id().with("video_surface"),
                    egui::Sense::click_and_drag(),
                );
                // Drag the picture while zoomed in, the way a map is moved.
                if response.dragged()
                    && self.zoom > 1.001
                    && drag_rect.width() > 0.0
                    && drag_rect.height() > 0.0
                {
                    let delta = response.drag_delta();
                    let max = egui::vec2(
                        ((1.0 - drag_uv.width()) * 0.5).max(0.0),
                        ((1.0 - drag_uv.height()) * 0.5).max(0.0),
                    );
                    self.pan -= egui::vec2(
                        delta.x / drag_rect.width() * drag_uv.width(),
                        delta.y / drag_rect.height() * drag_uv.height(),
                    );
                    self.pan.x = self.pan.x.clamp(-max.x, max.x);
                    self.pan.y = self.pan.y.clamp(-max.y, max.y);
                }
                if response.clicked() && has_file {
                    self.player.toggle_play();
                }
                if response.double_clicked() {
                    self.toggle_fullscreen();
                }
                self.video_context_menu(&response, has_file, playing);
                if response.secondary_clicked() {
                    self.interaction.controls_until = self.started.elapsed().as_secs_f64() + 2.5;
                }
                if response.hovered() {
                    let cursor = response.hover_pos();
                    if self.interaction.last_cursor != cursor {
                        self.interaction.last_cursor = cursor;
                        self.interaction.controls_until =
                            self.started.elapsed().as_secs_f64() + 2.5;
                    }
                }
            });

        // ---- control bar ----
        // Keep the bar present for any active control interaction. This is
        // separate from pointer motion so a slow drag cannot hide its widget
        // before the release frame is processed. Windowed mode always shows the
        // bar; only fullscreen hides it together with the rest of the chrome.
        let show_bar = bar_visible(
            self.interaction.fullscreen,
            controls_visible(
                ctx,
                playing,
                self.started.elapsed().as_secs_f64(),
                self.interaction.controls_until,
                self.control_bar.is_interacting(),
            ),
        );
        if !show_bar {
            self.control_bar.reset_waveform();
        }
        // In fullscreen the pointer hides with the controls, like a cinema
        // player, and comes back on any movement.
        if !show_bar && self.interaction.fullscreen {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }

        if self.mini {
            // Compact strip: play/pause, position and the way back out.
            let panel = egui::TopBottomPanel::bottom("mini_controls")
                .frame(
                    egui::Frame::none()
                        .fill(theme::panel())
                        .inner_margin(egui::Margin::symmetric(10.0, 6.0)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let glyph = if playing {
                            controls::icons::PAUSE
                        } else {
                            controls::icons::PLAY
                        };
                        if controls::icon_button(
                            ui,
                            glyph,
                            14.0,
                            &shortcut_label(&self.bindings, "Play / pause", Action::PlayPause),
                        )
                        .clicked()
                        {
                            self.player.toggle_play();
                        }
                        ui.label(
                            egui::RichText::new(format!(
                                "{} / {}",
                                format_time(snapshot.position),
                                format_time(snapshot.duration)
                            ))
                            .color(theme::muted())
                            .small(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(tr!("Restore"))
                                .on_hover_text(shortcut_label(
                                    &self.bindings,
                                    "Back to the full player",
                                    Action::Mini,
                                ))
                                .clicked()
                            {
                                self.toggle_mini();
                            }
                        });
                    });
                });
            self.bottom_inset += panel.response.rect.height();
        } else if show_bar {
            let panel = egui::TopBottomPanel::bottom("controls")
                .frame(
                    egui::Frame::none()
                        .fill(theme::panel())
                        .inner_margin(egui::Margin::symmetric(14.0, 10.0)),
                )
                .show(ctx, |ui| {
                    if ui.rect_contains_pointer(ui.max_rect()) {
                        self.interaction.controls_until =
                            self.started.elapsed().as_secs_f64() + 2.5;
                    }
                    let name = info
                        .as_ref()
                        .map(|i| source_name(std::path::Path::new(&i.path)))
                        .unwrap_or_default();
                    // The bar draws left to right, so a Persian file name needs
                    // the shaping and bidi pass to read correctly.
                    let name = crate::utils::text::for_ui(&name);
                    let state = ControlState {
                        bindings: &self.bindings,
                        position: snapshot.position,
                        duration: snapshot.duration,
                        playing,
                        volume: self.player.volume(),
                        muted: self.player.muted(),
                        speed: sync.speed(),
                        looping: sync.is_looping(),
                        file_name: if has_file { Some(&name) } else { None },
                        audio: info.as_ref().map(|i| i.has_audio).unwrap_or(false),
                        audio_waveform: self.player.audio_waveform(),
                        waveform_color: self.accent(),
                        theme: self.settings.theme,
                        ab_loop: match (self.ab_a, self.ab_b) {
                            (Some(a), Some(b)) if a != b => Some((a.min(b), a.max(b))),
                            _ => None,
                        },
                    };
                    let actions = self.control_bar.show(ui, &state);
                    for action in actions {
                        match action {
                            ControlAction::Toggle => self.player.toggle_play(),
                            ControlAction::SeekRelative(d) => {
                                self.player.seek_relative(d);
                                let pos = self.player.sync().position();
                                self.flash(format!("Seek {}", format_time(pos)));
                            }
                            ControlAction::SeekTo(t) => {
                                self.player.seek(t);
                                self.flash(format!("Seek {}", format_time(t)));
                            }
                            ControlAction::Volume(v) => {
                                self.player.set_volume(v);
                                self.flash(volume_label(self.player.muted(), v));
                            }
                            ControlAction::ToggleMute => {
                                self.player.toggle_mute();
                                self.flash(volume_label(self.player.muted(), self.player.volume()));
                            }
                            ControlAction::Speed(s) => {
                                self.player.set_speed(s);
                                self.flash(format!("Speed {:.2}x", s));
                            }
                            ControlAction::ToggleLoop => self.toggle_loop(),
                            ControlAction::Fullscreen => self.toggle_fullscreen(),
                        }
                    }
                });
            self.bottom_inset += panel.response.rect.height();
        }

        // ---- status bar ----
        let status_panel = egui::TopBottomPanel::bottom("status")
            .frame(
                egui::Frame::none()
                    .fill(theme::root())
                    .inner_margin(egui::Margin::symmetric(14.0, 4.0)),
            )
            .show_animated(ctx, chrome_visible, |ui| {
                ui.horizontal(|ui| {
                    let raw_status = self.network_label().unwrap_or_else(|| self.status.clone());
                    let status = if crate::utils::text::is_shaped(&raw_status) {
                        raw_status
                    } else {
                        crate::utils::text::for_ui(&raw_status)
                    };
                    ui.label(egui::RichText::new(status).color(theme::muted()).small());
                    if let Some(at) = self.sleep_at {
                        let remaining = at.saturating_duration_since(std::time::Instant::now());
                        let secs = remaining.as_secs();
                        ui.label(
                            egui::RichText::new(crate::utils::i18n::fill(
                                "Sleep {}:{}",
                                &[&format!("{:02}", secs / 60), &format!("{:02}", secs % 60)],
                            ))
                            .color(self.accent())
                            .small(),
                        );
                    } else if self.sleep_end_of_file {
                        ui.label(
                            egui::RichText::new(tr!("Sleep at end"))
                                .color(self.accent())
                                .small(),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(info) = info.as_ref() {
                            // The frame on screen, as a number and as a
                            // timestamp: the number comes from the picture's
                            // own pts, so it stays right after a seek.
                            let frame = sync
                                .frame_pts()
                                .map(|pts| {
                                    format!(
                                        "frame {}  *  {:.3}s  *  ",
                                        (pts.as_secs_f64() * info.frame_rate).round() as u64,
                                        pts.as_secs_f64()
                                    )
                                })
                                .unwrap_or_default();
                            let queue = if self.queue.len() > 1 {
                                format!("{}/{}  *  ", self.queue_index + 1, self.queue.len())
                            } else {
                                String::new()
                            };
                            let fps_label = match self.settings.fps_limit {
                                0 => format!("{} fps", info.frame_rate.round() as u32),
                                limit => format!(
                                    "{} fps (limit {limit})",
                                    info.frame_rate.round() as u32
                                ),
                            };
                            ui.label(
                                egui::RichText::new(format!(
                                    "{}{}  *  {}  *  {}{}",
                                    queue,
                                    format_size(info.width, info.height),
                                    fps_label,
                                    frame,
                                    info.audio_codec
                                ))
                                .color(theme::muted())
                                .small(),
                            );
                        }
                    });
                });
            });
        self.bottom_inset += status_panel.map_or(0.0, |p| p.response.rect.height());

        // ---- stats window ----
        if self.show_stats {
            egui::Window::new(tr!("Playback statistics"))
                .open(&mut self.show_stats)
                .default_width(300.0)
                .show(ctx, |ui| {
                    egui::Grid::new("stats_grid")
                        .num_columns(2)
                        .spacing([16.0, 6.0])
                        .show(ui, |ui| {
                            let rows: Vec<(String, String)> = if let Some(info) = info.as_ref() {
                                let audio = self.player.has_audio_device();
                                vec![
                                    ("File".into(), source_name(std::path::Path::new(&info.path))),
                                    ("Resolution".into(), format_size(info.width, info.height)),
                                    ("Duration".into(), format_time(info.duration)),
                                    ("Frame rate".into(), format!("{:.2}", info.frame_rate)),
                                    ("Video codec".into(), info.video_codec.clone()),
                                    (
                                        "Audio codec".into(),
                                        if info.audio_codec.is_empty() {
                                            "none".into()
                                        } else {
                                            info.audio_codec.clone()
                                        },
                                    ),
                                    (
                                        "Audio device".into(),
                                        if audio {
                                            self.player
                                                .audio_device_name()
                                                .unwrap_or("active")
                                                .into()
                                        } else {
                                            "unavailable".into()
                                        },
                                    ),
                                    (
                                        "Audio track".into(),
                                        if info.audio_tracks.len() > 1 {
                                            format!(
                                                "{} / {}",
                                                info.audio_track + 1,
                                                info.audio_tracks.len()
                                            )
                                        } else {
                                            "-".into()
                                        },
                                    ),
                                    (
                                        "Subtitles".into(),
                                        match self.subtitles.path.as_ref() {
                                            Some(path) => format!(
                                                "{} ({} lines{})",
                                                file_name(path),
                                                self.subtitles.len(),
                                                if self.subtitles.enabled {
                                                    ""
                                                } else {
                                                    ", hidden"
                                                }
                                            ),
                                            None => "none".into(),
                                        },
                                    ),
                                    ("Position".into(), format_time(snapshot.position)),
                                    ("Speed".into(), format!("{:.2}x", sync.speed())),
                                    (
                                        "Frame".into(),
                                        match sync.frame_pts() {
                                            Some(pts) => ((pts.as_secs_f64() * info.frame_rate)
                                                .round()
                                                as u64)
                                                .to_string(),
                                            None => "-".into(),
                                        },
                                    ),
                                    (
                                        "Frame pts".into(),
                                        match sync.frame_pts() {
                                            Some(pts) => format!("{:.3}s", pts.as_secs_f64()),
                                            None => "-".into(),
                                        },
                                    ),
                                ]
                            } else {
                                vec![("File".into(), "-".into())]
                            };
                            for (k, v) in rows {
                                ui.label(egui::RichText::new(k).color(theme::muted()));
                                ui.label(crate::utils::text::for_ui(&v));
                                ui.end_row();
                            }
                        });
                });
        }

        self.shortcut_editor
            .show(ctx, &mut self.show_shortcuts, &mut self.bindings);
        self.preferences_window(ctx);

        if self.show_appearance {
            // A window, not a menu entry: egui closes menus when the color
            // picker popup takes the click, which made the picker unusable.
            let mut open = self.show_appearance;
            egui::Window::new(tr!("Appearance"))
                .open(&mut open)
                .resizable(false)
                .collapsible(false)
                .default_width(380.0)
                .min_width(340.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(tr!("Interface language"));
                        let mut chosen = self.settings.language;
                        egui::ComboBox::from_id_source("language_combo")
                            .selected_text(chosen.native_shaped())
                            .show_ui(ui, |ui| {
                                for language in Language::ALL {
                                    ui.selectable_value(
                                        &mut chosen,
                                        language,
                                        language.native_shaped(),
                                    );
                                }
                            });
                        if chosen != self.settings.language {
                            self.set_language(chosen);
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(tr!(
                        "Accent color for the waveform, seek bar, volume and menus."
                    ));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if ui
                            .color_edit_button_srgba_unmultiplied(&mut self.settings.waveform_color)
                            .on_hover_text(tr!("Click to pick a color"))
                            .changed()
                        {
                            // A fixed pick turns the animated mode back off.
                            self.settings.rgb_cycle = false;
                            self.settings.save();
                        }
                        if ui.button(tr!("Reset")).clicked() {
                            self.settings.waveform_color =
                                crate::utils::settings::Settings::default().waveform_color;
                            self.settings.save();
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(tr!("Neon"));
                    ui.horizontal_wrapped(|ui| {
                        for (name, rgb) in NEON_COLORS {
                            let color = egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                            let (rect, response) = ui
                                .allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::click());
                            ui.painter()
                                .rect_filled(rect, egui::Rounding::same(4.0), color);
                            if !self.settings.rgb_cycle && self.settings.waveform_color == rgb {
                                ui.painter().rect_stroke(
                                    rect,
                                    egui::Rounding::same(4.0),
                                    egui::Stroke::new(1.5_f32, egui::Color32::WHITE),
                                );
                            }
                            if response.clicked() {
                                self.settings.waveform_color = rgb;
                                self.settings.rgb_cycle = false;
                                self.settings.save();
                            }
                            response.on_hover_text(tr!(name));
                        }
                    });
                    ui.add_space(8.0);
                    if ui
                        .checkbox(&mut self.settings.rgb_cycle, tr!("RGB lighting (animated)"))
                        .on_hover_text(tr!(
                            "Sweep the accent hue through the spectrum like RGB RAM"
                        ))
                        .changed()
                    {
                        self.settings.save();
                    }
                    if self.settings.rgb_cycle {
                        let speed = ui.add(
                            egui::Slider::new(&mut self.settings.rgb_speed, 0.02..=1.0)
                                .text(tr!("Speed"))
                                .suffix(tr!(" /s")),
                        );
                        if speed.drag_stopped() || (speed.changed() && !speed.dragged()) {
                            self.settings.save();
                        }
                    }
                    ui.add_space(8.0);
                    ui.label(tr!("Theme"));
                    ui.label(
                        egui::RichText::new(tr!(
                            "Each skin recolors the chrome, the text and the video \
                             trim, and reshapes every control.",
                        ))
                        .small()
                        .color(theme::muted()),
                    );
                    ui.add_space(2.0);
                    let accent = self.accent();
                    let gap = ui.spacing().item_spacing.x;
                    let card_width = (ui.available_width() - gap) * 0.5;
                    // Twelve cards would make the fixed window taller than some
                    // screens; only the grid scrolls, the rest stays put.
                    egui::ScrollArea::vertical()
                        .max_height(270.0)
                        .show(ui, |ui| {
                            for row in Theme::ALL.chunks(2) {
                                ui.horizontal(|ui| {
                                    for &candidate in row {
                                        let selected = self.settings.theme == candidate;
                                        if theme_card(ui, candidate, accent, selected, card_width) {
                                            self.settings.theme = candidate;
                                            self.settings.save();
                                        }
                                    }
                                });
                            }
                        });
                });
            self.show_appearance = open;
        }

        if self.show_history {
            let mut open = self.show_history;
            let mut play: Option<PathBuf> = None;
            let mut forget: Option<usize> = None;
            let mut clear = false;
            egui::Window::new(tr!("Watch history…"))
                .open(&mut open)
                .default_width(380.0)
                .show(ctx, |ui| {
                    if self.settings.playback_history.is_empty() {
                        ui.weak("No file has been watched yet.");
                    }
                    egui::ScrollArea::vertical()
                        .max_height(320.0)
                        .show(ui, |ui| {
                            for (index, entry) in self.settings.playback_history.iter().enumerate()
                            {
                                ui.horizontal(|ui| {
                                    if ui
                                        .small_button("▶")
                                        .on_hover_text(tr!("Open this file"))
                                        .clicked()
                                    {
                                        play = Some(entry.path.clone());
                                    }
                                    ui.vertical(|ui| {
                                        ui.label(crate::utils::text::for_ui(&source_name(
                                            &entry.path,
                                        )));
                                        let folder = entry
                                            .path
                                            .parent()
                                            .map(|parent| parent.display().to_string())
                                            .unwrap_or_default();
                                        ui.weak(format!(
                                            "{folder}  ·  {}  ·  {:.2}x",
                                            format_time(entry.position),
                                            entry.speed
                                        ));
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button(tr!("Remove")).clicked() {
                                                forget = Some(index);
                                            }
                                        },
                                    );
                                });
                                ui.separator();
                            }
                        });
                    if !self.settings.playback_history.is_empty() {
                        ui.horizontal(|ui| {
                            if ui.button(tr!("Clear all")).clicked() {
                                clear = true;
                            }
                            ui.weak(crate::utils::i18n::fill(
                                "{} file(s) remembered",
                                &[&self.settings.playback_history.len().to_string()],
                            ));
                        });
                    }
                });
            if let Some(index) = forget {
                self.settings.playback_history.remove(index);
                self.settings.save();
            }
            if clear {
                self.settings.playback_history.clear();
                self.settings.save();
            }
            if let Some(path) = play {
                self.show_history = false;
                self.open_path(path);
            } else {
                self.show_history = open && self.show_history;
            }
        }
        if self.show_jump {
            let mut open = self.show_jump;
            egui::Window::new(tr!("Go to time…"))
                .open(&mut open)
                .resizable(false)
                .collapsible(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(tr!("Position (mm:ss or hh:mm:ss)"));
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.jump_text)
                            .desired_width(150.0)
                            .hint_text("1:23"),
                    );
                    if self.jump_focus {
                        response.request_focus();
                        self.jump_focus = false;
                    }
                    let entered =
                        response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.horizontal(|ui| {
                        if ui.button(tr!("Go")).clicked() || entered {
                            self.jump_to_typed_time();
                        }
                        if ui.button(tr!("Cancel")).clicked() {
                            self.show_jump = false;
                        }
                    });
                });
            self.show_jump = open && self.show_jump;
        }
        if self.show_about {
            egui::Window::new(tr!("About"))
                .open(&mut self.show_about)
                .show(ctx, |ui| {
                    ui.heading("MH3 Video Player");
                    ui.label(tr!(
                        "A Rust video player: winit + wgpu + egui + ffmpeg-next + cpal"
                    ));
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(tr!(
                            "Hardware-accelerated UI, FFmpeg decoding, audio clock driven A/V sync."
                        ))
                        .color(theme::muted()),
                    );
                });
        }

        if self.show_open_url {
            let mut open = self.show_open_url;
            let mut do_open = false;
            let mut do_cancel = false;
            egui::Window::new(tr!("Open URL..."))
                .open(&mut open)
                .default_width(420.0)
                .show(ctx, |ui| {
                    ui.label(tr!("Media URL:"));
                    ui.text_edit_singleline(&mut self.open_url_text);
                    ui.horizontal(|ui| {
                        if ui.button(tr!("Open")).clicked() {
                            do_open = true;
                        }
                        if ui.button(tr!("Cancel")).clicked() {
                            do_cancel = true;
                        }
                    });
                });
            self.show_open_url = open;
            if do_open {
                self.open_url();
            }
            if do_cancel {
                self.show_open_url = false;
                self.open_url_text.clear();
            }
        }

        if self.show_bookmarks {
            let mut open = self.show_bookmarks;
            let mut add = false;
            let mut clear = false;
            let mut seek_to: Option<std::time::Duration> = None;
            let marks = self.bookmarks.clone();
            egui::Window::new(tr!("Bookmarks"))
                .open(&mut open)
                .show(ctx, |ui| {
                    if ui.button(tr!("Add bookmark (current position)")).clicked() {
                        add = true;
                    }
                    ui.separator();
                    if marks.is_empty() {
                        ui.label(tr!("No bookmarks for this file."));
                    } else {
                        for b in &marks {
                            if ui.button(format_time(*b)).clicked() {
                                seek_to = Some(*b);
                            }
                        }
                        if ui.button(tr!("Clear bookmarks for this file")).clicked() {
                            clear = true;
                        }
                    }
                });
            self.show_bookmarks = open;
            if add {
                self.add_bookmark();
            }
            if clear {
                self.clear_bookmarks();
            }
            if let Some(b) = seek_to {
                self.player.seek(b);
            }
        }

        if self.show_subtitle_url {
            let mut open = self.show_subtitle_url;
            let downloading = self.subtitle_fetch.is_some();
            let mut start = false;
            let mut cancel = false;
            egui::Window::new(tr!("Download subtitles"))
                .open(&mut open)
                .default_width(440.0)
                .show(ctx, |ui| {
                    ui.label(tr!("Subtitle URL (http or https):"));
                    ui.add_enabled(
                        !downloading,
                        egui::TextEdit::singleline(&mut self.subtitle_url_text)
                            .hint_text("https://example.com/movie.fa.srt"),
                    );
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !downloading && !self.subtitle_url_text.trim().is_empty(),
                                egui::Button::new(tr!("Download")),
                            )
                            .clicked()
                        {
                            start = true;
                        }
                        if ui.button(tr!("Cancel")).clicked() {
                            cancel = true;
                        }
                    });
                    if downloading {
                        ui.label(tr!("Downloading subtitles…"));
                    }
                });
            self.show_subtitle_url = open && !cancel;
            if start {
                self.download_subtitle();
            }
        }

        if self.show_update {
            let mut open = self.show_update;
            let mut again = false;
            let busy = self.update_check.is_some();
            egui::Window::new(tr!("Check for updates"))
                .open(&mut open)
                .default_width(440.0)
                .show(ctx, |ui| {
                    if let Some(message) = &self.update_message {
                        ui.label(message.as_str());
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new(tr!("Check again")))
                        .clicked()
                    {
                        again = true;
                    }
                });
            self.show_update = open;
            if again {
                self.check_updates();
            }
        }

        if self.show_opensubtitles {
            let mut open = self.show_opensubtitles;
            let mut search = false;
            let busy = self.subtitle_fetch.is_some();
            let mut key = self.settings.opensubtitles_api_key.clone();
            let mut language = self.opensubtitles_language.clone();
            let file_name = self
                .player
                .info()
                .map(|info| {
                    std::path::Path::new(&info.path)
                        .file_stem()
                        .map(|stem| stem.to_string_lossy().into_owned())
                        .unwrap_or_else(|| info.path.clone())
                })
                .unwrap_or_else(|| "—".to_string());
            egui::Window::new(tr!("Search subtitles online"))
                .open(&mut open)
                .default_width(440.0)
                .show(ctx, |ui| {
                    ui.label(crate::utils::i18n::fill("Search for: {}", &[&file_name]));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(tr!("Language"));
                        ui.add(egui::TextEdit::singleline(&mut language).desired_width(80.0));
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(tr!("OpenSubtitles API key"));
                        ui.add(
                            egui::TextEdit::singleline(&mut key)
                                .password(true)
                                .desired_width(200.0),
                        );
                    });
                    ui.label(tr!("Free key at opensubtitles.com/api"));
                    ui.add_space(6.0);
                    ui.add_enabled(
                        !busy,
                        egui::Button::new(if busy {
                            tr!("Searching…")
                        } else {
                            tr!("Search")
                        }),
                    )
                    .clicked()
                    .then(|| search = true);
                });
            self.show_opensubtitles = open;
            self.opensubtitles_language = language;
            self.settings.opensubtitles_api_key = key.trim().to_string();
            if search {
                self.search_opensubtitles();
            }
        }

        if let Some(path) = self.library.show(ctx, &self.settings.playback_history) {
            self.open_path(path);
        }
        let current_path = self.player.info().map(|info| PathBuf::from(info.path));
        let tool_actions = self.subtitle_tools.show(
            ctx,
            &self.subtitles,
            self.subtitle_delay_ms,
            self.player.sync().position(),
            current_path.as_deref(),
        );
        for action in tool_actions {
            match action {
                subtitle_tools::SubtitleToolAction::Seek(position) => self.player.seek(position),
                subtitle_tools::SubtitleToolAction::Load(path) => {
                    self.subtitle_delay_ms = 0;
                    self.load_subtitles(&path);
                }
            }
        }

        if self.show_media_info {
            egui::Window::new(tr!("Media information"))
                .open(&mut self.show_media_info)
                .default_width(420.0)
                .show(ctx, |ui| {
                    if let Some(info) = self.player.info() {
                        egui::Grid::new("media_info_grid")
                            .num_columns(2)
                            .striped(true)
                            .show(ui, |ui| {
                                let rows = vec![
                                    (tr!("Path"), info.path.clone()),
                                    (tr!("Resolution"), format!("{}x{}", info.width, info.height)),
                                    (tr!("Duration"), format_time(info.duration)),
                                    (tr!("FPS"), format!("{:.3}", info.frame_rate)),
                                    (
                                        tr!("Frame rate limit"),
                                        match self.settings.fps_limit {
                                            0 => tr!("Unlimited"),
                                            limit => format!("{limit} fps"),
                                        },
                                    ),
                                    (tr!("Video codec"), info.video_codec.clone()),
                                    (
                                        tr!("Audio codec"),
                                        if info.audio_codec.is_empty() {
                                            "-".into()
                                        } else {
                                            info.audio_codec
                                        },
                                    ),
                                    (tr!("Audio tracks"), info.audio_tracks.len().to_string()),
                                    (
                                        tr!("Subtitle tracks"),
                                        info.subtitle_tracks.len().to_string(),
                                    ),
                                    (tr!("Chapters"), info.chapters.len().to_string()),
                                ];
                                for (k, v) in rows {
                                    ui.label(k);
                                    ui.label(crate::utils::text::for_ui(&v));
                                    ui.end_row();
                                }
                            });
                    } else {
                        ui.label(tr!("No file open."));
                    }
                });
        }

        if self.appearance_settings_dirty && !ctx.input(|input| input.pointer.any_down()) {
            self.settings.save();
            self.appearance_settings_dirty = false;
        }
    }

    // --------------------------------------------------------------- render

    /// How often the UI needs to repaint: the video's own frame rate while
    /// playing (a new picture only exists once the decoder produced a frame), a
    /// fast heartbeat when paused so scrubbing stays responsive, and a slow one
    /// when there is nothing to show. egui's own request (menus settling, text
    /// cursor, animations) can shorten any of these.
    fn repaint_interval(&self) -> Duration {
        let video = if self.occluded {
            // Nothing on screen is visible, but the frame channel must still be
            // drained so the decode thread never queues megabytes behind us.
            Duration::from_millis(250)
        } else if !self.player.sync().is_playing() {
            // Paused: pointer and key events repaint immediately, so the slow
            // heartbeat only has to refresh derived UI such as the clock and
            // the preview strip.
            Duration::from_millis(100)
        } else {
            let fps = self
                .player
                .info()
                .map(|i| i.frame_rate)
                .filter(|f| (1.0..=240.0).contains(f))
                .unwrap_or(60.0);
            let fps = fps.min(if self.settings.fps_limit > 0 {
                f64::from(self.settings.fps_limit)
            } else {
                f64::INFINITY
            });
            // One repaint per frame. The decode thread wakes the event loop as
            // soon as a picture is queued, so this interval is only a fallback
            // for a missed wake-up.
            Duration::from_secs_f64(1.0 / fps)
                .clamp(Duration::from_millis(8), Duration::from_millis(100))
        };
        video.min(self.ui_repaint_delay)
    }

    /// Push the current picture to the GPU. The colour pass only runs when the
    /// user actually changed brightness, contrast, saturation or gamma; the
    /// common case uploads the decoded bytes without touching them.
    fn upload_frame(&mut self, adjustments: [f32; 4]) {
        let Self {
            source_frame,
            adjusted,
            texture,
            gfx,
            applied_adjustments,
            ..
        } = self;
        let Some(frame) = source_frame.as_ref() else {
            return;
        };
        let identity = adjustments_are_identity(adjustments);
        if !identity {
            adjusted.clear();
            adjusted.extend_from_slice(&frame.data);
            adjust_frame_rgba(
                adjusted,
                adjustments[0],
                adjustments[1],
                adjustments[2],
                adjustments[3],
            );
        }
        let Some(gfx) = gfx.as_mut() else {
            return;
        };
        let data: &[u8] = if identity { &frame.data } else { adjusted };
        if texture.upload(
            &gfx.device,
            &gfx.queue,
            &mut gfx.egui_renderer,
            frame.width,
            frame.height,
            data,
        ) {
            *applied_adjustments = adjustments;
        }
    }

    /// The pixels currently on screen: the decoded frame, or its adjusted copy.
    fn displayed_pixels(&self) -> Option<(u32, u32, &[u8])> {
        let frame = self.source_frame.as_ref()?;
        let data: &[u8] = if adjustments_are_identity(self.applied_adjustments)
            || self.adjusted.len() < frame.data.len()
        {
            // A failed upload leaves the scratch buffer stale, so fall back to
            // the decoded pixels rather than reading short data.
            &frame.data
        } else {
            &self.adjusted
        };
        Some((frame.width, frame.height, data))
    }

    fn render(&mut self) {
        self.last_repaint = std::time::Instant::now();
        let Some(window) = self.window.clone() else {
            return;
        };
        let Some(mut egui_state) = self.egui_state.take() else {
            return;
        };
        let egui_ctx = self.egui_ctx.clone();

        // Take the newest picture and upload it before the UI runs, so the
        // first paint of this frame already samples the new texture.
        self.player.poll();
        let mut adjustments = [
            self.brightness,
            self.contrast,
            self.saturation,
            self.settings.gamma,
        ];
        // Holding `\` shows the decoded picture, so an edit can be compared
        // with the original without resetting the sliders.
        if egui_ctx.input(|i| i.key_down(egui::Key::Backslash)) {
            adjustments = [0.0, 1.0, 1.0, 1.0];
        }
        let mut new_frame = false;
        if let Some(frame) = self.player.take_frame_owned() {
            self.source_frame = Some(frame);
            new_frame = true;
        }
        if new_frame || adjustments != self.applied_adjustments {
            self.upload_frame(adjustments);
        }

        let raw_input = egui_state.take_egui_input(&window);
        let full_output = egui_ctx.run(raw_input, |ctx| self.build_ui(ctx));
        self.ui_repaint_delay = full_output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|output| output.repaint_delay)
            .unwrap_or(Duration::MAX);
        egui_state.handle_platform_output(&window, full_output.platform_output);
        self.egui_state = Some(egui_state);

        let Some(gfx) = self.gfx.as_mut() else {
            return;
        };
        let pixels_per_point = full_output.pixels_per_point;
        let paint_jobs = egui_ctx.tessellate(full_output.shapes, pixels_per_point);
        // Keep texture updates even if the surface is temporarily unavailable.
        for (id, delta) in full_output.textures_delta.set {
            gfx.egui_renderer
                .update_texture(&gfx.device, &gfx.queue, id, &delta);
        }
        let result = gfx.present(&paint_jobs, pixels_per_point);
        // A frame may still refer to these textures, so free them after drawing.
        for id in full_output.textures_delta.free {
            gfx.egui_renderer.free_texture(&id);
        }

        match result {
            Ok(()) => {}
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                // The window size can change while the surface is out of date
                // (e.g. maximize/restore), so reconfigure from the actual size.
                let size = window.inner_size();
                gfx.resize(size.width, size.height);
                window.request_redraw();
            }
            Err(wgpu::SurfaceError::Timeout) => {
                window.request_redraw();
            }
            Err(wgpu::SurfaceError::OutOfMemory) => {
                logger::error("wgpu: surface out of memory");
            }
        }
    }
}

/// `volume_label` — what the OSD shows for the current level: "Muted" or a
/// percentage. Volume is a 0..3 linear gain, so the display is relative to 1.0.
fn volume_label(muted: bool, volume: f32) -> String {
    if muted || volume <= 0.001 {
        "Muted".to_string()
    } else {
        format!("Volume {:.0}%", volume * 100.0)
    }
}

/// The accent stored settings imply before the UI can animate it.
fn accent_of(settings: &crate::utils::settings::Settings) -> egui::Color32 {
    let [r, g, b, a] = settings.waveform_color;
    egui::Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// A clickable preview of one skin: its own palette, corner shape and a sliver
/// of accent-filled seek bar, drawn without borrowing the active theme.
fn theme_card(
    ui: &mut egui::Ui,
    idea: Theme,
    accent: egui::Color32,
    selected: bool,
    width: f32,
) -> bool {
    let palette = idea.palette();
    let shape = idea.shape();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 52.0), egui::Sense::click());
    let painter = ui.painter();
    let rounding = egui::Rounding::same(shape.frame_radius.min(10.0));
    painter.rect_filled(rect, rounding, palette.panel);
    let outline = if selected {
        egui::Stroke::new(2.0_f32, accent)
    } else if response.hovered() {
        egui::Stroke::new(1.0_f32, accent)
    } else {
        egui::Stroke::new(1.0_f32, palette.border)
    };
    painter.rect_stroke(rect, rounding, outline);

    let inner = rect.shrink(7.0);
    let button = egui::Rounding::same(shape.radius.min(inner.height() * 0.5));
    // Menu strip.
    let menu = egui::Rect::from_min_size(inner.min, egui::vec2(inner.width(), 9.0));
    painter.rect_filled(menu, button, palette.elevated);
    painter.circle_filled(menu.left_center() + egui::vec2(7.0, 0.0), 2.5, accent);
    // Seek track with the played part in accent.
    let track = egui::Rect::from_min_size(
        inner.min + egui::vec2(0.0, 15.0),
        egui::vec2(inner.width(), 3.0),
    );
    painter.rect_filled(track, 1.5, palette.elevated);
    let played = egui::Rect::from_min_size(track.min, egui::vec2(track.width() * 0.45, 3.0));
    painter.rect_filled(played, 1.5, accent);
    painter.text(
        egui::pos2(inner.left(), inner.bottom()),
        egui::Align2::LEFT_BOTTOM,
        idea.label(),
        egui::FontId::proportional(11.0),
        palette.text,
    );
    painter.text(
        egui::pos2(inner.right(), inner.bottom()),
        egui::Align2::RIGHT_BOTTOM,
        if selected { "ON" } else { "" },
        egui::FontId::proportional(9.0),
        palette.muted,
    );
    response.clicked()
}

/// Keep the zoom/pan window inside the picture so no gap shows at the edges.
fn clamp_uv(uv: egui::Rect) -> egui::Rect {
    let mut min = uv.min;
    let mut max = uv.max;
    if min.x < 0.0 {
        max.x -= min.x;
        min.x = 0.0;
    }
    if max.x > 1.0 {
        min.x -= max.x - 1.0;
        max.x = 1.0;
    }
    if min.y < 0.0 {
        max.y -= min.y;
        min.y = 0.0;
    }
    if max.y > 1.0 {
        min.y -= max.y - 1.0;
        max.y = 1.0;
    }
    egui::Rect::from_min_max(min, max)
}

/// The bottom control bar stays on screen in a window and only fades out in
/// fullscreen, where the picture gets the whole display.
fn bar_visible(fullscreen: bool, controls_active: bool) -> bool {
    !fullscreen || controls_active
}

fn controls_visible(
    ctx: &egui::Context,
    playing: bool,
    now: f64,
    controls_until: f64,
    control_interacting: bool,
) -> bool {
    !playing
        || now < controls_until
        || control_interacting
        || ctx.dragged_id().is_some()
        || ctx.drag_stopped_id().is_some()
        || ctx.memory(|m| m.any_popup_open())
        || ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO)
}

/// egui's bundled fonts have no Arabic/Persian glyphs, so Persian subtitles
/// would come out blank. Borrow an Arabic-capable font from Windows instead.
fn install_subtitle_font(ctx: &egui::Context) {
    const CANDIDATES: [&str; 4] = [
        "C:\\Windows\\Fonts\\tahoma.ttf",
        "C:\\Windows\\Fonts\\segoeui.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
        "C:\\Windows\\Fonts\\verdana.ttf",
    ];
    for path in CANDIDATES {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let mut fonts = egui::FontDefinitions::default();
        fonts
            .font_data
            .insert("subtitle".to_owned(), egui::FontData::from_owned(bytes));
        // Appended, so Latin text keeps using egui's own font and only the
        // glyphs it lacks fall through to this one.
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("subtitle".to_owned());
        }
        ctx.set_fonts(fonts);
        logger::info(&format!("subtitle font: {path}"));
        return;
    }
    logger::warn("no Arabic-capable font found; non-Latin subtitles will be blank");
}

/// Playback rates offered by `[` / `]` and the speed menus.
const SPEEDS: [f32; 8] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0];

/// Extensions offered in the open dialog.
const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "webm", "m4v", "wmv", "flv", "ts", "mpg", "mpeg", "3gp", "ogv",
    "mp3", "m4a", "aac", "flac", "wav", "opus",
];

/// Video files in `dir`, sorted by name, for the media library.
/// Expand one second-instance batch and start at its first appended row, even
/// when that same source already appears earlier in the playlist.
fn append_forwarded_sources(
    queue: &mut Vec<PathBuf>,
    queue_index: &mut usize,
    incoming: Vec<PathBuf>,
) -> Option<PathBuf> {
    let mut files = Vec::new();
    for path in incoming {
        expand_forwarded_source(path, &mut Vec::new(), &mut files);
    }
    let first = files.first()?.clone();
    *queue_index = queue.len();
    queue.extend(files);
    Some(first)
}

fn expand_forwarded_source(path: PathBuf, ancestors: &mut Vec<PathBuf>, files: &mut Vec<PathBuf>) {
    if is_remote_source(&path) {
        files.push(path);
        return;
    }
    if path.is_dir() {
        files.extend(library_entries(Some(&path)));
        return;
    }
    if !path.is_file() {
        return;
    }
    let playlist = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| {
            ["m3u", "m3u8", "pls", "xspf", "cue"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        });
    if !playlist {
        files.push(path);
        return;
    }
    let identity = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    // Nested lists may refer back to themselves. Also cap their nesting to
    // avoid exhausting the call stack on a malformed collection of lists.
    if ancestors.contains(&identity) || ancestors.len() >= 32 {
        return;
    }
    let Ok(body) = std::fs::read_to_string(&path) else {
        return;
    };
    let Some(playlist) = crate::utils::playlist::parse(&path, &body) else {
        return;
    };
    ancestors.push(identity);
    for entry in playlist.entries {
        expand_forwarded_source(entry, ancestors, files);
    }
    ancestors.pop();
}

fn replace_primary_subtitles(
    source: PrimarySubtitleSource,
    subtitles: &mut Subtitles,
    sub_source: &mut Option<usize>,
    bitmap_cues: &mut Vec<BitmapCue>,
    bitmap_texture: &mut BitmapTexture,
) {
    let (replacement, track) = match source {
        PrimarySubtitleSource::Off => (Subtitles::empty(), None),
        PrimarySubtitleSource::Internal(ordinal) => (Subtitles::empty(), Some(ordinal)),
        PrimarySubtitleSource::External(subtitles) => (subtitles, None),
    };
    *subtitles = replacement;
    *sub_source = track;
    bitmap_cues.clear();
    *bitmap_texture = None;
}

/// Match text subtitle timing: a positive delay looks earlier in the track.
fn subtitle_position(position: Duration, delay_ms: i32) -> Duration {
    let delay = Duration::from_millis(u64::from(delay_ms.unsigned_abs()));
    if delay_ms >= 0 {
        position.saturating_sub(delay)
    } else {
        position.saturating_add(delay)
    }
}

fn cache_bitmap_cue(cues: &mut Vec<BitmapCue>, cue: BitmapCue) {
    // Unknown-duration images arrive promptly, followed by the same start
    // with a corrected end once a clear/next display packet is decoded.
    if let Some(previous) = cues.iter_mut().find(|previous| previous.0 == cue.0) {
        *previous = cue;
    } else {
        cues.push(cue);
    }
    if cues.len() > 240 {
        cues.drain(..120);
    }
}

fn bitmap_subtitle_at(
    cues: &[BitmapCue],
    position: Duration,
    enabled: bool,
) -> Option<Arc<crate::player::decoder::SubtitleImage>> {
    enabled
        .then(|| {
            cues.iter()
                .filter(|(start, end, _)| *start <= position && position < *end)
                .max_by_key(|(start, _, _)| *start)
                .map(|(_, _, image)| image.clone())
        })
        .flatten()
}

fn library_entries(dir: Option<&std::path::Path>) -> Vec<PathBuf> {
    let Some(dir) = dir else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_video_file(path))
        .collect();
    files.sort_by_cached_key(|path| file_name(path).to_lowercase());
    files
}

fn is_video_file(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            VIDEO_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(ext))
        })
        .unwrap_or(false)
}

/// "2. eng - Commentary  subrip" — one row of the subtitle-track menu.
fn subtitle_track_label(track: &crate::player::decoder::SubtitleTrack) -> String {
    let mut label = format!("{}. ", track.ordinal + 1);
    if !track.language.is_empty() {
        label.push_str(&track.language);
        label.push(' ');
    }
    if !track.title.is_empty() {
        label.push_str("- ");
        label.push_str(&track.title);
        label.push(' ');
    }
    label.push_str(&track.codec);
    label
}

/// "2. eng Commentary  aac" — one row of the audio-track menu.
fn track_label(track: &crate::player::decoder::AudioTrack) -> String {
    let mut label = format!("{}. ", track.ordinal + 1);
    if !track.language.is_empty() {
        label.push_str(&track.language);
        label.push(' ');
    }
    if !track.title.is_empty() {
        label.push_str("- ");
        label.push_str(&track.title);
        label.push(' ');
    }
    label.push_str(&track.codec);
    label
}

impl Drop for App {
    fn drop(&mut self) {
        // Everything worth remembering is written once, on the way out.
        self.settings.volume = self.player.volume();
        self.settings.muted = self.player.muted();
        self.settings.speed = self.player.sync().speed();
        self.settings.looping = self.player.sync().is_looping();
        self.settings.always_on_top = self.always_on_top;
        self.settings.audio_delay_ms = self.audio_delay_ms;
        self.settings.hardware_decoding = self.hardware_decoding;
        self.settings.brightness = self.brightness;
        self.settings.contrast = self.contrast;
        self.settings.saturation = self.saturation;
        self.settings.rotation = self.rotation;
        self.settings.flip_h = self.flip_h;
        self.settings.flip_v = self.flip_v;
        self.settings.zoom = self.zoom;
        if let Some(path) = self.player.info().map(|i| PathBuf::from(i.path)) {
            self.settings.resume_path = Some(path);
            self.settings.resume_secs = self.player.sync().position().as_secs_f64();
            self.save_current_playback_history();
        }
        if let Some(window) = &self.window {
            let size = session_window_size(
                self.windowed_size,
                window.inner_size(),
                self.mini
                    || self.interaction.fullscreen
                    || window.is_maximized()
                    || window.is_minimized().unwrap_or(false),
            );
            self.settings.window = Some((size.width, size.height));
        }
        self.settings.recent = self.player.playlist().to_vec();
        self.settings.playlist = self.queue.clone();
        self.settings.playlist_index = self.queue_index;
        self.settings.playlist_panel = self.show_playlist;
        self.settings.deinterlace = self.deinterlace;
        self.settings.normalize_audio = self.normalize_audio;
        self.settings.equalizer = self.equalizer;
        self.settings.night_mode = self.night_mode;
        self.settings.shuffle = self.shuffle;
        self.settings.repeat_all = self.repeat_all;
        self.settings.save();
    }
}

/// Keep temporary layouts and minimized dimensions out of the next session.
fn session_window_size(
    windowed: winit::dpi::PhysicalSize<u32>,
    current: winit::dpi::PhysicalSize<u32>,
    temporary: bool,
) -> winit::dpi::PhysicalSize<u32> {
    if temporary || current.width < 200 || current.height < 150 {
        windowed
    } else {
        current
    }
}

fn draw_video_textured(
    painter: &egui::Painter,
    tex: egui::TextureId,
    rect: egui::Rect,
    uv: egui::Rect,
    rotation: u16,
    flip_h: bool,
    flip_v: bool,
) {
    if rotation == 0 && !flip_h && !flip_v {
        painter.image(tex, rect, uv, egui::Color32::WHITE);
        return;
    }
    let mut uvs = [
        uv.left_top(),
        uv.right_top(),
        uv.right_bottom(),
        uv.left_bottom(),
    ];
    if flip_h {
        uvs.swap(0, 1);
        uvs.swap(2, 3);
    }
    if flip_v {
        uvs.swap(0, 3);
        uvs.swap(1, 2);
    }
    let steps = ((rotation / 90) % 4) as usize;
    uvs.rotate_left(steps);
    let mut mesh = egui::Mesh::with_texture(tex);
    let idx = mesh.vertices.len() as u32;
    let corners = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ];
    for (p, uvp) in std::iter::zip(corners, uvs) {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: p,
            uv: uvp,
            color: egui::Color32::WHITE,
        });
    }
    mesh.indices
        .extend_from_slice(&[idx, idx + 1, idx + 2, idx, idx + 2, idx + 3]);
    painter.add(egui::Shape::mesh(mesh));
}

/// True when the colour controls are at their defaults, so the per-pixel pass
/// can be skipped and the decoded bytes uploaded as they are.
fn adjustments_are_identity(adjustments: [f32; 4]) -> bool {
    adjustments[0].abs() < 0.001
        && (adjustments[1] - 1.0).abs() < 0.001
        && (adjustments[2] - 1.0).abs() < 0.001
        && (adjustments[3] - 1.0).abs() < 0.001
}

fn adjust_frame_rgba(data: &mut [u8], brightness: f32, contrast: f32, saturation: f32, gamma: f32) {
    if adjustments_are_identity([brightness, contrast, saturation, gamma]) {
        return;
    }
    // Compute the curve once per frame; avoid three powf calls per 4K pixel.
    let gamma_curve: Option<[u8; 256]> = ((gamma - 1.0).abs() >= 0.001).then(|| {
        std::array::from_fn(|value| {
            ((value as f32 / 255.0).powf(1.0 / gamma.clamp(0.4, 3.0)) * 255.0).round() as u8
        })
    });
    if brightness.abs() < 0.001
        && (contrast - 1.0).abs() < 0.001
        && (saturation - 1.0).abs() < 0.001
    {
        if let Some(curve) = gamma_curve.as_ref() {
            for [r, g, b, _] in data.as_chunks_mut::<4>().0 {
                *r = curve[*r as usize];
                *g = curve[*g as usize];
                *b = curve[*b as usize];
            }
        }
        return;
    }
    // `as_chunks_mut` keeps the pixel shape in the type: each iteration hands
    // over exactly one RGBA quad, so there is no indexing by hand.
    for px in data.as_chunks_mut::<4>().0 {
        let [r8, g8, b8, _] = px;
        let mut r = *r8 as f32 / 255.0;
        let mut g = *g8 as f32 / 255.0;
        let mut b = *b8 as f32 / 255.0;
        r = (r - 0.5) * contrast + 0.5 + brightness;
        g = (g - 0.5) * contrast + 0.5 + brightness;
        b = (b - 0.5) * contrast + 0.5 + brightness;
        let gray = 0.299 * r + 0.587 * g + 0.114 * b;
        r = gray + (r - gray) * saturation;
        g = gray + (g - gray) * saturation;
        b = gray + (b - gray) * saturation;
        *r8 = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
        *g8 = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
        *b8 = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
        if let Some(curve) = gamma_curve.as_ref() {
            *r8 = curve[*r8 as usize];
            *g8 = curve[*g8 as usize];
            *b8 = curve[*b8 as usize];
        }
    }
}

/// Volume after the mouse wheel turns one notch: 5% of full scale per line,
/// kept inside the range the player accepts.
fn volume_after_wheel(volume: f32, delta: f64) -> f32 {
    (volume + delta as f32 * 0.05).clamp(0.0, 3.0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn shortcuts_work_after_button_focus_and_leave_text_editing_alone() {
        use super::{player_shortcut, Action, Bindings, KeyCode};
        let ctx = egui::Context::default();
        let bindings = Bindings::default();
        let mut text = String::new();
        for focus_text in [false, true, false] {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let button = ui.button("Mute");
                    let editor = ui.text_edit_singleline(&mut text);
                    if focus_text {
                        editor.request_focus();
                    } else {
                        button.request_focus();
                    }
                });
            });
            assert!(ctx.wants_keyboard_input());
            assert_eq!(
                player_shortcut(&ctx, &bindings, KeyCode::KeyM, egui::Modifiers::default()),
                (!focus_text).then_some(Action::Mute)
            );
            assert_eq!(
                player_shortcut(&ctx, &bindings, KeyCode::Space, egui::Modifiers::default()),
                (!focus_text).then_some(Action::PlayPause)
            );
        }
    }

    /// Run alone: the child test process redirects app state to a temporary folder.
    #[cfg(windows)]
    #[test]
    #[ignore = "creates a native Windows window and GPU surface; run with --test-threads=1"]
    fn new_tools_native_window_smoke() -> anyhow::Result<()> {
        use super::{App, Settings};
        use std::sync::Arc;
        use winit::platform::windows::EventLoopBuilderExtWindows;
        let directory = std::env::temp_dir().join(format!(
            "mh3-native-smoke-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory)?;
        struct IsolatedState {
            directory: PathBuf,
            old: Option<std::ffi::OsString>,
        }
        impl Drop for IsolatedState {
            fn drop(&mut self) {
                if let Some(old) = &self.old {
                    std::env::set_var("APPDATA", old);
                } else {
                    std::env::remove_var("APPDATA");
                }
                let _ = std::fs::remove_dir_all(&self.directory);
            }
        }
        let _state = IsolatedState {
            directory: directory.clone(),
            old: std::env::var_os("APPDATA"),
        };
        std::env::set_var("APPDATA", &directory);
        let settings = Settings {
            media_keys: false,
            volume: 0.0,
            ..Settings::default()
        };
        settings.save();
        let mut builder = winit::event_loop::EventLoopBuilder::<()>::with_user_event();
        builder.with_any_thread(true);
        let event_loop = builder.build()?;
        let window = Arc::new(
            winit::window::WindowBuilder::new()
                .with_visible(false)
                .with_inner_size(winit::dpi::LogicalSize::new(640.0, 400.0))
                .build(&event_loop)?,
        );
        let mut app = App::new(Vec::new(), window, event_loop.create_proxy())?;
        app.show_shortcuts = true;
        app.show_preferences = true;
        app.library.open = true;
        app.subtitle_tools.transcript_open = true;
        app.subtitle_tools.sync_open = true;
        app.subtitle_tools.transcription_open = true;
        app.render();
        app.render();
        let session = app
            .media_session
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Windows media session was unavailable"))?;
        session.set_enabled(true);
        assert!(session.is_enabled());
        session.update(
            "MH3 integration smoke test",
            std::time::Duration::from_secs(2),
            std::time::Duration::from_secs(8),
            false,
        );
        session.set_enabled(false);
        assert!(!session.is_enabled());
        assert!(app.player.info().is_none());
        assert!(app.library.open);
        assert!(app.show_preferences && app.show_shortcuts);
        drop(app);
        drop(event_loop);
        Ok(())
    }

    use super::{
        adjust_frame_rgba, controls_visible, volume_after_wheel, ControlAction, ControlBar,
        ControlState,
    };
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn temporary_window_sizes_do_not_replace_the_saved_session_size() {
        use winit::dpi::PhysicalSize;
        let ordinary = PhysicalSize::new(1100, 700);
        for current in [
            PhysicalSize::new(420, 260),
            PhysicalSize::new(1920, 1080),
            PhysicalSize::new(0, 0),
        ] {
            assert_eq!(
                super::session_window_size(ordinary, current, true),
                ordinary
            );
        }
        let resized = PhysicalSize::new(900, 600);
        assert_eq!(
            super::session_window_size(ordinary, resized, false),
            resized
        );
        assert_eq!(
            super::session_window_size(ordinary, PhysicalSize::new(0, 0), false),
            ordinary
        );
    }

    fn bitmap_image() -> Arc<crate::player::decoder::SubtitleImage> {
        Arc::new(crate::player::decoder::SubtitleImage {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            video_width: 1,
            video_height: 1,
            rgba: vec![255; 4],
        })
    }

    #[test]
    fn forwarded_batches_expand_in_order_and_start_at_the_first_appended_row() {
        let dir = std::env::temp_dir().join(format!(
            "mh3-forwarded-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        for name in [
            "first.mp4",
            "last.mkv",
            "folder/b.mp4",
            "folder/a.MKV",
            "folder/notes.txt",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        std::fs::write(
            dir.join("nested.pls"),
            "[playlist]\nFile2=missing.mp4\nFile1=https://example.org/nested\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("batch.m3u"),
            "first.mp4\nnested.pls\nfolder\ncycle.m3u\nlast.mkv\n",
        )
        .unwrap();
        std::fs::write(dir.join("cycle.m3u"), "batch.m3u\n").unwrap();
        let old = PathBuf::from("https://example.org/existing");
        let first = dir.join("first.mp4");
        let remote = PathBuf::from("https://example.org/live.m3u8");
        let mut queue = vec![old.clone(), first.clone()];
        let mut index = 0;
        let selected = super::append_forwarded_sources(
            &mut queue,
            &mut index,
            vec![dir.join("missing"), dir.join("batch.m3u"), remote.clone()],
        );
        assert_eq!(selected, Some(first.clone()));
        assert_eq!(index, 2);
        assert_eq!(
            queue,
            [
                old,
                first.clone(),
                first,
                PathBuf::from("https://example.org/nested"),
                dir.join("folder/a.MKV"),
                dir.join("folder/b.mp4"),
                dir.join("last.mkv"),
                remote,
            ]
        );
        let unchanged = queue.clone();
        assert_eq!(
            super::append_forwarded_sources(&mut queue, &mut index, vec![dir.join("missing")]),
            None
        );
        assert_eq!(queue, unchanged);
        assert_eq!(index, 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bitmap_delay_matches_text_timing_and_end_is_exclusive() {
        let start = Duration::from_secs(5);
        let end = Duration::from_secs(6);
        let cues = vec![(start, end, bitmap_image())];
        let mut text = crate::utils::subtitle::Subtitles::empty();
        text.push_cue(start, end, "line".into());
        for delay in [-1000, 0, 1000] {
            for milliseconds in [0, 3999, 4000, 4999, 5000, 5999, 6000, 6999, 7000] {
                let position = Duration::from_millis(milliseconds);
                assert_eq!(
                    super::bitmap_subtitle_at(
                        &cues,
                        super::subtitle_position(position, delay),
                        true,
                    )
                    .is_some(),
                    text.text_at(position, delay).is_some(),
                    "position {milliseconds}, delay {delay}",
                );
            }
        }
        assert_eq!(
            super::subtitle_position(Duration::ZERO, 1000),
            Duration::ZERO
        );
        assert_eq!(
            super::subtitle_position(Duration::MAX, -1000),
            Duration::MAX
        );
        assert!(super::bitmap_subtitle_at(&cues, start, false).is_none());
    }

    #[test]
    fn corrected_bitmap_end_replaces_the_provisional_cue() {
        let image = bitmap_image();
        let start = Duration::from_secs(5);
        let mut cues = Vec::new();
        super::cache_bitmap_cue(&mut cues, (start, Duration::from_secs(10), image.clone()));
        super::cache_bitmap_cue(&mut cues, (start, Duration::from_secs(6), image));
        assert_eq!(cues.len(), 1);
        assert!(super::bitmap_subtitle_at(&cues, Duration::from_secs(6), true).is_none());
    }

    #[test]
    fn changing_primary_source_drops_old_text_bitmap_cues_and_texture() {
        let ctx = egui::Context::default();
        let mut subtitles = crate::utils::subtitle::Subtitles::empty();
        let mut track = Some(1);
        let mut cues = Vec::new();
        let mut external = crate::utils::subtitle::Subtitles::empty();
        external.push_cue(Duration::ZERO, Duration::from_secs(1), "external".into());
        external.path = Some(PathBuf::from("downloaded.srt"));
        for (source, expected_track, expected_path) in [
            (super::PrimarySubtitleSource::Internal(2), Some(2), None),
            (
                super::PrimarySubtitleSource::External(external),
                None,
                Some(PathBuf::from("downloaded.srt")),
            ),
            (super::PrimarySubtitleSource::Off, None, None),
        ] {
            subtitles.push_cue(Duration::ZERO, Duration::from_secs(1), "old".into());
            cues.push((Duration::ZERO, Duration::from_secs(1), bitmap_image()));
            let mut texture = Some((
                1,
                ctx.load_texture(
                    "old-subtitle",
                    egui::ColorImage::new([1, 1], egui::Color32::WHITE),
                    egui::TextureOptions::LINEAR,
                ),
            ));
            super::replace_primary_subtitles(
                source,
                &mut subtitles,
                &mut track,
                &mut cues,
                &mut texture,
            );
            assert_eq!(track, expected_track);
            assert_eq!(subtitles.path, expected_path);
            assert!(cues.is_empty());
            assert!(texture.is_none());
            if subtitles.path.is_some() {
                assert_eq!(subtitles.text_at(Duration::ZERO, 0), Some("external"));
            } else {
                assert!(subtitles.is_empty());
            }
        }
    }

    #[test]
    fn zoom_pan_window_never_leaves_the_picture() {
        // A zoomed window dragged past the top-left edge is pushed back inside.
        let uv = super::clamp_uv(egui::Rect::from_min_max(
            egui::pos2(-0.2, -0.1),
            egui::pos2(0.3, 0.4),
        ));
        assert_eq!(uv.min, egui::pos2(0.0, 0.0));
        assert!((uv.width() - 0.5).abs() < 1e-6);
        assert!((uv.height() - 0.5).abs() < 1e-6);

        let uv = super::clamp_uv(egui::Rect::from_min_max(
            egui::pos2(0.7, 0.6),
            egui::pos2(1.2, 1.1),
        ));
        assert_eq!(uv.max, egui::pos2(1.0, 1.0));
        assert!((uv.width() - 0.5).abs() < 1e-6);

        // A full-frame window is already inside and stays put.
        let full = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        assert_eq!(super::clamp_uv(full), full);
    }

    #[test]
    fn the_wheel_steps_the_volume_and_stops_at_the_ends() {
        assert!((volume_after_wheel(0.5, 1.0) - 0.55).abs() < 1e-6);
        assert!((volume_after_wheel(0.5, -1.0) - 0.45).abs() < 1e-6);
        assert_eq!(volume_after_wheel(0.02, -1.0), 0.0);
        assert_eq!(volume_after_wheel(2.99, 1.0), 3.0);
        assert!((volume_after_wheel(0.5, 3.0 / 50.0) - 0.503).abs() < 1e-6);
    }

    #[test]
    fn picture_adjustments_preserve_alpha_and_gamma_endpoints() {
        let source = [0, 0, 0, 17, 64, 64, 64, 80, 255, 255, 255, 201];
        let mut pixels = source;
        adjust_frame_rgba(&mut pixels, 0.0, 1.0, 1.0, 1.0);
        assert_eq!(pixels, source);

        adjust_frame_rgba(&mut pixels, 0.0, 1.0, 1.0, 2.0);
        assert_eq!(&pixels[..4], &source[..4]);
        assert_eq!(&pixels[8..], &source[8..]);
        assert!((pixels[4] as i16 - 128).abs() <= 1);
        assert_eq!(pixels[7], source[7]);

        let mut pixels = [230, 150, 80, 127];
        adjust_frame_rgba(&mut pixels, 0.1, 1.2, 0.0, 0.6);
        assert_eq!(pixels[0], pixels[1]);
        assert_eq!(pixels[1], pixels[2]);
        assert_eq!(pixels[3], 127);
    }

    #[test]
    fn the_library_lists_only_video_files_sorted_by_name() {
        let dir = std::env::temp_dir().join(format!("mh3-library-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["b.mkv", "a.MP4", "notes.txt", "c.avi"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let names: Vec<String> = super::library_entries(Some(&dir))
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.MP4", "b.mkv", "c.avi"]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(super::library_entries(None).is_empty());
    }

    #[test]
    fn theme_gallery_renders_every_skin_in_one_frame() {
        let ctx = egui::Context::default();
        let mut cards = 0;
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                for row in super::Theme::ALL.chunks(2) {
                    ui.horizontal(|ui| {
                        for &candidate in row {
                            super::theme_card(ui, candidate, egui::Color32::WHITE, false, 150.0);
                            cards += 1;
                        }
                    });
                }
            });
        });
        assert_eq!(cards, super::Theme::ALL.len());
    }

    #[test]
    fn the_bar_only_hides_in_fullscreen() {
        assert!(super::bar_visible(false, false));
        assert!(super::bar_visible(false, true));
        assert!(super::bar_visible(true, true));
        assert!(!super::bar_visible(true, false));
    }

    fn run_control_frame(
        ctx: &egui::Context,
        time: f64,
        events: Vec<egui::Event>,
        controls_until: &mut f64,
        bar: &mut ControlBar,
        state: &ControlState<'_>,
    ) -> (bool, Vec<ControlAction>) {
        let mut visible = false;
        let mut actions = Vec::new();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 200.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ctx| {
                visible = controls_visible(ctx, true, time, *controls_until, bar.is_interacting());
                if visible {
                    egui::TopBottomPanel::top("controls")
                        .frame(egui::Frame::none())
                        .show(ctx, |ui| {
                            if ui.rect_contains_pointer(ui.max_rect()) {
                                *controls_until = time + 2.5;
                            }
                            actions = bar.show(ui, state);
                        });
                }
            },
        );
        (visible, actions)
    }

    #[test]
    fn long_scrub_stays_visible_and_seeks_on_release() {
        let ctx = egui::Context::default();
        let mut bar = ControlBar::new();
        let mut controls_until = 1.0;
        let state = ControlState {
            bindings: &crate::utils::shortcuts::Bindings::default(),
            position: std::time::Duration::ZERO,
            duration: std::time::Duration::from_secs(100),
            playing: true,
            volume: 1.0,
            muted: false,
            speed: 1.0,
            looping: false,
            file_name: None,
            audio: true,
            audio_waveform: [0.0; crate::player::audio::WAVE_BINS],
            waveform_color: egui::Color32::from_rgb(88, 152, 255),
            theme: crate::utils::theme::Theme::default(),
            ab_loop: None,
        };
        run_control_frame(&ctx, 0.0, Vec::new(), &mut controls_until, &mut bar, &state);

        let start = egui::pos2(100.0, 8.0);
        run_control_frame(
            &ctx,
            0.1,
            vec![egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::default(),
            }],
            &mut controls_until,
            &mut bar,
            &state,
        );
        let (visible, _) = run_control_frame(
            &ctx,
            0.2,
            vec![egui::Event::PointerMoved(egui::pos2(300.0, 100.0))],
            &mut controls_until,
            &mut bar,
            &state,
        );
        assert!(visible);

        let (visible, actions) = run_control_frame(
            &ctx,
            4.0,
            vec![egui::Event::PointerButton {
                pos: egui::pos2(300.0, 100.0),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::default(),
            }],
            &mut controls_until,
            &mut bar,
            &state,
        );
        assert!(visible);
        assert!(ctx.drag_stopped_id().is_some());
        assert!(matches!(
            actions.as_slice(),
            [ControlAction::SeekTo(target)]
                if *target == std::time::Duration::from_secs(75)
        ));

        let (visible, _) =
            run_control_frame(&ctx, 4.1, Vec::new(), &mut controls_until, &mut bar, &state);
        assert!(!visible);

        let (visible, _) = run_control_frame(
            &ctx,
            4.2,
            vec![egui::Event::PointerMoved(egui::pos2(301.0, 100.0))],
            &mut controls_until,
            &mut bar,
            &state,
        );
        assert!(visible);
    }
}
