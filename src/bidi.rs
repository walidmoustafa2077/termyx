//! Per-row UAX #9 analysis: flatten cells to UTF-8 and map visual runs.

use std::ops::Range;

use unicode_bidi::{BidiInfo, Level};

use crate::config::BaseDirection;
use crate::term::RowSnapshot;

/// A row flattened to UTF-8 with byte-to-cell and cell-to-byte maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowText {
    pub text: String,
    /// Byte offset of each cell's first byte; `len == cells + 1`.
    pub cell_starts: Vec<usize>,
    /// Cell index for every byte in `text`; `len == text.len()`.
    pub byte_cells: Vec<usize>,
    /// Grid width of each cell (0 = wide-character continuation).
    pub widths: Vec<u8>,
}

impl RowText {
    pub fn flatten(row: &RowSnapshot) -> Self {
        let mut text = String::new();
        let mut cell_starts = Vec::with_capacity(row.cells.len() + 1);
        let mut widths = Vec::with_capacity(row.cells.len());
        let mut byte_cells = Vec::new();
        for (index, cell) in row.cells.iter().enumerate() {
            cell_starts.push(text.len());
            widths.push(cell.width);
            if cell.width == 0 {
                continue;
            }
            for _ in 0..cell.text.len() {
                byte_cells.push(index);
            }
            text.push_str(&cell.text);
        }
        cell_starts.push(text.len());
        Self {
            text,
            cell_starts,
            byte_cells,
            widths,
        }
    }

    /// Cell containing `byte`; an out-of-range byte clamps to the last cell.
    /// Continuation cells own no bytes, so in-range lookups never return a
    /// width-0 cell.
    pub fn cell_of_byte(&self, byte: usize) -> usize {
        if self.widths.is_empty() {
            return 0;
        }
        self.byte_cells
            .get(byte)
            .copied()
            .unwrap_or_else(|| self.widths.len() - 1)
    }
}

/// A contiguous run of cells with one bidi level, in visual order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualRun {
    pub cells: Range<usize>,
    pub slots: Range<usize>,
    pub level: u8,
    pub rtl: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidiRow {
    pub levels: Vec<u8>,
    pub runs: Vec<VisualRun>,
    /// Resolved paragraph direction. `Auto` is resolved from the first strong
    /// character, so this is always the direction the line is anchored to.
    pub rtl_base: bool,
}

/// Resolves UAX #9 levels for one row and returns its runs in visual order.
pub fn analyze(row: &RowSnapshot, base: BaseDirection) -> BidiRow {
    let text = RowText::flatten(row);
    let cols = row.cells.len();
    if cols == 0 || text.text.is_empty() {
        let runs = if cols == 0 {
            Vec::new()
        } else {
            vec![VisualRun {
                cells: 0..cols,
                slots: 0..cols,
                level: 0,
                rtl: false,
            }]
        };
        return BidiRow {
            levels: vec![0; cols],
            runs,
            rtl_base: base == BaseDirection::Rtl,
        };
    }

    let base_level = match base {
        BaseDirection::Ltr => Some(Level::ltr()),
        BaseDirection::Rtl => Some(Level::rtl()),
        BaseDirection::Auto => None,
    };
    let mut info = BidiInfo::new(&text.text, base_level);
    lift_trailing_neutrals(&mut info);
    let Some(paragraph) = info.paragraphs.first() else {
        return BidiRow {
            levels: vec![0; cols],
            runs: Vec::new(),
            rtl_base: base == BaseDirection::Rtl,
        };
    };
    let (byte_levels, byte_runs) = info.visual_runs(paragraph, 0..text.text.len());

    let mut levels = vec![0u8; cols];
    for cell in 0..cols {
        levels[cell] = if row.cells[cell].width == 0 && cell > 0 {
            levels[cell - 1]
        } else {
            let byte = text.cell_starts[cell].min(text.text.len().saturating_sub(1));
            byte_levels
                .get(byte)
                .map(|level| level.number())
                .unwrap_or(0)
        };
    }

    let mut runs = Vec::with_capacity(byte_runs.len());
    let mut slot = 0usize;
    for byte_run in byte_runs {
        if byte_run.start >= byte_run.end || slot >= cols {
            continue;
        }
        let first = text.cell_of_byte(byte_run.start);
        let mut last = text.cell_of_byte(byte_run.end - 1);
        last += usize::from(row.cells[last].width.max(1) - 1);
        let last = last.min(cols - 1);
        let span = last.saturating_sub(first) + 1;
        let slot_end = (slot + span).min(cols);
        let level = levels[first];
        runs.push(VisualRun {
            cells: first..last + 1,
            slots: slot..slot_end,
            level,
            rtl: level % 2 == 1,
        });
        slot = slot_end;
    }

    BidiRow {
        levels,
        runs,
        rtl_base: paragraph.level.is_rtl(),
    }
}

