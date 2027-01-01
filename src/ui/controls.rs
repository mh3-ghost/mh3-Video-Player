//! Small reusable widgets: icon buttons, the seek bar and the control bar.

use egui::{Align, Color32, Layout, Response, RichText, Sense, Ui, Vec2};

use crate::player::audio::WAVE_BINS;
use crate::player::preview::FramePreview;
use crate::utils::format::format_time;
use crate::utils::shortcuts::{Action, Bindings};
use crate::utils::theme;
use std::path::PathBuf;

/// Glyphs used in place of an icon font (keeps the build dependency-free).
pub mod icons {
    pub const PLAY: &str = "▶";
    pub const PAUSE: &str = "⏸";
    pub const BACK10: &str = "⏪";
    pub const FWD10: &str = "⏩";
    pub const BACK5: &str = "«";
    pub const FWD5: &str = "»";
    pub const VOLUME: &str = "🔊";
    pub const MUTE: &str = "🔇";
    pub const FULLSCREEN: &str = "⛶";
    pub const LOOP: &str = "⟳";
}

/// A borderless icon button that highlights on hover.
pub fn icon_button(ui: &mut Ui, glyph: &str, size: f32, tooltip: &str) -> Response {
    let button_size = Vec2::splat(size * 2.0);
    let (rect, response) = ui.allocate_exact_size(button_size, Sense::click());

    if response.hovered() {
        let radius = ui
            .style()
            .visuals
            .widgets
            .inactive
            .rounding
            .nw
            .min(rect.height() * 0.5);
        ui.painter().rect_filled(
            rect,
            egui::Rounding::same(radius),
            ui.style().visuals.widgets.hovered.bg_fill,
        );
    }

    let color = if response.hovered() {
        theme::text()
    } else {
        theme::muted()
    };
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(size),
        color,
    );

    response.on_hover_text(tooltip)
}

/// The primary play/pause button: a circle in the round themes, a sharp square
/// in the squared-off ones, always filled with `accent`.
pub fn play_button(
    ui: &mut Ui,
    playing: bool,
    size: f32,
    accent: Color32,
    theme: crate::utils::theme::Theme,
    bindings: &Bindings,
) -> Response {
    let button_size = Vec2::splat(size * 2.6);
    let (rect, response) = ui.allocate_exact_size(button_size, Sense::click());
    let center = rect.center();
    let radius = button_size.x * 0.5;
    let corner = theme.shape().primary_radius.min(radius);

    let fill = if response.hovered() {
        accent
    } else {
        // Same hue, dimmed, so the resting button still reads as the accent.
        Color32::from_rgba_unmultiplied(
            (accent.r() as u16 * 3 / 5) as u8,
            (accent.g() as u16 * 3 / 5) as u8,
            (accent.b() as u16 * 3 / 5) as u8,
            accent.a(),
        )
    };
    if corner >= radius {
        ui.painter().circle_filled(center, radius, fill);
    } else {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(corner), fill);
    }

    let glyph = if playing { icons::PAUSE } else { icons::PLAY };
    ui.painter().text(
        center + egui::vec2(if playing { 0.0 } else { 1.5 }, 0.0),
        egui::Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(size),
        theme::on_accent(),
    );

    response.on_hover_text(bindings.hint(Action::PlayPause, if playing { "Pause" } else { "Play" }))
}

/// What the control bar asks the player to do.
pub enum ControlAction {
    Toggle,
    SeekRelative(f64),
    SeekTo(std::time::Duration),
    Volume(f32),
    ToggleMute,
    Speed(f32),
    ToggleLoop,
    Fullscreen,
}

/// Playback values the bar renders.
pub struct ControlState<'a> {
    pub bindings: &'a Bindings,
    pub position: std::time::Duration,
    pub duration: std::time::Duration,
    pub playing: bool,
    pub volume: f32,
    pub muted: bool,
    pub speed: f32,
    pub looping: bool,
    pub file_name: Option<&'a str>,
    pub audio: bool,
    /// Recent output peaks, oldest first, for the waveform widget.
    pub audio_waveform: [f32; WAVE_BINS],
    /// Tint of the waveform bars.
    pub waveform_color: Color32,
    /// Shape language the hand-painted widgets follow.
    pub theme: crate::utils::theme::Theme,
    /// A-B loop window to shade on the timeline, when set.
    pub ab_loop: Option<(std::time::Duration, std::time::Duration)>,
}

