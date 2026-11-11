//! Persian/Arabic text for a renderer that only draws left to right.
//!
//! `egui` lays glyphs out in logical order and has no shaping or bidi pass, so
//! Arabic script comes out as disconnected letters in the wrong order. Two
//! cheap steps fix that for subtitles: the letters are reshaped into their
//! contextual (joined) presentation forms, then each line is reordered into
//! visual order, which the LTR renderer then reproduces correctly.

use unicode_bidi::{BidiInfo, Level};

/// Prepare subtitle text for drawing: joined letter forms, visual order, and
/// one pass per line so a two-line cue keeps its line break.
pub fn for_display(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let shaped = arabic_reshaper::arabic_reshape(line);
        out.push_str(&visual_order(&shaped));
    }
    out
}

fn visual_order(line: &str) -> String {
    if line.is_empty() {
        return String::new();
    }
    // Persian subtitles are right-to-left paragraphs; a line without any Arabic
    // script keeps its natural left-to-right order.
    let base = if has_rtl_script(line) {
        Level::rtl()
    } else {
        Level::ltr()
    };
    let bidi = BidiInfo::new(line, Some(base));
    let Some(paragraph) = bidi.paragraphs.first() else {
        return line.to_string();
    };
    bidi.reorder_line(paragraph, paragraph.range.clone())
        .into_owned()
}

fn has_rtl_script(line: &str) -> bool {
    line.chars().any(|ch| {
        matches!(
            ch as u32,
            0x0590..=0x05FF // Hebrew
                | 0x0600..=0x06FF // Arabic
                | 0x0750..=0x077F // Arabic Supplement
                | 0xFB50..=0xFDFF // Arabic Presentation Forms-A
                | 0xFE70..=0xFEFF // Arabic Presentation Forms-B
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arabic_letters_become_presentation_forms() {
        let out = for_display("سلام");
        assert!(out.chars().any(|c| ('\u{FE70}'..='\u{FEFF}').contains(&c)));
        assert!(!out.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c)));
    }

    #[test]
    fn latin_runs_keep_their_order() {
        let out = for_display("سلام abc");
        assert!(out.contains("abc"));
        assert!(!out.contains("cba"));
    }

    #[test]
    fn latin_only_lines_are_untouched() {
        assert_eq!(for_display("plain subtitle"), "plain subtitle");
    }

    #[test]
    fn lines_stay_separate() {
        assert_eq!(for_display("a\nb"), "a\nb");
    }
}
