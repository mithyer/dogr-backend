//! The files of one terminal's history: rotating `seg_<start_seq>.{idx,text,style}` segments in one folder.
//!
//! `.text` and `.style` are appended first and `.idx` last, so a line exists only once its index record does and a
//! crash can only leave unreferenced bytes behind the last record. This module does the disk work for one writer;
//! the in-memory side lives in `buffer.rs`.

use super::{Line, Options, Stored, flags};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Bytes of the header every file starts with.
pub const HEADER_LEN: u64 = 16;
/// Bytes of one `.idx` record.
pub const RECORD_LEN: u64 = 24;
/// `RECORD_LEN` as a `usize`, the const-generic chunk size of `slice::as_chunks` when records are decoded.
const RECORD_SIZE: usize = RECORD_LEN as usize;

const MAGIC: [u8; 4] = *b"DGRH";
const VERSION: u16 = 1;
const KIND_IDX: u8 = 1;
const KIND_TEXT: u8 = 2;
const KIND_STYLE: u8 = 3;
/// The `ckpt` file of a folder (`ckpt.rs`) carries the same header.
pub(super) const KIND_CKPT: u8 = 4;

/// `magic`, `kind`, a reserved byte, `version: u16`, `start_seq: u64`.
pub(super) fn header(kind: u8, start_seq: u64) -> [u8; HEADER_LEN as usize] {
    let mut h = [0u8; HEADER_LEN as usize];
    h[..4].copy_from_slice(&MAGIC);
    h[4] = kind;
    h[6..8].copy_from_slice(&VERSION.to_le_bytes());
    h[8..].copy_from_slice(&start_seq.to_le_bytes());
    h
}

/// The path of one file of the segment that starts at `start`.
fn path(dir: &Path, start: u64, ext: &str) -> PathBuf {
    dir.join(format!("seg_{start}.{ext}"))
}

/// One index record: where a line sits in `.text` and `.style`, and what it is.
struct Record {
    text_off: u32,
    text_len: u32,
    style_off: u32,
    style_len: u32,
    display_cols: u32,
    flags: u16,
}

impl Record {
    fn encode(&self, out: &mut Vec<u8>) {
        for v in [self.text_off, self.text_len, self.style_off, self.style_len, self.display_cols] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
    }

    fn decode(b: &[u8]) -> Record {
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes"));
        Record {
            text_off: u32_at(0),
            text_len: u32_at(4),
            style_off: u32_at(8),
            style_len: u32_at(12),
            display_cols: u32_at(16),
            flags: u16::from_le_bytes([b[20], b[21]]),
        }
    }

    /// Where the line's bytes end in `.text` and `.style`.
    fn ends(&self) -> (u64, u64) {
        (u64::from(self.text_off) + u64::from(self.text_len), u64::from(self.style_off) + u64::from(self.style_len))
    }
}

/// The segment lines are appended to.
struct Active {
    idx: File,
    text: File,
    style: File,
    /// Where the next line goes in `.text` and `.style`; `records` is the number of complete lines.
    text_end: u64,
    style_end: u64,
    records: u64,
    /// A write failed part-way: the files may hold bytes past the ends above and must be cut back first.
    dirty: bool,
}

impl Active {
    /// Bytes the three files hold (the `.idx` has a record per line).
    fn bytes(&self) -> u64 {
        self.text_end + self.style_end + HEADER_LEN + self.records * RECORD_LEN
    }
}

pub struct Store {
    dir: PathBuf,
    segment_bytes: u64,
    /// `start_seq` of every segment, oldest first.
    starts: Vec<u64>,
    /// Bytes each segment holds on disk (its three files), parallel to `starts`.
    sizes: Vec<u64>,
    next_seq: u64,
    active: Option<Active>,
    /// `write_all` calls made so far (tests check a burst costs a few).
    pub writes: u64,
}