/// Bars in the control-bar waveform.
const WAVE_BARS: usize = 20;

/// Draw the recent audio output as a mirrored waveform: each bar is the peak
/// of two history bins, the rightmost bar is the newest and the opacity ramps
/// up towards it. Bars jump to a new peak at once and fall back slowly, so the
/// shape stays readable between paint calls. Silence leaves just the centre
/// line. `color` tints the bars; only its hue is used, the alpha ramp stays.
fn audio_waveform(
    ui: &mut Ui,
    levels: &[f32; WAVE_BINS],
    audio: bool,
    color: Color32,
    display: &mut [f32; WAVE_BARS],
) -> Response {
    const BARS: usize = WAVE_BARS;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(104.0, 26.0), Sense::hover());
    let painter = ui.painter();
    let shape_radius = ui.style().visuals.widgets.inactive.rounding.nw;
    painter.rect_filled(
        rect,
        egui::Rounding::same(shape_radius.min(rect.height() * 0.5)),
        theme::elevated(),
    );

    let inner = rect.shrink2(Vec2::new(4.0, 4.0));
    let center_y = inner.center().y;
    let max_half = inner.height() * 0.5;
    let gap = 1.0;
    let bar_width = ((inner.width() - gap * (BARS - 1) as f32) / BARS as f32).max(1.0);

    painter.line_segment(
        [
            egui::pos2(inner.min.x, center_y),
            egui::pos2(inner.max.x, center_y),
        ],
        egui::Stroke::new(
            1.0_f32,
            egui::Color32::from_rgba_unmultiplied(150, 156, 166, 45),
        ),
    );

    if audio {
        let bins_per_bar = levels.len() / BARS;
        // Scale against the loudest recent peak so dense, loud passages still
        // show their shape instead of pinning every bar near the top. The
        // floor keeps the reference above noise for quiet material.
        let loudest = levels.iter().copied().fold(0.0_f32, f32::max).max(0.02);
        for bar in 0..BARS {
            let level = levels[bar * bins_per_bar..(bar + 1) * bins_per_bar]
                .iter()
                .copied()
                .fold(0.0_f32, f32::max);
            // A gamma curve keeps quiet passages visible without pinning loud
            // ones to the top; the small floor stops a bar collapsing into an
            // invisible dash.
            let amplitude = if level > 0.000_1 {
                (level / loudest).powf(0.7).clamp(0.06, 1.0)
            } else {
                0.0
            };
            // Jump up immediately, fall back slowly (about a second).
            let shown = amplitude.max(display[bar] * 0.93);
            display[bar] = shown;
            if shown < 0.01 {
                continue;
            }
            let half = (max_half * shown).max(0.75);
            let x = inner.min.x + bar as f32 * (bar_width + gap);
            let alpha = (90.0 + 165.0 * bar as f32 / (BARS - 1) as f32) as u8;
            // The ramp sets the shape; the picked tint only colors it, and its
            // own alpha scales the ramp so a translucent choice stays visible.
            let alpha = (alpha as u16 * color.a() as u16 / 255) as u8;
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(x, center_y - half),
                    egui::pos2(x + bar_width, center_y + half),
                ),
                egui::Rounding::same(bar_width * 0.5),
                egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha),
            );
        }
    } else {
        display.fill(0.0);
    }

    response.on_hover_text(if audio {
        crate::tr!("Audio output waveform")
    } else {
        crate::tr!("This file has no audio track")
    })
}

