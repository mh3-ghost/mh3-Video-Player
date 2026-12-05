//! Visual skins. A theme carries both a palette (every background, text and
//! hairline) and a shape language (corner radius, border weight, spacing,
//! text scale), so switching one recolors and reshapes the whole window
//! instead of only nudging a few corners.

use std::sync::RwLock;

use egui::{Color32, FontId, Rounding, Stroke, TextStyle, Vec2};

/// Skins offered in the Appearance window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    /// The original dark slate look: soft corners, borderless buttons.
    #[default]
    Midnight,
    /// Near-black, square and hairline-ruled.
    Carbon,
    /// Cool light theme.
    Daylight,
    /// Warm cream light theme, like printed paper.
    Paper,
    /// Black-violet with lit accent outlines.
    Neon,
    /// Warm plum with fully round controls.
    Sunset,
    /// Green-on-black CRT.
    Terminal,
    /// Amber-on-black retro terminal.
    Amber,
    /// Deep teal-blue with generous rounded corners.
    Ocean,
    /// Mossy green with soft square controls.
    Forest,
    /// Light rose with large round frames.
    Blush,
    /// Warm metallic brown with brass outlines.
    Copper,
}

/// Colors of one skin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Outermost background: status bar and the strip around the picture.
    pub root: Color32,
    /// Menu bar, control bar, side panel and windows.
    pub panel: Color32,
    /// Buttons, inputs, seek track and the waveform bed.
    pub elevated: Color32,
    /// Primary text.
    pub text: Color32,
    /// Secondary text: time stamps, hints, file names.
    pub muted: Color32,
    /// Hairlines between surfaces and around square widgets.
    pub border: Color32,
    /// Letterbox behind the picture.
    pub video: Color32,
    /// Text drawn on top of an accent-filled button.
    pub on_accent: Color32,
    /// Whether the skin is dark (drives shadow strength).
    pub dark: bool,
}

impl Palette {
    const MIDNIGHT: Self = Self {
        root: Color32::from_rgb(14, 16, 21),
        panel: Color32::from_rgb(23, 26, 33),
        elevated: Color32::from_rgb(35, 40, 51),
        text: Color32::from_rgb(241, 243, 247),
        muted: Color32::from_rgb(152, 160, 173),
        border: Color32::from_rgb(44, 50, 64),
        video: Color32::BLACK,
        on_accent: Color32::WHITE,
        dark: true,
    };

    const CARBON: Self = Self {
        root: Color32::from_rgb(6, 6, 7),
        panel: Color32::from_rgb(13, 13, 15),
        elevated: Color32::from_rgb(23, 23, 27),
        text: Color32::from_rgb(237, 239, 242),
        muted: Color32::from_rgb(130, 133, 141),
        border: Color32::from_rgb(36, 36, 42),
        video: Color32::BLACK,
        on_accent: Color32::WHITE,
        dark: true,
    };

    const DAYLIGHT: Self = Self {
        root: Color32::from_rgb(228, 230, 235),
        panel: Color32::from_rgb(246, 247, 249),
        elevated: Color32::from_rgb(255, 255, 255),
        text: Color32::from_rgb(23, 25, 30),
        muted: Color32::from_rgb(100, 107, 120),
        border: Color32::from_rgb(205, 209, 217),
        video: Color32::BLACK,
        on_accent: Color32::WHITE,
        dark: false,
    };

    const PAPER: Self = Self {
        root: Color32::from_rgb(232, 225, 211),
        panel: Color32::from_rgb(246, 241, 228),
        elevated: Color32::from_rgb(255, 253, 247),
        text: Color32::from_rgb(51, 41, 27),
        muted: Color32::from_rgb(122, 108, 82),
        border: Color32::from_rgb(214, 203, 180),
        video: Color32::BLACK,
        on_accent: Color32::WHITE,
        dark: false,
    };

    const NEON: Self = Self {
        root: Color32::from_rgb(8, 6, 15),
        panel: Color32::from_rgb(16, 12, 27),
        elevated: Color32::from_rgb(27, 21, 48),
        text: Color32::from_rgb(242, 237, 255),
        muted: Color32::from_rgb(154, 143, 191),
        border: Color32::from_rgb(52, 40, 96),
        video: Color32::BLACK,
        on_accent: Color32::WHITE,
        dark: true,
    };

