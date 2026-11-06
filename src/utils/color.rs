//! Colors and the visual language of the player.

/// 32-bit RGBA color used across the UI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const ROOT: Self = Color { r: 18, g: 19, b: 22, a: 255 };
    pub const PANEL: Self = Color { r: 26, g: 28, b: 32, a: 255 };
    pub const ELEVATED: Self = Color { r: 34, g: 37, b: 42, a: 255 };
    pub const WHITE: Self = Color { r: 240, g: 242, b: 245, a: 255 };
    pub const MUTED: Self = Color { r: 150, g: 156, b: 166, a: 255 };
    pub const BLACK: Self = Color { r: 8, g: 8, b: 10, a: 255 };
    pub const ACCENT: Self = Color { r: 88, g: 152, b: 255, a: 255 };
    pub const ACCENT_DIM: Self = Color { r: 48, g: 88, b: 158, a: 255 };

    pub const fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Color { r, g, b, a: 255 }
    }

    /// Scale the color by `alpha` (0..=1) — note it scales the *channels*, so
    /// this returns a darkened color, which is what the old code intended.
    pub fn shade(self, factor: f32) -> Self {
        let f = factor.clamp(0.0, 1.0);
        Color {
            r: (self.r as f32 * f) as u8,
            g: (self.g as f32 * f) as u8,
            b: (self.b as f32 * f) as u8,
            a: self.a,
        }
    }

    /// Same color with a different alpha channel.
    pub const fn with_alpha(self, a: u8) -> Self {
        Color { a, ..self }
    }

    pub fn to_egui(self) -> egui::Color32 {
        egui::Color32::from_rgba_unmultiplied(self.r, self.g, self.b, self.a)
    }

    pub fn to_array(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

/// Install the player's egui theme once at startup.
pub fn apply_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = Color::ROOT.to_egui();
    visuals.window_fill = Color::PANEL.to_egui();
    visuals.extreme_bg_color = Color::BLACK.to_egui();
    visuals.faint_bg_color = Color::ELEVATED.to_egui();
    visuals.override_text_color = Some(Color::WHITE.to_egui());
    visuals.widgets.noninteractive.bg_fill = Color::PANEL.to_egui();
    visuals.widgets.inactive.bg_fill = Color::ELEVATED.to_egui();
    visuals.widgets.inactive.weak_bg_fill = Color::ELEVATED.to_egui();
    visuals.widgets.hovered.bg_fill = Color::ACCENT_DIM.to_egui();
    visuals.widgets.hovered.weak_bg_fill = Color::ACCENT_DIM.to_egui();
    visuals.widgets.active.bg_fill = Color::ACCENT.to_egui();
    visuals.widgets.active.weak_bg_fill = Color::ACCENT.to_egui();
    visuals.selection.bg_fill = Color::ACCENT_DIM.to_egui();
    visuals.selection.stroke.color = Color::WHITE.to_egui();
    visuals.slider_trailing_fill = true;
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(10.0, 6.0);
    style.spacing.slider_width = 120.0;
    style.visuals.slider_trailing_fill = true;
    ctx.set_style(style);
}
