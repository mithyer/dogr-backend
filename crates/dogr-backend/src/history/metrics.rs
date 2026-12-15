//! How many rows stored lines take at a width, counted without laying them out.
//!
//! `reflow.rs` gives the rows themselves, and it paints every line into a scratch terminal, which is too slow to run
//! over a whole history just to learn how long the scrollbar is. This counts them from what the index already has: a
//! line's width in columns, and for a line with wide characters its width bitmap. The rule is the one `reflow.rs`
//! gets from libghostty, and `metrics/tests.rs` checks the two against each other. The design is in
//! `docs/dogr-backend/api.md` 4.3.

/// Rows one stored line takes at a width.
///
/// * `display_cols` - the columns the line takes (`Stored::display_cols`).
/// * `wide` - the line's width bitmap as `line::wide_entries` returns it: the number of cell entries and one bit per
///   entry, `1` for a 2-column one. `None` for a line without wide cells.
/// * `cols` - the width in columns (at least 1).
///
/// Returns the number of rows, at least 1: a line with no text is one empty row.
// TEST: history/metrics/tests.rs
pub fn height(display_cols: u32, wide: Option<(usize, &[u8])>, cols: u16) -> u32 {
    let cols = u32::from(cols.max(1));
    if display_cols <= cols {
        return 1;
    }
    let Some((entries, bits)) = wide else { return display_cols.div_ceil(cols) };
    // Cells are put in a row one entry at a time. An entry that does not fit in what is left of the row starts the
    // next one, and a 2-column entry is the only kind that can be left over, so its row ends a column short.
    let (mut rows, mut at) = (1, 0);
    for i in 0..entries {
        let w = 1 + u32::from(bits.get(i / 8).is_some_and(|b| b >> (i % 8) & 1 == 1));
        if at > 0 && at + w > cols {
            rows += 1;
            at = 0;
        }
        at += w;
    }
    rows
}

#[cfg(test)]
mod tests;