    const SUNSET: Self = Self {
        root: Color32::from_rgb(26, 15, 20),
        panel: Color32::from_rgb(36, 20, 25),
        elevated: Color32::from_rgb(51, 32, 42),
        text: Color32::from_rgb(251, 237, 240),
        muted: Color32::from_rgb(176, 140, 152),
        border: Color32::from_rgb(66, 45, 53),
        video: Color32::BLACK,
        on_accent: Color32::WHITE,
        dark: true,
    };

    const TERMINAL: Self = Self {
        root: Color32::from_rgb(3, 11, 6),
        panel: Color32::from_rgb(6, 19, 11),
        elevated: Color32::from_rgb(11, 31, 18),
        text: Color32::from_rgb(140, 255, 176),
        muted: Color32::from_rgb(70, 150, 106),
        border: Color32::from_rgb(20, 63, 39),
        video: Color32::BLACK,
        on_accent: Color32::BLACK,
        dark: true,
    };

    const AMBER: Self = Self {
        root: Color32::from_rgb(16, 8, 2),
        panel: Color32::from_rgb(26, 14, 4),
        elevated: Color32::from_rgb(39, 22, 5),
        text: Color32::from_rgb(255, 195, 112),
        muted: Color32::from_rgb(156, 106, 46),
        border: Color32::from_rgb(60, 37, 16),
        video: Color32::BLACK,
        on_accent: Color32::BLACK,
        dark: true,
    };

    const OCEAN: Self = Self {
        root: Color32::from_rgb(7, 22, 31),
        panel: Color32::from_rgb(11, 34, 46),
        elevated: Color32::from_rgb(19, 51, 66),
        text: Color32::from_rgb(226, 244, 249),
        muted: Color32::from_rgb(125, 166, 180),
        border: Color32::from_rgb(30, 68, 83),
        video: Color32::BLACK,
        on_accent: Color32::WHITE,
        dark: true,
    };

    const FOREST: Self = Self {
        root: Color32::from_rgb(11, 18, 13),
        panel: Color32::from_rgb(17, 28, 21),
        elevated: Color32::from_rgb(26, 43, 32),
        text: Color32::from_rgb(232, 241, 226),
        muted: Color32::from_rgb(140, 165, 146),
        border: Color32::from_rgb(38, 60, 45),
        video: Color32::BLACK,
        on_accent: Color32::WHITE,
        dark: true,
    };

    const BLUSH: Self = Self {
        root: Color32::from_rgb(240, 225, 230),
        panel: Color32::from_rgb(250, 240, 243),
        elevated: Color32::from_rgb(255, 255, 255),
        text: Color32::from_rgb(56, 30, 40),
        muted: Color32::from_rgb(146, 105, 120),
        border: Color32::from_rgb(226, 203, 212),
        video: Color32::BLACK,
        on_accent: Color32::WHITE,
        dark: false,
    };

    const COPPER: Self = Self {
        root: Color32::from_rgb(18, 14, 10),
        panel: Color32::from_rgb(28, 22, 16),
        elevated: Color32::from_rgb(42, 33, 24),
        text: Color32::from_rgb(246, 234, 220),
        muted: Color32::from_rgb(172, 148, 120),
        border: Color32::from_rgb(64, 51, 36),
        video: Color32::BLACK,
        on_accent: Color32::WHITE,
        dark: true,
    };
}

/// What a theme changes about the geometry of every widget.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    /// Corner radius of buttons and inputs.
    pub radius: f32,
    /// Corner radius of panels, windows and popups.
    pub frame_radius: f32,
    /// Border width around buttons.
    pub stroke: f32,
    /// Padding inside a button.
    pub padding: Vec2,
    /// Spacing between widgets.
    pub spacing: f32,
    /// Corner radius of the big play button; large values mean a circle.
    pub primary_radius: f32,
    /// Multiplier for every font size.
    pub text_scale: f32,
}