/// Arabic prose ends with a full stop or a closing quote. Under a left-to-right
/// paragraph UAX#9 gives that trailing neutral the paragraph level, so it is
/// laid out after the Arabic run instead of at the end of the Arabic text and
/// floats in the margin, detached from the words. Raise the trailing neutrals
/// to the level of the Arabic they follow, which is what a right-to-left
/// paragraph would have produced, so the mark lands at the text's own edge.
///
/// Only rows whose letters are all Arabic are touched: a row with Latin text is
/// a mixed paragraph and keeps the standard resolution.
fn lift_trailing_neutrals(info: &mut BidiInfo<'_>) {
    let text = info.text;
    let levels = &mut info.levels;
    let mut arabic = false;
    for ch in text.chars() {
        if crate::shape::is_arabic_char(ch) {
            arabic = true;
        } else if ch.is_alphabetic() {
            return;
        }
    }
    if !arabic {
        return;
    }

    let mut fold_from = text.len();
    for (index, ch) in text.char_indices().rev() {
        if ch.is_whitespace() || is_trailing_neutral(ch) {
            fold_from = index;
        } else {
            break;
        }
    }
    let Some(last) = text[..fold_from].chars().next_back() else {
        return;
    };
    if !crate::shape::is_arabic_char(last) {
        return;
    }
    let Some(level) = levels
        .get(fold_from.saturating_sub(last.len_utf8()))
        .copied()
    else {
        return;
    };
    for level_slot in levels.iter_mut().skip(fold_from) {
        *level_slot = level;
    }
}

/// Punctuation that may close an Arabic sentence or quotation.
fn is_trailing_neutral(ch: char) -> bool {
    ch.is_ascii_punctuation()
        || matches!(
            ch,
            '\u{060C}'
                | '\u{061B}'
                | '\u{061F}'
                | '\u{00AB}'
                | '\u{00BB}'
                | '\u{2018}'
                | '\u{2019}'
                | '\u{201C}'
                | '\u{201D}'
                | '\u{2026}'
        )
}