/// The bottom control bar: timeline + transport buttons.
pub struct ControlBar {
    hover_fraction: Option<f32>,
    /// Pointer position while scrubbing.
    scrub_fraction: Option<f32>,
    /// Whether a timeline or volume interaction is currently held.
    interacting: bool,
    /// Smoothed bar heights, so peaks fall back instead of flickering.
    wave_display: [f32; WAVE_BARS],
    /// When the last live scrub seek was issued; only used while paused.
    last_scrub_seek: Option<std::time::Instant>,
    preview: Option<egui::TextureHandle>,
    preview_key: Option<(PathBuf, std::time::Duration)>,
}

/// How often a paused scrub asks the decoder to follow the pointer. Fast
/// enough to feel live, slow enough that each seek (which flushes both
/// decoders) finishes before the next one arrives.
const SCRUB_SEEK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(80);

impl ControlBar {
    pub fn new() -> Self {
        Self {
            hover_fraction: None,
            scrub_fraction: None,
            interacting: false,
            wave_display: [0.0; WAVE_BARS],
            last_scrub_seek: None,
            preview: None,
            preview_key: None,
        }
    }

    pub fn is_interacting(&self) -> bool {
        self.interacting
    }

    /// Forget the smoothed waveform so a hidden bar does not reappear frozen.
    pub fn reset_waveform(&mut self) {
        self.wave_display.fill(0.0);
    }

    pub fn preview_position(&self, duration: std::time::Duration) -> Option<std::time::Duration> {
        let fraction = self.scrub_fraction.or(self.hover_fraction)?;
        Some(std::time::Duration::from_secs_f64(
            duration.as_secs_f64() * fraction as f64,
        ))
    }

    pub fn set_preview(&mut self, ctx: &egui::Context, preview: Option<&FramePreview>) {
        let Some(preview) = preview else {
            self.preview_key = None;
            return;
        };
        let (path, position) = preview.identity();
        if self
            .preview_key
            .as_ref()
            .is_some_and(|(key_path, key_position)| key_path == path && *key_position == position)
        {
            return;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [preview.width as usize, preview.height as usize],
            &preview.data,
        );
        if let Some(handle) = self.preview.as_mut() {
            handle.set_partial([0, 0], image, egui::TextureOptions::LINEAR);
        } else {
            self.preview =
                Some(ctx.load_texture("seek-preview", image, egui::TextureOptions::LINEAR));
        }
        self.preview_key = Some((path.to_path_buf(), position));
    }

    pub fn show(&mut self, ui: &mut Ui, state: &ControlState<'_>) -> Vec<ControlAction> {
        let mut actions = Vec::new();
        // The picked waveform color doubles as the control-bar accent.
        let accent = state.waveform_color;

        let duration_s: f32 = state.duration.as_secs_f32().max(0.001);
        let position_s = state.position.as_secs_f32().min(duration_s);

        // ---- timeline ----
        let height: f32 = 6.0;
        let width = ui.available_width();
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(width, height.max(16.0)), Sense::click_and_drag());
        let bar = egui::Rect::from_center_size(rect.center(), Vec2::new(width, height));
        // The theme decides how square or round the timeline reads.
        let rounding = egui::Rounding::same(
            ui.style()
                .visuals
                .widgets
                .inactive
                .rounding
                .nw
                .min(height * 0.5),
        );

        // While the pointer is held down the bar follows the pointer: the
        // decoder is not touched until the drag is released.
        let dragging = response.dragged();
        self.interacting = response.is_pointer_button_down_on();
        let pointer_frac = response
            .interact_pointer_pos()
            .map(|p| ((p.x - bar.min.x) / width).clamp(0.0, 1.0));
        if dragging {
            self.scrub_fraction = pointer_frac;
        }
        let current = if dragging {
            self.scrub_fraction.unwrap_or(position_s / duration_s)
        } else {
            position_s / duration_s
        };

