//! Accent colors of the player.

/// Accent for RGB-lighting mode: a saturated hue walking the wheel at `speed`
/// cycles per second — the animated glow of RGB RAM sticks, not a fixed color.
pub fn cycle_accent(seconds: f64, speed: f32) -> egui::Color32 {
    let hue = (seconds * speed.max(0.0) as f64).rem_euclid(1.0) as f32;
    hsv_to_rgb(hue, 0.85, 1.0)
}

fn hsv_to_rgb(hue: f32, sat: f32, val: f32) -> egui::Color32 {
    let h = (hue - hue.floor()) * 6.0;
    let sector = h.floor() as i32;
    let f = h - sector as f32;
    let p = val * (1.0 - sat);
    let q = val * (1.0 - sat * f);
    let t = val * (1.0 - sat * (1.0 - f));
    let (r, g, b) = match sector {
        0 => (val, t, p),
        1 => (q, val, p),
        2 => (p, val, t),
        3 => (p, q, val),
        4 => (t, p, val),
        _ => (val, p, q),
    };
    egui::Color32::from_rgb(
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::cycle_accent;

    #[test]
    fn cycle_accent_walks_the_hue_wheel_and_wraps() {
        let start = cycle_accent(0.0, 0.25);
        let quarter = cycle_accent(1.0, 0.25);
        let full_turn = cycle_accent(4.0, 0.25);
        assert_eq!(start, full_turn);
        assert_ne!(start, quarter);
        for step in 0..40 {
            let color = cycle_accent(step as f64 * 0.037, 0.5);
            assert_eq!(color.a(), 255);
            assert!(
                color.r() == 255 || color.g() == 255 || color.b() == 255,
                "every phase keeps one channel at full brightness: {color:?}"
            );
        }
    }
}