pub fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// A cell whose entire text is bidi controls paints no glyph.
pub fn is_bidi_control_only(text: &str) -> bool {
    !text.is_empty() && text.chars().all(is_bidi_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{Cell, Style};
    use crate::visual::VisualMap;
    use unicode_width::UnicodeWidthStr;

    fn cell(text: &str) -> Cell {
        let width = UnicodeWidthStr::width(text).clamp(1, 2) as u8;
        Cell {
            text: text.to_string(),
            width,
            style: Style::default(),
        }
    }

    fn spacer() -> Cell {
        Cell {
            text: String::new(),
            width: 0,
            style: Style::default(),
        }
    }

    fn row(texts: &[&str]) -> RowSnapshot {
        RowSnapshot {
            cells: texts.iter().map(|text| cell(text)).collect(),
            wrapped: false,
        }
    }

    #[test]
    fn flatten_records_byte_to_cell_offsets() {
        let row = row(&["a", "م"]);
        let text = RowText::flatten(&row);
        assert_eq!(text.text, "aم");
        assert_eq!(text.cell_starts, vec![0, 1, 3]);
        assert_eq!(text.byte_cells, vec![0, 1, 1]);
        assert_eq!(text.cell_of_byte(0), 0);
        assert_eq!(text.cell_of_byte(1), 1);
        assert_eq!(text.cell_of_byte(2), 1);
    }

    #[test]
    fn combining_mark_bytes_belong_to_the_base_cell() {
        let row = row(&["a\u{064E}"]);
        let text = RowText::flatten(&row);
        assert_eq!(text.text, "a\u{064E}");
        assert_eq!(text.cell_starts, vec![0, 3]);
        assert_eq!(text.byte_cells, vec![0, 0, 0]);
        assert_eq!(text.cell_of_byte(2), 0);
    }

    #[test]
    fn wide_char_continuation_shares_the_base_cell() {
        let row = RowSnapshot {
            cells: vec![cell("中"), spacer()],
            wrapped: false,
        };
        let text = RowText::flatten(&row);
        assert_eq!(text.text, "中");
        assert_eq!(text.cell_starts, vec![0, 3, 3]);
        assert_eq!(text.byte_cells, vec![0, 0, 0]);
        let bidi = analyze(&row, BaseDirection::Ltr);
        assert_eq!(bidi.runs.len(), 1);
        assert_eq!(bidi.runs[0].cells, 0..2);
        assert_eq!(bidi.runs[0].slots, 0..2);
    }

    #[test]
    fn wide_glyph_base_stays_left_of_its_continuation_in_an_rtl_run() {
        let row = RowSnapshot {
            cells: vec![cell("م"), cell("😀"), spacer(), cell("ر")],
            wrapped: false,
        };
        let bidi = analyze(&row, BaseDirection::Ltr);
        assert_eq!(bidi.levels, vec![1, 1, 1, 1]);
        let map = VisualMap::from_bidi(&row, BaseDirection::Ltr);
        assert_eq!(map.visual_of(0), 3);
        assert_eq!(map.visual_of(1), 1);
        assert_eq!(map.visual_of(2), 2);
        assert_eq!(map.visual_of(3), 0);
        for logical in 0..row.cells.len() {
            assert_eq!(map.logical_of(map.visual_of(logical)), logical);
        }
    }

    #[test]
    fn ltr_row_produces_an_identity_map() {
        let row = row(&["a", "b", "c"]);
        let bidi = analyze(&row, BaseDirection::Ltr);
        assert_eq!(bidi.levels, vec![0, 0, 0]);
        let map = VisualMap::from_bidi(&row, BaseDirection::Ltr);
        assert_eq!(map.visual_of(0), 0);
        assert_eq!(map.visual_of(2), 2);
        assert_eq!(map.logical_of(2), 2);
    }

    #[test]
    fn rtl_row_reverses_visual_slots() {
        let row = row(&["م", "ر", "ح"]);
        let bidi = analyze(&row, BaseDirection::Ltr);
        assert_eq!(bidi.levels, vec![1, 1, 1]);
        let map = VisualMap::from_bidi(&row, BaseDirection::Ltr);
        assert_eq!(map.visual_of(0), 2);
        assert_eq!(map.visual_of(1), 1);
        assert_eq!(map.visual_of(2), 0);
    }

    #[test]
    fn rtl_base_direction_raises_latin_to_level_two() {
        let row = row(&["a", "b", "c"]);
        let bidi = analyze(&row, BaseDirection::Rtl);
        assert_eq!(bidi.levels, vec![2, 2, 2]);
        assert!(bidi.rtl_base);
    }

    #[test]
    fn auto_base_direction_follows_the_first_strong_character() {
        let row = row(&["م", "ر", "ح"]);
        let bidi = analyze(&row, BaseDirection::Auto);
        assert_eq!(bidi.levels, vec![1, 1, 1]);
        assert!(bidi.rtl_base);
    }

    #[test]
    fn trailing_full_stop_stays_with_the_arabic_text() {
        let row = row(&["م", "ر", "ح", "ب", "ا", "."]);
        let bidi = analyze(&row, BaseDirection::Ltr);
        assert_eq!(
            bidi.runs.len(),
            1,
            "the full stop must not become a separate run that floats in the margin"
        );
        assert!(bidi.runs[0].rtl);
        assert_eq!(bidi.runs[0].cells, 0..6);
        assert_eq!(bidi.runs[0].slots, 0..6);
        let map = VisualMap::from_bidi(&row, BaseDirection::Ltr);
        assert_eq!(
            map.visual_of(5),
            0,
            "the full stop ends the text on the left"
        );
        assert_eq!(map.visual_of(0), 5);
    }

    #[test]
    fn a_latin_row_keeps_the_standard_neutral_resolution() {
        let row = row(&["a", "b", "."]);
        let bidi = analyze(&row, BaseDirection::Ltr);
        assert_eq!(bidi.levels, vec![0, 0, 0]);
        assert_eq!(bidi.runs.len(), 1);
    }

    #[test]
    fn mixed_row_keeps_latin_left_and_reverses_the_arabic_run() {
        let row = row(&["a", "b", "c", "م", "ر", "ح"]);
        let bidi = analyze(&row, BaseDirection::Ltr);
        assert_eq!(bidi.levels, vec![0, 0, 0, 1, 1, 1]);
        assert!(!bidi.rtl_base);
        let map = VisualMap::from_bidi(&row, BaseDirection::Ltr);
        assert_eq!(map.visual_of(0), 0);
        assert_eq!(map.visual_of(3), 5);
        assert_eq!(map.visual_of(4), 4);
        assert_eq!(map.visual_of(5), 3);
        assert_eq!(map.logical_of(5), 3);
    }

    #[test]
    fn bidi_controls_stay_in_the_text_and_consume_one_slot() {
        let row = row(&["\u{200F}", "a"]);
        let text = RowText::flatten(&row);
        assert_eq!(text.text, "\u{200F}a");
        assert_eq!(text.cell_starts, vec![0, 3, 4]);
        let map = VisualMap::from_bidi(&row, BaseDirection::Ltr);
        assert_eq!(map.visual_of(0), 0);
        assert_eq!(map.visual_of(1), 1);
    }

    #[test]
    fn bidi_controls_are_recognized() {
        for ch in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            assert!(is_bidi_control(ch), "{ch:?} should be a bidi control");
        }
        for ch in ['a', 'م', ' ', '\u{200B}'] {
            assert!(!is_bidi_control(ch), "{ch:?} is not a bidi control");
        }
    }

    #[test]
    fn cells_made_only_of_bidi_controls_paint_nothing() {
        assert!(is_bidi_control_only("\u{200F}"));
        assert!(is_bidi_control_only("\u{202A}\u{200E}"));
        assert!(!is_bidi_control_only(""));
        assert!(!is_bidi_control_only("a"));
        assert!(!is_bidi_control_only("\u{200F}a"));
        assert!(!is_bidi_control_only(" "));
    }

    #[test]
    fn right_to_left_override_reverses_latin_text() {
        let row = row(&["\u{202E}", "a", "b", "c", "\u{202C}"]);
        let map = VisualMap::from_bidi(&row, BaseDirection::Ltr);
        assert_eq!(map.visual_of(1), 3);
        assert_eq!(map.visual_of(2), 2);
        assert_eq!(map.visual_of(3), 1);
    }

    #[test]
    fn mapping_round_trips_every_cell() {
        let row = row(&["a", "b", " ", "م", "ر", "ح", " ", "1"]);
        let map = VisualMap::from_bidi(&row, BaseDirection::Ltr);
        for logical in 0..row.cells.len() {
            assert_eq!(map.logical_of(map.visual_of(logical)), logical);
            assert_eq!(map.visual_of(map.logical_of(logical)), logical);
        }
    }
}