        let painter = ui.painter();
        painter.rect_filled(bar, rounding, theme::elevated());
        // A-B loop window: shade the repeated segment and mark its bounds, so
        // the user can see what the loop covers at a glance.
        if let Some((a, b)) = state.ab_loop {
            let a_frac = (a.as_secs_f32() / duration_s).clamp(0.0, 1.0);
            let b_frac = (b.as_secs_f32() / duration_s).clamp(0.0, 1.0);
            let x0 = bar.min.x + width * a_frac;
            let x1 = bar.min.x + width * b_frac;
            if x1 > x0 {
                let seg =
                    egui::Rect::from_min_max(egui::pos2(x0, bar.min.y), egui::pos2(x1, bar.max.y));
                painter.rect_filled(
                    seg,
                    egui::Rounding::same(0.0),
                    egui::Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 70),
                );
                // Tick marks at A and B.
                for x in [x0, x1] {
                    painter.line_segment(
                        [
                            egui::pos2(x, bar.min.y - 2.0),
                            egui::pos2(x, bar.max.y + 2.0),
                        ],
                        egui::Stroke::new(1.5_f32, accent),
                    );
                }
            }
        }
        painter.rect_filled(
            egui::Rect::from_min_size(bar.min, Vec2::new(width * current, height)),
            rounding,
            accent,
        );

        self.hover_fraction = None;
        if let Some(pointer) = response.hover_pos() {
            let frac = ((pointer.x - bar.min.x) / width).clamp(0.0, 1.0);
            self.hover_fraction = Some(frac);
            painter.circle_filled(
                egui::pos2(bar.min.x + width * frac, bar.center().y),
                height * 0.9,
                theme::text(),
            );
        }

        // While paused the picture follows the scrubber: there is no clock to
        // race, and a paused seek refreshes the frame at the new position.
        // During playback only the release seeks — a demuxer seek per frame
        // flushes both decoders, stalls the decode thread and makes playback
        // race ahead once the drag stops.
        if dragging && !state.playing {
            let due = self
                .last_scrub_seek
                .map(|t| t.elapsed() >= SCRUB_SEEK_INTERVAL)
                .unwrap_or(true);
            if due {
                if let Some(frac) = pointer_frac {
                    self.last_scrub_seek = Some(std::time::Instant::now());
                    let target = std::time::Duration::from_secs_f32(duration_s * frac);
                    actions.push(ControlAction::SeekTo(target));
                }
            }
        }

        // Seek on click, and on the frame the drag ends.
        if response.drag_stopped() || response.clicked() {
            self.last_scrub_seek = None;
            if let Some(frac) = pointer_frac {
                self.scrub_fraction = None;
                let target = std::time::Duration::from_secs_f32(duration_s * frac);
                actions.push(ControlAction::SeekTo(target));
            }
        }

        // ---- time labels ----
        let shown = if dragging {
            self.scrub_fraction
                .map(|f| std::time::Duration::from_secs_f32(duration_s * f))
                .unwrap_or(state.position)
        } else {
            self.hover_fraction
                .map(|f| std::time::Duration::from_secs_f32(duration_s * f))
                .unwrap_or(state.position)
        };

        if self.hover_fraction.is_some() || dragging {
            if let Some(texture) = self.preview.as_ref().filter(|_| self.preview_key.is_some()) {
                let id = ui.id().with("seek-preview");
                let layer = ui.layer_id();
                egui::show_tooltip_at_pointer(ui.ctx(), layer, id, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(0.0, 4.0);
                    ui.add(egui::Image::new((texture.id(), Vec2::new(192.0, 108.0))));
                    ui.label(RichText::new(format_time(shown)).monospace());
                });
            }
        }

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format_time(shown))
                    .color(theme::text())
                    .monospace(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format_time(state.duration))
                        .color(theme::muted())
                        .monospace(),
                );
            });
        });

        // ---- transport ----
        ui.horizontal(|ui| {
            if icon_button(ui, icons::BACK10, 14.0, &crate::tr!("Back 10s")).clicked() {
                actions.push(ControlAction::SeekRelative(-10.0));
            }
            if icon_button(ui, icons::BACK5, 15.0, &crate::tr!("Back 5s")).clicked() {
                actions.push(ControlAction::SeekRelative(-5.0));
            }

            if play_button(ui, state.playing, 13.0, accent, state.theme, state.bindings).clicked() {
                actions.push(ControlAction::Toggle);
            }

            if icon_button(ui, icons::FWD5, 15.0, &crate::tr!("Forward 5s")).clicked() {
                actions.push(ControlAction::SeekRelative(5.0));
            }
            if icon_button(ui, icons::FWD10, 14.0, &crate::tr!("Forward 10s")).clicked() {
                actions.push(ControlAction::SeekRelative(10.0));
            }

            ui.add_space(10.0);

            let vol_glyph = if state.muted || state.volume <= 0.001 {
                icons::MUTE
            } else {
                icons::VOLUME
            };
            if icon_button(
                ui,
                vol_glyph,
                13.0,
                &state.bindings.hint(Action::Mute, "Mute"),
            )
            .clicked()
            {
                actions.push(ControlAction::ToggleMute);
            }
            let mut volume = state.volume;
            let vol = ui.add(
                egui::Slider::new(&mut volume, 0.0..=3.0)
                    .show_value(false)
                    .trailing_fill(true),
            );
            self.interacting |= vol.is_pointer_button_down_on();
            if vol.changed() {
                actions.push(ControlAction::Volume(volume));
            }
            if !state.audio {
                vol.on_hover_text(crate::tr!("This file has no audio track"));
            }
            audio_waveform(
                ui,
                &state.audio_waveform,
                state.audio,
                state.waveform_color,
                &mut self.wave_display,
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(
                    ui,
                    icons::FULLSCREEN,
                    13.0,
                    &state.bindings.hint(Action::Fullscreen, "Fullscreen"),
                )
                .clicked()
                {
                    actions.push(ControlAction::Fullscreen);
                }

                // Loop is a toggle with a visible on-state, not just an icon.
                let glyph = RichText::new(icons::LOOP)
                    .size(17.0)
                    .color(if state.looping {
                        accent
                    } else {
                        theme::muted()
                    });
                if ui
                    .add(
                        egui::Button::new(glyph)
                            .frame(false)
                            .min_size(Vec2::splat(20.0)),
                    )
                    .on_hover_text(
                        state
                            .bindings
                            .hint(Action::Loop, if state.looping { "Looping" } else { "Loop" }),
                    )
                    .clicked()
                {
                    actions.push(ControlAction::ToggleLoop);
                }

                let mut speed = state.speed;
                egui::ComboBox::from_id_source("speed_combo")
                    .selected_text(format!("{speed:.2}×"))
                    .width(72.0)
                    .show_ui(ui, |ui| {
                        for option in [0.25f32, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0] {
                            if ui
                                .selectable_label(
                                    (speed - option).abs() < 0.001,
                                    format!("{option:.2}×"),
                                )
                                .clicked()
                            {
                                speed = option;
                                actions.push(ControlAction::Speed(option));
                            }
                        }
                    });

                if let Some(name) = state.file_name {
                    ui.label(RichText::new(name).color(theme::muted()).small());
                }
            });
        });

        actions
    }
}

