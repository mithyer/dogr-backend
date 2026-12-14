//! Reading rows back out of a terminal, and keeping a place in them.
//!
//! A [`TrackedRef`] marks one row of the primary screen and follows it as the terminal scrolls, prunes and reflows.
//! [`Terminal::read_row`] reads the cells of a row once: text, width, style and hyperlink.
//! Rows are counted in screen coordinates: row 0 is the oldest row still held, and the active screen starts at
//! [`Terminal::scrollback_rows`].

use std::ffi::c_void;
use std::ptr;

use crate::{Terminal, ffi};

/// GhosttyStyleFlags bits (`style.h`), as stored in [`Style::flags`].
pub const STYLE_BOLD: u16 = 1 << 0;
pub const STYLE_ITALIC: u16 = 1 << 1;
pub const STYLE_FAINT: u16 = 1 << 2;
pub const STYLE_BLINK: u16 = 1 << 3;
pub const STYLE_INVERSE: u16 = 1 << 4;
pub const STYLE_INVISIBLE: u16 = 1 << 5;
pub const STYLE_STRIKETHROUGH: u16 = 1 << 6;
pub const STYLE_OVERLINE: u16 = 1 << 7;
/// The underline kind lives in these three bits (`0` none, `1` single, `2` double, `3` curly, `4` dotted, `5` dashed).
pub const STYLE_UNDERLINE_MASK: u16 = 0x7 << 8;

/// A color as the program set it: nothing, a palette entry, or true color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Color {
    #[default]
    None,
    Palette(u8),
    Rgb(u8, u8, u8),
}

/// What a cell looks like. `Style::default()` is the terminal's default style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub underline_color: Color,
    /// `STYLE_*` bits.
    pub flags: u16,
}

/// How many columns a cell takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wide {
    Narrow,
    /// The first of two columns.
    Wide,
    /// The second column of a wide cell; holds no text.
    SpacerTail,
    /// Blank filler at the end of a wrapped row when a wide cell did not fit; holds no text.
    SpacerHead,
}

#[derive(Clone, Debug)]
pub struct Cell {
    /// The grapheme cluster, empty for a cell that was never written.
    pub text: String,
    pub wide: Wide,
    /// Includes the color of a blank cell that only has a background.
    pub style: Style,
    /// The OSC 8 link this cell belongs to.
    pub link: Option<String>,
}

/// One row, `cols` cells wide.
#[derive(Clone, Debug)]
pub struct Row {
    /// The line continues in the next row (soft wrap).
    pub wrap: bool,
    /// The line continues from the row above.
    pub wrap_continuation: bool,
    pub cells: Vec<Cell>,
}

/// A row of the primary screen that moves with its content. Freed on drop.
pub struct TrackedRef {
    raw: *mut c_void,
}

// The handle is only touched through the owning `Terminal`'s `&self` / `&mut self`.
unsafe impl Send for TrackedRef {}

impl Drop for TrackedRef {
    fn drop(&mut self) {
        // Safe after the terminal is freed too: the handle then just reports no value.
        unsafe { ghostty_tracked_grid_ref_free(self.raw) }
    }
}

/// `GhosttyStyleColor`: a tag (`0` none, `1` palette, `2` rgb) and a three byte value.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawColor {
    tag: u8,
    value: [u8; 3],
}

/// `GhosttyStyle`.
#[repr(C)]
#[derive(Default)]
struct RawStyle {
    fg: RawColor,
    bg: RawColor,
    underline: RawColor,
    flags: u16,
    reserved: u16,
}

impl RawColor {
    fn color(self) -> Color {
        match self.tag {
            1 => Color::Palette(self.value[0]),
            2 => Color::Rgb(self.value[0], self.value[1], self.value[2]),
            _ => Color::None,
        }
    }
}