impl Store {
    /// Open the history folder (creating it, private to the user), cut a torn tail off the newest segment and drop
    /// segments that hold no complete line (the last one left is kept: it remembers the count). No file is created
    /// until the first line is appended.
    ///
    /// * `dir` - the terminal's history folder.
    /// * `opts` - segment size.
    ///
    /// Returns the store, whose `next_seq` is the seq after the last complete line on disk.
    // TEST: history/tests.rs[a_torn_tail_is_cut_back_to_the_last_complete_line, a_segment_without_lines_is_dropped_when_reopened, a_segment_half_deleted_by_a_crash_is_finished_on_reopen]
    pub fn open(dir: &Path, opts: &Options) -> io::Result<Store> {
        crate::platform::private_dir(dir)?;
        let mut starts = scan(dir)?;
        // Eviction deletes `.idx` first. A crash in between leaves the oldest segment without it: finish the job.
        while starts.len() > 1 && !path(dir, starts[0], "idx").exists() {
            for ext in ["text", "style"] {
                remove_if_there(&path(dir, starts[0], ext))?;
            }
            starts.remove(0);
        }
        let mut next_seq = 0;
        while let Some(&last) = starts.last() {
            let records = cut_back(dir, last)?;
            if records == 0 {
                // The only segment left stays on disk even with no line: its name is all that remembers where the
                // count goes on (a folder with no segment starts again at 0, which a second crash before the next
                // line would show). The next segment started at that seq replaces its files.
                // TEST: history/tests.rs[double_crash_after_cut_to_only_segment_preserves_next_seq]
                if starts.len() > 1 {
                    for ext in ["idx", "text", "style"] {
                        remove_if_there(&path(dir, last, ext))?;
                    }
                }
                starts.pop();
                next_seq = last;
            } else {
                next_seq = last + records;
                break;
            }
        }
        let sizes = starts.iter().map(|&start| size_of(dir, start)).collect::<io::Result<Vec<u64>>>()?;
        Ok(Store {
            dir: dir.to_path_buf(),
            segment_bytes: opts.segment_bytes,
            starts,
            sizes,
            next_seq,
            active: None,
            writes: 0,
        })
    }

    /// The seq the next appended line gets.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// `start_seq` of every segment, oldest first.
    pub fn starts(&self) -> &[u64] {
        &self.starts
    }

    /// Append lines (their seqs are `next_seq()` onward): one write each to `.text`, `.style` and then `.idx` for
    /// every run that fits one segment. A full segment is synced and closed. On failure the bytes of the failed run are
    /// cut back before the next call, lines of runs that completed stay appended (see `next_seq`).
    ///
    /// * `lines` - encoded lines in seq order.
    // TEST: history/tests.rs[segments_rotate_and_reads_cross_them]
    pub fn append(&mut self, lines: &[&Line]) -> io::Result<()> {
        let mut rest = lines;
        while !rest.is_empty() {
            if self.active.is_none() {
                self.active = Some(self.create_segment()?);
            }
            let active = self.active.as_mut().expect("just created");
            // Take lines while the segment has room, at least one, so rotation is by size and never starves.
            let mut used = active.text_end + active.style_end;
            let mut taken = 0;
            while taken < rest.len() && (taken == 0 || used < self.segment_bytes) {
                used += (rest[taken].text.len() + 1 + rest[taken].style.len()) as u64;
                taken += 1;
            }
            let (run, tail) = rest.split_at(taken);
            self.writes += write_run(active, run)?;
            self.next_seq += run.len() as u64;
            // The segment being written is the newest one.
            *self.sizes.last_mut().expect("a segment is open") = active.bytes();
            rest = tail;
            if active.text_end + active.style_end >= self.segment_bytes {
                let done = self.active.take().expect("active");
                done.text.sync_all()?;
                done.style.sync_all()?;
                done.idx.sync_all()?;
            }
        }
        Ok(())
    }

    /// Flush the open segment to the device (`.text`, `.style`, then `.idx`).
    pub fn sync(&mut self) -> io::Result<()> {
        if let Some(a) = &self.active {
            a.text.sync_all()?;
            a.style.sync_all()?;
            a.idx.sync_all()?;
        }
        Ok(())
    }