impl Default for ControlBar {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether the pointer rests on a floating egui area — a window, a menu, a
/// tooltip — which scrolls and reads the wheel itself.
///
/// `Context::is_pointer_over_area` cannot answer this: it also counts the drawn
/// background, so it reports the video as an area, and no wheel ever reaches the
/// volume.
pub fn pointer_over_floating(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.pointer.hover_pos())
        .and_then(|pos| ctx.layer_id_at(pos))
        .is_some_and(|layer| layer.order != egui::Order::Background)
}

/// Menu buttons whose entries follow the interface direction.
///
/// `egui` opens every menu with `Layout::top_down_justified(Align::LEFT)`, which
/// pins each entry's text to the left edge. In a right-to-left language the same
/// entries are laid out with `Align::Max`, so the text sits at the right edge of
/// the same full-width item: the entries keep their order, width and position,
/// and only the text inside moves.
///
/// The alignment is skipped while egui is measuring the popup. That pass asks the
/// contents for their smallest size, and a right-aligned entry reports the whole
/// available width as used, which is what made every Persian menu as wide as the
/// window.
pub trait RtlMenu {
    fn rtl_menu<R>(
        &mut self,
        title: impl Into<egui::WidgetText>,
        add_contents: impl FnOnce(&mut Ui) -> R,
    ) -> egui::InnerResponse<Option<R>>;
}

