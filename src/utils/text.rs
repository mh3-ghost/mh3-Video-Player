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
    each_line(text, |line| visual_order(line, base_direction(line, true)))
}

/// Same, for interface labels: a path or title that is mostly Latin keeps its
/// left-to-right order even when a folder name inside it is Persian.
pub fn for_ui(text: &str) -> String {
    each_line(text, |line| visual_order(line, base_direction(line, false)))
}

/// Which way a line reads. Text without any Arabic script is left to right. A
/// line that mixes both is right to left only while the Persian half is at
/// least half of the letters, so `فایل: D:\فیلم\clip.mkv` keeps its path in one
/// piece instead of being cut into reversed fragments.
fn base_direction(line: &str, rtl_by_default: bool) -> Level {
    let mut rtl = 0usize;
    let mut latin = 0usize;
    for ch in line.chars().filter(|ch| ch.is_alphabetic()) {
        if is_rtl_char(ch) {
            rtl += 1;
        } else {
            latin += 1;
        }
    }
    if rtl == 0 {
        return Level::ltr();
    }
    // A path is still a path: keep `D:\فیلم\clip.mkv` in one piece so every
    // segment stays next to its separator instead of being split and reversed.
    if latin > 0 && (line.contains('\\') || line.contains("://")) {
        return Level::ltr();
    }
    let mixed = latin > 0;
    let rtl_heavy = rtl * 2 >= latin;
    if mixed && !rtl_heavy {
        return Level::ltr();
    }
    // A label that opens with Latin stays left to right even when it ends in
    // Persian; a subtitle line with any Persian still reads right to left.
    if mixed && !rtl_by_default && !starts_with_rtl(line) {
        return Level::ltr();
    }
    Level::rtl()
}

fn starts_with_rtl(line: &str) -> bool {
    for ch in line.chars() {
        // Punctuation, digits and the `{}` of a template are neutral: the first
        // real letter decides which way the line reads.
        if !ch.is_alphabetic() {
            continue;
        }
        return is_rtl_char(ch);
    }
    false
}

fn is_rtl_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0590..=0x05FF // Hebrew
            | 0x0600..=0x06FF // Arabic
            | 0x0750..=0x077F // Arabic Supplement
            | 0xFB50..=0xFDFF // Arabic Presentation Forms-A
            | 0xFE70..=0xFEFF // Arabic Presentation Forms-B
    )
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

/// A bracket drawn inside a right-to-left run has to be flipped by hand: the
/// bidi reorder puts it on the correct side but never mirrors the glyph.
fn mirror_for_rtl(ch: char) -> char {
    match ch {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        other => other,
    }
}

fn visual_order(line: &str, base: Level) -> String {
    if line.is_empty() {
        return String::new();
    }
    let shaped = arabic_reshaper::arabic_reshape(line);
    let mirrored = mirror_brackets(&shaped, base);
    let bidi = BidiInfo::new(&mirrored, Some(base));
    let Some(paragraph) = bidi.paragraphs.first() else {
        return mirrored;
    };
    bidi.reorder_line(paragraph, paragraph.range.clone())
        .into_owned()
}

fn mirror_brackets(text: &str, base: Level) -> String {
    let bidi = BidiInfo::new(text, Some(base));
    let mut out = String::with_capacity(text.len());
    for (offset, ch) in text.char_indices() {
        let rtl = bidi
            .levels
            .get(offset)
            .is_some_and(|level: &Level| level.is_rtl());
        out.push(if rtl { mirror_for_rtl(ch) } else { ch });
    }
    out
}

/// Whether text already went through [`for_ui`] or [`for_display`]. Shaping a
/// second time would reverse the line again, so callers check this first.
pub fn is_shaped(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch as u32,
            0xFB50..=0xFDFF // Arabic Presentation Forms-A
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
    fn persian_lines_reverse_and_join() {
        // Letters take their joined forms and the line is laid out for a
        // left-to-right renderer, which means visual (not logical) order.
        assert_eq!(for_ui("سلام دنیا"), "ﺎﯿﻧﺩ ﻡﻼﺳ");
        assert_eq!(for_ui("abc"), "abc");
    }

    #[test]
    fn brackets_are_mirrored_inside_rtl_text() {
        // Without the mirroring pass the pair came out as ")متن(".
        assert_eq!(for_ui("(فایل)"), format!("({})", for_ui("فایل")));
        assert_eq!(for_ui("[۱]"), "[۱]");
    }

    #[test]
    fn paths_and_numbers_keep_their_order() {
        // A mixed line whose value is a path stays left to right so the
        // separators keep the segments together.
        let line = for_ui("فایل: D:\\فیلم\\clip.mkv");
        assert!(line.starts_with(&for_ui("فایل")), "{line}");
        assert!(line.ends_with("clip.mkv"), "{line}");
        // Digits inside Persian text keep their own order.
        assert!(for_ui("پرش به 01:23").starts_with("01:23"));
        // A half-space between two halves of one word survives.
        assert!(for_ui("می\u{200c}خواهم").contains('\u{200c}'));
    }

    #[test]
    fn subtitles_and_labels_pick_different_base_directions() {
        // A label keeps its Latin run first; an RTL paragraph puts it last.
        assert_ne!(for_ui("abc سلام"), for_display("abc سلام"));
    }
}
