//! A logical line as stored: the text of its cells, and a `.style` blob that says how that text looked.
//!
//! The blob is a small binary format (all numbers are LEB128 varints unless noted):
//!
//! * styles: count, then per style `flags: u16 LE` and three colors (`fg`, `bg`, underline color), each one kind byte
//!   (`0` default, `1` palette, `2` rgb) followed by 0, 1 or 3 bytes;
//! * links: count, then per link the byte length and the OSC 8 URI;
//! * runs: count, then per run its text byte length, style number and link number (`0` none, else 1-based);
//! * for a line with wide cells: the number of cell entries, then one bit per entry (LSB first), `1` for a 2-column one.
//!
//! A line that is one default-style run without links or wide cells has an empty blob, which is most lines.

use super::{Line, flags};
use ghostty_vt::{Color, Row, Style, Wide};

/// Consecutive cells that share a style and a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// Bytes of the line's text this run covers.
    pub bytes: usize,
    pub style: Style,
    /// The OSC 8 URI of the run, if it is a link.
    pub link: Option<String>,
}

/// What a `.style` blob says about a line.
#[derive(Debug, PartialEq, Eq)]
pub struct Decoded {
    pub runs: Vec<Run>,
    /// Per cell entry of the text: whether it takes two columns. Empty unless the line has wide cells.
    pub wide: Vec<bool>,
}

/// One non-spacer cell of the line.
struct Entry<'a> {
    text: &'a str,
    wide: bool,
    style: Style,
    link: Option<&'a str>,
}

impl Entry<'_> {
    /// A cell that shows nothing: no text (or a space) in the default style, not part of a link.
    fn blank(&self) -> bool {
        (self.text.is_empty() || self.text == " ") && self.style == Style::default() && self.link.is_none()
    }
}

/// Encode the rows of one logical line (a chain of soft-wrapped rows) into its stored form. Trailing blanks in the
/// default style are cut; blanks that carry a color stay as styled spaces.
///
/// * `rows` - the rows in order; all but the last wrap into the next.
///
/// Returns the encoded line, with no seq flags set besides `HAS_WIDE` / `EMPTY`.
// TEST: history/line/tests.rs[a_plain_line_trims_trailing_blanks_and_has_no_style_blob, colors_links_and_wide_cells_round_trip_through_the_style_blob, blanks_that_carry_a_background_stay_as_styled_spaces]
pub fn encode(rows: &[Row]) -> Line {
    // A wide cell is one entry (its spacer cell is skipped), and the blank filler at a wrapped row's end is not text.
    // Sized up front: a filtered iterator has no size hint, so collecting it would grow the vector again and again.
    let mut entries: Vec<Entry> = Vec::with_capacity(rows.iter().map(|r| r.cells.len()).sum());
    entries.extend(
        rows.iter()
            .flat_map(|r| &r.cells)
            .filter(|c| !matches!(c.wide, Wide::SpacerTail | Wide::SpacerHead))
            .map(|c| Entry { text: &c.text, wide: c.wide == Wide::Wide, style: c.style, link: c.link.as_deref() }),
    );
    while entries.last().is_some_and(Entry::blank) {
        entries.pop();
    }
    let mut text = Vec::with_capacity(entries.len());
    let mut display_cols = 0;
    let mut styles: Vec<Style> = Vec::new();
    let mut links: Vec<&str> = Vec::new();
    // (text bytes, style number, link number) per run.
    let mut runs: Vec<(usize, usize, usize)> = Vec::new();
    for e in &entries {
        let before = text.len();
        match e.text {
            "" => text.push(b' '),
            t if t.bytes().any(|b| b < 0x20 || b == 0x7f) => {
                // Cells never hold control characters; never let one split a stored line.
                text.extend(t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().bytes());
            }
            t => text.extend_from_slice(t.as_bytes()),
        }
        display_cols += if e.wide { 2 } else { 1 };
        let style = styles.iter().position(|s| *s == e.style).unwrap_or_else(|| {
            styles.push(e.style);
            styles.len() - 1
        });
        let link = e.link.map_or(0, |l| {
            1 + links.iter().position(|x| *x == l).unwrap_or_else(|| {
                links.push(l);
                links.len() - 1
            })
        });
        match runs.last_mut() {
            Some((bytes, s, l)) if (*s, *l) == (style, link) => *bytes += text.len() - before,
            _ => runs.push((text.len() - before, style, link)),
        }
    }
    let has_wide = entries.iter().any(|e| e.wide);
    let mut line_flags = if has_wide { flags::HAS_WIDE } else { 0 };
    if entries.is_empty() {
        line_flags |= flags::EMPTY;
    }
    let plain = !has_wide && links.is_empty() && styles.iter().all(|s| *s == Style::default());
    let mut style = Vec::new();
    if !plain {
        put(&mut style, styles.len());
        for s in &styles {
            style.extend_from_slice(&s.flags.to_le_bytes());
            for c in [s.fg, s.bg, s.underline_color] {
                match c {
                    Color::None => style.push(0),
                    Color::Palette(i) => style.extend_from_slice(&[1, i]),
                    Color::Rgb(r, g, b) => style.extend_from_slice(&[2, r, g, b]),
                }
            }
        }
        put(&mut style, links.len());
        for l in &links {
            put(&mut style, l.len());
            style.extend_from_slice(l.as_bytes());
        }
        put(&mut style, runs.len());
        for (bytes, s, l) in &runs {
            put(&mut style, *bytes);
            put(&mut style, *s);
            put(&mut style, *l);
        }
        if has_wide {
            put(&mut style, entries.len());
            let mut bits = vec![0u8; entries.len().div_ceil(8)];
            for (i, _) in entries.iter().enumerate().filter(|(_, e)| e.wide) {
                bits[i / 8] |= 1 << (i % 8);
            }
            style.extend_from_slice(&bits);
        }
    }
    Line { text, style, display_cols, flags: line_flags }
}