impl Theme {
    pub const ALL: [Self; 12] = [
        Self::Midnight,
        Self::Carbon,
        Self::Daylight,
        Self::Paper,
        Self::Neon,
        Self::Sunset,
        Self::Terminal,
        Self::Amber,
        Self::Ocean,
        Self::Forest,
        Self::Blush,
        Self::Copper,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Midnight => "Midnight",
            Self::Carbon => "Carbon",
            Self::Daylight => "Daylight",
            Self::Paper => "Paper",
            Self::Neon => "Neon",
            Self::Sunset => "Sunset",
            Self::Terminal => "Terminal",
            Self::Amber => "Amber",
            Self::Ocean => "Ocean",
            Self::Forest => "Forest",
            Self::Blush => "Blush",
            Self::Copper => "Copper",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Midnight => "midnight",
            Self::Carbon => "carbon",
            Self::Daylight => "daylight",
            Self::Paper => "paper",
            Self::Neon => "neon",
            Self::Sunset => "sunset",
            Self::Terminal => "terminal",
            Self::Amber => "amber",
            Self::Ocean => "ocean",
            Self::Forest => "forest",
            Self::Blush => "blush",
            Self::Copper => "copper",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            // The old shape-only names keep loading, mapped to their closest skin.
            "midnight" | "rounded" | "default" => Some(Self::Midnight),
            "carbon" | "square" | "sharp" | "black" => Some(Self::Carbon),
            "daylight" | "light" => Some(Self::Daylight),
            "paper" | "cream" | "sepia" => Some(Self::Paper),
            "neon" | "glow" => Some(Self::Neon),
            "sunset" | "pill" | "round" => Some(Self::Sunset),
            "terminal" | "retro" => Some(Self::Terminal),
            "amber" | "phosphor" => Some(Self::Amber),
            "ocean" | "teal" | "deep" => Some(Self::Ocean),
            "forest" | "moss" => Some(Self::Forest),
            "blush" | "rose" => Some(Self::Blush),
            "copper" | "bronze" => Some(Self::Copper),
            _ => None,
        }
    }

    pub fn palette(self) -> Palette {
        match self {
            Self::Midnight => Palette::MIDNIGHT,
            Self::Carbon => Palette::CARBON,
            Self::Daylight => Palette::DAYLIGHT,
            Self::Paper => Palette::PAPER,
            Self::Neon => Palette::NEON,
            Self::Sunset => Palette::SUNSET,
            Self::Terminal => Palette::TERMINAL,
            Self::Amber => Palette::AMBER,
            Self::Ocean => Palette::OCEAN,
            Self::Forest => Palette::FOREST,
            Self::Blush => Palette::BLUSH,
            Self::Copper => Palette::COPPER,
        }
    }

    pub fn shape(self) -> Shape {
        match self {
            Self::Midnight => Shape {
                radius: 6.0,
                frame_radius: 8.0,
                stroke: 0.0,
                padding: Vec2::new(10.0, 6.0),
                spacing: 8.0,
                primary_radius: 999.0,
                text_scale: 1.0,
            },
            Self::Carbon => Shape {
                radius: 0.0,
                frame_radius: 0.0,
                stroke: 1.0,
                padding: Vec2::new(11.0, 6.0),
                spacing: 6.0,
                primary_radius: 0.0,
                text_scale: 0.95,
            },
            Self::Daylight => Shape {
                radius: 10.0,
                frame_radius: 12.0,
                stroke: 0.0,
                padding: Vec2::new(12.0, 7.0),
                spacing: 9.0,
                primary_radius: 999.0,
                text_scale: 1.0,
            },
            Self::Paper => Shape {
                radius: 4.0,
                frame_radius: 6.0,
                stroke: 0.5,
                padding: Vec2::new(11.0, 6.0),
                spacing: 8.0,
                primary_radius: 999.0,
                text_scale: 1.0,
            },
            Self::Neon => Shape {
                radius: 3.0,
                frame_radius: 4.0,
                stroke: 1.5,
                padding: Vec2::new(10.0, 6.0),
                spacing: 8.0,
                primary_radius: 3.0,
                text_scale: 1.0,
            },
            Self::Sunset => Shape {
                radius: 999.0,
                frame_radius: 16.0,
                stroke: 0.0,
                padding: Vec2::new(14.0, 7.0),
                spacing: 9.0,
                primary_radius: 999.0,
                text_scale: 1.05,
            },
            Self::Terminal => Shape {
                radius: 0.0,
                frame_radius: 0.0,
                stroke: 0.5,
                padding: Vec2::new(8.0, 4.0),
                spacing: 4.0,
                primary_radius: 0.0,
                text_scale: 0.9,
            },
            Self::Amber => Shape {
                radius: 2.0,
                frame_radius: 2.0,
                stroke: 1.0,
                padding: Vec2::new(9.0, 5.0),
                spacing: 6.0,
                primary_radius: 999.0,
                text_scale: 0.95,
            },
            Self::Ocean => Shape {
                radius: 12.0,
                frame_radius: 14.0,
                stroke: 0.0,
                padding: Vec2::new(12.0, 7.0),
                spacing: 9.0,
                primary_radius: 999.0,
                text_scale: 1.0,
            },
            Self::Forest => Shape {
                radius: 4.0,
                frame_radius: 6.0,
                stroke: 0.5,
                padding: Vec2::new(10.0, 6.0),
                spacing: 7.0,
                primary_radius: 12.0,
                text_scale: 1.0,
            },
            Self::Blush => Shape {
                radius: 14.0,
                frame_radius: 18.0,
                stroke: 0.0,
                padding: Vec2::new(12.0, 7.0),
                spacing: 10.0,
                primary_radius: 999.0,
                text_scale: 1.0,
            },
            Self::Copper => Shape {
                radius: 2.0,
                frame_radius: 4.0,
                stroke: 1.5,
                padding: Vec2::new(10.0, 6.0),
                spacing: 8.0,
                primary_radius: 999.0,
                text_scale: 1.0,
            },
        }
    }
}