    /// Start a new segment at `next_seq`, replacing stray files of an earlier torn attempt.
    fn create_segment(&mut self) -> io::Result<Active> {
        // The folder may have been removed under a running core: make it again.
        crate::platform::private_dir(&self.dir)?;
        let start = self.next_seq;
        let mut open = |ext: &str, kind: u8| -> io::Result<File> {
            let file = path(&self.dir, start, ext);
            remove_if_there(&file)?;
            let mut f = crate::platform::private_file(&file)?;
            f.write_all(&header(kind, start))?;
            self.writes += 1;
            Ok(f)
        };
        let (text, style, idx) = (open("text", KIND_TEXT)?, open("style", KIND_STYLE)?, open("idx", KIND_IDX)?);
        self.starts.push(start);
        self.sizes.push(3 * HEADER_LEN);
        Ok(Active { idx, text, style, text_end: HEADER_LEN, style_end: HEADER_LEN, records: 0, dirty: false })
    }

    /// Bytes all segments hold on disk.
    pub fn bytes(&self) -> u64 {
        self.sizes.iter().sum()
    }

    /// Delete the oldest whole segments until the rest fits `limit` bytes. The newest segment always stays, so a
    /// limit under one segment is met to within that segment. `seq` is not touched: it never goes back.
    ///
    /// * `limit` - the most bytes the segments may hold.
    // TEST: history/tests.rs[a_terminal_over_its_disk_limit_loses_its_oldest_segments_and_keeps_counting]
    pub fn evict_over(&mut self, limit: u64) -> io::Result<()> {
        while self.starts.len() > 1 && self.bytes() > limit {
            self.drop_oldest()?;
        }
        Ok(())
    }

    /// Delete the whole segments that start before `seq` (never the newest).
    ///
    /// * `seq` - the first seq to keep, as far as whole segments allow.
    // TEST: history/limits.rs[tests::a_pass_trims_open_and_closed_histories], history/tests.rs[a_reader_skips_a_segment_evicted_under_it]
    pub fn evict_before(&mut self, seq: u64) -> io::Result<()> {
        while self.starts.len() > 1 && self.starts[0] < seq {
            self.drop_oldest()?;
        }
        Ok(())
    }

    /// Delete the oldest segment's files. `.idx` goes first: a reader needs it, so one that arrives mid-delete finds
    /// nothing instead of a half-empty segment.
    fn drop_oldest(&mut self) -> io::Result<()> {
        for ext in ["idx", "text", "style"] {
            remove_if_there(&path(&self.dir, self.starts[0], ext))?;
        }
        self.starts.remove(0);
        self.sizes.remove(0);
        Ok(())
    }
}

/// What each segment of a history folder holds, for judging all folders together.
pub struct Segment {
    /// `start_seq` of the segment.
    pub start: u64,
    /// Bytes its three files take.
    pub bytes: u64,
    /// When it was last written, the age the global limit goes by.
    pub modified: std::time::SystemTime,
}

