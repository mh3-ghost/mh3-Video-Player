//! Window, event loop and the egui UI.

pub mod controls;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use winit::event::{ElementState, Event, WindowEvent};
use winit::event_loop::ControlFlow;
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Fullscreen, Window};

use crate::player::engine::Player;
use crate::player::video::VideoTexture;
use crate::utils::color::{self, Color};
use crate::utils::format::{file_name, format_bytes, format_size, format_time};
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
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::default());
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
}

/// Keyboard/mouse interaction state for the video surface.
#[derive(Default)]
struct Interaction {
    /// Seconds of "controls visible" time left after the last mouse move.
    controls_until: f64,
    fullscreen: bool,
    last_cursor: Option<egui::Pos2>,
}

/// The top-level application.
pub struct App {
    window: Option<Arc<Window>>,
    gfx: Option<Gfx>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    player: Player,
    /// Latest picture (RGBA), kept so it can be saved without decoding again.
    last_frame: Option<(u32, u32, Vec<u8>)>,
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
    /// Extra lift for subtitles, as a fraction of the video height.
    subtitle_offset: f32,
    /// Subtitle timing offset in milliseconds (positive = show later).
    subtitle_delay_ms: i32,
    /// Subtitle text scale relative to the default size.
    subtitle_scale: f32,
    /// How the picture fits the window.
    video_fit: VideoFit,
    texture: VideoTexture,
    control_bar: ControlBar,
    status: String,
    show_about: bool,
    show_stats: bool,
    show_shortcuts: bool,
    exit_requested: bool,
    interaction: Interaction,
    last_repaint: std::time::Instant,
    started: std::time::Instant,
}