static CURRENT: RwLock<Palette> = RwLock::new(Palette::MIDNIGHT);

/// Colors of the active theme, for widgets that paint by hand.
pub fn palette() -> Palette {
    *CURRENT
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn root() -> Color32 {
    palette().root
}

pub fn panel() -> Color32 {
    palette().panel
}

pub fn elevated() -> Color32 {
    palette().elevated
}

pub fn text() -> Color32 {
    palette().text
}

pub fn muted() -> Color32 {
    palette().muted
}

pub fn video_bg() -> Color32 {
    palette().video
}

pub fn on_accent() -> Color32 {
    palette().on_accent
}

/// Install `theme` across egui, tinting the accent parts (hover, slider fill,
/// selection) with `accent`.
pub fn apply(ctx: &egui::Context, theme: Theme, accent: Color32) {
    let palette = theme.palette();
    *CURRENT
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = palette;
    let shape = theme.shape();
    let dim = dimmed(accent);
    let radius = Rounding::same(shape.radius);
    let frame = Rounding::same(shape.frame_radius);
    let border = |width: f32, color: Color32| Stroke::new(width, color);
    // A hairline keeps square skins readable without boxing in the soft ones.
    let edge = if shape.stroke > 0.0 { 1.0 } else { 0.0 };

    let mut style = (*ctx.style()).clone();
    // One text scale per skin: tight terminal type, airy pill type.
    for (text_style, base) in [
        (TextStyle::Heading, 18.0),
        (TextStyle::Body, 14.0),
        (TextStyle::Button, 14.0),
        (TextStyle::Small, 10.0),
        (TextStyle::Monospace, 12.0),
    ] {
        style.text_styles.insert(
            text_style,
            FontId::proportional((base * shape.text_scale).max(8.0)),
        );
    }

    let visuals = &mut style.visuals;
    visuals.panel_fill = palette.root;
    visuals.window_fill = palette.panel;
    visuals.extreme_bg_color = palette.video;
    visuals.faint_bg_color = palette.elevated;
    visuals.code_bg_color = palette.elevated;
    visuals.override_text_color = Some(palette.text);
    visuals.window_rounding = frame;
    visuals.menu_rounding = frame;
    visuals.window_stroke = border(edge, palette.border);
    visuals.selection.bg_fill = dim;
    visuals.selection.stroke = border(1.0, palette.text);
    visuals.hyperlink_color = accent;
    visuals.striped = true;
    visuals.slider_trailing_fill = true;
    let shadow_alpha = if palette.dark { 150 } else { 50 };
    visuals.window_shadow = egui::epaint::Shadow {
        offset: egui::vec2(0.0, 4.0),
        blur: 16.0,
        spread: 0.0,
        color: Color32::from_black_alpha(shadow_alpha),
    };
    visuals.popup_shadow = visuals.window_shadow;

    visuals.widgets.noninteractive.bg_fill = palette.panel;
    visuals.widgets.noninteractive.weak_bg_fill = palette.panel;
    visuals.widgets.noninteractive.rounding = frame;
    visuals.widgets.noninteractive.bg_stroke = border(edge, palette.border);
    visuals.widgets.noninteractive.fg_stroke = border(1.0, palette.text);

    visuals.widgets.inactive.bg_fill = palette.elevated;
    visuals.widgets.inactive.weak_bg_fill = palette.elevated;
    visuals.widgets.inactive.rounding = radius;
    visuals.widgets.inactive.bg_stroke = border(shape.stroke, palette.border);
    visuals.widgets.inactive.fg_stroke = border(1.0, palette.text);

    visuals.widgets.hovered.bg_fill = dim;
    visuals.widgets.hovered.weak_bg_fill = dim;
    visuals.widgets.hovered.rounding = radius;
    visuals.widgets.hovered.bg_stroke = border(shape.stroke.max(1.0), accent);
    visuals.widgets.hovered.fg_stroke = border(1.5, palette.text);

    visuals.widgets.active.bg_fill = accent;
    visuals.widgets.active.weak_bg_fill = accent;
    visuals.widgets.active.rounding = radius;
    visuals.widgets.active.bg_stroke = border(shape.stroke.max(1.0), palette.text);
    visuals.widgets.active.fg_stroke = border(1.5, palette.on_accent);

    visuals.widgets.open = visuals.widgets.hovered;

    style.spacing.item_spacing = egui::vec2(shape.spacing, shape.spacing);
    style.spacing.button_padding = shape.padding;
    style.spacing.slider_width = 120.0;
    // Terminal skins pack the rows tighter; every other skin keeps the stock
    // height, so switching back never inherits a cramped layout.
    style.spacing.interact_size.y = if matches!(theme, Theme::Terminal | Theme::Amber) {
        16.0
    } else {
        18.0
    };
    ctx.set_style(style);
}

fn dimmed(color: Color32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        (color.r() as u16 * 3 / 5) as u8,
        (color.g() as u16 * 3 / 5) as u8,
        (color.b() as u16 * 3 / 5) as u8,
        color.a(),
    )
}

