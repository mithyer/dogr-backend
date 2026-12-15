//! Stored lines laid out as rows of a given width.
//!
//! The wrap rule is libghostty's (a wide character that does not fit in the last column moves to the next row, and
//! graphemes are never split), so the rows come from a scratch terminal: each stored line is painted into it as the
//! escape sequences that make the same cells, and its rows are read back. Doing it that way keeps a second table of
//! character widths out of this crate, and a reader gets the rows its own terminal would have shown at that width.
//! The design is in `docs/dogr-backend/api.md` 4.1 and 4.3.

use super::{Stored, flags, line};
use ghostty_vt::{
    Cell, Color, STYLE_BLINK, STYLE_BOLD, STYLE_FAINT, STYLE_INVERSE, STYLE_INVISIBLE, STYLE_ITALIC, STYLE_OVERLINE,
    STYLE_STRIKETHROUGH, STYLE_UNDERLINE_MASK, Style, Terminal, Wide,
};

/// The most memory the scratch terminal may use for rows that scrolled out of its screen: enough for a page of
/// the longest lines, and nothing is allocated until rows exist.
pub(super) const SCRATCH_BYTES: usize = 1 << 30;

/// One row of a stored line, as it looks at the width it was laid out for.
#[derive(Clone, Debug)]
pub struct VisualRow {
    /// The line the row belongs to.
    pub seq: u64,
    /// Which row of that line this is, counted from 0 at this width.
    pub sub_wrap: u32,
    /// The line goes on in the next row.
    pub wrapped_next: bool,
    /// The row's cells: a wide character is its cell and a spacer after it. A row that ends its line stops at its
    /// last written cell, so an empty line has none.
    pub cells: Vec<Cell>,
}

/// Lay out stored lines at a width.
///
/// * `lines` - the lines, in the order they should appear.
/// * `cols` - the width in columns (at least 1).
///
/// Returns the rows of all the lines, in order: a line with no text is one empty row.
// TEST: history/reflow/tests.rs[at_one_column_every_character_has_a_row_of_its_own]
pub fn reflow(lines: &[Stored], cols: u16) -> Vec<VisualRow> {
    if lines.is_empty() {
        return Vec::new();
    }
    // A one-column terminal cannot hold a wide character (it paints a space for it) and cuts a joined one apart, so at
    // 1 the lines are laid out at 2, where each character is one cell, and every row is then cut into one row per
    // character (see `one_column`).
    let mut screen = Terminal::new(cols.max(2), 24, SCRATCH_BYTES);
    let mut bytes = Vec::new();
    // The scratch terminal clusters graphemes (mode 2027 on). A line read from a screen that did not has its cells
    // split differently, and its width bitmap and `stored_height` follow them, so the mode is switched to match the
    // line before it is painted.
    let mut clustering = true;
    for l in lines {
        let wants = l.flags & flags::NO_CLUSTER == 0;
        if wants != clustering {
            bytes.extend_from_slice(if wants { b"\x1b[?2027h" } else { b"\x1b[?2027l" });
            clustering = wants;
        }
        paint(&mut bytes, l);
        // A line ends with a hard newline, so the next one starts a row of its own (a line that fills the last
        // column wraps only when more text follows it).
        bytes.extend_from_slice(b"\r\n");
    }
    screen.write(&bytes);
    let mut out = Vec::new();
    let mut y = 0;
    // The line ends at the first row that does not wrap into the next one.
    for l in lines {
        let mut sub_wrap = 0;
        loop {
            let Some(row) = screen.read_row(y) else { return out };
            y += 1;
            let more = row.wrap;
            let pieces = if cols == 1 { one_column(row.cells, more) } else { vec![(more, row.cells)] };
            for (wraps, cells) in pieces {
                out.push(VisualRow { seq: l.seq, sub_wrap, wrapped_next: wraps, cells });
                sub_wrap += 1;
            }
            if !more {
                break;
            }
        }
    }
    out
}

/// A row laid out at 2 columns, cut into the rows of a one-column terminal: one per character, a wide one with its
/// spacer (it is wider than the row, which is all a one-column terminal could do with it).
///
/// * `cells` - the row's cells.
/// * `wraps` - the row's line goes on in the next row.
///
/// Returns the pieces in order, each with whether its line goes on in the next row. An empty row is one empty piece.
// TEST: history/reflow/tests.rs[at_one_column_every_character_has_a_row_of_its_own]
fn one_column(cells: Vec<Cell>, wraps: bool) -> Vec<(bool, Vec<Cell>)> {
    let mut pieces: Vec<Vec<Cell>> = Vec::new();
    for cell in cells {
        match (cell.wide, pieces.last_mut()) {
            // The filler a wide character that did not fit left behind: it holds no text.
            (Wide::SpacerHead, _) => {}
            (Wide::SpacerTail, Some(piece)) => piece.push(cell),
            _ => pieces.push(vec![cell]),
        }
    }
    if pieces.is_empty() {
        pieces.push(Vec::new());
    }
    let last = pieces.len() - 1;
    pieces.into_iter().enumerate().map(|(n, piece)| (n < last || wraps, piece)).collect()
}