impl RtlMenu for Ui {
    fn rtl_menu<R>(
        &mut self,
        title: impl Into<egui::WidgetText>,
        add_contents: impl FnOnce(&mut Ui) -> R,
    ) -> egui::InnerResponse<Option<R>> {
        self.menu_button(title, |ui| {
            if crate::utils::i18n::rtl() && !ui.is_sizing_pass() {
                ui.with_layout(Layout::top_down_justified(Align::Max), |ui| {
                    add_contents(ui)
                })
                .inner
            } else {
                add_contents(ui)
            }
        })
    }
}

/// A centered message with an optional hint line.
pub fn empty_state(ui: &mut Ui, title: &str, subtitle: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.32);
        ui.label(RichText::new(title).size(20.0).color(theme::text()));
        ui.add_space(6.0);
        ui.label(RichText::new(subtitle).color(theme::muted()));
    });
}

/// Faint rounded badge drawn on top of the video (pause / buffering).
pub fn overlay_badge(painter: &egui::Painter, rect: egui::Rect, text: &str) {
    let galley = painter.layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(15.0),
        Color32::from_rgb(240, 242, 245),
    );
    let pad = Vec2::new(16.0, 9.0);
    let size = galley.size() + pad * 2.0;
    let center = rect.center();
    let bg = egui::Rect::from_center_size(center, size);
    painter.rect_filled(
        bg,
        egui::Rounding::same(8.0),
        Color32::from_rgba_unmultiplied(8, 8, 10, 190),
    );
    painter.galley(center - galley.size() * 0.5, galley, Color32::WHITE);
}

#[derive(Clone, Copy)]
pub struct SubtitleStyle {
    pub color: [u8; 4],
    pub background: f32,
    pub outline: bool,
}

/// One subtitle line, wrapped, sitting on the picture above `bottom_inset` —
/// the height of the bars drawn over the bottom of the video — so the line is
/// never hidden behind them. `lift` is an extra offset as a fraction of the
/// picture height (0.0 default, higher moves it up). `scale` resizes the text.
pub fn subtitle_overlay(
    painter: &egui::Painter,
    video: egui::Rect,
    bottom_inset: f32,
    lift: f32,
    scale: f32,
    style: SubtitleStyle,
    text: &str,
) {
    if text.is_empty() {
        return;
    }
    let font = egui::FontId::proportional(
        (video.width() * 0.026).clamp(14.0, 30.0) * scale.clamp(0.5, 2.5),
    );
    // EGUI has no shaping or bidi pass, so Arabic script is handed over already
    // joined and in visual order.
    let color = Color32::from_rgba_unmultiplied(
        style.color[0],
        style.color[1],
        style.color[2],
        style.color[3],
    );
    let galley = painter.layout(
        if crate::utils::text::is_shaped(text) {
            text.to_string()
        } else {
            crate::utils::text::for_display(text)
        },
        font,
        color,
        video.width() * 0.86,
    );
    let pad = Vec2::new(12.0, 7.0);
    let half = galley.size().y * 0.5;
    // Clear the bars first, then sit a little above the new bottom edge; the
    // user offset lifts it further, clamped to keep the line on the picture.
    let base = video.height() * (0.02 + lift.clamp(0.0, 0.7));
    let lifted = video.bottom() - bottom_inset - half - base;
    let center = egui::pos2(video.center().x, lifted.max(video.top() + half));
    let bg = egui::Rect::from_center_size(center, galley.size() + pad * 2.0);
    painter.rect_filled(
        bg,
        egui::Rounding::same(6.0),
        Color32::from_rgba_unmultiplied(
            0,
            0,
            0,
            (style.background.clamp(0.0, 1.0) * 255.0).round() as u8,
        ),
    );
    let position = bg.center() - galley.size() * 0.5;
    if style.outline {
        let radius = scale.clamp(1.0, 2.0);
        for (x, y) in [
            (-1.0, -1.0),
            (0.0, -1.0),
            (1.0, -1.0),
            (-1.0, 0.0),
            (1.0, 0.0),
            (-1.0, 1.0),
            (0.0, 1.0),
            (1.0, 1.0),
        ] {
            painter.galley_with_override_text_color(
                position + egui::vec2(x * radius, y * radius),
                galley.clone(),
                Color32::from_rgba_unmultiplied(0, 0, 0, style.color[3]),
            );
        }
    }
    painter.galley(position, galley, color);
}

