//! Window, event loop and the egui UI.

pub mod controls;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use winit::event::{ElementState, Event, WindowEvent};
use winit::event_loop::ControlFlow;
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowLevel};

use crate::player::engine::Player;
use crate::player::preview::PreviewManager;
use crate::player::video::VideoTexture;
use crate::utils::color::{self, Color};
use crate::utils::format::{
    file_name, format_bytes, format_size, format_time, is_remote_source, source_name,
};
use crate::utils::logger;
use crate::utils::screenshot;
use crate::utils::settings::{Settings, VideoFit};
use crate::utils::subtitle::Subtitles;
use controls::{ControlAction, ControlBar, ControlState};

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
    last_cursor: Option<egui::Pos2>,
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
    subtitles: Subtitles,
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
    show_bookmarks: bool,
    show_media_info: bool,
    /// Playlist side panel.
    show_playlist: bool,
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
    exit_requested: bool,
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
}

impl App {
    pub fn new(
        files: Vec<String>,
        window: Arc<Window>,
        waker: winit::event_loop::EventLoopProxy<()>,
    ) -> anyhow::Result<Self> {
        let gfx = Gfx::new(&window)?;
        let settings = Settings::load();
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
        let recent = settings.recent.clone();
        let window_size = settings.window;
        let hardware_decoding = settings.hardware_decoding;
        let playlist_panel = settings.playlist_panel;
        let shuffle = settings.shuffle;
        let repeat_all = settings.repeat_all;
        let deinterlace = settings.deinterlace;
        let normalize_audio = settings.normalize_audio;
        let player = Player::new_with_device(settings.audio_device.clone());
        let mut settings = settings;
        if settings.audio_device.is_some()
            && settings.audio_device.as_deref() != player.audio_device_id()
        {
            logger::warn("saved audio output is unavailable; using the system default");
            settings.audio_device = None;
        }
        let egui_ctx = egui::Context::default();
        color::apply_theme(&egui_ctx);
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
            subtitles: Subtitles::empty(),
            queue: Vec::new(),
            queue_index: 0,
            advanced_from: None,
            sub_source: None,
            bottom_inset: 0.0,
            last_bottom_inset: 0.0,
            subtitle_offset,
            subtitle_delay_ms,
            subtitle_scale,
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
            show_bookmarks: false,
            show_media_info: false,
            show_playlist: playlist_panel,
            sleep_at: None,
            sleep_end_of_file: false,
            shuffle,
            repeat_all,
            deinterlace,
            normalize_audio,
            exit_requested: false,
            interaction: Interaction::default(),
            last_repaint: std::time::Instant::now(),
            ui_repaint_delay: Duration::from_millis(16),
            started: std::time::Instant::now(),
            last_history_save: std::time::Instant::now(),
            last_history_position: Duration::ZERO,
            appearance_settings_dirty: false,
            osd_text: String::new(),
            osd_until: std::time::Instant::now(),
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
        app.player.set_waker(waker);
        app.player.set_recent(recent);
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
                let mut repaint_now = false;
                if let (Some(window), Some(state)) = (&self.window, &mut self.egui_state) {
                    repaint_now = state.on_window_event(window.as_ref(), &event).repaint;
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
                        self.exit_requested = true;
                        elwt.set_control_flow(ControlFlow::Wait);
                    }
                    WindowEvent::Resized(size) => {
                        if let Some(gfx) = &mut self.gfx {
                            gfx.resize(size.width, size.height);
                        }
                        if let Some(window) = &self.window {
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
                    WindowEvent::KeyboardInput { event, .. } => {
                        if event.state == ElementState::Pressed {
                            // While a text field (Open URL dialog) or the egui
                            // UI owns the keyboard, shortcuts must not fire:
                            // typing a path containing "p" would save a frame.
                            if self.egui_ctx.wants_keyboard_input() {
                                return;
                            }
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
                        if dy.abs() > 0.01 && self.egui_ctx.input(|i| i.modifiers.ctrl) {
                            let v = (self.player.volume() + dy as f32 * 0.05).clamp(0.0, 3.0);
                            self.player.set_volume(v);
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
            }
            _ => {}
        }
    }

    fn on_key(&mut self, code: KeyCode) {
        let sync = self.player.sync();
        match code {
            KeyCode::Space => self.player.toggle_play(),
            KeyCode::ArrowRight => {
                if self.egui_ctx.input(|i| i.modifiers.ctrl) {
                    self.jump_chapter(true);
                } else {
                    self.player.seek_relative(5.0);
                    let pos = self.player.sync().position();
                    self.flash(format!("Seek {}", format_time(pos)));
                }
            }
            KeyCode::ArrowLeft => {
                if self.egui_ctx.input(|i| i.modifiers.ctrl) {
                    self.jump_chapter(false);
                } else {
                    self.player.seek_relative(-5.0);
                    let pos = self.player.sync().position();
                    self.flash(format!("Seek {}", format_time(pos)));
                }
            }
            KeyCode::ArrowUp => {
                if self.egui_ctx.input(|i| i.modifiers.ctrl) {
                    self.set_subtitle_offset(self.subtitle_offset + 0.03);
                } else {
                    let v = (self.player.volume() + 0.05).clamp(0.0, 3.0);
                    self.player.set_volume(v);
                    self.flash(volume_label(self.player.muted(), v));
                }
            }
            KeyCode::ArrowDown => {
                if self.egui_ctx.input(|i| i.modifiers.ctrl) {
                    self.set_subtitle_offset(self.subtitle_offset - 0.03);
                } else {
                    let v = (self.player.volume() - 0.05).clamp(0.0, 3.0);
                    self.player.set_volume(v);
                    self.flash(volume_label(self.player.muted(), v));
                }
            }
            KeyCode::KeyM => {
                self.player.toggle_mute();
                self.flash(volume_label(self.player.muted(), self.player.volume()));
            }
            KeyCode::KeyL if self.egui_ctx.input(|i| i.modifiers.ctrl) => {
                self.show_playlist = !self.show_playlist;
                if self.show_playlist {
                    self.status = format!("Playlist: {} file(s)", self.queue.len());
                }
            }
            KeyCode::KeyL => self.toggle_loop(),
            KeyCode::KeyA => self.set_ab_a(),
            KeyCode::KeyB => self.set_ab_b(),
            KeyCode::KeyP => self.save_frame(),
            KeyCode::KeyV => self.toggle_subtitles(),
            KeyCode::KeyG => self.set_subtitle_delay(self.subtitle_delay_ms - 100),
            KeyCode::KeyH => self.set_subtitle_delay(self.subtitle_delay_ms + 100),
            KeyCode::KeyZ => self.set_subtitle_scale(self.subtitle_scale - 0.1),
            KeyCode::KeyX => self.set_subtitle_scale(self.subtitle_scale + 0.1),
            KeyCode::PageDown => self.next_file(),
            KeyCode::PageUp => self.previous_file(),
            KeyCode::BracketLeft => self.change_speed(-1),
            KeyCode::BracketRight => self.change_speed(1),
            KeyCode::Comma => self.step_frames(-1),
            KeyCode::Period => self.step_frames(1),
            KeyCode::KeyF | KeyCode::F11 => self.toggle_fullscreen(),
            KeyCode::Escape => {
                if self.interaction.fullscreen {
                    self.toggle_fullscreen();
                }
            }
            KeyCode::Home => {
                self.player.seek(Duration::ZERO);
                self.flash("Seek 00:00");
            }
            KeyCode::End => {
                let d = sync.duration();
                self.player.seek(d);
                self.flash(format!("Seek {}", format_time(d)));
            }
            KeyCode::KeyO if self.egui_ctx.input(|i| i.modifiers.ctrl) => self.pick_file(),
            KeyCode::KeyS => self.show_stats = !self.show_stats,
            KeyCode::F1 => self.show_shortcuts = !self.show_shortcuts,
            _ => {}
        }
    }

    /// Show a short on-screen message (volume, speed, ...) for a moment.
    fn flash(&mut self, text: impl Into<String>) {
        self.osd_text = text.into();
        self.osd_until = std::time::Instant::now() + std::time::Duration::from_millis(1200);
    }

    fn toggle_fullscreen(&mut self) {
        let Some(window) = &self.window else { return };
        if self.interaction.fullscreen {
            window.set_fullscreen(None);
            self.interaction.fullscreen = false;
            self.flash("Fullscreen off");
        } else {
            window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            self.interaction.fullscreen = true;
            self.flash("Fullscreen");
        }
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
            self.flash(format!("Speed {:.2}x", speed));
        }
    }

    /// Step the picture by frames; stepping always leaves the player paused.
    fn step_frames(&mut self, frames: i32) {
        if self.player.sync().is_playing() {
            self.player.toggle_play();
        }
        self.player.step(frames);
        self.flash(format!(
            "Step {} frame(s)",
            if frames > 0 {
                format!("+{frames}")
            } else {
                format!("{frames}")
            }
        ));
    }

    fn toggle_loop(&mut self) {
        let sync = self.player.sync();
        let looping = !sync.is_looping();
        sync.set_looping(looping);
        self.settings.looping = looping;
        self.status = if looping {
            "Loop on".to_string()
        } else {
            "Loop off".to_string()
        };
        self.flash(if looping { "Loop on" } else { "Loop off" });
    }

    /// Save the picture currently on screen next to the video.
    fn save_frame(&mut self) {
        if self.source_frame.is_none() {
            self.status = "No picture to save yet".to_string();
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
            (Some(pts), fps) if fps > 0.5 => format!(
                " at frame {} pts {:.3}s",
                (pts.as_secs_f64() * fps).round() as u64,
                pts.as_secs_f64()
            ),
            (Some(pts), _) => format!(" at pts {:.3}s", pts.as_secs_f64()),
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
                self.status = format!("Saved {}", path.display());
            }
            Err(e) => {
                logger::error(&format!("save frame failed: {e}"));
                self.status = format!("Cannot save frame: {e}");
            }
        }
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
        self.status = format!("Screenshots: {}", dir.display());
        let message = self.status.clone();
        self.flash(message);
    }

    fn reset_screenshot_dir(&mut self) {
        self.settings.screenshot_dir = None;
        self.settings.save();
        self.status = "Screenshots: next to the video".to_string();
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
            None => self.subtitles = Subtitles::empty(),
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
                self.status = format!("Subtitles: {}", file_name(path));
                self.subtitles = subtitles;
            }
            Err(e) => {
                logger::warn(&format!("subtitles {}: {e}", path.display()));
                self.status = format!("Cannot load subtitles: {e}");
                self.subtitles = Subtitles::empty();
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

    fn toggle_subtitles(&mut self) {
        if self.subtitles.is_empty() {
            self.status = "No subtitles loaded".to_string();
            self.flash("No subtitles loaded");
            return;
        }
        self.subtitles.enabled = !self.subtitles.enabled;
        self.status = if self.subtitles.enabled {
            "Subtitles on".to_string()
        } else {
            "Subtitles off".to_string()
        };
        let message = self.status.clone();
        self.flash(message);
    }

    /// Move subtitles up or down (0.0 = default, higher lifts them up).
    fn set_subtitle_offset(&mut self, offset: f32) {
        self.subtitle_offset = offset.clamp(0.0, 0.7);
        self.settings.subtitle_offset = self.subtitle_offset;
        self.settings.save();
        self.status = format!("Subtitle position: {:.0}%", self.subtitle_offset * 100.0);
        let message = self.status.clone();
        self.flash(message);
    }

    /// Shift subtitle timing (positive = show later).
    fn set_subtitle_delay(&mut self, delay_ms: i32) {
        self.subtitle_delay_ms = delay_ms.clamp(-20_000, 20_000);
        self.settings.subtitle_delay_ms = self.subtitle_delay_ms;
        self.settings.save();
        let sign = if self.subtitle_delay_ms >= 0 { "+" } else { "" };
        self.status = format!("Subtitle delay: {sign}{} ms", self.subtitle_delay_ms);
        let message = self.status.clone();
        self.flash(message);
    }

    /// Scale subtitle text relative to the default size.
    fn set_subtitle_scale(&mut self, scale: f32) {
        self.subtitle_scale = scale.clamp(0.5, 2.5);
        self.settings.subtitle_scale = self.subtitle_scale;
        self.settings.save();
        self.status = format!("Subtitle size: {:.0}%", self.subtitle_scale * 100.0);
        let message = self.status.clone();
        self.flash(message);
    }

    /// How the picture fits inside the window.
    fn set_video_fit(&mut self, fit: VideoFit) {
        self.video_fit = fit;
        self.settings.video_fit = fit;
        self.settings.save();
        self.status = format!(
            "Video: {}",
            match fit {
                VideoFit::Fit => "Fit",
                VideoFit::Stretch => "Stretch",
                VideoFit::Fill => "Fill",
            }
        );
        self.flash(self.status.clone());
    }

    /// Turn the picture by `degrees` (90, 180, 270) without leaving the menu.
    fn rotate_by(&mut self, degrees: u16) {
        self.rotation = (self.rotation + degrees) % 360;
        self.settings.rotation = self.rotation;
        self.settings.save();
        self.flash(format!("Rotation {}°", self.rotation));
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
        if ui.button("Rotate 90°").clicked() {
            self.rotate_by(90);
        }
        if ui.button("Rotate 180°").clicked() {
            self.rotate_by(180);
        }
        if ui.button("Rotate 270°").clicked() {
            self.rotate_by(270);
        }
        ui.separator();
        if ui.checkbox(&mut self.flip_h, "Flip horizontal").changed() {
            self.settings.flip_h = self.flip_h;
            self.settings.save();
            self.flash(if self.flip_h {
                "Flip horizontal on"
            } else {
                "Flip horizontal off"
            });
        }
        if ui.checkbox(&mut self.flip_v, "Flip vertical").changed() {
            self.settings.flip_v = self.flip_v;
            self.settings.save();
            self.flash(if self.flip_v {
                "Flip vertical on"
            } else {
                "Flip vertical off"
            });
        }
        if ui.button("Reset").clicked() {
            self.reset_orientation();
        }
    }

    /// Shared by the View menu and the context menu: picture sliders.
    fn adjustments_menu(&mut self, ui: &mut egui::Ui) {
        let brightness =
            ui.add(egui::Slider::new(&mut self.brightness, -0.5..=0.5).text("Brightness"));
        let contrast = ui.add(egui::Slider::new(&mut self.contrast, 0.5..=2.0).text("Contrast"));
        let saturation =
            ui.add(egui::Slider::new(&mut self.saturation, 0.0..=2.0).text("Saturation"));
        let gamma = ui.add(egui::Slider::new(&mut self.settings.gamma, 0.4..=3.0).text("Gamma"));
        let zoom = ui.add(egui::Slider::new(&mut self.zoom, 0.5..=4.0).text("Zoom"));
        if brightness.changed()
            || contrast.changed()
            || saturation.changed()
            || gamma.changed()
            || zoom.changed()
        {
            self.flash("Picture adjustments updated");
        }
        if ui.button("Reset").clicked() {
            self.brightness = 0.0;
            self.contrast = 1.0;
            self.saturation = 1.0;
            self.settings.gamma = 1.0;
            self.zoom = 1.0;
            self.flash("Picture adjustments reset");
        }
        self.settings.brightness = self.brightness;
        self.settings.contrast = self.contrast;
        self.settings.saturation = self.saturation;
        self.settings.zoom = self.zoom;
    }

    /// Shared by the Playback menu and the context menu: the fps cap list.
    fn fps_limit_menu(&mut self, ui: &mut egui::Ui, source_fps: Option<f64>) {
        if let Some(fps) = source_fps {
            ui.label(format!("Source: {fps:.2} fps"));
        }
        if ui
            .selectable_label(self.settings.fps_limit == 0, "Unlimited")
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
            ui.label("Custom");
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
            w.set_window_level(if on {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
        }
        self.status = if on {
            "Always on top: on".into()
        } else {
            "Always on top: off".into()
        };
    }

    fn set_audio_delay(&mut self, delay_ms: i32) {
        self.audio_delay_ms = delay_ms.clamp(-20_000, 20_000);
        self.settings.audio_delay_ms = self.audio_delay_ms;
        self.settings.save();
        self.player.sync().set_audio_delay(self.audio_delay_ms);
        let sign = if self.audio_delay_ms >= 0 { "+" } else { "" };
        self.status = format!("Audio delay: {sign}{} ms", self.audio_delay_ms);
    }

    /// Limit how many pictures per second are presented; 0 means unlimited.
    fn set_fps_limit(&mut self, limit: u32) {
        let limit = limit.min(360);
        self.settings.fps_limit = limit;
        self.settings.save();
        self.player.set_fps_limit(limit);
        self.status = if limit == 0 {
            "Frame rate: unlimited".to_string()
        } else {
            format!("Frame rate limit: {limit} fps")
        };
    }

    /// Right-click menu on the picture. Kept to actions that are useful in the
    /// moment; the menu bar still holds the full set.
    fn video_context_menu(&mut self, response: &egui::Response, has_file: bool, playing: bool) {
        response.context_menu(|ui| {
            ui.set_min_width(280.0);
            ui.spacing_mut().item_spacing.y = 4.0;

            if ui.button("Open...   Ctrl+O").clicked() {
                ui.close_menu();
                self.pick_file();
            }
            if has_file {
                ui.separator();
                let play_label = if playing {
                    "Pause   Space"
                } else {
                    "Play   Space"
                };
                if ui.button(play_label).clicked() {
                    ui.close_menu();
                    self.player.toggle_play();
                }
                if ui.button("Stop").clicked() {
                    ui.close_menu();
                    self.player.stop();
                }
                if ui.button("Save frame as PNG   P").clicked() {
                    ui.close_menu();
                    self.save_frame();
                }
                if let Some(info) = self.player.info() {
                    if !info.chapters.is_empty() {
                        ui.menu_button("Chapters", |ui| {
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
                ui.menu_button("Picture", |ui| self.picture_context_menu(ui));
                ui.menu_button("Playback options", |ui| self.playback_context_menu(ui));
            } else if ui.button("Fullscreen   F11").clicked() {
                ui.close_menu();
                self.toggle_fullscreen();
            }
            ui.menu_button("More", |ui| self.more_context_menu(ui, has_file));
        });
    }

    fn playlist_context_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Playlist", |ui| {
            ui.checkbox(&mut self.show_playlist, "Show playlist panel   Ctrl+L");
            if ui.button("Add files...").clicked() {
                ui.close_menu();
                self.add_files();
            }
            ui.separator();
            let mut shuffle = self.shuffle;
            if ui.checkbox(&mut shuffle, "Shuffle").changed() {
                self.set_shuffle(shuffle);
            }
            let mut repeat = self.repeat_all;
            if ui.checkbox(&mut repeat, "Repeat all").changed() {
                self.set_repeat_all(repeat);
            }
        });
    }

    fn picture_context_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Video fit", |ui| {
            for (label, fit) in [
                ("Fit (keep aspect)", VideoFit::Fit),
                ("Stretch", VideoFit::Stretch),
                ("Fill (crop)", VideoFit::Fill),
            ] {
                if ui.selectable_label(self.video_fit == fit, label).clicked() {
                    self.set_video_fit(fit);
                    ui.close_menu();
                }
            }
        });
        ui.menu_button("Rotation / Flip", |ui| self.orientation_menu(ui));
        ui.menu_button("Adjustments", |ui| self.adjustments_menu(ui));
        ui.menu_button("Frame rate limit", |ui| self.fps_limit_menu(ui, None));

        let mut deinterlace = self.deinterlace;
        if ui.checkbox(&mut deinterlace, "Deinterlace").changed() {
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
    }

    fn playback_context_menu(&mut self, ui: &mut egui::Ui) {
        let mut normalize = self.normalize_audio;
        if ui.checkbox(&mut normalize, "Audio normalization").changed() {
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
        ui.menu_button("Sleep timer", |ui| {
            for minutes in [15u32, 30, 45, 60, 90] {
                if ui.button(format!("{minutes} minutes")).clicked() {
                    self.set_sleep_minutes(minutes);
                    ui.close_menu();
                }
            }
            if ui.button("At end of file").clicked() {
                self.sleep_at_end_of_file();
                ui.close_menu();
            }
            if ui
                .add_enabled(
                    self.sleep_at.is_some() || self.sleep_end_of_file,
                    egui::Button::new("Off"),
                )
                .clicked()
            {
                self.cancel_sleep_timer();
                ui.close_menu();
            }
        });
    }

    fn more_context_menu(&mut self, ui: &mut egui::Ui, has_file: bool) {
        if ui.button("Open URL...").clicked() {
            ui.close_menu();
            self.open_url_dialog();
        }
        if has_file && ui.button("Add bookmark").clicked() {
            ui.close_menu();
            self.add_bookmark();
        }
        ui.menu_button("Screenshots", |ui| {
            if ui.button("Choose folder...").clicked() {
                ui.close_menu();
                self.pick_screenshot_dir();
            }
            if ui
                .add_enabled(
                    self.settings.screenshot_dir.is_some(),
                    egui::Button::new("Save next to the video"),
                )
                .clicked()
            {
                ui.close_menu();
                self.reset_screenshot_dir();
            }
        });
        if has_file {
            if ui.button("Subtitles on / off   V").clicked() {
                ui.close_menu();
                self.toggle_subtitles();
            }
            if ui.button("Fullscreen   F11").clicked() {
                ui.close_menu();
                self.toggle_fullscreen();
            }
        }
        let mut aot = self.always_on_top;
        if ui.checkbox(&mut aot, "Always on top").changed() {
            self.set_always_on_top(aot);
        }
        ui.separator();
        ui.checkbox(&mut self.show_stats, "Playback statistics   S");
        ui.checkbox(&mut self.show_media_info, "Media information");
        if ui.button("Keyboard shortcuts   F1").clicked() {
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

    fn sleep_at_end_of_file(&mut self) {
        self.sleep_at = None;
        self.sleep_end_of_file = true;
        self.flash("Sleep timer: pause at end of file");
    }

    fn cancel_sleep_timer(&mut self) {
        self.sleep_at = None;
        self.sleep_end_of_file = false;
        self.status = "Sleep timer off".to_string();
        let message = self.status.clone();
        self.flash(message);
    }

    fn set_shuffle(&mut self, on: bool) {
        self.shuffle = on;
        self.settings.shuffle = on;
        self.settings.save();
        self.flash(if on {
            "Playlist shuffle on"
        } else {
            "Playlist shuffle off"
        });
    }

    fn set_repeat_all(&mut self, on: bool) {
        self.repeat_all = on;
        self.settings.repeat_all = on;
        self.settings.save();
        self.flash(if on {
            "Repeat all on"
        } else {
            "Repeat all off"
        });
    }

    /// Jump to the next or previous chapter start.
    fn jump_chapter(&mut self, forward: bool) {
        let Some(info) = self.player.info() else {
            return;
        };
        if info.chapters.is_empty() {
            self.status = "No chapters in this file".to_string();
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
                    "Last chapter"
                } else {
                    "First chapter"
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
                self.status = format!(
                    "Audio output: {}",
                    self.player.audio_device_name().unwrap_or("System default")
                );
                logger::info(&self.status);
            }
            Err(error) => {
                logger::warn(&format!("audio output: {error}"));
                self.status = format!("Cannot change audio output: {error}");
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
        self.status = format!("A-B: point A set ({})", format_time(pos));
        self.flash(self.status.clone());
    }
    fn set_ab_b(&mut self) {
        let pos = self.player.sync().position();
        self.ab_b = Some(pos);
        if let Some(a) = self.ab_a {
            self.player.set_ab_loop(Some((a.min(pos), a.max(pos))));
        }
        self.status = format!("A-B: point B set ({})", format_time(pos));
        self.flash(self.status.clone());
    }
    fn clear_ab(&mut self) {
        self.ab_a = None;
        self.ab_b = None;
        self.player.set_ab_loop(None);
        self.status = "A-B loop cleared".into();
        self.flash(self.status.clone());
    }

    fn add_bookmark(&mut self) {
        let pos = self.player.sync().position();
        if !self.bookmarks.contains(&pos) {
            self.bookmarks.push(pos);
            self.bookmarks.sort();
        }
        self.status = format!("Bookmark added at {}", format_time(pos));
        self.save_current_playback_history();
    }

    fn clear_bookmarks(&mut self) {
        self.bookmarks.clear();
        self.save_current_playback_history();
        self.status = "Bookmarks cleared for this file".to_owned();
        self.flash(self.status.clone());
    }

    fn save_current_playback_history(&mut self) {
        let Some(info) = self.player.info() else {
            return;
        };
        let path = PathBuf::from(&info.path);
        // A finished file starts over next time: storing the end position would
        // reopen it at a point where nothing is left to play.
        let mut position = self.player.sync().position();
        if self.player.sync().ended()
            || (!info.duration.is_zero() && position + Duration::from_secs(2) >= info.duration)
        {
            position = Duration::ZERO;
        }
        self.last_history_position = position;
        self.settings
            .set_playback_history(&path, position, &self.bookmarks);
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
                self.status = format!("Playlist saved: {}", file_name(&path));
            }
        }
    }

    fn load_playlist(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Playlist", &["m3u", "m3u8"])
            .pick_file()
        {
            if let Ok(content) = std::fs::read_to_string(&path) {
                let files: Vec<PathBuf> = content
                    .trim_start_matches('\u{feff}')
                    .lines()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .map(|entry| {
                        let source = PathBuf::from(entry);
                        if is_remote_source(&source) || source.is_absolute() {
                            source
                        } else {
                            path.parent()
                                .unwrap_or(std::path::Path::new("."))
                                .join(source)
                        }
                    })
                    .filter(|p| is_remote_source(p) || p.is_file())
                    .collect();
                if !files.is_empty() {
                    self.queue = files;
                    self.queue_index = 0;
                    if let Some(first) = self.queue.first().cloned() {
                        self.load_path(first);
                    }
                    self.status = format!("Playlist: {} file(s)", self.queue.len());
                }
            }
        }
    }

    // -------------------------------------------------------------- playlist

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
        self.status = format!("Playlist: {} file(s)", self.queue.len());
    }

    fn next_file(&mut self) {
        if self.queue.is_empty() {
            self.status = "End of playlist".to_string();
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
            None => self.status = "End of playlist".to_string(),
        }
    }

    fn previous_file(&mut self) {
        if self.queue.is_empty() {
            self.status = "Start of playlist".to_string();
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
            None => self.status = "Start of playlist".to_string(),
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
        self.status = format!("Playlist: {} file(s)", self.queue.len());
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
                self.status = "Playlist cleared".to_string();
            }
        }
    }

    /// The playlist side panel. Every change is deferred so the rows can borrow
    /// the queue while they are drawn.
    fn playlist_panel(&mut self, ctx: &egui::Context) {
        if !self.show_playlist {
            return;
        }
        let entries = self.queue.clone();
        let mut actions: Vec<PlaylistAction> = Vec::new();
        let mut close = false;
        let mut drop_move: Option<(usize, usize)> = None;
        egui::SidePanel::right("playlist_panel")
            .resizable(true)
            .default_width(280.0)
            .min_width(210.0)
            .frame(
                egui::Frame::none()
                    .fill(Color::PANEL.to_egui())
                    .inner_margin(8.0),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(format!("Playlist ({})", entries.len()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Close").clicked() {
                            close = true;
                        }
                    });
                });
                ui.separator();
                if entries.is_empty() {
                    ui.label(
                        egui::RichText::new("No files in the playlist.")
                            .color(Color::MUTED.to_egui()),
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
                                                        .on_hover_text("Remove")
                                                        .clicked()
                                                    {
                                                        actions.push(PlaylistAction::Remove(index));
                                                    }
                                                    if ui
                                                        .add_enabled(
                                                            index + 1 < entries.len(),
                                                            egui::Button::new("↓").small(),
                                                        )
                                                        .on_hover_text("Move down")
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
                                                        .on_hover_text("Move up")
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
                                            egui::Stroke::new(2.0_f32, Color::ACCENT.to_egui()),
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
                        .selectable_label(self.shuffle, "Shuffle")
                        .on_hover_text("Play the list in random order")
                        .clicked()
                    {
                        let shuffle = !self.shuffle;
                        self.set_shuffle(shuffle);
                    }
                    if ui
                        .selectable_label(self.repeat_all, "Repeat all")
                        .on_hover_text("Wrap around instead of stopping")
                        .clicked()
                    {
                        let repeat = !self.repeat_all;
                        self.set_repeat_all(repeat);
                    }
                    if ui.small_button("Add files...").clicked() {
                        actions.push(PlaylistAction::Add);
                    }
                    if ui.small_button("Save...").clicked() {
                        actions.push(PlaylistAction::Save);
                    }
                    if ui.small_button("Load...").clicked() {
                        actions.push(PlaylistAction::Load);
                    }
                    if ui
                        .add_enabled(!entries.is_empty(), egui::Button::new("Clear").small())
                        .clicked()
                    {
                        actions.push(PlaylistAction::Clear);
                    }
                });
            });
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
            self.status = format!("Playlist: {} file(s)", self.queue.len());
            return;
        }
        self.open_path(path);
    }

    /// Open a file picked or dropped by hand: it becomes the playlist.
    fn open_path(&mut self, path: PathBuf) {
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
                if let Some(gfx) = self.gfx.as_mut() {
                    self.texture.clear(&mut gfx.egui_renderer);
                }
                self.source_frame = None;
                self.adjusted.clear();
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
                    self.status = format!("Opened: {}", path.display());
                }
                if let Some(window) = &self.window {
                    window.set_title(&format!("{} - MH3 Video Player", source_name(&path)));
                }
                self.settings.push_recent(&path);
                self.settings.save();
                self.advanced_from = None;
                self.sub_source = None;
                self.subtitles = Subtitles::empty();
                if !is_remote_source(&path) {
                    self.load_sibling_subtitles(&path);
                }
                // Without an external file, read the file's own text subtitles.
                if self.subtitles.is_empty() {
                    let track = self.player.info().and_then(|info| {
                        info.subtitle_tracks
                            .iter()
                            .find(|track| track.supported)
                            .cloned()
                    });
                    if let Some(track) = track {
                        self.player.set_subtitle_track(Some(track.ordinal));
                        self.sub_source = Some(track.ordinal);
                        self.status = format!("Subtitles: track {}", track.ordinal + 1);
                    }
                }
                // Resume from last position for this file.
                self.ab_a = None;
                self.ab_b = None;
                self.player.set_ab_loop(None);
                let history = self.settings.playback_history_for(&path);
                self.bookmarks = history
                    .as_ref()
                    .map(|entry| entry.bookmarks.clone())
                    .unwrap_or_default();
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
                    self.status = format!("{} (resumed)", self.status);
                }
                self.last_history_save = std::time::Instant::now();
            }
            Err(e) => {
                logger::error(&format!("open failed: {e}"));
                self.status = format!("Cannot open file: {e}");
            }
        }
    }

    // ------------------------------------------------------------------- UI

    fn build_ui(&mut self, ctx: &egui::Context) {
        // Cues decoded since the last frame join whichever track is on.
        for event in self.player.drain_subtitles() {
            self.subtitles.push_cue(event.start, event.end, event.text);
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
                }
            }
        }

        // ---- menu bar ----
        egui::TopBottomPanel::top("menu_bar")
            .frame(
                egui::Frame::none()
                    .fill(Color::PANEL.to_egui())
                    .inner_margin(6.0),
            )
            .show(ctx, |ui| {
                egui::menu::bar(ui, |ui| {
                    ui.menu_button("File", |ui| {
                        if ui.button("Open...   Ctrl+O").clicked() {
                            ui.close_menu();
                            self.pick_file();
                        }
                        if ui.button("Open URL...").clicked() {
                            ui.close_menu();
                            self.open_url_dialog();
                        }
                        ui.menu_button("Screenshots", |ui| {
                            if ui.button("Choose folder...").clicked() {
                                ui.close_menu();
                                self.pick_screenshot_dir();
                            }
                            if ui
                                .add_enabled(
                                    self.settings.screenshot_dir.is_some(),
                                    egui::Button::new("Save next to the video"),
                                )
                                .clicked()
                            {
                                ui.close_menu();
                                self.reset_screenshot_dir();
                            }
                            if let Some(dir) = &self.settings.screenshot_dir {
                                ui.label(
                                    egui::RichText::new(dir.display().to_string())
                                        .color(Color::MUTED.to_egui())
                                        .small(),
                                );
                            }
                        });
                        if ui.button("Add files to playlist...").clicked() {
                            ui.close_menu();
                            self.add_files();
                        }
                        if ui.button("Save playlist...").clicked() {
                            ui.close_menu();
                            self.save_playlist();
                        }
                        if ui.button("Load playlist...").clicked() {
                            ui.close_menu();
                            self.load_playlist();
                        }
                        ui.separator();
                        let recent: Vec<PathBuf> = self.player.playlist().to_vec();
                        if recent.is_empty() {
                            ui.add_enabled(false, egui::Button::new("No recent files"));
                        } else {
                            ui.menu_button("Recent", |ui| {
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
                            .add_enabled(in_queue, egui::Button::new("Previous file   PageUp"))
                            .clicked()
                        {
                            ui.close_menu();
                            self.previous_file();
                        }
                        if ui
                            .add_enabled(in_queue, egui::Button::new("Next file   PageDown"))
                            .clicked()
                        {
                            ui.close_menu();
                            self.next_file();
                        }
                        if in_queue && ui.button("Clear playlist").clicked() {
                            self.queue.truncate(self.queue_index + 1);
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui.button("Exit").clicked() {
                            self.exit_requested = true;
                            ui.close_menu();
                        }
                    });

                    ui.menu_button("Playback", |ui| {
                        let label = if playing {
                            "Pause   Space"
                        } else {
                            "Play   Space"
                        };
                        if ui.button(label).clicked() {
                            self.player.toggle_play();
                            ui.close_menu();
                        }
                        if ui.button("Stop").clicked() {
                            self.player.stop();
                            ui.close_menu();
                        }
                        let mut looping = sync.is_looping();
                        if ui.checkbox(&mut looping, "Loop   L").changed() {
                            self.player.sync().set_looping(looping);
                            self.settings.looping = looping;
                        }
                        ui.separator();
                        ui.menu_button("A-B loop", |ui| {
                            if ui.button("Set point A").clicked() {
                                self.set_ab_a();
                                ui.close_menu();
                            }
                            if ui.button("Set point B").clicked() {
                                self.set_ab_b();
                                ui.close_menu();
                            }
                            if ui.button("Clear").clicked() {
                                self.clear_ab();
                                ui.close_menu();
                            }
                            if let (Some(a), Some(b)) = (self.ab_a, self.ab_b) {
                                ui.label(format!("A {}  B {}", format_time(a), format_time(b)));
                            }
                        });
                        ui.menu_button("Audio delay", |ui| {
                            if ui.button("-100 ms").clicked() {
                                self.set_audio_delay(self.audio_delay_ms - 100);
                            }
                            if ui.button("+100 ms").clicked() {
                                self.set_audio_delay(self.audio_delay_ms + 100);
                            }
                            if ui.button("Reset").clicked() {
                                self.set_audio_delay(0);
                            }
                            let sign = if self.audio_delay_ms >= 0 { "+" } else { "" };
                            ui.label(format!("{sign}{} ms", self.audio_delay_ms));
                        });
                        let output_menu = ui.menu_button("Audio output", |ui| {
                            if ui
                                .selectable_label(
                                    self.settings.audio_device.is_none(),
                                    "System default",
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
                            if ui.button("Refresh devices").clicked() {
                                self.audio_devices = Player::output_devices();
                            }
                            if !self.player.has_audio_device() {
                                ui.label("No audio output is active");
                            }
                        });
                        if output_menu.response.clicked() {
                            self.audio_devices = Player::output_devices();
                        }
                        if ui.button("Add bookmark").clicked() {
                            self.add_bookmark();
                            ui.close_menu();
                        }
                        ui.checkbox(&mut self.show_bookmarks, "Bookmarks window");
                        if let Some(info) = info.as_ref() {
                            if info.audio_tracks.len() > 1 {
                                ui.menu_button("Audio track", |ui| {
                                    for track in &info.audio_tracks {
                                        if ui
                                            .selectable_label(
                                                info.audio_track == track.ordinal,
                                                track_label(track),
                                            )
                                            .clicked()
                                        {
                                            self.player.set_audio_track(track.ordinal);
                                            ui.close_menu();
                                        }
                                    }
                                });
                            }
                        }
                        if ui.button("Save frame as image   P").clicked() {
                            ui.close_menu();
                            self.save_frame();
                        }
                        ui.separator();
                        for (label, delta) in [
                            ("Back 10s   \u{2190}", -10.0),
                            ("Forward 10s   \u{2192}", 10.0),
                        ] {
                            if ui.button(label).clicked() {
                                self.player.seek_relative(delta);
                                ui.close_menu();
                            }
                        }
                        ui.separator();
                        ui.menu_button("Frame rate limit", |ui| {
                            self.fps_limit_menu(ui, info.as_ref().map(|i| i.frame_rate))
                        });
                        ui.menu_button("Speed", |ui| {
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
                        if ui.button("Mute   M").clicked() {
                            self.player.toggle_mute();
                            ui.close_menu();
                        }
                        ui.separator();
                        let has_chapters =
                            info.as_ref().is_some_and(|info| !info.chapters.is_empty());
                        ui.menu_button("Chapters   Ctrl+←/→", |ui| {
                            if !has_chapters {
                                ui.label("No chapters in this file");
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
                        ui.menu_button("Sleep timer", |ui| {
                            for minutes in [15u32, 30, 45, 60, 90] {
                                if ui.button(format!("{minutes} minutes")).clicked() {
                                    self.set_sleep_minutes(minutes);
                                    ui.close_menu();
                                }
                            }
                            if ui.button("At end of file").clicked() {
                                self.sleep_at_end_of_file();
                                ui.close_menu();
                            }
                            if ui
                                .add_enabled(
                                    self.sleep_at.is_some() || self.sleep_end_of_file,
                                    egui::Button::new("Off"),
                                )
                                .clicked()
                            {
                                self.cancel_sleep_timer();
                                ui.close_menu();
                            }
                        });
                        ui.separator();
                        let mut shuffle = self.shuffle;
                        if ui.checkbox(&mut shuffle, "Shuffle playlist").changed() {
                            self.set_shuffle(shuffle);
                        }
                        let mut repeat = self.repeat_all;
                        if ui.checkbox(&mut repeat, "Repeat playlist").changed() {
                            self.set_repeat_all(repeat);
                        }
                    });

                    ui.menu_button("Subtitles", |ui| {
                        if ui.button("Load subtitles...").clicked() {
                            ui.close_menu();
                            self.pick_subtitles();
                        }
                        let mut enabled = self.subtitles.enabled;
                        let loaded = !self.subtitles.is_empty();
                        if ui
                            .add_enabled(
                                loaded,
                                egui::Checkbox::new(&mut enabled, "Show subtitles   V"),
                            )
                            .changed()
                        {
                            self.subtitles.enabled = enabled;
                        }
                        ui.separator();
                        ui.label("Position");
                        ui.horizontal(|ui| {
                            if ui.button("Lower").clicked() {
                                self.set_subtitle_offset(self.subtitle_offset - 0.03);
                            }
                            if ui.button("Higher").clicked() {
                                self.set_subtitle_offset(self.subtitle_offset + 0.03);
                            }
                            if ui.button("Reset").clicked() {
                                self.set_subtitle_offset(0.0);
                            }
                        });
                        ui.label(
                            egui::RichText::new(format!(
                                "Offset: {:.0}%  (Ctrl+↑ / Ctrl+↓)",
                                self.subtitle_offset * 100.0
                            ))
                            .color(Color::MUTED.to_egui())
                            .small(),
                        );
                        ui.separator();
                        ui.label("Timing");
                        ui.horizontal(|ui| {
                            if ui.button("−100 ms").clicked() {
                                self.set_subtitle_delay(self.subtitle_delay_ms - 100);
                            }
                            if ui.button("+100 ms").clicked() {
                                self.set_subtitle_delay(self.subtitle_delay_ms + 100);
                            }
                            if ui.button("Reset").clicked() {
                                self.set_subtitle_delay(0);
                            }
                        });
                        let sign = if self.subtitle_delay_ms >= 0 { "+" } else { "" };
                        ui.label(
                            egui::RichText::new(format!(
                                "Delay: {sign}{} ms  (G / H)",
                                self.subtitle_delay_ms
                            ))
                            .color(Color::MUTED.to_egui())
                            .small(),
                        );
                        ui.separator();
                        ui.label("Size");
                        ui.horizontal(|ui| {
                            if ui.button("Smaller").clicked() {
                                self.set_subtitle_scale(self.subtitle_scale - 0.1);
                            }
                            if ui.button("Larger").clicked() {
                                self.set_subtitle_scale(self.subtitle_scale + 0.1);
                            }
                            if ui.button("Reset").clicked() {
                                self.set_subtitle_scale(1.0);
                            }
                        });
                        ui.label(
                            egui::RichText::new(format!(
                                "Scale: {:.0}%  (Z / X)",
                                self.subtitle_scale * 100.0
                            ))
                            .color(Color::MUTED.to_egui())
                            .small(),
                        );
                        ui.separator();
                        ui.menu_button("Appearance", |ui| {
                            let mut changed = false;
                            ui.horizontal(|ui| {
                                ui.label("Text color");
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
                                    .text("Background opacity"),
                                )
                                .changed();
                            changed |= ui
                                .checkbox(&mut self.settings.subtitle_outline, "Text outline")
                                .changed();
                            if ui.button("Reset appearance").clicked() {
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
                                ui.menu_button("Internal tracks", |ui| {
                                    for track in &info.subtitle_tracks {
                                        let mut name = subtitle_track_label(track);
                                        if !track.supported {
                                            name.push_str("  (bitmap, unsupported)");
                                        }
                                        let active = self.sub_source == Some(track.ordinal);
                                        if ui.selectable_label(active, name).clicked() {
                                            self.subtitles = Subtitles::empty();
                                            self.player.set_subtitle_track(Some(track.ordinal));
                                            self.sub_source = Some(track.ordinal);
                                            self.status =
                                                format!("Subtitles: track {}", track.ordinal + 1);
                                            ui.close_menu();
                                        }
                                    }
                                    if ui
                                        .selectable_label(self.sub_source.is_none(), "Off")
                                        .clicked()
                                    {
                                        self.subtitles = Subtitles::empty();
                                        self.player.set_subtitle_track(None);
                                        self.sub_source = None;
                                        ui.close_menu();
                                    }
                                });
                            }
                        }
                        let label = match (self.subtitles.path.as_ref(), self.sub_source) {
                            (Some(path), _) => {
                                format!("{} ({} lines)", file_name(path), self.subtitles.len())
                            }
                            (None, Some(ordinal)) => format!(
                                "internal track {} ({} cues)",
                                ordinal + 1,
                                self.subtitles.len()
                            ),
                            (None, None) => "no subtitles".to_string(),
                        };
                        ui.label(
                            egui::RichText::new(crate::utils::text::for_ui(&label))
                                .color(Color::MUTED.to_egui())
                                .small(),
                        );
                    });

                    ui.menu_button("View", |ui| {
                        if ui.button("Fullscreen   F11").clicked() {
                            self.toggle_fullscreen();
                            ui.close_menu();
                        }
                        let mut aot = self.always_on_top;
                        if ui.checkbox(&mut aot, "Always on top").changed() {
                            self.set_always_on_top(aot);
                        }
                        let mut hardware = self.hardware_decoding;
                        if ui
                            .checkbox(&mut hardware, "Hardware decoding (D3D11)")
                            .on_hover_text(
                                "Applies to the next file. Falls back to software when \
                                 the GPU or codec is unsupported.",
                            )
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
                        ui.separator();
                        let mut deinterlace = self.deinterlace;
                        if ui
                            .checkbox(&mut deinterlace, "Deinterlace")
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
                        let mut normalize = self.normalize_audio;
                        if ui
                            .checkbox(&mut normalize, "Audio normalization")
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
                        ui.separator();
                        ui.menu_button("Video fit", |ui| {
                            for (label, fit) in [
                                ("Fit (keep aspect)", VideoFit::Fit),
                                ("Stretch", VideoFit::Stretch),
                                ("Fill (crop)", VideoFit::Fill),
                            ] {
                                if ui.selectable_label(self.video_fit == fit, label).clicked() {
                                    self.set_video_fit(fit);
                                    ui.close_menu();
                                }
                            }
                        });
                        ui.menu_button("Rotation / Flip", |ui| self.orientation_menu(ui));
                        ui.menu_button("Adjustments", |ui| self.adjustments_menu(ui));
                        ui.separator();
                        ui.checkbox(&mut self.show_stats, "Playback statistics   S");
                        ui.checkbox(&mut self.show_media_info, "Media information");
                        if ui
                            .checkbox(&mut self.show_playlist, "Playlist panel   Ctrl+L")
                            .changed()
                        {
                            self.status = format!("Playlist: {} file(s)", self.queue.len());
                        }
                    });

                    ui.menu_button("Help", |ui| {
                        ui.checkbox(&mut self.show_shortcuts, "Keyboard shortcuts   F1");
                        if ui.button("About").clicked() {
                            self.show_about = true;
                            ui.close_menu();
                        }
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new("MH3 Video Player")
                                .color(Color::MUTED.to_egui())
                                .small(),
                        );
                    });
                });
            });

        // ---- playlist panel ----
        self.playlist_panel(ctx);

        // ---- video area ----
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Color::BLACK.to_egui()))
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                let mut picture_rect: Option<egui::Rect> = None;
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
                        // Subtitles follow the visible picture area.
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
                } else if has_file {
                    controls::empty_state(ui, "Loading...", "Decoding the first frame");
                } else {
                    controls::empty_state(
                        ui,
                        "Drop a video here",
                        "or press Ctrl+O to open a file",
                    );
                }

                // Overlays
                let painter = ui.painter();
                if has_file && !playing && !snapshot.ended {
                    controls::overlay_badge(painter, rect, "Paused");
                }
                if snapshot.ended {
                    controls::overlay_badge(painter, rect, "End of file");
                }

                // Subtitles sit on the picture itself, not on the letterbox.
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
                let response =
                    ui.interact(rect, ui.id().with("video_surface"), egui::Sense::click());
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
        // before the release frame is processed.
        let controls_visible = controls_visible(
            ctx,
            playing,
            self.started.elapsed().as_secs_f64(),
            self.interaction.controls_until,
            self.control_bar.is_interacting(),
        );
        if !controls_visible {
            self.control_bar.reset_waveform();
        }

        if controls_visible {
            let panel = egui::TopBottomPanel::bottom("controls")
                .frame(
                    egui::Frame::none()
                        .fill(Color::PANEL.to_egui())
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
                    .fill(Color::ROOT.to_egui())
                    .inner_margin(egui::Margin::symmetric(14.0, 4.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(crate::utils::text::for_ui(&self.status))
                            .color(Color::MUTED.to_egui())
                            .small(),
                    );
                    if let Some(at) = self.sleep_at {
                        let remaining = at.saturating_duration_since(std::time::Instant::now());
                        let secs = remaining.as_secs();
                        ui.label(
                            egui::RichText::new(format!("Sleep {:02}:{:02}", secs / 60, secs % 60))
                                .color(Color::ACCENT.to_egui())
                                .small(),
                        );
                    } else if self.sleep_end_of_file {
                        ui.label(
                            egui::RichText::new("Sleep at end")
                                .color(Color::ACCENT.to_egui())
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
                                .color(Color::MUTED.to_egui())
                                .small(),
                            );
                        }
                    });
                });
            });
        self.bottom_inset += status_panel.response.rect.height();

        // ---- stats window ----
        if self.show_stats {
            egui::Window::new("Playback statistics")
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
                                ui.label(egui::RichText::new(k).color(Color::MUTED.to_egui()));
                                ui.label(crate::utils::text::for_ui(&v));
                                ui.end_row();
                            }
                        });
                });
        }

        if self.show_shortcuts {
            egui::Window::new("Keyboard shortcuts")
                .open(&mut self.show_shortcuts)
                .default_width(340.0)
                .show(ctx, |ui| {
                    let rows = [
                        ("Space", "Play / pause"),
                        ("\u{2190} / \u{2192}", "Seek 5 s"),
                        ("\u{2191} / \u{2193}", "Volume"),
                        ("M", "Mute"),
                        ("F11 / F", "Fullscreen"),
                        ("Home / End", "Start / end"),
                        ("Ctrl+O", "Open file"),
                        ("[ / ]", "Slower / faster"),
                        (". / ,", "Next / previous frame"),
                        ("L", "Loop"),
                        ("A / B", "Set A-B loop start / end"),
                        ("P", "Save frame as image"),
                        ("V", "Subtitles on / off"),
                        ("Ctrl+↑ / Ctrl+↓", "Move subtitles up / down"),
                        ("G / H", "Subtitle delay − / +"),
                        ("Z / X", "Subtitle size − / +"),
                        ("PageUp / PageDown", "Previous / next file"),
                        ("Ctrl+L", "Playlist panel"),
                        ("Ctrl+← / Ctrl+→", "Previous / next chapter"),
                        ("S", "Statistics"),
                        ("Double click", "Fullscreen"),
                    ];
                    egui::Grid::new("shortcut_grid")
                        .num_columns(2)
                        .spacing([18.0, 4.0])
                        .show(ui, |ui| {
                            for (k, v) in rows {
                                ui.label(
                                    egui::RichText::new(k)
                                        .monospace()
                                        .color(Color::ACCENT.to_egui()),
                                );
                                ui.label(v);
                                ui.end_row();
                            }
                        });
                });
        }

        if self.show_about {
            egui::Window::new("About")
                .open(&mut self.show_about)
                .show(ctx, |ui| {
                    ui.heading("MH3 Video Player");
                    ui.label("A Rust video player: winit + wgpu + egui + ffmpeg-next + cpal");
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(
                            "Hardware-accelerated UI, FFmpeg decoding, \
                             audio clock driven A/V sync.",
                        )
                        .color(Color::MUTED.to_egui()),
                    );
                });
        }

        if self.show_open_url {
            let mut open = self.show_open_url;
            let mut do_open = false;
            let mut do_cancel = false;
            egui::Window::new("Open URL")
                .open(&mut open)
                .default_width(420.0)
                .show(ctx, |ui| {
                    ui.label("Media URL:");
                    ui.text_edit_singleline(&mut self.open_url_text);
                    ui.horizontal(|ui| {
                        if ui.button("Open").clicked() {
                            do_open = true;
                        }
                        if ui.button("Cancel").clicked() {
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
            egui::Window::new("Bookmarks")
                .open(&mut open)
                .show(ctx, |ui| {
                    if ui.button("Add bookmark (current position)").clicked() {
                        add = true;
                    }
                    ui.separator();
                    if marks.is_empty() {
                        ui.label("No bookmarks for this file.");
                    } else {
                        for b in &marks {
                            if ui.button(format_time(*b)).clicked() {
                                seek_to = Some(*b);
                            }
                        }
                        if ui.button("Clear bookmarks for this file").clicked() {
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

        if self.show_media_info {
            egui::Window::new("Media information")
                .open(&mut self.show_media_info)
                .default_width(420.0)
                .show(ctx, |ui| {
                    if let Some(info) = self.player.info() {
                        egui::Grid::new("media_info_grid")
                            .num_columns(2)
                            .striped(true)
                            .show(ui, |ui| {
                                let rows = vec![
                                    ("Path", info.path.clone()),
                                    ("Resolution", format!("{}x{}", info.width, info.height)),
                                    ("Duration", format_time(info.duration)),
                                    ("FPS", format!("{:.3}", info.frame_rate)),
                                    (
                                        "Frame rate limit",
                                        match self.settings.fps_limit {
                                            0 => "Unlimited".to_string(),
                                            limit => format!("{limit} fps"),
                                        },
                                    ),
                                    ("Video codec", info.video_codec.clone()),
                                    (
                                        "Audio codec",
                                        if info.audio_codec.is_empty() {
                                            "-".into()
                                        } else {
                                            info.audio_codec
                                        },
                                    ),
                                    ("Audio tracks", info.audio_tracks.len().to_string()),
                                    ("Subtitle tracks", info.subtitle_tracks.len().to_string()),
                                    ("Chapters", info.chapters.len().to_string()),
                                ];
                                for (k, v) in rows {
                                    ui.label(k);
                                    ui.label(crate::utils::text::for_ui(&v));
                                    ui.end_row();
                                }
                            });
                    } else {
                        ui.label("No file open.");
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
        let adjustments = [
            self.brightness,
            self.contrast,
            self.saturation,
            self.settings.gamma,
        ];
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
        if !self.interaction.fullscreen {
            if let Some(window) = &self.window {
                let size = window.inner_size();
                if size.width >= 200 && size.height >= 150 {
                    self.settings.window = Some((size.width, size.height));
                }
            }
        }
        self.settings.recent = self.player.playlist().to_vec();
        self.settings.playlist = self.queue.clone();
        self.settings.playlist_index = self.queue_index;
        self.settings.playlist_panel = self.show_playlist;
        self.settings.deinterlace = self.deinterlace;
        self.settings.normalize_audio = self.normalize_audio;
        self.settings.shuffle = self.shuffle;
        self.settings.repeat_all = self.repeat_all;
        self.settings.save();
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

#[cfg(test)]
mod tests {
    use super::{adjust_frame_rgba, controls_visible, ControlAction, ControlBar, ControlState};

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