/// The row of a line that a byte of its text lands in, at a width.
///
/// The rows come from [`reflow`], and the text is walked along with their cells: a cell holds one character or a
/// joined group of them, a wide character's spacer holds none, and a control character was painted as one space, so
/// the characters of the cells are those of the text one for one.
///
/// * `line` - the line.
/// * `cols` - the width in columns (at least 1).
/// * `byte` - a byte of `line.text`, at the start of a character.
///
/// Returns the row, counted from 0 as `VisualRow::sub_wrap` is, or `None` when the byte is past the text or the cells
/// do not hold exactly the text's characters (a character the terminal did not put in a cell): then the row cannot
/// be told, and saying nothing is better than a wrong row.
// TEST: history/reflow/tests.rs[a_byte_is_in_the_row_that_holds_its_character]
pub fn sub_wrap_of(line: &Stored, cols: u16, byte: usize) -> Option<u32> {
    let (mut at, mut seen, mut found) = (0, 0, None);
    for row in reflow(std::slice::from_ref(line), cols) {
        for cell in &row.cells {
            let n = cell.text.chars().count();
            // The bytes these characters take in the text, which may differ from the cell's own text.
            let len: usize = line.text[at..].chars().take(n).map(char::len_utf8).sum();
            if found.is_none() && byte < at + len {
                found = Some(row.sub_wrap);
            }
            (at, seen) = (at + len, seen + n);
        }
    }
    (seen == line.text.chars().count()).then_some(found).flatten()
}

/// Write the escape sequences that paint one stored line, without its newline.
///
/// * `out` - where they go.
/// * `line` - the line; one whose style blob cannot be read is painted as plain text.
fn paint(out: &mut Vec<u8>, line: &Stored) {
    let decoded = line::decode(&line.style, &line.text, line.flags & flags::HAS_WIDE != 0);
    let (start, mut at, mut styled) = (out.len(), 0, decoded.is_some());
    for run in decoded.iter().flat_map(|d| &d.runs) {
        // Cut where the run says; a run that does not land on a character is a corrupt blob: start over as plain.
        let Some(text) = line.text.get(at..at + run.bytes) else {
            out.truncate(start);
            styled = false;
            break;
        };
        at += run.bytes;
        sgr(out, &run.style);
        if let Some(uri) = &run.link {
            out.extend_from_slice(b"\x1b]8;;");
            out.extend(uri.bytes().filter(|b| *b >= 0x20 && *b != 0x7f));
            out.push(0x07);
        }
        text_of(out, text);
        if run.link.is_some() {
            out.extend_from_slice(b"\x1b]8;;\x07");
        }
    }
    if !styled {
        text_of(out, &line.text);
    }
    out.extend_from_slice(b"\x1b[0m");
}

/// Text as the terminal should get it: a control character, which a cell never holds, becomes a space.
fn text_of(out: &mut Vec<u8>, text: &str) {
    for c in text.chars() {
        let mut buf = [0u8; 4];
        out.extend_from_slice(if c.is_control() { " " } else { c.encode_utf8(&mut buf) }.as_bytes());
    }
}

/// Write the SGR sequence that makes `style` the current one, whatever was current before.
fn sgr(out: &mut Vec<u8>, style: &Style) {
    out.extend_from_slice(b"\x1b[0");
    let bits = [
        (STYLE_BOLD, "1"),
        (STYLE_FAINT, "2"),
        (STYLE_ITALIC, "3"),
        (STYLE_BLINK, "5"),
        (STYLE_INVERSE, "7"),
        (STYLE_INVISIBLE, "8"),
        (STYLE_STRIKETHROUGH, "9"),
        (STYLE_OVERLINE, "53"),
    ];
    for (bit, code) in bits {
        if style.flags & bit != 0 {
            out.extend_from_slice(format!(";{code}").as_bytes());
        }
    }
    // Underline kinds are numbered as in `4:n`: 1 single, 2 double, 3 curly, 4 dotted, 5 dashed.
    let underline = (style.flags & STYLE_UNDERLINE_MASK) >> 8;
    if underline != 0 {
        out.extend_from_slice(format!(";4:{underline}").as_bytes());
    }
    for (lead, color) in [(38, style.fg), (48, style.bg), (58, style.underline_color)] {
        match color {
            Color::None => {}
            Color::Palette(i) => out.extend_from_slice(format!(";{lead};5;{i}").as_bytes()),
            Color::Rgb(r, g, b) => out.extend_from_slice(format!(";{lead};2;{r};{g};{b}").as_bytes()),
        }
    }
    out.push(b'm');
}

#[cfg(test)]
mod tests;