/// Read a `.style` blob back.
///
/// * `style` - the blob of a stored line.
/// * `text` - the line's text, which the empty blob stands for.
/// * `has_wide` - whether the line's flags say `HAS_WIDE`.
///
/// Returns `None` when the blob is malformed.
// TEST: history/line/tests.rs[a_malformed_style_blob_is_refused]
pub fn decode(style: &[u8], text: &str, has_wide: bool) -> Option<Decoded> {
    if style.is_empty() {
        let runs =
            if text.is_empty() { vec![] } else { vec![Run { bytes: text.len(), style: Style::default(), link: None }] };
        return Some(Decoded { runs, wide: vec![] });
    }
    let mut at = Reader(style);
    let styles = (0..at.varint()?)
        .map(|_| {
            let flags = u16::from_le_bytes([at.byte()?, at.byte()?]);
            let mut color = || match at.byte()? {
                0 => Some(Color::None),
                1 => Some(Color::Palette(at.byte()?)),
                2 => Some(Color::Rgb(at.byte()?, at.byte()?, at.byte()?)),
                _ => None,
            };
            Some(Style { fg: color()?, bg: color()?, underline_color: color()?, flags })
        })
        .collect::<Option<Vec<_>>>()?;
    let links = (0..at.varint()?)
        .map(|_| {
            let len = at.varint()?;
            String::from_utf8(at.take(len)?.to_vec()).ok()
        })
        .collect::<Option<Vec<_>>>()?;
    let runs = (0..at.varint()?)
        .map(|_| {
            let (bytes, s, l) = (at.varint()?, at.varint()?, at.varint()?);
            let link = if l == 0 { None } else { Some(links.get(l - 1)?.clone()) };
            Some(Run { bytes, style: *styles.get(s)?, link })
        })
        .collect::<Option<Vec<_>>>()?;
    if runs.iter().map(|r| r.bytes).sum::<usize>() != text.len() {
        return None;
    }
    let mut wide = Vec::new();
    if has_wide {
        let entries = at.varint()?;
        let bits = at.take(entries.div_ceil(8))?;
        wide = (0..entries).map(|i| bits[i / 8] >> (i % 8) & 1 == 1).collect();
    }
    at.0.is_empty().then_some(Decoded { runs, wide })
}

/// Find the width bitmap of a line with wide cells, without decoding its styles and runs.
///
/// * `style` - the blob of a line whose flags say `HAS_WIDE`.
///
/// Returns the number of cell entries and the bitmap (one bit per entry, LSB first, `1` for a 2-column one), or `None`
/// when the blob is malformed (or has no bitmap).
// TEST: history/line/tests.rs[the_width_bitmap_is_found_without_decoding_the_blob]
pub fn wide_entries(style: &[u8]) -> Option<(usize, &[u8])> {
    let mut at = Reader(style);
    // Each section is skipped by its own layout (see the module doc); a count never allocates, only reads.
    for _ in 0..at.varint()? {
        at.take(2)?;
        for _ in 0..3 {
            let color_bytes = match at.byte()? {
                0 => 0,
                1 => 1,
                2 => 3,
                _ => return None,
            };
            at.take(color_bytes)?;
        }
    }
    for _ in 0..at.varint()? {
        let len = at.varint()?;
        at.take(len)?;
    }
    for _ in 0..at.varint()? {
        at.varint()?;
        at.varint()?;
        at.varint()?;
    }
    let entries = at.varint()?;
    let bits = at.take(entries.div_ceil(8))?;
    at.0.is_empty().then_some((entries, bits))
}

fn put(out: &mut Vec<u8>, mut n: usize) {
    while n >= 0x80 {
        out.push(n as u8 & 0x7f | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// A cursor over a blob; every read is `None` past the end.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Option<u8> {
        let (&b, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(b)
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn varint(&mut self) -> Option<usize> {
        let (mut n, mut shift) = (0usize, 0);
        loop {
            let b = self.byte()?;
            n |= usize::from(b & 0x7f).checked_shl(shift)?;
            if b & 0x80 == 0 {
                return Some(n);
            }
            shift += 7;
            if shift > 28 {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests;