impl App {
    pub fn new(files: Vec<String>, window: Arc<Window>) -> anyhow::Result<Self> {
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
        ) = (
            settings.volume,
            settings.muted,
            settings.speed,
            settings.looping,
            settings.subtitle_offset,
            settings.subtitle_delay_ms,
            settings.subtitle_scale,
            settings.video_fit,
        );
        let recent = settings.recent.clone();
        let window_size = settings.window;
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
            window: Some(window),
            gfx: Some(gfx),
            egui_ctx,
            egui_state: Some(egui_state),
            player: Player::new(),
            last_frame: None,
            settings,
            subtitles: Subtitles::empty(),
            queue: Vec::new(),
            queue_index: 0,
            advanced_from: None,
            sub_source: None,
            bottom_inset: 0.0,
            subtitle_offset,
            subtitle_delay_ms,
            subtitle_scale,
            video_fit,
            texture: VideoTexture::new(),
            control_bar: ControlBar::new(),
            status: "Open a video file, or drop one onto the window".to_string(),
            show_about: false,
            show_stats: false,
            show_shortcuts: false,
            exit_requested: false,
            interaction: Interaction::default(),
            last_repaint: std::time::Instant::now(),
            started: std::time::Instant::now(),
        };

        // Restore the session: level, rate, looping, recents, window size.
        app.player.set_volume(volume);
        app.player.set_muted(muted);
        app.player.set_speed(speed);
        app.player.sync().set_looping(looping);
        app.player.set_recent(recent);
        if let (Some((w, h)), Some(window)) = (window_size, app.window.as_ref()) {
            let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(w, h));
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
                if let (Some(window), Some(state)) = (&self.window, &mut self.egui_state) {
                    let _ = state.on_window_event(window.as_ref(), &event);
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
                    WindowEvent::DroppedFile(path) => self.open_path(path),
                    WindowEvent::KeyboardInput { event, .. } => {
                        if event.state == ElementState::Pressed {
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
                            let v = (self.player.volume() + dy as f32 * 0.05).clamp(0.0, 1.0);
                            self.player.set_volume(v);
                        }
                    }
                    _ => {}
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
            KeyCode::ArrowRight => self.player.seek_relative(5.0),
            KeyCode::ArrowLeft => self.player.seek_relative(-5.0),
            KeyCode::ArrowUp => {
                if self.egui_ctx.input(|i| i.modifiers.ctrl) {
                    self.set_subtitle_offset(self.subtitle_offset + 0.03);
                } else {
                    let v = (self.player.volume() + 0.05).clamp(0.0, 1.0);
                    self.player.set_volume(v);
                }
            }
            KeyCode::ArrowDown => {
                if self.egui_ctx.input(|i| i.modifiers.ctrl) {
                    self.set_subtitle_offset(self.subtitle_offset - 0.03);
                } else {
                    let v = (self.player.volume() - 0.05).clamp(0.0, 1.0);
                    self.player.set_volume(v);
                }
            }
            KeyCode::KeyM => self.player.toggle_mute(),
            KeyCode::KeyL => self.toggle_loop(),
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
            KeyCode::Home => self.player.seek(Duration::ZERO),
            KeyCode::End => {
                let d = sync.duration();
                self.player.seek(d);
            }
            KeyCode::KeyO if self.egui_ctx.input(|i| i.modifiers.ctrl) => self.pick_file(),
            KeyCode::KeyS => self.show_stats = !self.show_stats,
            KeyCode::F1 => self.show_shortcuts = !self.show_shortcuts,
            _ => {}
        }
    }

    fn toggle_fullscreen(&mut self) {
        let Some(window) = &self.window else { return };
        if self.interaction.fullscreen {
            window.set_fullscreen(None);
            self.interaction.fullscreen = false;
        } else {
            window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            self.interaction.fullscreen = true;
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
            self.player.set_speed(SPEEDS[next]);
            self.settings.speed = SPEEDS[next];
        }
    }

    /// Step the picture by frames; stepping always leaves the player paused.
    fn step_frames(&mut self, frames: i32) {
        if self.player.sync().is_playing() {
            self.player.toggle_play();
        }
        self.player.step(frames);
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
    }

    /// Save the picture currently on screen next to the video.
    fn save_frame(&mut self) {
        let Some((width, height, rgba)) = self.last_frame.as_ref() else {
            self.status = "No picture to save yet".to_string();
            return;
        };
        let info = self.player.info();
        let stem = info
            .as_ref()
            .and_then(|i| {
                std::path::Path::new(&i.path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "frame".to_string());
        let dir = info
            .as_ref()
            .and_then(|i| {
                std::path::Path::new(&i.path)
                    .parent()
                    .map(|p| p.to_path_buf())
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
        match screenshot::save_frame(&dir, &stem, *width, *height, rgba) {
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
        let mut dialog = rfd::FileDialog::new().add_filter("Subtitles", &["srt"]);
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
            return;
        }
        self.subtitles.enabled = !self.subtitles.enabled;
        self.status = if self.subtitles.enabled {
            "Subtitles on".to_string()
        } else {
            "Subtitles off".to_string()
        };
    }

    /// Move subtitles up or down (0.0 = default, higher lifts them up).
    fn set_subtitle_offset(&mut self, offset: f32) {
        self.subtitle_offset = offset.clamp(0.0, 0.7);
        self.settings.subtitle_offset = self.subtitle_offset;
        self.settings.save();
        self.status = format!("Subtitle position: {:.0}%", self.subtitle_offset * 100.0);
    }

    /// Shift subtitle timing (positive = show later).
    fn set_subtitle_delay(&mut self, delay_ms: i32) {
        self.subtitle_delay_ms = delay_ms.clamp(-20_000, 20_000);
        self.settings.subtitle_delay_ms = self.subtitle_delay_ms;
        self.settings.save();
        let sign = if self.subtitle_delay_ms >= 0 { "+" } else { "" };
        self.status = format!("Subtitle delay: {sign}{} ms", self.subtitle_delay_ms);
    }

    /// Scale subtitle text relative to the default size.
    fn set_subtitle_scale(&mut self, scale: f32) {
        self.subtitle_scale = scale.clamp(0.5, 2.5);
        self.settings.subtitle_scale = self.subtitle_scale;
        self.settings.save();
        self.status = format!("Subtitle size: {:.0}%", self.subtitle_scale * 100.0);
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
        if self.queue_index + 1 >= self.queue.len() {
            self.status = "End of playlist".to_string();
            return;
        }
        self.queue_index += 1;
        let path = self.queue[self.queue_index].clone();
        self.load_path(path);
    }

    fn previous_file(&mut self) {
        if self.queue_index == 0 {
            self.status = "Start of playlist".to_string();
            return;
        }
        self.queue_index -= 1;
        let path = self.queue[self.queue_index].clone();
        self.load_path(path);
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
        logger::info(&format!("opening {}", path.display()));
        match self.player.open(path.clone()) {
            Ok(()) => {
                self.texture.clear();
                if let Some(info) = self.player.info() {
                    logger::info(&format!(
                        "{}: {}x{}, {} audio track(s), {} subtitle track(s), {:.2} fps",
                        file_name(&path),
                        info.width,
                        info.height,
                        info.audio_tracks.len(),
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
                        format_bytes(std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)),
                    );
                } else {
                    self.status = format!("Opened: {}", path.display());
                }
                if let Some(window) = &self.window {
                    window.set_title(&format!("{} - MH3 Video Player", file_name(&path)));
                }
                self.settings.push_recent(&path);
                self.settings.save();
                self.advanced_from = None;
                self.sub_source = None;
                self.subtitles = Subtitles::empty();
                self.load_sibling_subtitles(&path);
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
        // Rebuilt below from the bars that are actually drawn this frame.
        self.bottom_inset = 0.0;
        let sync = self.player.sync();
        let snapshot = sync.snapshot();
        let info = self.player.info();
        let has_file = info.is_some();
        let playing = snapshot.playing;

        // Subtitle line for this position, owned so the closures below can still
        // borrow `self` mutably.
        let subtitle_line = self
            .subtitles
            .text_at(snapshot.position, self.subtitle_delay_ms)
            .map(|line| line.to_string());

        // Walk the playlist when a file ends. Looping one file is the decode
        // thread's job, so only advance when looping is off.
        if snapshot.ended && !sync.is_looping() {
            let current = info.as_ref().map(|entry| entry.path.clone());
            if current.is_some() && self.advanced_from != current {
                self.advanced_from = current;
                if self.queue_index + 1 < self.queue.len() {
                    self.queue_index += 1;
                    let next = self.queue[self.queue_index].clone();
                    self.load_path(next);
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
                        if ui.button("Add files to playlist...").clicked() {
                            ui.close_menu();
                            self.add_files();
                        }
                        ui.separator();
                        let recent: Vec<PathBuf> = self.player.playlist().to_vec();
                        if recent.is_empty() {
                            ui.add_enabled(false, egui::Button::new("No recent files"));
                        } else {
                            ui.menu_button("Recent", |ui| {
                                for path in recent.iter().rev().take(10) {
                                    if ui
                                        .button(crate::utils::text::for_ui(&file_name(path)))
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
                        for (label, delta) in [("Back 10s   ?", -10.0), ("Forward 10s   ?", 10.0)] {
                            if ui.button(label).clicked() {
                                self.player.seek_relative(delta);
                                ui.close_menu();
                            }
                        }
                        ui.separator();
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
                        ui.separator();
                        ui.checkbox(&mut self.show_stats, "Playback statistics   S");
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
                        let (image_rect, uv) = match self.video_fit {
                            VideoFit::Fit => {
                                let scale =
                                    (avail.x / vw as f32).min(avail.y / vh as f32).max(0.0001);
                                let size = egui::vec2(vw as f32 * scale, vh as f32 * scale);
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
                                let scale =
                                    (avail.x / vw as f32).max(avail.y / vh as f32).max(0.0001);
                                let draw = egui::vec2(vw as f32 * scale, vh as f32 * scale);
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
                        // Subtitles follow the visible picture area.
                        picture_rect = Some(image_rect);
                        ui.painter()
                            .image(tex, image_rect, uv, egui::Color32::WHITE);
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
                        self.bottom_inset,
                        self.subtitle_offset,
                        self.subtitle_scale,
                        line,
                    );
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
        let controls_visible = !playing
            || self.started.elapsed().as_secs_f64() < self.interaction.controls_until
            || ctx.input(|i| i.pointer.has_pointer());

        if controls_visible {
            let panel = egui::TopBottomPanel::bottom("controls")
                .frame(
                    egui::Frame::none()
                        .fill(Color::PANEL.to_egui())
                        .inner_margin(egui::Margin::symmetric(14.0, 10.0)),
                )
                .show(ctx, |ui| {
                    let name = info
                        .as_ref()
                        .map(|i| file_name(std::path::Path::new(&i.path)))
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
                    };
                    let actions = self.control_bar.show(ui, &state);
                    for action in actions {
                        match action {
                            ControlAction::Toggle => self.player.toggle_play(),
                            ControlAction::SeekRelative(d) => self.player.seek_relative(d),
                            ControlAction::SeekTo(t) => self.player.seek(t),
                            ControlAction::Volume(v) => self.player.set_volume(v),
                            ControlAction::ToggleMute => self.player.toggle_mute(),
                            ControlAction::Speed(s) => self.player.set_speed(s),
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
                            ui.label(
                                egui::RichText::new(format!(
                                    "{}{}  *  {} fps  *  {}{}",
                                    queue,
                                    format_size(info.width, info.height),
                                    info.frame_rate.round() as u32,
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
                                    ("File".into(), file_name(std::path::Path::new(&info.path))),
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
                                            "active".into()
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
                        ("? / ?", "Seek 5 s"),
                        ("? / ?", "Volume"),
                        ("M", "Mute"),
                        ("F11 / F", "Fullscreen"),
                        ("Home / End", "Start / end"),
                        ("Ctrl+O", "Open file"),
                        ("[ / ]", "Slower / faster"),
                        (". / ,", "Next / previous frame"),
                        ("L", "Loop"),
                        ("P", "Save frame as image"),
                        ("V", "Subtitles on / off"),
                        ("Ctrl+↑ / Ctrl+↓", "Move subtitles up / down"),
                        ("G / H", "Subtitle delay − / +"),
                        ("Z / X", "Subtitle size − / +"),
                        ("PageUp / PageDown", "Previous / next file"),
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
    }

    // --------------------------------------------------------------- render

    /// How often the UI needs to repaint: the video's own frame rate while
    /// playing (a new picture only exists once the decoder produced a frame), a
    /// fast heartbeat when paused so scrubbing stays responsive, and a slow one
    /// when there is nothing to show.
    fn repaint_interval(&self) -> Duration {
        if !self.player.sync().is_playing() {
            return if self.player.info().is_some() {
                Duration::from_millis(16)
            } else {
                Duration::from_millis(100)
            };
        }
        let fps = self
            .player
            .info()
            .map(|i| i.frame_rate)
            .filter(|f| (1.0..=240.0).contains(f))
            .unwrap_or(60.0);
        // Twice the frame rate: cheap next to spinning at the GPU's limit, and
        // fast enough that a repaint never lands just before the next frame
        // arrives and skips it.
        Duration::from_secs_f64(0.5 / fps)
            .clamp(Duration::from_millis(8), Duration::from_millis(100))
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

        let raw_input = egui_state.take_egui_input(&window);
        let full_output = egui_ctx.run(raw_input, |ctx| {
            // Collect the newest decoded frame and push it to the texture
            // *during* the egui frame so egui tracks it in textures_delta.
            self.player.poll();
            if let Some(frame) = self.player.take_frame_owned() {
                self.texture
                    .upload(ctx, frame.width, frame.height, &frame.data);
                // Kept for "save frame" until the next picture replaces it.
                self.last_frame = Some((frame.width, frame.height, frame.data));
            }
            self.build_ui(ctx);
        });
        egui_state.handle_platform_output(&window, full_output.platform_output);

        let paint_jobs = egui_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
        let (surface_w, surface_h) = self.gfx.as_ref().map(|g| g.size).unwrap_or((1, 1));
        let screen_descriptor = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [surface_w.max(1), surface_h.max(1)],
            pixels_per_point: full_output.pixels_per_point,
        };

        // Upload any texture the UI requested (fonts, video, images).
        if let Some(gfx) = self.gfx.as_mut() {
            for (id, delta) in &full_output.textures_delta.set {
                gfx.egui_renderer
                    .update_texture(&gfx.device, &gfx.queue, *id, delta);
            }
        }

        // `egui_state` was taken above; every early return must put it back or the
        // next `render()` bails out at `take()` and the window freezes forever.
        let Some(gfx) = self.gfx.as_mut() else {
            self.egui_state = Some(egui_state);
            return;
        };
        if gfx.size.0 == 0 || gfx.size.1 == 0 {
            self.egui_state = Some(egui_state);
            return;
        }

        let frame = match gfx.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                // The window size can change while the surface is out of date
                // (e.g. maximize/restore), so reconfigure from the actual size.
                let size = window.inner_size();
                gfx.resize(size.width, size.height);
                window.request_redraw();
                self.egui_state = Some(egui_state);
                return;
            }
            Err(wgpu::SurfaceError::Timeout) => {
                window.request_redraw();
                self.egui_state = Some(egui_state);
                return;
            }
            Err(wgpu::SurfaceError::OutOfMemory) => {
                logger::error("wgpu: surface out of memory");
                self.egui_state = Some(egui_state);
                return;
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = gfx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("encoder"),
            });

        let cmd_buffers = gfx.egui_renderer.update_buffers(
            &gfx.device,
            &gfx.queue,
            &mut encoder,
            &paint_jobs,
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
            gfx.egui_renderer
                .render(&mut rpass, &paint_jobs, &screen_descriptor);
        }

        gfx.queue.submit(
            cmd_buffers
                .into_iter()
                .chain(std::iter::once(encoder.finish())),
        );
        frame.present();

        self.egui_state = Some(egui_state);
    }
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
        if !self.interaction.fullscreen {
            if let Some(window) = &self.window {
                let size = window.inner_size();
                if size.width >= 200 && size.height >= 150 {
                    self.settings.window = Some((size.width, size.height));
                }
            }
        }
        self.settings.recent = self.player.playlist().to_vec();
        self.settings.save();
    }
}
