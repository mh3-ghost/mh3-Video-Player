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
    each_line(text, |line| {
        // A Persian subtitle line is a right-to-left paragraph; one without any
        // Arabic script keeps its natural left-to-right order.
        let base = if has_rtl_script(line) {
            Level::rtl()
        } else {
            Level::ltr()
        };
        visual_order(line, base)
    })
}

/// Same, for interface labels: a path or a title reads left to right even when a
/// folder name inside it is Persian, so the base direction is not guessed.
pub fn for_ui(text: &str) -> String {
    each_line(text, |line| visual_order(line, Level::ltr()))
}

fn each_line(text: &str, mut line_to_display: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&line_to_display(line));
    }
    out
}

fn visual_order(line: &str, base: Level) -> String {
    if line.is_empty() {
        return String::new();
    }
    let shaped = arabic_reshaper::arabic_reshape(line);
    let bidi = BidiInfo::new(&shaped, Some(base));
    let Some(paragraph) = bidi.paragraphs.first() else {
        return shaped;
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

    #[test]
    fn ui_labels_keep_paths_in_order() {
        let out = for_ui("D:\\فیلم\\sample.mkv");
        assert!(out.starts_with("D:\\"));
        assert!(out.ends_with("sample.mkv"));
        assert!(out.chars().any(|c| ('\u{FE70}'..='\u{FEFF}').contains(&c)));
    }

    #[test]
    fn subtitles_and_labels_pick_different_base_directions() {
        // A label keeps its Latin run first; an RTL paragraph puts it last.
        assert_ne!(for_ui("abc سلام"), for_display("abc سلام"));
    }
}