unsafe extern "C" {
    fn ghostty_terminal_grid_ref_track(t: ffi::Terminal, point: ffi::Point, out: *mut *mut c_void) -> i32;
    fn ghostty_tracked_grid_ref_free(r: *mut c_void);
    fn ghostty_tracked_grid_ref_has_value(r: *mut c_void) -> bool;
    fn ghostty_tracked_grid_ref_point(r: *mut c_void, tag: i32, out: *mut ffi::Coord) -> i32;
    fn ghostty_tracked_grid_ref_set(r: *mut c_void, t: ffi::Terminal, point: ffi::Point) -> i32;
    fn ghostty_grid_ref_cell(grid: *const ffi::GridRef, out: *mut u64) -> i32;
    fn ghostty_cell_get(cell: u64, data: i32, out: *mut c_void) -> i32;
    fn ghostty_grid_ref_graphemes(grid: *const ffi::GridRef, buf: *mut u32, len: usize, written: *mut usize) -> i32;
    fn ghostty_grid_ref_hyperlink_uri(grid: *const ffi::GridRef, buf: *mut u8, len: usize, written: *mut usize) -> i32;
    fn ghostty_grid_ref_style(grid: *const ffi::GridRef, out: *mut RawStyle) -> i32;
}

const OPT_RESIZE_PULL_SCROLLBACK: i32 = 41;
const DATA_SCROLLBACK_ROWS: i32 = 15;
const DATA_CURSOR_Y: i32 = 4;
const POINT_SCREEN: i32 = 2;
const CELL_CONTENT_TAG: i32 = 2;
const CELL_WIDE: i32 = 3;
const CELL_HAS_HYPERLINK: i32 = 7;
const CELL_COLOR_PALETTE: i32 = 10;
const CELL_COLOR_RGB: i32 = 11;
const CONTENT_BG_PALETTE: i32 = 2;
const CONTENT_BG_RGB: i32 = 3;
const ROW_WRAP: i32 = 1;
const ROW_WRAP_CONTINUATION: i32 = 2;
/// `GHOSTTY_OUT_OF_SPACE`: the buffer was too small and the needed size was written back.
const OUT_OF_SPACE: i32 = -3;

fn point(y: u32) -> ffi::Point {
    ffi::Point { tag: POINT_SCREEN, value: ffi::PointValue { coord: ffi::Coord { x: 0, y } } }
}

impl Terminal {
    /// Rows above the active screen. The active screen's first row is this row.
    pub fn scrollback_rows(&self) -> u32 {
        let mut rows: usize = 0;
        unsafe { ffi::ghostty_terminal_get(self.raw, DATA_SCROLLBACK_ROWS, (&raw mut rows).cast()) };
        rows as u32
    }

    /// The row the cursor is on, counted in screen rows (so scrollback rows are included).
    pub fn cursor_screen_row(&self) -> u32 {
        let mut y: u16 = 0;
        unsafe { ffi::ghostty_terminal_get(self.raw, DATA_CURSOR_Y, (&raw mut y).cast()) };
        self.scrollback_rows() + u32::from(y)
    }

    /// When false, growing the screen never pulls rows back out of scrollback (default true). A soft-wrapped line
    /// with a row still on the active screen may still unwrap into view.
    pub fn set_resize_pull_scrollback(&mut self, on: bool) {
        unsafe { ffi::ghostty_terminal_set(self.raw, OPT_RESIZE_PULL_SCROLLBACK, (&raw const on).cast()) };
    }

    /// Track the row at `screen_row` of the active screen. `None` when there is no such row.
    pub fn track_row(&mut self, screen_row: u32) -> Option<TrackedRef> {
        let mut raw = ptr::null_mut();
        let rc = unsafe { ghostty_terminal_grid_ref_track(self.raw, point(screen_row), &mut raw) };
        (rc == ffi::SUCCESS && !raw.is_null()).then_some(TrackedRef { raw })
    }