/// A short status message drawn in the top-left corner of the picture and
/// faded out over `alpha` — instant feedback for volume, speed, subtitle and
/// seek changes without moving the eyes to the status bar. `alpha` is 0..1;
/// the caller drives it from a timer and simply skips drawing at 0.
pub fn osd_overlay(painter: &egui::Painter, video: egui::Rect, text: &str, alpha: f32) {
    if text.is_empty() || alpha <= 0.0 {
        return;
    }
    let font = egui::FontId::proportional((video.height() * 0.028).clamp(14.0, 24.0));
    let galley = painter.layout_no_wrap(text.to_owned(), font, egui::Color32::WHITE);
    let pad = Vec2::new(12.0, 7.0);
    let gap = 16.0;
    let size = galley.size() + pad * 2.0;
    let center = egui::pos2(
        video.left() + gap + size.x * 0.5,
        video.top() + gap + size.y * 0.5,
    );
    let bg = egui::Rect::from_center_size(center, size);
    let a = alpha.clamp(0.0, 1.0);
    painter.rect_filled(
        bg,
        egui::Rounding::same(6.0),
        Color32::from_rgba_unmultiplied(10, 10, 14, (190.0 * a) as u8),
    );
    painter.galley(
        bg.center() - galley.size() * 0.5,
        galley,
        Color32::from_rgba_unmultiplied(255, 255, 255, (255.0 * a) as u8),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waveform_normalizes_to_the_loudest_peak_and_decays_after_silence() {
        let mut display = [0.0_f32; WAVE_BARS];
        let mut levels = [0.0_f32; WAVE_BINS];
        levels[0] = 0.1;
        levels[WAVE_BINS / 2] = 0.8;
        levels[WAVE_BINS - 1] = 0.9;

        egui::__run_test_ui(|ui| {
            audio_waveform(
                ui,
                &levels,
                true,
                Color32::from_rgb(88, 152, 255),
                &mut display,
            );
        });

        let loudest = display.iter().copied().fold(0.0_f32, f32::max);
        assert!(loudest > 0.95, "loudest bar should reach the top");
        assert!(
            display[0] > 0.06 && display[0] < display[WAVE_BARS / 2],
            "quiet bins stay visible but below loud ones"
        );

        let before = display[WAVE_BARS - 1];
        egui::__run_test_ui(|ui| {
            audio_waveform(ui, &[0.0; WAVE_BINS], true, Color32::WHITE, &mut display);
        });
        assert!(display[WAVE_BARS - 1] < before);
        assert!(display[WAVE_BARS - 1] > 0.0, "bars fall back slowly");

        egui::__run_test_ui(|ui| {
            audio_waveform(ui, &levels, false, Color32::WHITE, &mut display);
        });
        assert_eq!(display, [0.0; WAVE_BARS]);
    }

    /// A menu entry is a full-width button, so aligning the text must move the
    /// text to the other edge and leave the button exactly as wide as before.
    #[test]
    fn menu_entry_text_moves_to_the_right_edge_and_keeps_its_size() {
        fn text_of(align: Align) -> (f32, f32) {
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 200.0),
                )),
                ..Default::default()
            };
            let mut found = None;
            for _ in 0..2 {
                let output = ctx.run(input.clone(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.with_layout(Layout::top_down_justified(align), |ui| {
                            let _ = ui.button("abc");
                        });
                    });
                });
                if let Some(pos) = output.shapes.iter().find_map(|canvas| match &canvas.shape {
                    egui::epaint::Shape::Text(text) if text.galley.text() == "abc" => {
                        Some((text.pos.x, text.galley.size().x))
                    }
                    _ => None,
                }) {
                    found = Some(pos);
                }
            }
            found.expect("the button label is drawn")
        }

        let (left_x, left_w) = text_of(Align::Min);
        let (right_x, right_w) = text_of(Align::Max);

        assert!(left_x < 40.0, "left-to-right menu text starts at the left");
        assert!(
            right_x + right_w > 360.0,
            "right-to-left menu text ends at the right"
        );
        assert!(
            (left_w - right_w).abs() < 0.5,
            "the label keeps its size: {left_w} vs {right_w}"
        );
        assert!(
            right_x > left_x + 200.0,
            "the text moves across the item: {left_x} -> {right_x}"
        );
    }

    /// The popup of a menu is an `Area` that egui sizes from the contents, so a
    /// right-aligned entry must not report the whole window as used width.
    #[test]
    fn an_rtl_menu_popup_stays_content_sized() {
        fn popup(always_align: bool) -> (f32, Option<f32>) {
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            };
            let mut rect = egui::Rect::NOTHING;
            let mut text_end = None;
            for _ in 0..4 {
                let output = ctx.run(input.clone(), |ctx| {
                    let area = egui::Area::new(egui::Id::new("test-menu"))
                        .fixed_pos(egui::pos2(20.0, 20.0))
                        .show(ctx, |ui| {
                            egui::Frame::menu(ui.style()).show(ui, |ui| {
                                let add = |ui: &mut Ui| {
                                    let _ = ui.button("Alpha entry");
                                    let _ = ui.button("B");
                                };
                                if always_align || !ui.is_sizing_pass() {
                                    ui.with_layout(Layout::top_down_justified(Align::Max), add);
                                } else {
                                    add(ui);
                                }
                            });
                        });
                    rect = area.response.rect;
                });
                text_end = output.shapes.iter().find_map(|canvas| match &canvas.shape {
                    egui::epaint::Shape::Text(text) if text.galley.text() == "Alpha entry" => {
                        Some(text.pos.x + text.galley.size().x)
                    }
                    _ => None,
                });
            }
            (rect.width(), text_end)
        }

        let (fixed, text_end) = popup(false);
        let (broken, _) = popup(true);
        assert!(
            broken > 400.0,
            "without the sizing-pass check the popup stretches: {broken}"
        );
        assert!(fixed < 200.0, "the popup stays content sized: {fixed}");
        let text_end = text_end.expect("the entry is drawn");
        assert!(
            (text_end - 20.0 - fixed).abs() < 16.0,
            "the entry ends at the popup edge: {text_end} vs {}",
            20.0 + fixed
        );
    }

    #[test]
    fn only_floating_areas_own_the_wheel() {
        fn order_at(window: bool) -> Option<egui::Order> {
            let ctx = egui::Context::default();
            let pos = egui::pos2(400.0, 300.0);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                events: vec![egui::Event::PointerMoved(pos)],
                ..Default::default()
            };
            let mut order = None;
            for _ in 0..3 {
                let _ = ctx.run(input.clone(), |ctx| {
                    egui::TopBottomPanel::bottom("bar").show(ctx, |ui| {
                        let _ = ui.label("bottom");
                    });
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let _ = ui.label("video");
                    });
                    if window {
                        egui::Window::new("dialog")
                            .fixed_pos(egui::pos2(360.0, 260.0))
                            .show(ctx, |ui| {
                                let _ = ui.label("dialog");
                            });
                    }
                });
                order = ctx.layer_id_at(pos).map(|layer| layer.order);
            }
            order
        }

        // `Context::is_pointer_over_area` counts the drawn background, so it is
        // true over the video as well; the wheel has to look at the layer order.
        assert_eq!(order_at(false), Some(egui::Order::Background));
        assert_ne!(order_at(true), Some(egui::Order::Background));
    }
}