/// The segments in a history folder, oldest first, without opening any of them for writing.
///
/// * `dir` - the terminal's history folder; a missing one has no segments.
///
/// Returns each segment's size and last write time.
// TEST: history/limits.rs[the_global_limit_evicts_finished_terminals_first_and_oldest_first]
pub fn segments(dir: &Path) -> io::Result<Vec<Segment>> {
    let starts = match scan(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        starts => starts?,
    };
    let mut out = Vec::with_capacity(starts.len());
    for start in starts {
        let modified = match std::fs::metadata(path(dir, start, "idx")) {
            Ok(m) => m.modified()?,
            // Evicted since the listing.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        out.push(Segment { start, bytes: size_of(dir, start)?, modified });
    }
    Ok(out)
}

/// Delete the whole segments of a folder nobody writes to that start before `seq` (never the newest).
///
/// * `dir` - the terminal's history folder.
/// * `seq` - the first seq to keep, as far as whole segments allow.
// TEST: history/limits.rs[the_global_limit_evicts_finished_terminals_first_and_oldest_first]
pub fn evict_dir_before(dir: &Path, seq: u64) -> io::Result<()> {
    let starts = scan(dir)?;
    for &start in starts.iter().take(starts.len().saturating_sub(1)).take_while(|&&s| s < seq) {
        for ext in ["idx", "text", "style"] {
            remove_if_there(&path(dir, start, ext))?;
        }
    }
    Ok(())
}

/// Cut a folder nobody writes to back to `seq`: no line at or after it stays, and the next `Store::open` counts on
/// from `seq`. Used by crash recovery, which replays the output from a checkpoint and so writes those lines again.
///
/// * `dir` - the terminal's history folder.
/// * `seq` - the seq the next line gets. At or past the end this changes nothing, and neither does a `seq` below
///   the oldest segment (that history is already evicted, there is nothing to cut back to).
// TEST: history/tests.rs[a_folder_is_cut_back_to_a_seq_and_counts_on_from_there, a_cut_to_the_first_seq_of_the_only_segment_left_keeps_the_count]
pub fn cut_dir_to(dir: &Path, seq: u64) -> io::Result<()> {
    let starts = scan(dir)?;
    if starts.first().is_none_or(|&first| seq < first) {
        return Ok(());
    }
    for &start in starts.iter().rev() {
        if start > seq {
            for ext in ["idx", "text", "style"] {
                remove_if_there(&path(dir, start, ext))?;
            }
            continue;
        }
        // The segment holding `seq` is kept even with no line left: `Store::open` drops an empty one and counts on
        // from its start, which a folder with no segment at all could not (it would start again at 0).
        match OpenOptions::new().read(true).write(true).open(path(dir, start, "idx")) {
            Ok(idx) => {
                let records = idx.metadata()?.len().saturating_sub(HEADER_LEN) / RECORD_LEN;
                if idx.metadata()?.len() >= HEADER_LEN {
                    idx.set_len(HEADER_LEN + records.min(seq - start) * RECORD_LEN)?;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        // The data files still hold the cut lines: trim them to what the index now points at.
        cut_back(dir, start)?;
        break;
    }
    Ok(())
}

/// Write one run of lines to the active segment; returns the `write_all` calls made.
fn write_run(a: &mut Active, run: &[&Line]) -> io::Result<u64> {
    let too_big = || io::Error::new(io::ErrorKind::InvalidInput, "history segment offsets overflow u32");
    if a.dirty {
        // A failed run left bytes behind: drop them so the offsets in the new records stay true.
        a.text.set_len(a.text_end)?;
        a.style.set_len(a.style_end)?;
        a.idx.set_len(HEADER_LEN + a.records * RECORD_LEN)?;
        a.text.seek(SeekFrom::Start(a.text_end))?;
        a.style.seek(SeekFrom::Start(a.style_end))?;
        a.idx.seek(SeekFrom::Start(HEADER_LEN + a.records * RECORD_LEN))?;
        a.dirty = false;
    }
    let (mut text, mut style, mut idx) = (Vec::new(), Vec::new(), Vec::new());
    for line in run {
        Record {
            text_off: u32::try_from(a.text_end + text.len() as u64).map_err(|_| too_big())?,
            // The `\n` after the line is part of its length.
            text_len: u32::try_from(line.text.len() + 1).map_err(|_| too_big())?,
            style_off: u32::try_from(a.style_end + style.len() as u64).map_err(|_| too_big())?,
            style_len: u32::try_from(line.style.len()).map_err(|_| too_big())?,
            display_cols: line.display_cols,
            flags: line.flags,
        }
        .encode(&mut idx);
        text.extend_from_slice(&line.text);
        text.push(b'\n');
        style.extend_from_slice(&line.style);
    }
    a.dirty = true;
    // Order matters: the index record is what makes a line exist.
    a.text.write_all(&text)?;
    a.style.write_all(&style)?;
    a.idx.write_all(&idx)?;
    a.dirty = false;
    a.text_end += text.len() as u64;
    a.style_end += style.len() as u64;
    a.records += run.len() as u64;
    Ok(3)
}

/// The `start_seq` of every segment in `dir` (any of its three files counts), oldest first.
fn scan(dir: &Path) -> io::Result<Vec<u64>> {
    let mut starts = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name();
        let name = name.to_string_lossy();
        let start = name
            .strip_prefix("seg_")
            .and_then(|n| n.split_once('.'))
            .and_then(|(n, ext)| matches!(ext, "idx" | "text" | "style").then(|| n.parse::<u64>().ok()).flatten());
        starts.extend(start.filter(|s| !starts.contains(s)));
    }
    starts.sort_unstable();
    Ok(starts)
}

fn remove_if_there(file: &Path) -> io::Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn len_of(file: &Path) -> io::Result<u64> {
    match std::fs::metadata(file) {
        Ok(m) => Ok(m.len()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

/// Bytes the three files of segment `start` take (a missing file counts as none).
fn size_of(dir: &Path, start: u64) -> io::Result<u64> {
    ["idx", "text", "style"].iter().map(|ext| len_of(&path(dir, start, ext))).sum()
}

/// Check a file's header: a short file is a torn creation, a wrong one is not ours.
fn header_ok(file: &Path, kind: u8, start: u64) -> io::Result<bool> {
    let mut got = [0u8; HEADER_LEN as usize];
    let mut f = match File::open(file) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if f.read_exact(&mut got).is_err() {
        return Ok(false);
    }
    if got != header(kind, start) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{}: not a history file", file.display())));
    }
    Ok(true)
}

/// Cut the torn tail off a segment: drop a partial index record, then records pointing past the data, then the
/// unreferenced bytes of `.text` and `.style`. Returns the complete lines left.
fn cut_back(dir: &Path, start: u64) -> io::Result<u64> {
    let (idx_path, text_path, style_path) =
        (path(dir, start, "idx"), path(dir, start, "text"), path(dir, start, "style"));
    if !(header_ok(&idx_path, KIND_IDX, start)?
        && header_ok(&text_path, KIND_TEXT, start)?
        && header_ok(&style_path, KIND_STYLE, start)?)
    {
        return Ok(0);
    }
    let (text_len, style_len) = (len_of(&text_path)?, len_of(&style_path)?);
    let mut idx = OpenOptions::new().read(true).write(true).open(&idx_path)?;
    let mut records = idx.metadata()?.len().saturating_sub(HEADER_LEN) / RECORD_LEN;
    let (mut text_end, mut style_end) = (HEADER_LEN, HEADER_LEN);
    while records > 0 {
        let mut raw = [0u8; RECORD_LEN as usize];
        idx.seek(SeekFrom::Start(HEADER_LEN + (records - 1) * RECORD_LEN))?;
        idx.read_exact(&mut raw)?;
        let (t, s) = Record::decode(&raw).ends();
        if t <= text_len && s <= style_len {
            (text_end, style_end) = (t, s);
            break;
        }
        records -= 1;
    }
    idx.set_len(HEADER_LEN + records * RECORD_LEN)?;
    OpenOptions::new().write(true).open(&text_path)?.set_len(text_end)?;
    OpenOptions::new().write(true).open(&style_path)?.set_len(style_end)?;
    Ok(records)
}

/// Read lines `from..to` (seq) from the segments on disk.
///
/// * `dir` - the history folder.
/// * `starts` - `start_seq` of every segment, oldest first.
/// * `end` - the seq after the last line on disk; nothing at or past it is read.
/// * `from`, `to` - the half-open range; the part below the first segment is skipped.
///
/// Returns the lines in seq order. Takes no lock: a segment only grows, and the caller passes an `end` that is
/// already fully on disk. A segment evicted since the caller listed them is skipped: eviction only takes the oldest,
/// so what is returned is still one run that ends at the same line.
// TEST: history/tests.rs[segments_rotate_and_reads_cross_them, a_reader_skips_a_segment_evicted_under_it]
pub fn read_disk(dir: &Path, starts: &[u64], end: u64, from: u64, to: u64) -> io::Result<Vec<Stored>> {
    let mut out = Vec::new();
    for (i, &seg) in starts.iter().enumerate() {
        let seg_end = starts.get(i + 1).copied().unwrap_or(end);
        let (lo, hi) = (from.max(seg), to.min(seg_end));
        if lo >= hi {
            continue;
        }
        match read_segment(dir, seg, lo, hi) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            lines => out.extend(lines?),
        }
    }
    Ok(out)
}

/// What the row count needs to know of one line: how wide it is, and for a line with wide cells its style blob (which
/// holds the width bitmap). The text is never read.
pub struct Shape {
    pub display_cols: u32,
    pub flags: u16,
    /// The `.style` blob of a `HAS_WIDE` line; empty for any other.
    pub style: Vec<u8>,
}

/// Read the shapes of lines `lo..hi` (seq) of the segment that starts at `seg`.
///
/// * `dir` - the history folder.
/// * `seg` - `start_seq` of the segment.
/// * `lo`, `hi` - the half-open range, inside the segment and inside what is already on disk.
///
/// Returns the shapes in seq order. A segment evicted meanwhile is `ErrorKind::NotFound`.
// TEST: history/metrics/index/tests.rs
pub fn read_shapes(dir: &Path, seg: u64, lo: u64, hi: u64) -> io::Result<Vec<Shape>> {
    let mut idx = File::open(path(dir, seg, "idx"))?;
    idx.seek(SeekFrom::Start(HEADER_LEN + (lo - seg) * RECORD_LEN))?;
    let mut raw = vec![0u8; ((hi - lo) * RECORD_LEN) as usize];
    idx.read_exact(&mut raw)?;
    // `raw` holds a whole number of records (`read_exact` above), so `as_chunks` leaves no remainder.
    let records: Vec<Record> = raw.as_chunks::<RECORD_SIZE>().0.iter().map(|r| Record::decode(r.as_slice())).collect();
    // The blobs of the lines with wide cells are read in one call, from the first of them to the last.
    let wide = |r: &&Record| r.flags & flags::HAS_WIDE != 0;
    let mut style = Vec::new();
    let mut base = 0;
    if let (Some(first), Some(last)) = (records.iter().find(wide), records.iter().rfind(wide)) {
        base = u64::from(first.style_off);
        style = vec![0u8; (last.ends().1 - base) as usize];
        let mut file = File::open(path(dir, seg, "style"))?;
        file.seek(SeekFrom::Start(base))?;
        file.read_exact(&mut style)?;
    }
    Ok(records
        .iter()
        .map(|r| {
            let blob = if wide(&r) {
                let at = (u64::from(r.style_off) - base) as usize;
                style[at..at + r.style_len as usize].to_vec()
            } else {
                Vec::new()
            };
            Shape { display_cols: r.display_cols, flags: r.flags, style: blob }
        })
        .collect())
}

/// Read lines `lo..hi` (seq) of the segment that starts at `seg`.
fn read_segment(dir: &Path, seg: u64, lo: u64, hi: u64) -> io::Result<Vec<Stored>> {
    let mut idx = File::open(path(dir, seg, "idx"))?;
    idx.seek(SeekFrom::Start(HEADER_LEN + (lo - seg) * RECORD_LEN))?;
    let mut raw = vec![0u8; ((hi - lo) * RECORD_LEN) as usize];
    idx.read_exact(&mut raw)?;
    // `raw` holds a whole number of records (`read_exact` above), so `as_chunks` leaves no remainder.
    let records: Vec<Record> = raw.as_chunks::<RECORD_SIZE>().0.iter().map(|r| Record::decode(r.as_slice())).collect();
    // Lines are contiguous in `.text`: read them with one call.
    let (first, last) = (&records[0], &records[records.len() - 1]);
    let mut text = vec![0u8; (last.ends().0 - u64::from(first.text_off)) as usize];
    let mut file = File::open(path(dir, seg, "text"))?;
    file.seek(SeekFrom::Start(u64::from(first.text_off)))?;
    file.read_exact(&mut text)?;
    // The style blobs are contiguous too. A missing `.style` file is an error like a missing `.text`.
    let mut style = vec![0u8; (last.ends().1 - u64::from(first.style_off)) as usize];
    let mut file = File::open(path(dir, seg, "style"))?;
    file.seek(SeekFrom::Start(u64::from(first.style_off)))?;
    file.read_exact(&mut style)?;
    let mut out = Vec::with_capacity(records.len());
    for (n, r) in records.iter().enumerate() {
        let at = (r.text_off - first.text_off) as usize;
        let line = &text[at..at + r.text_len as usize - 1];
        let sat = (r.style_off - first.style_off) as usize;
        out.push(Stored {
            seq: lo + n as u64,
            flags: r.flags,
            display_cols: r.display_cols,
            text: String::from_utf8_lossy(line).into_owned(),
            style: style[sat..sat + r.style_len as usize].to_vec(),
        });
    }
    Ok(out)
}