    /// The screen row the tracked row is at now, or `None` when its content is gone (pruned, erased or reset).
    ///
    /// Counted on the screen the reference was made on, so call it while that screen is the active one.
    pub fn tracked_row(&self, tracked: &TrackedRef) -> Option<u32> {
        if !unsafe { ghostty_tracked_grid_ref_has_value(tracked.raw) } {
            return None;
        }
        let mut at = ffi::Coord { x: 0, y: 0 };
        let rc = unsafe { ghostty_tracked_grid_ref_point(tracked.raw, POINT_SCREEN, &mut at) };
        (rc == ffi::SUCCESS).then_some(at.y)
    }

    /// Track `screen_row` instead. Returns false (and keeps the old row) when it does not exist.
    pub fn move_tracked(&mut self, tracked: &TrackedRef, screen_row: u32) -> bool {
        unsafe { ghostty_tracked_grid_ref_set(tracked.raw, self.raw, point(screen_row)) == ffi::SUCCESS }
    }

    /// Whether the row at `screen_row` soft-wraps into the next one, read without touching its cells (a cheap way
    /// to find where logical lines end). `None` past the last row.
    pub fn row_wraps(&self, screen_row: u32) -> Option<bool> {
        let base = self.grid_ref(POINT_SCREEN, 0, screen_row)?;
        let mut bits = 0u64;
        let mut on = false;
        let have_row = unsafe { ffi::ghostty_grid_ref_row(&base, &mut bits) } == ffi::SUCCESS;
        Some(have_row && unsafe { ffi::ghostty_row_get(bits, ROW_WRAP, (&raw mut on).cast()) } == ffi::SUCCESS && on)
    }

    /// The text from `screen_row` down to the bottom of the screen, like [`Terminal::plain_text`] for part of it:
    /// soft wraps joined, trailing blanks trimmed. A row that continues a wrapped line brings the whole line only
    /// from that row on. Empty when there is no such row.
    pub fn plain_text_from(&self, screen_row: u32) -> String {
        let (cols, rows) = self.size();
        let last = self.scrollback_rows() + u32::from(rows).saturating_sub(1);
        if screen_row > last || cols == 0 {
            return String::new();
        }
        let Some(selection) = self.select(POINT_SCREEN, (0, screen_row), (cols - 1, last)) else {
            return String::new();
        };
        String::from_utf8_lossy(&self.format(ffi::FORMAT_PLAIN, Some(&selection), false)).into_owned()
    }

    /// The cells of the row at `screen_row` of the active screen, or `None` past the last row.
    ///
    /// A row that ends its line (no soft wrap) stops at its last cell that was ever written: the blank rest is what
    /// a short line leaves behind, and reading it is most of the cost of reading a row. A row that wraps keeps all
    /// its cells, because the line goes on in the next row and a never-written cell in between is still a column.
    // TEST: rows/tests.rs[a_row_ends_at_its_last_written_cell_unless_the_line_goes_on]
    pub fn read_row(&self, screen_row: u32) -> Option<Row> {
        let base = self.grid_ref(POINT_SCREEN, 0, screen_row)?;
        let mut bits = 0u64;
        let have_row = unsafe { ffi::ghostty_grid_ref_row(&base, &mut bits) } == ffi::SUCCESS;
        let flag = |data: i32| {
            let mut on = false;
            have_row && unsafe { ffi::ghostty_row_get(bits, data, (&raw mut on).cast()) } == ffi::SUCCESS && on
        };
        let (wrap, wrap_continuation) = (flag(ROW_WRAP), flag(ROW_WRAP_CONTINUATION));
        let cols = self.size().0;
        // A page is as wide as the terminal, so a cell of this row is the same reference with another `x`.
        let at = |x| ffi::GridRef { x, ..base };
        // Looked for from the right: a short line finds its end after the blank rest, a full one at once.
        let end = if wrap { cols } else { (0..cols).rev().find(|&x| raw_cell(&at(x)) != 0).map_or(0, |x| x + 1) };
        let cells = (0..end).map(|x| read_cell(at(x))).collect();
        Some(Row { wrap, wrap_continuation, cells })
    }
}