#[cfg(test)]
mod tests {
    use super::{apply, Theme};

    #[test]
    fn applying_a_theme_recolors_the_whole_style() {
        let ctx = egui::Context::default();
        let accent = egui::Color32::from_rgb(88, 152, 255);
        for theme in Theme::ALL {
            apply(&ctx, theme, accent);
            let palette = theme.palette();
            assert_eq!(ctx.style().visuals.panel_fill, palette.root);
            assert_eq!(ctx.style().visuals.window_fill, palette.panel);
            assert_eq!(ctx.style().visuals.override_text_color, Some(palette.text));
            assert_eq!(super::palette(), palette);
            let shape = theme.shape();
            assert_eq!(
                ctx.style().visuals.widgets.inactive.rounding.nw,
                shape.radius
            );
            assert_eq!(ctx.style().spacing.item_spacing.x, shape.spacing);
            let body = ctx
                .style()
                .text_styles
                .get(&egui::TextStyle::Body)
                .expect("body style")
                .size;
            assert!((body - 14.0 * shape.text_scale).abs() < 0.01);
        }
    }

    #[test]
    fn every_theme_round_trips_through_its_name() {
        for theme in Theme::ALL {
            assert_eq!(Theme::parse(theme.as_str()), Some(theme));
        }
        // Old saved names keep working after the skin rework.
        assert_eq!(Theme::parse(" SHARP "), Some(Theme::Carbon));
        assert_eq!(Theme::parse("rounded"), Some(Theme::Midnight));
        assert_eq!(Theme::parse("pill"), Some(Theme::Sunset));
        assert_eq!(Theme::parse("unknown"), None);
    }

    #[test]
    fn no_two_themes_share_a_palette() {
        for (index, first) in Theme::ALL.iter().enumerate() {
            for second in &Theme::ALL[index + 1..] {
                let (a, b) = (first.palette(), second.palette());
                assert!(
                    a.root != b.root || a.panel != b.panel || a.text != b.text,
                    "{:?} and {:?} look the same",
                    first,
                    second
                );
            }
        }
    }

    #[test]
    fn light_and_dark_themes_keep_their_contrast() {
        for theme in Theme::ALL {
            let palette = theme.palette();
            let luminance = |c: egui::Color32| {
                0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32
            };
            if palette.dark {
                assert!(luminance(palette.text) > luminance(palette.panel) + 80.0);
            } else {
                assert!(luminance(palette.text) + 80.0 < luminance(palette.panel));
            }
            assert!(luminance(palette.muted) != luminance(palette.text));
        }
    }
}