/// The cell's own 64 bits: text kind, character, style number, width and flags. 0 for a cell that was never written
/// (Ghostty's `Cell` is all zero by default) and for one that cannot be read.
fn raw_cell(grid: &ffi::GridRef) -> u64 {
    let mut cell = 0u64;
    if unsafe { ghostty_grid_ref_cell(grid, &mut cell) } != ffi::SUCCESS {
        return 0;
    }
    cell
}

fn read_cell(grid: ffi::GridRef) -> Cell {
    let cell = raw_cell(&grid);
    // Never written: no text, narrow, default style, no link. Saves the six calls below for most cells of a row.
    if cell == 0 {
        return Cell { text: String::new(), wide: Wide::Narrow, style: Style::default(), link: None };
    }
    let get = |data: i32, out: *mut c_void| unsafe { ghostty_cell_get(cell, data, out) } == ffi::SUCCESS;
    let mut wide = 0i32;
    get(CELL_WIDE, (&raw mut wide).cast());
    let wide = [Wide::Narrow, Wide::Wide, Wide::SpacerTail, Wide::SpacerHead].get(wide as usize).copied();
    let mut raw = RawStyle::default();
    unsafe { ghostty_grid_ref_style(&grid, &mut raw) };
    let mut style =
        Style { fg: raw.fg.color(), bg: raw.bg.color(), underline_color: raw.underline.color(), flags: raw.flags };
    // A blank cell painted with a background has no style of its own: the color is the cell's content.
    let mut content = 0i32;
    get(CELL_CONTENT_TAG, (&raw mut content).cast());
    match content {
        CONTENT_BG_PALETTE => {
            let mut index = 0u8;
            get(CELL_COLOR_PALETTE, (&raw mut index).cast());
            style.bg = Color::Palette(index);
        }
        CONTENT_BG_RGB => {
            let mut rgb = [0u8; 3];
            get(CELL_COLOR_RGB, rgb.as_mut_ptr().cast());
            style.bg = Color::Rgb(rgb[0], rgb[1], rgb[2]);
        }
        _ => {}
    }
    let mut linked = false;
    get(CELL_HAS_HYPERLINK, (&raw mut linked).cast());
    Cell {
        text: graphemes(&grid),
        wide: wide.unwrap_or(Wide::Narrow),
        style,
        link: linked.then(|| hyperlink(&grid)).flatten(),
    }
}

fn graphemes(grid: &ffi::GridRef) -> String {
    let mut stack = [0u32; 8];
    let mut count = 0usize;
    let rc = unsafe { ghostty_grid_ref_graphemes(grid, stack.as_mut_ptr(), stack.len(), &mut count) };
    let mut heap;
    let codepoints = if rc == OUT_OF_SPACE {
        heap = vec![0u32; count];
        let rc = unsafe { ghostty_grid_ref_graphemes(grid, heap.as_mut_ptr(), heap.len(), &mut count) };
        if rc != ffi::SUCCESS {
            return String::new();
        }
        &heap[..count.min(heap.len())]
    } else if rc == ffi::SUCCESS {
        &stack[..count]
    } else {
        return String::new();
    };
    codepoints.iter().filter_map(|&cp| char::from_u32(cp)).collect()
}

fn hyperlink(grid: &ffi::GridRef) -> Option<String> {
    let mut needed = 0usize;
    if unsafe { ghostty_grid_ref_hyperlink_uri(grid, ptr::null_mut(), 0, &mut needed) } != OUT_OF_SPACE {
        return None;
    }
    let mut buf = vec![0u8; needed];
    let rc = unsafe { ghostty_grid_ref_hyperlink_uri(grid, buf.as_mut_ptr(), buf.len(), &mut needed) };
    (rc == ffi::SUCCESS).then(|| String::from_utf8_lossy(&buf[..needed.min(buf.len())]).into_owned())
}

#[cfg(test)]
mod tests;
