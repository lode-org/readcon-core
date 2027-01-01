//=============================================================================
// The Public API - A clean iterator for users of our library
//=============================================================================

use crate::parser::{LineStream, parse_declared_sections};
use crate::{error, types};
use std::path::Path;

/// memchr-backed line cursor for the full parse path (not only frame skip).
///
/// Profile note: `str::Lines` + `Peekable` showed up under
/// `ConFrameIterator::next` on multi-atom multi-frame workloads. One cursor
/// serves `next` / `peek` / `forward_fast` so skip and full parse share the
/// same O(1) newline scan rather than two desynchronized views of the buffer.
pub struct MemchrLines<'a> {
    bytes: &'a [u8],
    pos: usize,
    peeked: Option<&'a str>,
    /// When the buffer was not already a `&str`, header lines are checked
    /// as they are tokenized. Coordinate rows stay on the byte parser.
    check_utf8: bool,
    utf8_bad: bool,
    /// Absolute offsets of every `\n`. Set only for a frame-start scan.
    /// `None` keeps the per-line `memchr` path used by a full parse.
    newlines: Option<Vec<usize>>,
    /// Index of the line that starts at `pos` when `newlines` is in use.
    index_line: usize,
    /// 1-based index of the last line produced by [`Self::read_one`], including
    /// a line rejected as UTF-8. 0 before that.
    line_no: u32,
    /// Whether hitting end-of-file has already incremented `line_no` to the
    /// first missing line (`total_lines + 1`).
    eof_counted: bool,
    /// The slice is the whole input. A stream prefix sets this false so a
    /// velocity block cut by the buffer is not decided yet.
    input_complete: bool,
    /// The legacy velocity probe ran off the end of a prefix.
    need_more: bool,
    /// A line read hit the end of a prefix. A zero-atom tail filled in
    /// from that end is not a finished frame yet.
    prefix_end: bool,
}

impl<'a> MemchrLines<'a> {
    pub fn new(text: &'a str) -> Self {
        Self::from_parts(text.as_bytes(), false)
    }

    /// Cursor over bytes that are not yet known to be UTF-8.
    ///
    /// ASCII coordinate rows are accepted by the numeric scan. Text lines
    /// are validated when they are materialized, so there is no separate
    /// whole-buffer UTF-8 pass.
    pub fn from_bytes(bytes: &'a [u8]) -> Self {
        Self::from_parts(bytes, true)
    }

    fn from_parts(bytes: &'a [u8], check_utf8: bool) -> Self {
        Self {
            bytes,
            pos: 0,
            peeked: None,
            check_utf8,
            utf8_bad: false,
            newlines: None,
            index_line: 0,
            line_no: 0,
            eof_counted: false,
            input_complete: true,
            need_more: false,
            prefix_end: false,
        }
    }

    /// 1-based index of the last line read, including a line that is only peeked.
    #[inline]
    pub fn line_no(&self) -> u32 {
        self.line_no
    }

    #[inline]
    fn read_one(&mut self) -> Option<&'a str> {
        if self.newlines.is_some() {
            return self.read_one_indexed();
        }
        if self.utf8_bad {
            return None;
        }
        if self.pos >= self.bytes.len() {
            if !self.input_complete {
                self.prefix_end = true;
            }
            if !self.eof_counted {
                self.eof_counted = true;
                self.line_no = self.line_no.saturating_add(1);
            }
            return None;
        }
        let rest = &self.bytes[self.pos..];
        let (line_bytes, advance) = match memchr::memchr(b'\n', rest) {
            Some(i) => (&rest[..i], i + 1),
            None => (rest, rest.len()),
        };
        let trimmed = if line_bytes.last() == Some(&b'\r') {
            &line_bytes[..line_bytes.len() - 1]
        } else {
            line_bytes
        };
        if self.check_utf8 {
            match std::str::from_utf8(trimmed) {
                Ok(s) => {
                    self.accept_line(advance);
                    Some(s)
                }
                Err(_) => {
                    // Stay on the rejected line. Moving past it makes a
                    // whitespace tail look like a clean end of file.
                    // The line number still names this line.
                    self.line_no = self.line_no.saturating_add(1);
                    self.utf8_bad = true;
                    None
                }
            }
        } else {
            self.accept_line(advance);
            // SAFETY: source was `&str`; line is a UTF-8 prefix cut on ASCII `\n`/`\r`.
            Some(unsafe { std::str::from_utf8_unchecked(trimmed) })
        }
    }

    #[inline]
    fn accept_line(&mut self, advance: usize) {
        self.pos += advance;
        self.line_no = self.line_no.saturating_add(1);
        self.prefix_end = false;
    }

    #[inline]
    pub fn next_line(&mut self) -> Option<&'a str> {
        if let Some(p) = self.peeked.take() {
            return Some(p);
        }
        self.read_one()
    }

    #[inline]
    pub fn peek_line(&mut self) -> Option<&'a str> {
        if self.peeked.is_none() {
            self.peeked = self.read_one();
        }
        self.peeked
    }

    /// Bytes from the start of the next line, a peeked one included, to the
    /// end of the buffer.
    pub(crate) fn unread_len(&self) -> usize {
        let start = match self.peeked {
            Some(p) => p.as_ptr() as usize - self.bytes.as_ptr() as usize,
            None => self.pos,
        };
        self.bytes.len() - start
    }

    /// Drop any peek buffer (required before bulk cursor advances).
    fn clear_peek(&mut self) {
        if let Some(p) = self.peeked.take() {
            // Rewind pos to the start of the peeked line.
            let start = p.as_ptr() as usize - self.bytes.as_ptr() as usize;
            self.pos = start;
            // A peek already counted this line. Rewinding must drop that
            // count so the next read names it once, and must put the
            // newline index back on the line `pos` now starts.
            self.line_no = self.line_no.saturating_sub(1);
            if let Some(nl) = self.newlines.as_deref() {
                self.index_line = line_no_for_pos(nl, self.bytes.len(), start);
            }
        }
    }

    /// Count from `line`, the number of lines before this buffer.
    pub(crate) fn resume_at_line(&mut self, line: u32) {
        self.line_no = line;
    }

    /// Byte where the next line starts, and the number of lines before it.
    pub(crate) fn next_line_start(&mut self) -> (usize, u32) {
        self.clear_peek();
        // A line rejected as UTF-8 is counted, and the cursor stays on it.
        (self.pos, self.line_no - u32::from(self.utf8_bad))
    }

    /// One line from the precomputed newline index.
    ///
    /// The cursor must sit on a line start (or at the end). The bytes of
    /// the line are the same slice `memchr` would return, including a line
    /// whose body crosses a chunk boundary: only the `\n` is indexed.
    fn read_one_indexed(&mut self) -> Option<&'a str> {
        if self.utf8_bad {
            return None;
        }
        if self.pos >= self.bytes.len() {
            if !self.input_complete {
                self.prefix_end = true;
            }
            if !self.eof_counted {
                self.eof_counted = true;
                self.line_no = self.line_no.saturating_add(1);
            }
            return None;
        }
        let len = self.bytes.len();
        let nl = self.newlines.as_deref()?;
        let line_no = if self.pos == line_start_pos(nl, len, self.index_line) {
            self.index_line
        } else {
            line_no_for_pos(nl, len, self.pos)
        };
        let span = indexed_span(nl, self.bytes, line_no)?;
        let trimmed = &self.bytes[span.start..span.content_end];
        if self.check_utf8 {
            match std::str::from_utf8(trimmed) {
                Ok(s) => {
                    self.pos = span.next_pos;
                    self.index_line = line_no + 1;
                    self.line_no = self.index_line as u32;
                    self.prefix_end = false;
                    Some(s)
                }
                Err(_) => {
                    self.utf8_bad = true;
                    self.index_line = line_no;
                    // The rejected line is 1-based `line_no + 1`. The index
                    // stays on that line so a later read does not skip it.
                    self.line_no = (line_no as u32).saturating_add(1);
                    None
                }
            }
        } else {
            self.pos = span.next_pos;
            self.index_line = line_no + 1;
            self.line_no = self.index_line as u32;
            self.prefix_end = false;
            // SAFETY: source was `&str`; the span is a UTF-8 line cut on ASCII `\n`/`\r`.
            Some(unsafe { std::str::from_utf8_unchecked(trimmed) })
        }
    }

    fn utf8_error(&self) -> Option<error::ParseError> {
        self.utf8_bad.then(invalid_utf8)
    }

    /// Keep `err` unless this cursor already rejected a line as UTF-8.
    #[inline]
    fn prefer_utf8(&self, err: error::ParseError) -> error::ParseError {
        if self.utf8_bad { invalid_utf8() } else { err }
    }
}

#[cold]
#[inline(never)]
fn invalid_utf8() -> error::ParseError {
    error::ParseError::ValidationError("invalid UTF-8".into())
}

impl<'a> Iterator for MemchrLines<'a> {
    type Item = &'a str;
    fn next(&mut self) -> Option<&'a str> {
        self.next_line()
    }
}

impl<'a> LineStream<'a> for MemchrLines<'a> {
    #[inline]
    fn next_line(&mut self) -> Option<&'a str> {
        MemchrLines::next_line(self)
    }
    #[inline]
    fn peek_line(&mut self) -> Option<&'a str> {
        MemchrLines::peek_line(self)
    }
    #[inline]
    fn next_coord_row(
        &mut self,
        spec_version: u32,
        default_id: u64,
    ) -> Result<([f64; 3], [bool; 3], u64), crate::error::ParseError> {
        if let Some(p) = self.peeked.take() {
            return crate::parser::parse_coord_row_at(p.as_bytes(), 0, spec_version, default_id)
                .map(|(row, _)| row);
        }
        // The failing row is this line even when the numeric scan returns Err
        // before the cursor moves.
        if !self.eof_counted {
            self.line_no = self.line_no.saturating_add(1);
            if self.pos >= self.bytes.len() {
                self.eof_counted = true;
            }
        }
        let (row, pos) =
            crate::parser::parse_coord_row_at(self.bytes, self.pos, spec_version, default_id)?;
        self.pos = pos;
        Ok(row)
    }
    fn try_take_coord_block(
        &mut self,
        n: usize,
        spec_version: u32,
        start_id: u64,
        symbol: &std::sync::Arc<str>,
        workers: usize,
    ) -> Option<crate::parser::CoordRows> {
        if self.peeked.is_some() || self.utf8_bad {
            return None;
        }
        #[cfg(feature = "parallel")]
        {
            let rest = &self.bytes[self.pos..];
            let block = crate::parser::parallel_coord_rows(
                rest,
                n,
                spec_version,
                start_id,
                workers,
                Some(symbol),
            )
            .ok()?;
            self.pos += block.consumed;
            self.line_no = self.line_no.saturating_add(n as u32);
            if self.newlines.is_some() {
                self.index_line = self.index_line.saturating_add(n);
            }
            Some(block)
        }
        #[cfg(not(feature = "parallel"))]
        {
            let _ = (n, spec_version, start_id, symbol, workers);
            None
        }
    }
    #[inline]
    fn next_vector_row(
        &mut self,
        spec_version: u32,
    ) -> Result<([f64; 3], [bool; 3], u64), crate::error::ParseError> {
        if let Some(p) = self.peeked.take() {
            return crate::parser::parse_vector_row_at(p.as_bytes(), 0, spec_version)
                .map(|(row, _)| row);
        }
        // The failing row is this line even when the numeric scan returns
        // Err before the cursor moves. Count the first missing EOF line once.
        if !self.eof_counted {
            self.line_no = self.line_no.saturating_add(1);
            if self.pos >= self.bytes.len() {
                self.eof_counted = true;
            }
        }
        let (row, pos) = crate::parser::parse_vector_row_at(self.bytes, self.pos, spec_version)?;
        self.pos = pos;
        Ok(row)
    }
    fn remainder_is_whitespace(&mut self) -> bool {
        if self.utf8_bad {
            return false;
        }
        if let Some(line) = self.peek_line()
            && !line.trim().is_empty()
        {
            return false;
        }
        // `peek_line` may have rejected a line. That is a decode error,
        // including when every byte after it is ASCII whitespace.
        if self.utf8_bad {
            return false;
        }
        self.bytes[self.pos..]
            .iter()
            .all(|b| b.is_ascii_whitespace())
    }
    fn blank_line_opens_section(&mut self) -> bool {
        // `peek_line` has already moved `pos` to the line after the peek.
        let Some(peeked) = self.peeked else {
            return false;
        };
        if !peeked.trim().is_empty() {
            return false;
        }
        match probe_section(&self.bytes[self.pos..]) {
            SectionProbe::Opens => true,
            SectionProbe::Closed => false,
            // Leave the rejected bytes on the cursor. `prefer_utf8` then
            // reports the decode error instead of a missing section.
            SectionProbe::InvalidUtf8 => {
                self.utf8_bad = true;
                false
            }
        }
    }

    fn blank_opens_velocity_block(&mut self) -> bool {
        match self.peek_line() {
            Some(line) if line.trim().is_empty() => self.blank_line_opens_section(),
            _ => true,
        }
    }

    fn legacy_velocity_complete(&mut self, counts: &[usize]) -> bool {
        let blank = matches!(self.peek_line(), Some(line) if line.trim().is_empty());
        if !blank {
            // The prefix ended on the coordinate newline. A legacy velocity
            // block can still open in the next window. A non-blank line is
            // the next frame, and EOF with no block still yields this one.
            if !self.input_complete && self.peeked.is_none() && !self.utf8_bad {
                self.need_more = true;
            }
            return true;
        }
        let probe = crate::parser::legacy_velocity_block(&self.bytes[self.pos..], counts);
        self.finish_legacy_probe(probe)
    }
}

impl MemchrLines<'_> {
    fn finish_legacy_probe(&mut self, probe: crate::parser::LegacyVelocity) -> bool {
        match probe {
            crate::parser::LegacyVelocity::Opens => true,
            crate::parser::LegacyVelocity::Closed => false,
            crate::parser::LegacyVelocity::Truncated => {
                if !self.input_complete {
                    self.need_more = true;
                }
                false
            }
        }
    }
}

fn split_raw_line(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    if bytes.is_empty() {
        return None;
    }
    match memchr::memchr(b'\n', bytes) {
        Some(i) => Some((&bytes[..i], &bytes[i + 1..])),
        None => Some((bytes, &[])),
    }
}

fn strip_cr(line: &[u8]) -> &[u8] {
    if line.last() == Some(&b'\r') {
        &line[..line.len() - 1]
    } else {
        line
    }
}

enum SectionProbe {
    Opens,
    Closed,
    InvalidUtf8,
}

/// A blank line opens a section when the next line is a symbol and the
/// line after that is a component label (CON-file.5, CON-header.4).
fn probe_section(after_blank: &[u8]) -> SectionProbe {
    let Some((raw1, after1)) = split_raw_line(after_blank) else {
        return SectionProbe::Closed;
    };
    let line1 = strip_cr(raw1);
    if line1.iter().all(|b| matches!(b, b' ' | b'\t')) {
        return SectionProbe::Closed;
    }
    let Ok(text1) = std::str::from_utf8(line1) else {
        return SectionProbe::InvalidUtf8;
    };
    if text1.trim_start().starts_with('{') {
        return SectionProbe::Closed;
    }
    let Some((raw2, _)) = split_raw_line(after1) else {
        return SectionProbe::Closed;
    };
    let Ok(text2) = std::str::from_utf8(strip_cr(raw2)) else {
        return SectionProbe::InvalidUtf8;
    };
    if crate::parser::line_has_component_label(text2) {
        SectionProbe::Opens
    } else {
        SectionProbe::Closed
    }
}

/// How many declared sections follow the coordinates. `Legacy` is a missing
/// `sections` key. An empty array is `Declared(0)`: no legacy velocity block.
enum SectionPlan {
    Legacy,
    Declared(usize),
}

fn section_plan(line: &str) -> Result<SectionPlan, error::ParseError> {
    let trimmed = line.trim_matches(|c: char| c == ' ' || c == '\t');
    if !trimmed.starts_with('{') {
        return Ok(SectionPlan::Legacy);
    }
    let value: serde_json::Value = crate::parser::parse_metadata_value(trimmed)?;
    let Some(obj) = value.as_object() else {
        return Err(error::ParseError::InvalidMetadataJson(
            "expected a JSON object".into(),
        ));
    };
    match obj.get("sections") {
        None => Ok(SectionPlan::Legacy),
        Some(serde_json::Value::Array(items)) => Ok(SectionPlan::Declared(items.len())),
        Some(_) => Err(error::ParseError::InvalidMetadataJson(
            "sections must be an array of strings".into(),
        )),
    }
}

/// Line 2 of `frame` has no `sections` key.
///
/// That is the legacy velocity fallback. An empty array is declared:
/// the blank after the frame is the next frame, not a legacy tail.
fn header_omits_sections(frame: &[u8]) -> bool {
    let Some(nl) = memchr::memchr(b'\n', frame) else {
        return false;
    };
    let mut line = &frame[nl + 1..];
    if let Some(end) = memchr::memchr(b'\n', line) {
        line = &line[..end];
    }
    if line.last() == Some(&b'\r') {
        line = &line[..line.len() - 1];
    }
    let Ok(text) = std::str::from_utf8(line) else {
        return false;
    };
    matches!(section_plan(text), Ok(SectionPlan::Legacy))
}

/// A cut span is not the whole file.
///
/// `IncompleteFrame` for a short legacy tail is an EOF class. A span that
/// stops before `bytes.len()` still has a later frame, so the bad cell
/// stays `InvalidNumberFormat`.
fn arm_span_at(
    iter: &mut ConFrameIterator<'_>,
    bytes: &[u8],
    boundaries: &[usize],
    start: usize,
    end: usize,
) {
    iter.buffer_reaches_eof = end >= bytes.len();
    let index = boundaries.partition_point(|&offset| offset < start);
    if index > 0 && boundaries.get(index) == Some(&start) {
        let prev = boundaries[index - 1];
        if prev < start && start <= bytes.len() {
            iter.follows_legacy_frame = header_omits_sections(&bytes[prev..start]);
        }
    }
}

/// True when [`ConFrameIterator`] yields nothing from byte `pos` of `bytes`
/// on, because only whitespace is left (CON-frame.1). Frame scans stop
/// here, so they find the frames that the iterator yields.
pub(crate) fn no_frame_at(bytes: &[u8], pos: usize) -> bool {
    match bytes.get(pos) {
        None => true,
        // A line that opens with a printable ASCII byte is not blank.
        Some(b) if b.is_ascii_graphic() => false,
        Some(_) => MemchrLines::from_bytes(&bytes[pos..]).remainder_is_whitespace(),
    }
}

/// The blank test of the full parse: `line` is UTF-8 and [`str::trim`]
/// leaves nothing of it. A line that opens with a printable ASCII byte is
/// not blank, so that byte settles it without a decode.
fn is_blank_line(line: &[u8]) -> bool {
    match line.first() {
        Some(b) if b.is_ascii_graphic() => false,
        _ => std::str::from_utf8(line).is_ok_and(|s| s.trim().is_empty()),
    }
}

/// An iterator that lazily parses simulation frames from a `.con` or `.convel`
/// file's contents.
///
/// This struct wraps a memchr line cursor over the file buffer and, upon each
/// iteration, attempts to parse a complete `ConFrame`. A blank line after the
/// coordinates is a velocity section only when it begins a complete velocity
/// block. Otherwise that line is line 1 of the next frame, and it may be empty.
///
/// The iterator yields items of type `Result<ConFrame, ParseError>`, allowing for
/// robust error handling for each frame.
pub struct ConFrameIterator<'a> {
    pub(crate) lines: MemchrLines<'a>,
    /// 0-based index of the frame the cursor is about to read.
    /// Successful `next` and `forward_fast` advance it. A failure leaves
    /// it on the frame that failed.
    frame_index: u64,
    /// Lines already consumed when this frame started. Line 2 of the frame
    /// is `frame_origin + 2`, which is where metadata errors are reported.
    frame_origin: u32,
    /// Cross-frame id set when `ids_persistent` is in use (CON-id.11).
    persistent_ids: Option<crate::types::PersistentIds>,
    /// The frame before this one had no `sections` key.
    ///
    /// A short blank-led tail at EOF is then `IncompleteFrame`, matching
    /// `forward`. A declared list, including an empty one, is not that tail.
    pub(crate) follows_legacy_frame: bool,
    /// This buffer runs through the end of the file.
    ///
    /// A span that stops at the next frame is not EOF, so a bad cell there
    /// stays `InvalidNumberFormat` even when the span itself is short.
    buffer_reaches_eof: bool,
}

/// Newlines seen and the byte index just past the `n`-th `\n`.
///
/// When fewer than `n` newlines exist, the count is how many were seen
/// and the index is `hay.len()`.
///
/// # Safety
/// The CPU supports AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,popcnt")]
#[inline]
unsafe fn skip_newlines_avx2(hay: &[u8], n: usize) -> (usize, usize) {
    use std::arch::x86_64::{
        __m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_set1_epi8,
        _popcnt32,
    };
    if n == 0 {
        return (0, 0);
    }
    let mut need = n;
    let mut offset = 0usize;
    let ptr = hay.as_ptr();
    let len = hay.len();
    let nl = _mm256_set1_epi8(b'\n' as i8);
    while offset + 32 <= len {
        // SAFETY: `offset + 32 <= len`, so the 32-byte load stays inside `hay`.
        let chunk = unsafe { _mm256_loadu_si256(ptr.add(offset) as *const __m256i) };
        let eq = _mm256_cmpeq_epi8(chunk, nl);
        let mask = _mm256_movemask_epi8(eq) as u32;
        let count = _popcnt32(mask as i32) as usize;
        if count >= need {
            let mut bits = mask;
            for _ in 1..need {
                bits &= bits - 1;
            }
            let bit = bits.trailing_zeros() as usize;
            return (n, offset + bit + 1);
        }
        need -= count;
        offset += 32;
    }
    while offset < len {
        if hay[offset] == b'\n' {
            need -= 1;
            if need == 0 {
                return (n, offset + 1);
            }
        }
        offset += 1;
    }
    (n - need, len)
}

impl<'a> ConFrameIterator<'a> {
    /// Creates a new `ConFrameIterator` from a string slice of the entire file.
    ///
    /// # Arguments
    ///
    /// * `file_contents` - A string slice containing the text of one or more `.con` frames.
    pub fn new(file_contents: &'a str) -> Self {
        ConFrameIterator {
            lines: MemchrLines::new(file_contents),
            frame_index: 0,
            frame_origin: 0,
            persistent_ids: None,
            follows_legacy_frame: false,
            buffer_reaches_eof: true,
        }
    }

    /// Like [`Self::new`], but reading from byte `pos` of `file_contents`.
    ///
    /// `pos` must be 0 or follow a `\n`. The iterator keeps no state from
    /// earlier frames, so skipping from `pos` sees what a scan sees there.
    pub(crate) fn starting_at(file_contents: &'a str, pos: usize) -> Self {
        debug_assert!(pos == 0 || file_contents.as_bytes()[pos - 1] == b'\n');
        let mut it = Self::new(file_contents);
        it.lines.pos = pos;
        it
    }

    /// Like [`Self::new`] for a buffer that has not been UTF-8 validated.
    ///
    /// Text lines are checked as they are tokenized. Numeric rows reject a
    /// non-ASCII byte during the fused parse, which is the UTF-8 check for
    /// those lines.
    pub fn from_bytes(bytes: &'a [u8]) -> Self {
        ConFrameIterator {
            lines: MemchrLines::from_bytes(bytes),
            frame_index: 0,
            frame_origin: 0,
            persistent_ids: None,
            follows_legacy_frame: false,
            buffer_reaches_eof: true,
        }
    }

    /// The buffer is a prefix. A velocity block cut off at its end is not
    /// a decision yet. [`Self::needs_more`] reports that.
    pub(crate) fn mark_prefix(&mut self) {
        self.lines.input_complete = false;
    }

    /// The legacy velocity probe needs bytes past this prefix.
    pub(crate) fn needs_more(&self) -> bool {
        self.lines.need_more
    }

    /// A zero-atom tail that ended because the prefix did is not settled.
    ///
    /// EOF still yields the frame: a missing line 8 or 9 is empty there.
    /// The next window supplies the blank lines, or the end of the file.
    fn hold_open_zero_atom_tail(&mut self) {
        if self.lines.prefix_end && !self.lines.input_complete {
            self.lines.need_more = true;
        }
    }

    /// 0-based index of the frame the cursor is on.
    ///
    /// This is the frame a following error belongs to. It is not the
    /// number of frames still ahead.
    pub(crate) fn frame_index(&self) -> u64 {
        self.frame_index
    }

    /// File line of `error` on this cursor.
    ///
    /// An unknown section name and a missing `units.time` on a declared
    /// velocities section are metadata, so they are line 2 of the frame
    /// (CON-error.2). A header that runs out of lines names the missing
    /// line. Every other error names the line the cursor is on.
    pub fn error_line(&self, error: &error::ParseError) -> u32 {
        use error::ParseError;
        if matches!(error, ParseError::UnknownSection(_))
            || matches!(error, ParseError::InvalidUnits(msg)
                if msg.contains("units.time") && crate::parser::declared_velocities())
        {
            return self.frame_origin.saturating_add(2).max(1);
        }
        // A read that already counted the missing line at EOF keeps that
        // number. A header that stopped on the last stored line names the
        // next one.
        if matches!(error, ParseError::IncompleteHeader)
            && self.lines.peeked.is_none()
            && self.lines.pos >= self.lines.bytes.len()
            && !self.lines.eof_counted
        {
            return self.lines.line_no().saturating_add(1).max(1);
        }
        let line = self.lines.line_no();
        if line == 0 { 1 } else { line }
    }

    /// `error`, which this cursor has just returned, with its line and frame.
    pub(crate) fn located(&self, error: error::ParseError) -> error::LocatedParseError {
        let line = self.error_line(&error);
        error::LocatedParseError::new(error, line, self.frame_index)
    }

    fn note_skipped_frame(&mut self) -> Option<Result<(), error::ParseError>> {
        self.frame_index = self.frame_index.saturating_add(1);
        Some(Ok(()))
    }

    /// Bulk-skips `n` lines from the shared memchr cursor.
    ///
    /// A final line with no trailing newline still counts when it is the
    /// last line this call needs and its bytes are present. The full
    /// parser accepts that line. Further lines after it are missing.
    ///
    /// The header has already named the line count, so the skip counts
    /// newlines instead of parsing the rows. On AVX2 that count is one
    /// pass over the span.
    #[inline(always)]
    fn advance_lines(&mut self, n: usize) -> Result<(), error::ParseError> {
        self.lines.clear_peek();
        if self.lines.newlines.is_some() {
            return self.advance_lines_indexed(n);
        }
        #[cfg(target_arch = "x86_64")]
        {
            if n > 1 && std::is_x86_feature_detected!("avx2") {
                return self.advance_lines_avx2(n);
            }
        }
        self.advance_lines_memchr(n)
    }

    fn advance_lines_memchr(&mut self, n: usize) -> Result<(), error::ParseError> {
        for i in 0..n {
            let rest = &self.lines.bytes[self.lines.pos..];
            match memchr::memchr(b'\n', rest) {
                Some(pos) => {
                    self.lines.pos += pos + 1;
                    self.lines.line_no = self.lines.line_no.saturating_add(1);
                }
                None => {
                    if rest.is_empty() {
                        if !self.lines.eof_counted {
                            self.lines.eof_counted = true;
                            self.lines.line_no = self.lines.line_no.saturating_add(1);
                        }
                        return Err(error::ParseError::IncompleteFrame);
                    }
                    self.lines.pos = self.lines.bytes.len();
                    // Count the unterminated line so a later located error
                    // names it. It satisfies this skip only when it is the
                    // last line still required; the full parser accepts it.
                    self.lines.line_no = self.lines.line_no.saturating_add(1);
                    if i + 1 == n {
                        return Ok(());
                    }
                    return Err(error::ParseError::IncompleteFrame);
                }
            }
        }
        Ok(())
    }

    /// [`Self::advance_lines_memchr`] counting newlines in AVX2 chunks.
    ///
    /// The landed position and the incomplete-frame condition match the
    /// per-line search. `n > 1` is the caller's guard: a one-line skip
    /// is already a single `memchr`.
    #[cfg(target_arch = "x86_64")]
    #[inline]
    fn advance_lines_avx2(&mut self, n: usize) -> Result<(), error::ParseError> {
        let rest = &self.lines.bytes[self.lines.pos..];
        let (found, end) = unsafe { skip_newlines_avx2(rest, n) };
        if found == n {
            self.lines.pos += end;
            // The per-line walk counts each skipped line. The vectorized
            // jump has to keep the same 1-based file line.
            self.lines.line_no = self
                .lines
                .line_no
                .saturating_add(u32::try_from(n).unwrap_or(u32::MAX));
            return Ok(());
        }
        if rest.is_empty() {
            if !self.lines.eof_counted {
                self.lines.eof_counted = true;
                self.lines.line_no = self.lines.line_no.saturating_add(1);
            }
            return Err(error::ParseError::IncompleteFrame);
        }
        let has_tail = rest.last().copied() != Some(b'\n');
        self.lines.pos = self.lines.bytes.len();
        let counted = found + usize::from(has_tail);
        self.lines.line_no = self
            .lines
            .line_no
            .saturating_add(u32::try_from(counted).unwrap_or(u32::MAX));
        if counted >= n {
            Ok(())
        } else {
            if !self.lines.eof_counted {
                self.lines.eof_counted = true;
                self.lines.line_no = self.lines.line_no.saturating_add(1);
            }
            Err(error::ParseError::IncompleteFrame)
        }
    }

    /// [`Self::advance_lines`] for `n` lines expected to end at `end`.
    ///
    /// When `end` follows a `\n` and exactly `n` newlines lie before it,
    /// the per-line search would stop at `end` too, so one vectorized
    /// count replaces it. Any other case takes the per-line search.
    fn advance_lines_to(&mut self, n: usize, end: Option<usize>) -> Result<(), error::ParseError> {
        // The newline index jumps by line count. `end` does not change
        // where that jump lands; it only shortcuts the per-line search.
        if self.lines.newlines.is_some() {
            return self.advance_lines(n);
        }
        self.lines.clear_peek();
        let pos = self.lines.pos;
        let bytes = self.lines.bytes;
        if let Some(end) = end
            && pos < end
            && end <= bytes.len()
            && bytes[end - 1] == b'\n'
            && memchr::memchr_iter(b'\n', &bytes[pos..end]).count() == n
        {
            self.lines.pos = end;
            // The per-line walk would count each of these lines. The
            // vectorized jump has to keep the same 1-based line.
            self.lines.line_no = self
                .lines
                .line_no
                .saturating_add(u32::try_from(n).unwrap_or(u32::MAX));
            return Ok(());
        }
        self.advance_lines(n)
    }

    /// [`Self::advance_lines`] using the stitched newline index.
    ///
    /// A missing line and a final line with no `\n` land on the same byte
    /// as the `memchr` loop. The index is not consulted for a full parse.
    fn advance_lines_indexed(&mut self, n: usize) -> Result<(), error::ParseError> {
        let len = self.lines.bytes.len();
        let step = {
            let Some(nl) = self.lines.newlines.as_deref() else {
                return self.advance_lines(n);
            };
            let nlines = line_count(nl, len);
            let line_no = if self.lines.pos == line_start_pos(nl, len, self.lines.index_line) {
                self.lines.index_line
            } else {
                line_no_for_pos(nl, len, self.lines.pos)
            };
            if n == 0 {
                IndexStep::Stay(line_no)
            } else if line_no >= nlines {
                IndexStep::Missing(line_no)
            } else {
                match line_no.checked_add(n) {
                    Some(target) if target <= nlines => {
                        let pos = if target == nlines {
                            len
                        } else {
                            line_start_pos(nl, len, target)
                        };
                        IndexStep::Landed(target, pos)
                    }
                    _ => IndexStep::Short(nlines, len),
                }
            }
        };
        match step {
            IndexStep::Stay(line_no) => {
                self.lines.index_line = line_no;
                self.lines.line_no = u32::try_from(line_no).unwrap_or(u32::MAX);
                Ok(())
            }
            IndexStep::Missing(line_no) => {
                self.lines.index_line = line_no;
                self.lines.eof_counted = true;
                self.lines.line_no = u32::try_from(line_no.saturating_add(1)).unwrap_or(u32::MAX);
                Err(error::ParseError::IncompleteFrame)
            }
            IndexStep::Landed(line_no, pos) => {
                self.lines.index_line = line_no;
                self.lines.line_no = u32::try_from(line_no).unwrap_or(u32::MAX);
                self.lines.pos = pos;
                Ok(())
            }
            IndexStep::Short(line_no, pos) => {
                self.lines.index_line = line_no;
                self.lines.eof_counted = true;
                self.lines.line_no = u32::try_from(line_no.saturating_add(1)).unwrap_or(u32::MAX);
                self.lines.pos = pos;
                Err(error::ParseError::IncompleteFrame)
            }
        }
    }

    /// One line from the shared cursor (same as full-parse path).
    fn read_line_str(&mut self) -> Option<&'a str> {
        self.lines.clear_peek();
        self.lines.next_line()
    }

    /// A blank line, then only whitespace, is not a section (CON-frame.5).
    fn at_blank_separator(&self) -> Option<bool> {
        let rest = &self.lines.bytes[self.lines.pos..];
        if rest.is_empty() {
            return None;
        }
        let (line, after) = split_raw_line(rest)?;
        if !is_blank_line(line) {
            return Some(false);
        }
        if after.iter().all(|b| b.is_ascii_whitespace()) {
            return None;
        }
        Some(true)
    }

    fn section_line<'b>(&'b mut self, name: &str) -> Result<&'b str, error::ParseError> {
        match self.read_line_str() {
            Some(line) => Ok(line),
            None => Err(self
                .lines
                .prefer_utf8(error::ParseError::IncompleteSection(name.to_string()))),
        }
    }

    /// Consume one section block the full parser would consume.
    ///
    /// `exact` selects [`crate::parser::labels_equal`] against
    /// `{name} of Component N`. Otherwise the label is a prefix, which is
    /// what the reserved-section parsers check.
    fn consume_section_block(
        &mut self,
        header: &types::FrameHeader,
        name: &str,
        prefix: &str,
        exact: bool,
        end: Option<usize>,
    ) -> Result<(), error::ParseError> {
        let missing = || error::ParseError::IncompleteSection(name.to_string());
        let blank = self.section_line(name)?;
        if !blank.trim().is_empty() {
            return Err(missing());
        }
        for (type_idx, &rows) in header.natms_per_type.iter().enumerate() {
            let _symbol = self.section_line(name)?;
            let label = self.section_line(name)?;
            let ok = if exact {
                let expected = format!("{name} of Component {}", type_idx + 1);
                crate::parser::labels_equal(label, &expected)
            } else {
                crate::parser::label_has_prefix(label, prefix)
            };
            if !ok {
                return Err(missing());
            }
            self.advance_lines_to(rows, end).map_err(|_| missing())?;
        }
        Ok(())
    }

    /// True when `after` is a complete legacy velocity block.
    /// A prefix that ends mid-block sets [`MemchrLines::need_more`] and
    /// does not open. A bad line does not open either.
    fn legacy_probe_opens(&mut self, after: &[u8], counts: &[usize]) -> bool {
        match crate::parser::legacy_velocity_block(after, counts) {
            crate::parser::LegacyVelocity::Opens => true,
            crate::parser::LegacyVelocity::Truncated => {
                if !self.lines.input_complete {
                    self.lines.need_more = true;
                }
                false
            }
            _ => false,
        }
    }

    /// Legacy velocity block: only a blank that begins a velocity label.
    /// Anything else is the next frame, left for the following skip.
    fn skip_legacy_velocity(
        &mut self,
        header: &types::FrameHeader,
        end: Option<usize>,
    ) -> Result<(), error::ParseError> {
        if self.at_blank_separator().is_none() {
            return Ok(());
        }
        let rest = &self.lines.bytes[self.lines.pos..];
        let Some((_, after)) = split_raw_line(rest) else {
            return Ok(());
        };
        if !self.legacy_probe_opens(after, &header.natms_per_type) {
            return Ok(());
        }
        self.consume_section_block(header, "velocities", "Velocities of Component", false, end)
    }

    /// Skip the sections [`crate::parser::parse_declared_sections`] would read.
    ///
    /// A blank symbol line fails CON-section.4 for every declared section.
    /// An undeclared block after `sections: []` is the next frame, not a
    /// section this frame owns.
    fn skip_declared_sections(
        &mut self,
        header: &types::FrameHeader,
        end: Option<usize>,
    ) -> Result<(), error::ParseError> {
        if !header.sections_declared && header.sections.is_empty() {
            return self.skip_legacy_velocity(header, end);
        }
        for name in &header.sections {
            if let Some(prefix) = crate::parser::reserved_section_label_prefix(name) {
                if self.at_blank_separator() != Some(true) {
                    return Err(error::ParseError::IncompleteSection(name.clone()));
                }
                self.consume_section_block(header, name, prefix, true, end)?;
                continue;
            }
            let newer = crate::parser::frame_minor(header)
                > crate::parser::implemented_minor(header.spec_version);
            if newer && crate::parser::section_row_arity(header, name).is_some() {
                if self.at_blank_separator() != Some(true) {
                    return Err(error::ParseError::IncompleteSection(name.clone()));
                }
                self.consume_section_block(header, name, "", true, end)?;
                continue;
            }
            return Err(error::ParseError::UnknownSection(name.clone()));
        }
        Ok(())
    }

    /// memchr-backed equivalent of [`Self::forward`]. Skips the next
    /// frame without fully parsing its atom data. Shares the same line
    /// cursor as [`Iterator::next`], so skip and full parse interleave safely.
    pub fn forward_fast(&mut self) -> Option<Result<(), error::ParseError>> {
        self.forward_fast_to(None)
    }

    /// [`Self::forward_fast`] for a frame expected to end at byte `end`.
    ///
    /// The result and the new position are the same as without `end`.
    /// Line blocks that end exactly at `end` are counted, not searched.
    #[inline(always)]
    pub(crate) fn forward_fast_to(
        &mut self,
        end: Option<usize>,
    ) -> Option<Result<(), error::ParseError>> {
        self.lines.clear_peek();
        if self.lines.pos >= self.lines.bytes.len() {
            return None;
        }
        // Line 1, then line 2. The section list on line 2 decides whether a
        // following blank is a section or the next frame. Skipping six lines
        // without reading that list was the thread split: the scan and the
        // parser ended the frame at different bytes.
        // CON-file.2: no frame may begin with U+FEFF. The full parse
        // rejects it, and a skip of the same frame must too.
        let line1 = match self.read_line_str() {
            Some(line) => line,
            None => return Some(Err(error::ParseError::IncompleteHeader)),
        };
        if line1.starts_with('\u{feff}') {
            return Some(Err(error::ParseError::ValidationError(
                "frame begins with a byte-order mark".into(),
            )));
        }
        let line2 = match self.read_line_str() {
            Some(line) => line.to_string(),
            None => return Some(Err(error::ParseError::IncompleteHeader)),
        };
        let sections = match section_plan(&line2) {
            Ok(plan) => plan,
            Err(err) => return Some(Err(err)),
        };
        if let Err(e) = self.advance_lines(4) {
            return Some(Err(e));
        }
        // Line 7: natm_types.
        let natm_types: usize = match self.read_line_str() {
            Some(line) => match crate::parser::parse_count_line(line, 1) {
                Ok(v) => v[0],
                Err(e) => return Some(Err(e)),
            },
            None => return Some(Err(error::ParseError::IncompleteHeader)),
        };
        if natm_types == 0 {
            // Lines 8 and 9 are whitespace, or absent at EOF. Do not scan
            // for coordinates or a legacy velocity block (CON-count.1).
            // A prefix that stops on the count newline, or on the first
            // blank, has not seen both lines. Hold that frame.
            return match crate::parser::read_zero_atom_tail(|| self.read_line_str()) {
                Ok(()) => {
                    self.hold_open_zero_atom_tail();
                    self.follows_legacy_frame = matches!(sections, SectionPlan::Legacy);
                    self.note_skipped_frame()
                }
                Err(e) => Some(Err(e)),
            };
        }
        // Line 8: natms_per_type.
        let natms_per_type: Vec<usize> = match self.read_line_str() {
            Some(line) => match crate::parser::parse_count_line(line, natm_types) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            },
            None => return Some(Err(error::ParseError::IncompleteHeader)),
        };
        if natms_per_type.contains(&0) {
            return Some(Err(error::ParseError::InvalidCount(
                "each per-type count must be >= 1".into(),
            )));
        }
        // Line 9: masses_per_type, consumed.
        if let Err(e) = self.advance_lines(1) {
            return Some(Err(e));
        }
        // A block longer than `usize::MAX` lines never fits the buffer, so a
        // saturated length ends in `IncompleteFrame` as the exact one would.
        let total_atoms = natms_per_type
            .iter()
            .fold(0usize, |sum, &n| sum.saturating_add(n));
        let coord_block_lines = total_atoms.saturating_add(natm_types.saturating_mul(2));
        if let Err(e) = self.advance_lines_to(coord_block_lines, end) {
            return Some(Err(e));
        }
        // Sections the full parser will read. A declared list, including an
        // empty one, is not the legacy velocity probe (CON-frame.7).
        self.lines.clear_peek();
        match sections {
            SectionPlan::Legacy => {
                // One legacy block. A second blank is the next frame.
                // A short block is the next frame, not a section of this one.
                if let Err(err) =
                    self.legacy_velocity_block(end, coord_block_lines, &natms_per_type)
                {
                    return Some(Err(err));
                }
            }
            SectionPlan::Declared(n) => {
                for _ in 0..n {
                    // A short window and a short section are the same skip
                    // error. Calling `next` here would turn a window that
                    // still needs bytes into a hard error. The span parser
                    // reports the verdict once the whole frame is in hand.
                    if let Err(err) = self.skip_declared_section(end, coord_block_lines) {
                        return Some(Err(err));
                    }
                }
            }
        }
        self.follows_legacy_frame = matches!(sections, SectionPlan::Legacy);
        self.note_skipped_frame()
    }

    /// Consume one legacy velocity block when the blank opens one.
    ///
    /// `Ok(false)` leaves the cursor where it was: the blank is line 1 of
    /// the next frame, or a whitespace tail. A block that opens and then
    /// runs out of rows is `IncompleteFrame`, the same error as a full parse.
    fn legacy_velocity_block(
        &mut self,
        end: Option<usize>,
        block_lines: usize,
        counts: &[usize],
    ) -> Result<bool, error::ParseError> {
        let rest = &self.lines.bytes[self.lines.pos..];
        if rest.is_empty() {
            return Ok(false);
        }
        let next_eol = memchr::memchr(b'\n', rest);
        let line = match next_eol {
            Some(pos) => &rest[..pos],
            None => rest,
        };
        if !is_blank_line(line) {
            return Ok(false);
        }
        let after = match next_eol {
            Some(pos) => &rest[pos + 1..],
            None => &[][..],
        };
        if after.iter().all(|b| b.is_ascii_whitespace()) {
            self.lines.pos = self.lines.bytes.len();
            return Ok(false);
        }
        if !self.legacy_probe_opens(after, counts) {
            return Ok(false);
        }
        self.lines.pos += next_eol.map(|p| p + 1).unwrap_or(rest.len());
        self.lines.line_no = self.lines.line_no.saturating_add(1);
        self.advance_lines_to(block_lines, end)?;
        Ok(true)
    }

    /// One declared section: the separator blank, then the same number of
    /// lines as a coordinate block. A blank symbol line still counts
    /// (CON-section.23). The full parse checks the label and the rows.
    fn skip_declared_section(
        &mut self,
        end: Option<usize>,
        block_lines: usize,
    ) -> Result<(), error::ParseError> {
        let rest = &self.lines.bytes[self.lines.pos..];
        if rest.is_empty() {
            return Err(error::ParseError::IncompleteSection("section".into()));
        }
        let next_eol = memchr::memchr(b'\n', rest);
        let line = match next_eol {
            Some(pos) => &rest[..pos],
            None => rest,
        };
        if !is_blank_line(line) {
            return Err(error::ParseError::IncompleteSection("section".into()));
        }
        let after = match next_eol {
            Some(pos) => &rest[pos + 1..],
            None => &[][..],
        };
        if after.iter().all(|b| b.is_ascii_whitespace()) {
            return Err(error::ParseError::IncompleteSection("section".into()));
        }
        self.lines.pos += next_eol.map(|p| p + 1).unwrap_or(rest.len());
        self.lines.line_no = self.lines.line_no.saturating_add(1);
        self.advance_lines_to(block_lines, end)
    }

    /// Boundary scan for the parallel reader.
    ///
    /// [`Self::forward_fast`] skips six header lines and then any blank that
    /// looks like a section. This scan reads the sections list the parser
    /// reads, so an undeclared tail stays the next frame.
    fn scan_declared_frame(&mut self, end: Option<usize>) -> Option<Result<(), error::ParseError>> {
        self.lines.clear_peek();
        if self.lines.pos >= self.lines.bytes.len() {
            return None;
        }
        // A header the parser rejects, such as a non-finite box length, is
        // still a frame the line skip can walk past. Falling back keeps the
        // later frames in the boundary list.
        let saved = (
            self.lines.pos,
            self.lines.line_no,
            self.lines.index_line,
            self.lines.utf8_bad,
            self.lines.eof_counted,
        );
        // The header parse is the same one `next` uses, so a declared
        // `sections` list, including an empty one, is known before the
        // coordinate skip. Skipping those lines wholesale treated every
        // blank-plus-label tail as a section of this frame.
        let header = match crate::parser::parse_frame_header_inner(&mut self.lines) {
            Ok(header) => header,
            Err(_) => {
                self.lines.pos = saved.0;
                self.lines.line_no = saved.1;
                self.lines.index_line = saved.2;
                self.lines.utf8_bad = saved.3;
                self.lines.eof_counted = saved.4;
                self.lines.clear_peek();
                return self.forward_fast_to(end);
            }
        };
        if header.natm_types == 0 {
            self.hold_open_zero_atom_tail();
            self.follows_legacy_frame = !header.sections_declared;
            return self.note_skipped_frame();
        }
        // A block longer than `usize::MAX` lines never fits the buffer, so a
        // saturated length ends in `IncompleteFrame` as the exact one would.
        let total_atoms = header
            .natms_per_type
            .iter()
            .fold(0usize, |sum, &n| sum.saturating_add(n));
        let coord_block_lines = total_atoms.saturating_add(header.natm_types.saturating_mul(2));
        if let Err(e) = self.advance_lines_to(coord_block_lines, end) {
            return Some(Err(e));
        }
        self.lines.clear_peek();
        if let Err(e) = self.skip_declared_sections(&header, end) {
            return Some(Err(e));
        }
        self.follows_legacy_frame = !header.sections_declared;
        self.note_skipped_frame()
    }

    /// Skips the next frame without fully parsing its atomic data.
    ///
    /// This is more efficient than `next()` if you only need to advance the
    /// iterator. It reads the frame's header to determine how many lines to skip,
    /// including any velocity section if present.
    ///
    /// # Returns
    ///
    /// * `Some(Ok(()))` on a successful skip.
    /// * `Some(Err(ParseError::...))` if there's an error parsing the header.
    /// * `None` if the iterator is already at the end.
    pub fn forward(&mut self) -> Option<Result<(), error::ParseError>> {
        // Prefer the shared memchr skip path (same cursor as full parse).
        self.forward_fast()
    }

    /// Byte offset of the next frame start in the buffer passed to [`Self::new`].
    pub fn byte_pos(&self) -> usize {
        self.lines.pos
    }

    /// Skip `n` frames without parsing atom data. Returns how many were skipped.
    /// Named `skip_frames` so it does not collide with [`Iterator::skip`].
    pub fn skip_frames(&mut self, n: usize) -> Result<usize, error::ParseError> {
        self.skip_frames_counted(n).map_err(|(_, err)| err)
    }

    /// Like [`Self::skip_frames`]. The error's first field is how many frames
    /// were skipped before the failure, which is the 0-based index of the
    /// failing frame when the iterator started at frame 0.
    pub(crate) fn skip_frames_counted(
        &mut self,
        n: usize,
    ) -> Result<usize, (usize, error::ParseError)> {
        let mut skipped = 0usize;
        for _ in 0..n {
            match self.forward() {
                None => break,
                Some(Err(e)) => return Err((skipped, e)),
                Some(Ok(())) => skipped += 1,
            }
        }
        Ok(skipped)
    }

    /// Next frame plus the exact substring of the buffer passed to [`Self::new`].
    ///
    /// **Corpus ingest contract:** successive successful spans from the same
    /// `file_contents` are contiguous (`end` of frame *i* equals `start` of frame
    /// *i+1*) and, for a buffer that is only multi-frame CON (no prefix garbage),
    /// concatenating all spans reproduces the trajectory text. Campaign stores
    /// (`readcon-db`) must persist these spans as authoritative blobs—do not
    /// re-serialize on the hot ingest path unless the caller supplied in-memory
    /// [`types::ConFrame`] values without source text.
    ///
    /// See also [`crate::index_proj::frame_byte_spans`] and
    /// [`crate::index_proj::spans_cover_buffer`].
    pub fn next_with_raw_span(
        &mut self,
        file_contents: &'a str,
    ) -> Option<Result<(types::ConFrame, &'a str), error::ParseError>> {
        let base = file_contents.as_ptr() as usize;
        let start = {
            let line = self.lines.peek_line()?;
            line.as_ptr() as usize - base
        };
        let frame = match self.next()? {
            Ok(f) => f,
            Err(e) => return Some(Err(e)),
        };
        let end = match self.lines.peek_line() {
            Some(line) => line.as_ptr() as usize - base,
            None => file_contents.len(),
        };
        debug_assert!(end >= start && end <= file_contents.len());
        Some(Ok((frame, &file_contents[start..end])))
    }

    /// [`Iterator::next`] plus the byte offset where the frame ends.
    pub(crate) fn next_with_end(
        &mut self,
    ) -> Option<Result<(types::ConFrame, usize), error::ParseError>> {
        let frame = match self.next()? {
            Ok(f) => f,
            Err(e) => return Some(Err(e)),
        };
        let end = match self.lines.peek_line() {
            Some(line) => line.as_ptr() as usize - self.lines.bytes.as_ptr() as usize,
            None => self.lines.pos,
        };
        Some(Ok((frame, end)))
    }

    /// `forward` reads two header lines and then skips four more. Fewer
    /// than six lines from the frame start to EOF is that same
    /// `IncompleteFrame` for a legacy tail. A metadata header whose cell
    /// token is already bad stays `InvalidNumberFormat`.
    fn truncated_header_number(&self, frame_start: usize, err: &error::ParseError) -> bool {
        if !matches!(err, error::ParseError::InvalidNumberFormat(_)) {
            return false;
        }
        let bytes = self.lines.bytes;
        let rest = &bytes[frame_start.min(bytes.len())..];
        let mut newlines = 0usize;
        for byte in rest {
            if *byte == b'\n' {
                newlines += 1;
                if newlines >= 6 {
                    return false;
                }
            }
        }
        let tail = usize::from(rest.last().is_some_and(|byte| *byte != b'\n'));
        newlines + tail < 6
    }

    /// Line 2 of the frame at `frame_start` opens with `{`.
    /// That is a metadata header, not a legacy velocity tail.
    fn line2_opens_metadata(&self, frame_start: usize) -> bool {
        let rest = self.lines.bytes.get(frame_start..).unwrap_or(b"");
        let Some(i) = memchr::memchr(b'\n', rest) else {
            return false;
        };
        let mut line = &rest[i + 1..];
        if let Some(j) = memchr::memchr(b'\n', line) {
            line = &line[..j];
        }
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        while line.first().is_some_and(|b| matches!(b, b' ' | b'\t')) {
            line = &line[1..];
        }
        line.first() == Some(&b'{')
    }

    /// Line 1 of the frame at `frame_start` is blank.
    ///
    /// A legacy tail is the blank that did not open a velocity block.
    fn frame_opens_blank(&self, frame_start: usize) -> bool {
        let rest = self.lines.bytes.get(frame_start..).unwrap_or(b"");
        let mut line = match memchr::memchr(b'\n', rest) {
            Some(i) => &rest[..i],
            None => rest,
        };
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        is_blank_line(line)
    }

    /// `InvalidNumberFormat` at EOF is `IncompleteFrame` only for a short
    /// legacy velocity tail. A finished bad cell stays a bad number.
    fn legacy_tail_at_eof(&self, frame_start: usize, err: &error::ParseError) -> bool {
        self.lines.input_complete
            && self.buffer_reaches_eof
            && self.follows_legacy_frame
            && self.truncated_header_number(frame_start, err)
            && !self.line2_opens_metadata(frame_start)
            && self.frame_opens_blank(frame_start)
    }
}

impl<'a> Iterator for ConFrameIterator<'a> {
    /// The type of item yielded by the iterator.
    ///
    /// Each item is a `Result` that contains a successfully parsed `ConFrame` or a
    /// `ParseError` if the frame's data is malformed.
    type Item = Result<types::ConFrame, error::ParseError>;

    /// Advances the iterator and attempts to parse the next frame.
    ///
    /// This method will return `None` only when there are no more lines to consume.
    /// If there are lines but they do not form a complete frame, it will return
    /// `Some(Err(ParseError::...))`. Invalid UTF-8 is a validation error, not
    /// the end of the stream.
    fn next(&mut self) -> Option<Self::Item> {
        // A line rejected earlier in this cursor (for example while probing
        // for a velocity block) must not be reported as a clean EOF.
        if let Some(err) = self.lines.utf8_error() {
            return Some(Err(err));
        }
        // Trailing whitespace after the last complete frame is not a frame
        // (CON-frame.1, D2). An empty line that is followed by more text is
        // line 1 of the next frame (CON-frame.7).
        if self.lines.remainder_is_whitespace() {
            if let Some(err) = self.lines.utf8_error() {
                return Some(Err(err));
            }
            while self.lines.next_line().is_some() {}
            return None;
        }
        if let Some(err) = self.lines.utf8_error() {
            return Some(Err(err));
        }
        // Otherwise, attempt to parse the next frame from the available lines.
        // A peek of line 1 has already counted that line. The origin is the
        // line before the frame, so the metadata line is origin + 2.
        self.frame_origin = match self.lines.peeked {
            Some(_) => self.lines.line_no().saturating_sub(1),
            None => self.lines.line_no(),
        };
        // A zero-atom tail read on this frame must not inherit an earlier hit.
        self.lines.prefix_end = false;
        let frame_start = match self.lines.peeked {
            Some(line) => line.as_ptr() as usize - self.lines.bytes.as_ptr() as usize,
            None => self.lines.pos,
        };
        let max_rows = Some(self.lines.unread_len() / crate::parser::MIN_COORD_ROW_BYTES);
        let mut frame = match crate::parser::parse_single_frame_ls(&mut self.lines, max_rows) {
            Ok(f) => f,
            Err(e) => {
                let err = self.lines.prefer_utf8(e);
                // The bad token is already complete. While more input can
                // arrive, keep `InvalidNumberFormat` and do not ask for
                // the rest of the file. A three-line `abc` header is this
                // case. `IncompleteFrame` is only the EOF class of a short
                // legacy tail: a blank line after a frame with no `sections`
                // key. A declared list, including `sections: []`, and a
                // file that starts on the bad cell, stay `InvalidNumberFormat`
                // (`CON-num.8`, `CON-frame.9`).
                if self.legacy_tail_at_eof(frame_start, &err) {
                    return Some(Err(error::ParseError::IncompleteFrame));
                }
                return Some(Err(err));
            }
        };
        // Optional sections mutate AoS; only re-sync section SoA when needed.
        // Plain .con assembly already filled positions/ids/masses (no O(N)
        // post-scan when no velocity/force sections were applied).
        let sections = match parse_declared_sections(&mut self.lines, &mut frame) {
            Ok(n) => n,
            // A section line that failed UTF-8 makes `next_line` return
            // `None`. That must not surface as `IncompleteSection`.
            Err(e) => return Some(Err(self.lines.prefer_utf8(e))),
        };
        if sections > 0 {
            // One flat fill per section that was actually parsed. The full
            // sync walks every absent section and writes each row through
            // ArcArray uniqueness checks.
            frame.sequential_plain = false;
            frame.install_declared_section_soa();
        }
        if let Err(error) = crate::types::observe_persistent_ids(&mut self.persistent_ids, &frame) {
            return Some(Err(self.lines.prefer_utf8(error)));
        }
        if frame.header.natm_types == 0 {
            self.hold_open_zero_atom_tail();
        }
        self.follows_legacy_frame = !frame.header.sections_declared;
        self.frame_index = self.frame_index.saturating_add(1);
        Some(Ok(frame))
    }
}

#[cfg(test)]
mod aos_soa_agreement_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn iterator_vel_forces_soa_matches_aos() {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources/test/tiny_cuh2_vel_forces.con");
        let text = std::fs::read_to_string(&p).expect("fixture");
        let fr = ConFrameIterator::new(&text)
            .next()
            .expect("frame")
            .expect("parse");
        let n = fr.atom_data.len();
        assert!(n > 0);
        assert_eq!(fr.positions.nrows(), n);
        let has_vel = fr.atom_data.iter().any(|a| a.velocity().is_some());
        let has_frc = fr.atom_data.iter().any(|a| a.force().is_some());
        if has_vel {
            assert_eq!(
                fr.velocities.nrows(),
                n,
                "SoA velocities must match AoS after section parse"
            );
        }
        if has_frc {
            assert_eq!(fr.forces.nrows(), n, "SoA forces must match AoS");
        }
        for (i, a) in fr.atom_data.iter().enumerate() {
            let p = fr.positions.as_f64_row(i);
            assert_eq!(fr.xyz_at(i), p);
            if let Some(v) = a.velocity() {
                assert_eq!(v, fr.velocities.as_f64_row(i));
            }
            if let Some(f) = a.force() {
                assert_eq!(f, fr.forces.as_f64_row(i));
            }
        }
    }

    /// After SoA-primary parse, section sync must not require rewriting positions
    /// (nrows already equals N); forces SoA still filled from AoS.
    #[test]
    fn sync_skips_pos_when_nrows_matches_keeps_force_soa() {
        let p =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/test/tiny_cuh2_forces.con");
        let text = std::fs::read_to_string(&p).expect("fixture");
        let fr = ConFrameIterator::new(&text)
            .next()
            .expect("frame")
            .expect("parse");
        let n = fr.atom_data.len();
        assert_eq!(fr.positions.nrows(), n);
        assert_eq!(fr.forces.nrows(), n);
        // Snapshot first position SoA row then re-sync; coords must stay bit-identical
        // (no needless rewrite would change nothing but we still require agreement).
        let p0 = fr.positions.as_f64_row(0);
        let mut fr2 = fr.clone();
        fr2.sync_arrays_from_atom_data();
        assert_eq!(fr2.positions.as_f64_row(0), p0);
        assert_eq!(fr2.forces.nrows(), n);
        assert_eq!(
            fr2.forces.as_f64_row(0),
            fr2.atom_data[0].force().expect("force")
        );
    }

    /// Section SoA is filled from one flat buffer. Every value must match the
    /// per-atom tail, including past a small-vector boundary.
    #[test]
    fn declared_sections_soa_matches_every_atom() {
        let n = 400;
        let mut text = String::new();
        text.push_str("soa fill\n");
        text.push_str(
            "{\"con_spec_version\":2,\"sections\":[\"velocities\",\"forces\",\"energies\"]}\n",
        );
        text.push_str("10.0 10.0 10.0\n90.0 90.0 90.0\n0 0\n0 0 0\n1\n");
        text.push_str(&format!("{n}\n63.546\nCu\nCoordinates of Component 1\n"));
        for i in 0..n {
            let x = (i as f64) * 0.125 - 3.5;
            let y = (i as f64) * -0.05 + 1.0;
            let z = (i % 17) as f64 * 0.333;
            text.push_str(&format!("{x:.8} {y:.8} {z:.8} 0 {i}\n"));
        }
        text.push_str("\nCu\nVelocities of Component 1\n");
        for i in 0..n {
            let vx = (i as f64) * 1.0e-4 - 0.02;
            let vy = ((i * 3) % 11) as f64 * -1.0e-3;
            let vz = rgsafemath_core::sin_certified(i as f64) * 0.01;
            text.push_str(&format!("{vx:.8} {vy:.8} {vz:.8} 0 {i}\n"));
        }
        text.push_str("\nCu\nForces of Component 1\n");
        for i in 0..n {
            let fx = (i as f64) * 0.01;
            let fy = -fx / 2.0;
            let fz = (i % 5) as f64;
            text.push_str(&format!("{fx:.8} {fy:.8} {fz:.8} 0 {i}\n"));
        }
        text.push_str("\nCu\nEnergies of Component 1\n");
        for i in 0..n {
            let e = (i as f64) * 0.02 - 4.0;
            text.push_str(&format!("{e:.8} 0 {i}\n"));
        }
        let frame = ConFrameIterator::new(&text)
            .next()
            .expect("frame")
            .expect("parse");
        assert_eq!(frame.atom_data.len(), n);
        assert_eq!(frame.velocities.nrows(), n);
        assert_eq!(frame.forces.nrows(), n);
        assert_eq!(frame.atom_energies.len(), n);
        assert_eq!(frame.positions.nrows(), n);
        assert!(frame.magmoms.nrows() == 0);
        for i in 0..n {
            let atom = &frame.atom_data[i];
            let pos = frame.positions.as_f64_row(i);
            assert_eq!(pos, frame.xyz_at(i));
            let vel = atom.velocity().unwrap();
            let soa_v = frame.velocities.as_f64_row(i);
            assert_eq!(soa_v[0].to_bits(), vel[0].to_bits());
            assert_eq!(soa_v[1].to_bits(), vel[1].to_bits());
            assert_eq!(soa_v[2].to_bits(), vel[2].to_bits());
            let frc = atom.force().unwrap();
            let soa_f = frame.forces.as_f64_row(i);
            assert_eq!(soa_f[0].to_bits(), frc[0].to_bits());
            assert_eq!(soa_f[1].to_bits(), frc[1].to_bits());
            assert_eq!(soa_f[2].to_bits(), frc[2].to_bits());
            assert_eq!(
                frame.atom_energies.get_f64(i).to_bits(),
                atom.energy().unwrap().to_bits()
            );
            assert_eq!(frame.atom_ids[i], atom.atom_id);
        }
    }
}

/// Reads all frames from a file.
///
/// A plain file is parsed from a window on the calling thread, so the
/// file is not resident together with the finished frames. Compressed
/// input is read into one buffer. A worker pool runs only when
/// [`read_all_frames_with_threads`] is asked for two or more threads.
pub fn read_all_frames(path: &Path) -> Result<Vec<types::ConFrame>, Box<dyn std::error::Error>> {
    read_all_frames_with_threads(path, None)
}

/// Collect every frame from `text`.
///
/// `None`, `Some(0)`, and `Some(1)` parse on the calling thread.
/// `Some(n)` with `n >= 2` uses a Rayon pool of that size when the
/// `parallel` feature is on. Builds without `parallel` always parse
/// sequentially.
///
/// ```
/// use readcon_core::iterators::frames_from_text;
/// let text = include_str!("../resources/test/tiny_multi_cuh2.con");
/// let one = frames_from_text(text, Some(1)).unwrap();
/// let pool = frames_from_text(text, Some(2)).unwrap();
/// assert_eq!(one.len(), pool.len());
/// assert!(one.len() >= 2);
/// ```
pub fn frames_from_text(
    text: &str,
    num_threads: Option<usize>,
) -> Result<Vec<types::ConFrame>, error::ParseError> {
    #[cfg(feature = "parallel")]
    {
        if let Some(n) = num_threads.filter(|n| *n >= 2) {
            // The phased path finishes the slots on the same pool. A
            // serial move of every frame was a growing tail once a worker
            // owned tens of thousands of frames.
            return Ok(frames_from_bytes_phased(text.as_bytes(), Some(n))?.frames);
        }
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = num_threads;
    }
    ConFrameIterator::new(text).collect()
}

/// Like [`read_all_frames`], with an explicit worker count.
///
/// `None`, `Some(0)`, and `Some(1)` parse on the calling thread.
/// `Some(n)` with `n >= 2` pins a Rayon pool when `parallel` is on.
///
/// A parse failure is the [`error::LocatedParseError`] from that parse.
/// Its line is the cursor that failed and its frame is the 0-based index.
/// The path is not opened again.
///
/// One thread reads a plain file in windows. Two or more threads map
/// the file. Compressed input is read into one buffer.
pub fn read_all_frames_with_threads(
    path: &Path,
    num_threads: Option<usize>,
) -> Result<Vec<types::ConFrame>, Box<dyn std::error::Error>> {
    if matches!(num_threads, Some(n) if n >= 2) {
        let bytes = crate::compression::read_bytes_owned(path)?;
        return Ok(frames_from_bytes_located(bytes.as_slice(), num_threads)?);
    }
    stream_frames(path).map_err(public_load_error)
}

fn public_load_error(err: LoadError) -> Box<dyn std::error::Error> {
    match err {
        LoadError::Parse(located) => Box::new(located),
        other => Box::new(other),
    }
}

/// Read plain text in windows and parse each complete frame before the next
/// window. The window is a few mebibytes, so the file is not resident with
/// the finished frames. Gzip and zstd are inflated into one buffer.
///
/// A regular file is opened again for that inflate. A plain file and a pipe
/// are not: the magic bytes stay on the handle that read them.
fn stream_frames(path: &Path) -> Result<Vec<types::ConFrame>, LoadError> {
    crate::fsclass::retry_stale(load_is_stale, || stream_frames_once(path))
}

fn load_is_stale(err: &LoadError) -> bool {
    matches!(err, LoadError::Io(err) if crate::fsclass::is_stale(err))
}

fn stream_frames_once(path: &Path) -> Result<Vec<types::ConFrame>, LoadError> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(LoadError::Io)?;
    let sniff = crate::compression::probe_magic(&mut file).map_err(LoadError::Io)?;
    let compression = crate::compression::detect_compression(sniff.bytes());
    if matches!(compression, crate::compression::Compression::None) {
        // A length of 0 is not a pipe. `/proc/self/auxv` is a regular
        // file, reports that length, and still holds bytes. Pipe-ness
        // is the file type. A missing type stays a pipe, matching the
        // old length-0 fallback.
        let meta = file.metadata();
        let (file_len, pipe) = match &meta {
            Ok(meta) => (meta.len(), !meta.file_type().is_file()),
            Err(_) => (0, true),
        };
        // A modest plain file stays mapped, the same way the coordinate
        // read does. Copying it into a buffer first was a visible share of
        // a million-atom frame read. The windowed reader stays for a long
        // trajectory so the text is not resident beside every frame.
        // 128 MiB covers a million-atom frame with velocities and forces.
        // The 100k-frame, 32-atom trajectory is larger and stays on the window.
        // macOS reports the bytes queued in a pipe reached through
        // `/dev/fd` as its length, so a pipe never takes this reopen.
        if reopen_plain_file(file_len, pipe)
            && let Ok(meta) = &meta
        {
            let source = crate::compression::rest_of_file(file, sniff.bytes(), meta)
                .map_err(LoadError::Io)?;
            return frames_from_bytes_located(source.as_slice(), Some(1)).map_err(LoadError::Parse);
        }
        // The sniff hit end of file before four bytes. That is the whole
        // pipe, and only a pipe. A regular file is not selected by a
        // length of 0. The pipe uses the one-buffer parser for every
        // one of those bytes.
        if pipe && sniff.saw_eof && !sniff.bytes().is_empty() && sniff.bytes().len() < 4 {
            return frames_from_short_pipe(sniff.bytes());
        }
        return stream_reader(&mut file, sniff.bytes(), file_len, 8 << 20, pipe);
    }
    if crate::compression::handle_is_seekable(&mut file) {
        drop(file);
        // Indexed members inflate straight into one buffer. The plain bytes
        // are parsed in place, so a gzip file is not copied into a `String`.
        let bytes = crate::compression::read_file_bytes(path).map_err(load_error_from_box)?;
        return parse_inflated(&bytes);
    }
    let mut compressed = sniff.bytes().to_vec();
    file.read_to_end(&mut compressed).map_err(LoadError::Io)?;
    let plain = crate::compression::inflate_owned(compressed).map_err(load_error_from_box)?;
    parse_inflated(&plain)
}

/// A plain path is opened again only for a regular file in this window.
///
/// The window is 128 MiB. A pipe stays on the handle that took the probe,
/// including a pipe that reports a length.
pub(crate) const PLAIN_FILE_REOPEN_MAX: u64 = 128 * 1024 * 1024;

#[inline(always)]
fn reopen_plain_file(file_len: u64, pipe: bool) -> bool {
    !pipe && file_len > 0 && file_len <= PLAIN_FILE_REOPEN_MAX
}

fn parse_inflated(bytes: &[u8]) -> Result<Vec<types::ConFrame>, LoadError> {
    let budget = crate::compression::decode_thread_budget();
    let threads = if budget >= 2 { Some(budget) } else { Some(1) };
    frames_from_bytes_located(bytes, threads).map_err(LoadError::Parse)
}

/// Whole pipe, shorter than the magic probe.
///
/// A regular file of this size is one buffer. The window reader is a
/// different decision: a hard error in the valid prefix can hide a
/// trailing byte that is not UTF-8.
fn frames_from_short_pipe(bytes: &[u8]) -> Result<Vec<types::ConFrame>, LoadError> {
    frames_from_bytes_located(bytes, Some(1)).map_err(LoadError::Parse)
}

/// Decode `bytes`.
///
/// `pipe` is set for a pipe or other non-file. A pipe then uses
/// [`plain_window_error`], so its class matches a one-buffer file.
/// A regular file returns the raw UTF-8 error, including a file whose
/// reported length is 0. At end of that file, a hard error in the
/// valid prefix still wins.
fn utf8_text(
    bytes: &[u8],
    eof: bool,
    line_base: u32,
    frame_base: u64,
    pipe: bool,
) -> Result<&str, LoadError> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(err) if pipe => Err(plain_window_error(bytes, eof, err, line_base, frame_base)),
        Err(err) if eof => earlier_parse_or_utf8(bytes, err),
        Err(err) => Err(LoadError::Utf8(err)),
    }
}

/// At end of a regular file, a hard error in the valid prefix wins.
///
/// A frame cut off by the bad byte stays the raw UTF-8 error. A finished
/// frame that already failed is the error to keep.
fn earlier_parse_or_utf8(bytes: &[u8], err: std::str::Utf8Error) -> Result<&str, LoadError> {
    let valid = err.valid_up_to();
    if valid > 0
        && let Ok(prefix) = std::str::from_utf8(&bytes[..valid])
        && let Err(located) = frames_from_text_located(prefix, Some(1))
        && !error_needs_more_input(&located.error)
    {
        return Err(LoadError::Parse(located));
    }
    Err(LoadError::Utf8(err))
}

fn error_needs_more_input(error: &error::ParseError) -> bool {
    matches!(
        error,
        error::ParseError::IncompleteHeader
            | error::ParseError::IncompleteFrame
            | error::ParseError::IncompleteVelocitySection
            | error::ParseError::IncompleteForceSection
            | error::ParseError::IncompleteEnergySection
            | error::ParseError::IncompleteSection(_)
    )
}

/// The one-buffer parser's error for a pipe window that is not UTF-8.
///
/// Runs only for a pipe: `utf8_text` calls it when the handle is not a
/// regular file. A reported length of 0 does not select it. A regular
/// file does not call this, including a file past the one-buffer cutoff
/// and a file whose `st_size` is 0. That file keeps the raw UTF-8 error,
/// or, at end of file, a hard error already present in the valid prefix.
/// Kept cold so the large-file loop does not inline this parser.
#[cold]
#[inline(never)]
fn plain_window_error(
    bytes: &[u8],
    eof: bool,
    err: std::str::Utf8Error,
    line_base: u32,
    frame_base: u64,
) -> LoadError {
    match collect_bytes_located(bytes) {
        Err(located) if eof || !error_needs_more_input(&located.error) => {
            LoadError::Parse(shift_located(located, line_base, frame_base))
        }
        _ => LoadError::Utf8(err),
    }
}

fn shift_located(
    located: error::LocatedParseError,
    line_base: u32,
    frame_base: u64,
) -> error::LocatedParseError {
    if line_base == 0 && frame_base == 0 {
        return located;
    }
    error::LocatedParseError::new(
        located.error,
        located.line.saturating_add(line_base),
        located.frame_index.saturating_add(frame_base),
    )
}

/// Missing newline-terminated lines of a legacy velocity block whose first
/// label is already in `text`.
///
/// `None` means this prefix is not that hold. The block may still be only
/// the coordinate tail, it may already be complete, or a line may show it
/// is not velocities. The caller then reads one window, as before.
fn legacy_confirmed_shortfall(text: &str) -> Option<VelocityNeed> {
    let mut iter = ConFrameIterator::new(text);
    iter.mark_prefix();
    iter.lines.clear_peek();
    if iter.lines.pos >= iter.lines.bytes.len() {
        return None;
    }
    let line1 = iter.read_line_str()?;
    if line1.starts_with('\u{feff}') {
        return None;
    }
    let line2 = iter.read_line_str()?;
    if !matches!(section_plan(line2).ok()?, SectionPlan::Legacy) {
        return None;
    }
    iter.advance_lines(4).ok()?;
    let natm_line = iter.read_line_str()?;
    let natm_types = *crate::parser::parse_count_line(natm_line, 1)
        .ok()?
        .first()?;
    if natm_types == 0 {
        return None;
    }
    let counts = crate::parser::parse_count_line(iter.read_line_str()?, natm_types).ok()?;
    if counts.is_empty() || counts.contains(&0) {
        return None;
    }
    iter.advance_lines(1).ok()?;
    let total = counts
        .iter()
        .fold(0usize, |sum, count| sum.saturating_add(*count));
    let coord_lines = total.saturating_add(counts.len().saturating_mul(2));
    iter.advance_lines(coord_lines).ok()?;
    let base = iter.lines.pos;
    let rest = &iter.lines.bytes[base..];
    let (blank, after) = split_raw_line(rest)?;
    if !is_blank_line(blank) {
        return None;
    }
    let origin = base + (rest.len() - after.len());
    confirmed_velocity_need(after, origin, &counts)
}

enum VelocityPhase {
    Symbol,
    Label,
    Rows(usize),
}

/// Where a confirmed legacy velocity block still needs lines, and which
/// line is expected next. `at` is an index into the buffer that held `text`.
struct VelocityNeed {
    at: usize,
    comp: usize,
    phase: VelocityPhase,
    counts: Vec<usize>,
}

impl VelocityNeed {
    #[cfg(test)]
    fn missing(&self) -> usize {
        let mut missing = match self.phase {
            VelocityPhase::Symbol => 2 + self.counts[self.comp],
            VelocityPhase::Label => 1 + self.counts[self.comp],
            VelocityPhase::Rows(done) => self.counts[self.comp] - done,
        };
        for later in &self.counts[self.comp + 1..] {
            missing = missing.saturating_add(2 + *later);
        }
        missing
    }

    /// Walk newline-terminated lines that arrived after the last check.
    /// `false` means stop reading: the block is complete, or a finished
    /// line is not the velocity line this phase expects. An unfinished
    /// line stays in the buffer and the caller reads another window.
    fn take_window(&mut self, buf: &[u8], eof: bool) -> bool {
        if self.at > buf.len() {
            self.at = buf.len();
        }
        let mut rest = &buf[self.at..];
        loop {
            if rest.is_empty() {
                self.at = buf.len();
                return true;
            }
            let Some(nl) = memchr::memchr(b'\n', rest) else {
                self.at = buf.len() - rest.len();
                if !eof {
                    return true;
                }
                let Ok(line) = std::str::from_utf8(strip_cr(rest)) else {
                    return false;
                };
                return self.accept_line(line);
            };
            let raw = strip_cr(&rest[..nl]);
            let next = &rest[nl + 1..];
            let Ok(line) = std::str::from_utf8(raw) else {
                return false;
            };
            if !self.accept_line(line) {
                return false;
            }
            rest = next;
            self.at = buf.len() - rest.len();
        }
    }

    /// `true` when `line` is the velocity line this phase still expects.
    fn accept_line(&mut self, line: &str) -> bool {
        match self.phase {
            VelocityPhase::Symbol => {
                if line.trim_start().starts_with('{') {
                    return false;
                }
                self.phase = VelocityPhase::Label;
                true
            }
            VelocityPhase::Label => {
                let expected = format!("Velocities of Component {}", self.comp + 1);
                if !crate::parser::labels_equal(line, &expected) {
                    return false;
                }
                self.phase = VelocityPhase::Rows(0);
                true
            }
            VelocityPhase::Rows(done) => {
                if line.split_ascii_whitespace().count() != 5 {
                    return false;
                }
                let done = done + 1;
                if done < self.counts[self.comp] {
                    self.phase = VelocityPhase::Rows(done);
                    return true;
                }
                if self.comp + 1 < self.counts.len() {
                    self.comp += 1;
                    self.phase = VelocityPhase::Symbol;
                    return true;
                }
                false
            }
        }
    }
}

/// A newline-terminated line. A tail with no newline is not a row yet.
fn split_terminated(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let i = memchr::memchr(b'\n', bytes)?;
    Some((&bytes[..i], &bytes[i + 1..]))
}

fn confirmed_velocity_need(
    after_blank: &[u8],
    origin: usize,
    counts: &[usize],
) -> Option<VelocityNeed> {
    if counts.is_empty() {
        return None;
    }
    let mut rest = after_blank;
    let mut saw_label = false;
    let mut comp;
    let mut phase;
    for (index, &nrows) in counts.iter().enumerate() {
        comp = index;
        phase = VelocityPhase::Symbol;
        let Some((raw, next)) = split_terminated(rest) else {
            return velocity_resume(saw_label, origin, after_blank, rest, counts, comp, phase);
        };
        let Ok(symbol) = std::str::from_utf8(strip_cr(raw)) else {
            return None;
        };
        if symbol.trim_start().starts_with('{') {
            return None;
        }
        rest = next;
        phase = VelocityPhase::Label;
        let Some((raw, next)) = split_terminated(rest) else {
            return velocity_resume(saw_label, origin, after_blank, rest, counts, comp, phase);
        };
        let Ok(label) = std::str::from_utf8(strip_cr(raw)) else {
            return None;
        };
        let expected = format!("Velocities of Component {}", index + 1);
        if !crate::parser::labels_equal(label, &expected) {
            return None;
        }
        saw_label = true;
        rest = next;
        for done in 0..nrows {
            phase = VelocityPhase::Rows(done);
            let Some((raw, next)) = split_terminated(rest) else {
                return velocity_resume(true, origin, after_blank, rest, counts, comp, phase);
            };
            let Ok(row) = std::str::from_utf8(strip_cr(raw)) else {
                return None;
            };
            if row.split_ascii_whitespace().count() != 5 {
                return None;
            }
            rest = next;
        }
    }
    None
}

/// Lines still required once a velocity label has matched.
/// Before that match the next frame may not be a velocity block, so the
/// caller must not read a whole block of later frames.
fn velocity_resume(
    saw_label: bool,
    origin: usize,
    after_blank: &[u8],
    rest: &[u8],
    counts: &[usize],
    comp: usize,
    phase: VelocityPhase,
) -> Option<VelocityNeed> {
    let confirmed = matches!(phase, VelocityPhase::Rows(_)) || saw_label;
    if !confirmed {
        return None;
    }
    Some(VelocityNeed {
        at: origin + (after_blank.len() - rest.len()),
        comp,
        phase,
        counts: counts.to_vec(),
    })
}

/// An unfinished numeric token shorter than this is not final.
///
/// A short field is read to its end, so the error names the whole field,
/// as a parse of the finished line does. A longer run that cannot become
/// a number is final: the rest of that line is not read, and the error
/// names only the shortest leading part of the token that cannot become
/// a number.
pub(crate) const OPEN_DOOMED_TOKEN_MIN: usize = 256;

/// A numeric header line in `partial` whose error cannot change if that
/// line grows.
///
/// `complete` is the newline-terminated prefix. Box lengths are the third
/// line and angles are the fourth. A token that is already illegal decides
/// the error. An unfinished token decides it once the token is at least
/// [`OPEN_DOOMED_TOKEN_MIN`] bytes and cannot become a finite number or a
/// non-finite spelling. Later bytes of a decided line are not required.
pub(crate) fn decided_header_error(complete: &[u8], partial: &[u8]) -> Option<error::ParseError> {
    if partial.is_empty() || partial.last() == Some(&b'\r') {
        return None;
    }
    let complete = std::str::from_utf8(complete).ok()?;
    let partial = std::str::from_utf8(partial).ok()?;
    let field = match complete.bytes().filter(|byte| *byte == b'\n').count() {
        2 => "boxl",
        3 => "angles",
        _ => return None,
    };
    let bytes = partial.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let start = i;
        while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        let closed = i < bytes.len();
        let token = &partial[start..i];
        if closed {
            if numeric_token_is_bad(token) {
                return crate::parser::parse_cell_line(&partial[..i], field).err();
            }
        } else if token.len() >= OPEN_DOOMED_TOKEN_MIN && open_float_is_doomed(token) {
            let head = shortest_doomed_float_head(token);
            let end = start + head.len();
            return crate::parser::parse_cell_line(&partial[..end], field).err();
        } else {
            return None;
        }
    }
    None
}

fn numeric_token_is_bad(token: &str) -> bool {
    crate::parser::parse_line_of_n_f64(token, 1).is_err()
}

/// `token` cannot grow, by appending characters, into a finite float or a
/// non-finite spelling. Only a short head is inspected: a doomed head stays
/// doomed, and a long digit string is not doomed.
fn open_float_is_doomed(token: &str) -> bool {
    let end = token
        .char_indices()
        .nth(16)
        .map(|(index, _)| index)
        .unwrap_or(token.len());
    float_head_is_doomed(&token[..end])
}

fn shortest_doomed_float_head(token: &str) -> &str {
    let mut end = 0;
    for (index, ch) in token.char_indices() {
        end = index + ch.len_utf8();
        if float_head_is_doomed(&token[..end]) {
            return &token[..end];
        }
        if end >= 16 {
            break;
        }
    }
    &token[..end.max(1).min(token.len())]
}

fn float_head_is_doomed(head: &str) -> bool {
    if head.is_empty() || nonfinite_prefix(head) {
        return false;
    }
    const SUFFIXES: &[&str] = &["", "0", "1", "5", ".0", "0.0", "e1", "e+1", "e-1", "0e1"];
    for suffix in SUFFIXES {
        let trial = format!("{head}{suffix}");
        match crate::parser::parse_line_of_n_f64(&trial, 1) {
            Ok(_) | Err(error::ParseError::NonFiniteValue(_)) => return false,
            Err(_) => {}
        }
    }
    true
}

/// `head` is a leading piece of `nan`, `inf`, or `infinity`, ignoring case
/// and an optional sign. Those spellings are errors, but not this class.
fn nonfinite_prefix(head: &str) -> bool {
    let rest = head
        .strip_prefix('+')
        .or_else(|| head.strip_prefix('-'))
        .unwrap_or(head);
    if rest.is_empty() {
        return false;
    }
    let lower = rest.to_ascii_lowercase();
    ["nan", "inf", "infinity"]
        .iter()
        .any(|word| word.starts_with(&lower))
}

fn stream_reader(
    reader: &mut dyn std::io::Read,
    prefix: &[u8],
    file_len: u64,
    window: usize,
    pipe: bool,
) -> Result<Vec<types::ConFrame>, LoadError> {
    use crate::compression::read_retrying;
    let mut buf = Vec::with_capacity(window);
    buf.extend_from_slice(prefix);
    let mut frames = Vec::new();
    let mut sized = false;
    let mut line_base = 0u32;
    let mut eof = false;
    let short_read = std::cell::Cell::new(false);
    let mut read_more = |buf: &mut Vec<u8>, eof: &mut bool| -> Result<(), LoadError> {
        if *eof {
            return Ok(());
        }
        // The read after a short one, or after `buf` already holds
        // `file_len`, confirms EOF. Filling `window` first would zero
        // that span, about 8 MiB, when the read returns nothing. One
        // byte tells EOF from a longer file. A byte that arrives is
        // kept, and the rest of the window follows it.
        let mut primed = 0usize;
        let mut prime = [0u8; 1];
        let at_end =
            window > 0 && (short_read.get() || (file_len > 0 && buf.len() as u64 >= file_len));
        if at_end {
            let n = read_retrying(reader, &mut prime).map_err(LoadError::Io)?;
            if n == 0 {
                *eof = true;
                return Ok(());
            }
            primed = 1;
        }
        let start = buf.len();
        buf.resize(start + window, 0);
        if primed == 1 {
            buf[start] = prime[0];
        }
        let dest = start + primed;
        let more = if dest < start + window {
            read_retrying(reader, &mut buf[dest..]).map_err(LoadError::Io)?
        } else {
            0
        };
        let got = primed + more;
        buf.truncate(start + got);
        short_read.set(got < window);
        if got == 0 {
            *eof = true;
        }
        Ok(())
    };
    if buf.len() < window {
        read_more(&mut buf, &mut eof)?;
    }
    loop {
        if buf.is_empty() {
            break;
        }
        let end = if eof {
            buf.len()
        } else {
            match buf.iter().rposition(|byte| *byte == b'\n') {
                Some(i) => i + 1,
                None => {
                    read_more(&mut buf, &mut eof)?;
                    continue;
                }
            }
        };
        let taken = {
            let text = utf8_text(&buf[..end], eof, line_base, frames.len() as u64, pipe)?;
            take_complete_frames(text, eof, line_base, frames.len() as u64)
        };
        // A short read may already be the whole file. One more read tells
        // EOF from a prefix. That read is the one-byte probe in `read_more`.
        // A full window is not probed: a finished bad velocity row must not
        // pull the rest of the file.
        let was_short = short_read.get();
        let taken = match taken {
            Err(err) if !eof && (was_short || (file_len > 0 && buf.len() as u64 >= file_len)) => {
                let before = buf.len();
                read_more(&mut buf, &mut eof)?;
                if eof && buf.len() == before {
                    continue;
                }
                return Err(err);
            }
            other => other?,
        };
        let (parsed, consumed, held, shortfall) = {
            let text = utf8_text(&buf[..end], eof, line_base, frames.len() as u64, pipe)?;
            let (parsed, consumed, held) = taken;
            let shortfall = if consumed == 0 && !eof && held {
                legacy_confirmed_shortfall(text)
            } else {
                None
            };
            (parsed, consumed, held, shortfall)
        };
        if consumed == 0 && !eof {
            // A carriage return at the end of an unfinished box or angle
            // line may begin a CRLF pair. Read the next whole window,
            // then decide. A carriage return earlier in the line leaves
            // that decision here: a closed token stops in this window,
            // and an open token of 256 bytes stops once its leading
            // bytes are already illegal. Other lines keep the held-block
            // and known-length reads below.
            if buf[end..].ends_with(b"\r")
                && matches!(
                    buf[..end]
                        .iter()
                        .filter(|byte| **byte == b'\n')
                        .take(4)
                        .count(),
                    2 | 3
                )
            {
                read_more(&mut buf, &mut eof)?;
                continue;
            }
            // The window holds the start of one frame and nothing else.
            // Parsing again after every 8 MiB rereads that prefix. Pull
            // the rest of a single oversized frame, then parse it once.
            // A held legacy velocity block can be longer than one window.
            // Once its label has matched, read the missing rows and parse
            // that frame once. A finished line that is not a five-field
            // velocity row stops the read. Slurping would keep later frames.
            if held {
                if let Some(mut need) = shortfall {
                    while !eof {
                        let before = buf.len();
                        read_more(&mut buf, &mut eof)?;
                        if buf.len() == before {
                            if !eof {
                                eof = true;
                            }
                            break;
                        }
                        if !need.take_window(&buf, eof) {
                            break;
                        }
                    }
                } else {
                    let before = buf.len();
                    read_more(&mut buf, &mut eof)?;
                    if buf.len() == before && !eof {
                        eof = true;
                    }
                }
                continue;
            }
            // A numeric header token that cannot become a number is already
            // the error. The rest of its line is not required, so a long run
            // after the token is not read.
            if let Some(error) = decided_header_error(&buf[..end], &buf[end..]) {
                let line =
                    line_base + buf[..end].iter().filter(|byte| **byte == b'\n').count() as u32 + 1;
                return Err(LoadError::Parse(error::LocatedParseError::new(
                    error,
                    line,
                    frames.len() as u64,
                )));
            }
            if frames.is_empty() && file_len > 0 && file_len <= 512 * 1024 * 1024 {
                while !eof {
                    let before = buf.len();
                    read_more(&mut buf, &mut eof)?;
                    if buf.len() == before {
                        break;
                    }
                }
                continue;
            }
            let before = buf.len();
            read_more(&mut buf, &mut eof)?;
            if buf.len() == before && !eof {
                eof = true;
            }
            continue;
        }
        frames.extend(parsed);
        if !sized && consumed > 0 && !frames.is_empty() && file_len > 0 {
            let per = (consumed / frames.len()).max(1);
            let guess = (file_len as usize) / per + 8;
            if guess > frames.capacity() {
                frames.reserve_exact(guess - frames.len());
            }
            sized = true;
        }
        line_base += buf[..consumed]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count() as u32;
        buf.drain(..consumed);
        if buf.is_empty() && eof {
            break;
        }
        if !eof && buf.len() < window {
            read_more(&mut buf, &mut eof)?;
        }
    }
    Ok(frames)
}

#[cfg(test)]
thread_local! {
    static TAKE_COMPLETE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn take_complete_frames(
    text: &str,
    eof: bool,
    line_base: u32,
    frame_base: u64,
) -> Result<(Vec<types::ConFrame>, usize, bool), LoadError> {
    #[cfg(test)]
    TAKE_COMPLETE_CALLS.with(|calls| calls.set(calls.get().saturating_add(1)));
    let mut iter = ConFrameIterator::new(text);
    // A window that is not the end of the file is a prefix. A legacy
    // velocity block cut on that boundary is not closed yet.
    if !eof {
        iter.mark_prefix();
    }
    iter.lines.line_no = line_base;
    let mut frames = Vec::new();
    loop {
        // A finished frame may have peeked the next user line. That peek
        // moves `pos` past the line. Rewind before recording the resume point.
        iter.lines.clear_peek();
        let start = iter.lines.pos;
        if !eof && text[start..].trim().is_empty() {
            // A trailing blank line is the next frame's user line, not the
            // end of the file. Leave it for the next window.
            return Ok((frames, start, false));
        }
        match iter.next() {
            Some(Ok(frame)) => {
                // More bytes may still open the block. Do not keep the frame.
                if iter.needs_more() {
                    return Ok((frames, start, true));
                }
                frames.push(frame);
            }
            Some(Err(error)) => {
                // A complete line that is already illegal will not become
                // legal when the next window arrives. Do not read further.
                // An unfinished legacy tail still reports `need_more` from
                // the velocity probe. That hold reads one window, not the
                // rest of the file.
                if !eof && iter.needs_more() && !error_needs_more_input(&error) {
                    return Ok((frames, start, true));
                }
                if eof || !error_needs_more_input(&error) {
                    return Err(LoadError::Parse(error::LocatedParseError::new(
                        error,
                        iter.lines.line_no(),
                        frame_base + frames.len() as u64,
                    )));
                }
                return Ok((frames, start, false));
            }
            None => {
                if eof {
                    return Ok((frames, text.len(), false));
                }
                return Ok((frames, start, false));
            }
        }
    }
}

#[cfg(test)]
mod window_cut_tests {
    use super::{LoadError, frames_from_bytes, frames_from_bytes_located, stream_reader};
    use std::io::Cursor;

    fn with_velocities() -> Vec<u8> {
        b"user\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n\
Coordinates of Component 1\n0 0 0 0 0\n\nH\nVelocities of Component 1\n\
0.1 0.2 0.3 0 0\n"
            .to_vec()
    }

    fn read_window(bytes: &[u8], window: usize) -> Vec<crate::types::ConFrame> {
        let mut cur = Cursor::new(bytes);
        stream_reader(&mut cur, &[], bytes.len() as u64, window, false)
            .unwrap_or_else(|err| panic!("window {window}: {err}"))
    }

    /// A legacy velocity block cut by the window stays open until the row arrives.
    #[test]
    fn cut_legacy_block_matches_the_whole_file() {
        let bytes = with_velocities();
        let label = b"Velocities of Component 1\n";
        let label_end = bytes
            .windows(label.len())
            .position(|w| w == label)
            .expect("label")
            + label.len();
        let marker = b"\n\nH\n";
        let at = bytes
            .windows(marker.len())
            .position(|w| w == marker)
            .expect("blank");
        let blank_end = at + 2;
        let symbol_end = at + marker.len();
        assert!(blank_end < symbol_end && symbol_end < label_end && label_end < bytes.len());
        let want = frames_from_bytes(&bytes, Some(1)).expect("whole file");
        for window in [blank_end, symbol_end, label_end] {
            let got = read_window(&bytes, window);
            assert_eq!(got.len(), 1, "window {window}");
            assert!(got[0].has_velocities(), "window {window}");
            assert_eq!(
                got[0].atom_data[0].velocity(),
                want[0].atom_data[0].velocity(),
                "window {window}"
            );
        }
    }

    /// Two coordinate rows, so a cut can land on each velocity row.
    fn two_velocity_rows() -> Vec<u8> {
        b"user\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n2\n1.0\nH\n\
Coordinates of Component 1\n0 0 0 0 1\n1 0 0 0 2\n\nH\nVelocities of Component 1\n\
0.1 0.2 0.3 0 1\n0.4 0.5 0.6 0 2\n"
            .to_vec()
    }

    /// Two components, so the block is still open after the first component's row.
    fn two_components() -> Vec<u8> {
        b"user\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n2\n1 1\n1.0 12.0\nH\n\
Coordinates of Component 1\n0 0 0 0 1\nC\nCoordinates of Component 2\n1 0 0 0 2\n\n\
H\nVelocities of Component 1\n0.1 0.2 0.3 0 1\nC\nVelocities of Component 2\n\
0.4 0.5 0.6 0 2\n"
            .to_vec()
    }

    /// A blank symbol line is still the velocity block (CON-section.23).
    fn blank_symbol() -> Vec<u8> {
        b"user\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n\
Coordinates of Component 1\n0 0 0 0 0\n\n\nVelocities of Component 1\n\
0.1 0.2 0.3 0 0\n"
            .to_vec()
    }

    fn no_velocity_then_another() -> Vec<u8> {
        let one = b"user\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n\
Coordinates of Component 1\n0 0 0 0 0\n";
        let mut bytes = one.to_vec();
        bytes.extend_from_slice(one);
        bytes
    }

    /// The blank after the coordinates is line 1 of the next frame.
    fn blank_user_next_frame() -> Vec<u8> {
        let one = b"user\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n\
Coordinates of Component 1\n0 0 0 0 0\n";
        let mut bytes = one.to_vec();
        bytes.extend_from_slice(
            b"\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n\
Coordinates of Component 1\n2 0 0 0 0\n",
        );
        bytes
    }

    fn declared_sections() -> Vec<u8> {
        b"user\n{\"con_spec_version\":2,\"sections\":[\"velocities\"]}\n10 10 10\n90 90 90\n\n\n\
1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n\nH\nVelocities of Component 1\n\
0.1 0.2 0.3 0 0\n"
            .to_vec()
    }

    fn try_read(bytes: &[u8], window: usize) -> Result<Vec<crate::types::ConFrame>, String> {
        let mut cur = Cursor::new(bytes);
        stream_reader(&mut cur, &[], bytes.len() as u64, window, false)
            .map_err(|err| err.to_string())
    }

    fn try_read_prefixed(
        bytes: &[u8],
        prefix: usize,
        window: usize,
    ) -> Result<Vec<crate::types::ConFrame>, String> {
        let mut cur = Cursor::new(&bytes[prefix..]);
        stream_reader(
            &mut cur,
            &bytes[..prefix],
            bytes.len() as u64,
            window,
            false,
        )
        .map_err(|err| err.to_string())
    }

    /// Offsets just past each `\n`. A window of that size snaps on that line.
    fn newline_ends(bytes: &[u8]) -> Vec<usize> {
        bytes
            .iter()
            .enumerate()
            .filter_map(|(i, byte)| (*byte == b'\n').then_some(i + 1))
            .collect()
    }

    fn mismatches(bytes: &[u8], windows: &[usize]) -> Vec<String> {
        let want = match frames_from_bytes(bytes, Some(1)) {
            Ok(frames) => frames,
            Err(err) => return vec![format!("whole file: {err}")],
        };
        let mut bad = Vec::new();
        for &window in windows {
            match try_read(bytes, window) {
                Ok(got) if got == want => {}
                Ok(got) => bad.push(format!(
                    "window {window}: got {} frames (vel {})",
                    got.len(),
                    got.first().is_some_and(|frame| frame.has_velocities())
                )),
                Err(err) => bad.push(format!("window {window}: {err}")),
            }
        }
        bad
    }

    fn end_of(bytes: &[u8], needle: &[u8]) -> usize {
        bytes
            .windows(needle.len())
            .position(|window| window == needle)
            .expect("marker")
            + needle.len()
    }

    /// A prefix ending on the coordinate newline must keep the velocity block.
    #[test]
    fn cut_on_the_coordinate_newline_keeps_the_velocity_block() {
        let bytes = two_velocity_rows();
        let want = frames_from_bytes(&bytes, Some(1)).expect("whole file");
        assert!(want[0].has_velocities());
        let coord = end_of(&bytes, b"1 0 0 0 2\n");
        let mut bad = Vec::new();
        match try_read(&bytes, coord) {
            Ok(got) if got == want => {}
            Ok(_) => bad.push(format!("window {coord}: velocities dropped")),
            Err(err) => bad.push(format!("window {coord}: {err}")),
        }
        match try_read_prefixed(&bytes, 4, coord - 4) {
            Ok(got) if got == want => {}
            Ok(_) => bad.push(format!("prefix {}: velocities dropped", coord - 4)),
            Err(err) => bad.push(format!("prefix {}: {err}", coord - 4)),
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// Coordinate newline, opening blank, symbol, label, and each velocity row.
    #[test]
    fn legacy_cuts_before_each_velocity_row_match_the_whole_file() {
        let bytes = two_velocity_rows();
        let cuts = [
            end_of(&bytes, b"1 0 0 0 2\n"),
            end_of(&bytes, b"1 0 0 0 2\n\n"),
            end_of(&bytes, b"\n\nH\n"),
            end_of(&bytes, b"Velocities of Component 1\n"),
            end_of(&bytes, b"0.1 0.2 0.3 0 1\n"),
            end_of(&bytes, b"0.4 0.5 0.6 0 2\n"),
        ];
        assert!(cuts.windows(2).all(|pair| pair[0] < pair[1]));
        let mut bad = mismatches(&bytes, &cuts);

        let parts = two_components();
        let part_cuts = [
            end_of(&parts, b"1 0 0 0 2\n"),
            end_of(&parts, b"1 0 0 0 2\n\n"),
            end_of(&parts, b"\n\nH\n"),
            end_of(&parts, b"Velocities of Component 1\n"),
            end_of(&parts, b"0.1 0.2 0.3 0 1\n"),
            end_of(&parts, b"0.1 0.2 0.3 0 1\nC\n"),
            end_of(&parts, b"Velocities of Component 2\n"),
            end_of(&parts, b"0.4 0.5 0.6 0 2\n"),
        ];
        for item in mismatches(&parts, &part_cuts) {
            bad.push(format!("components {item}"));
        }

        let blank = blank_symbol();
        let blank_cuts = [
            end_of(&blank, b"0 0 0 0 0\n"),
            end_of(&blank, b"0 0 0 0 0\n\n"),
            end_of(&blank, b"0 0 0 0 0\n\n\n"),
            end_of(&blank, b"Velocities of Component 1\n"),
            end_of(&blank, b"0.1 0.2 0.3 0 0\n"),
        ];
        for item in mismatches(&blank, &blank_cuts) {
            bad.push(format!("blank-symbol {item}"));
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// Every newline snap matches `frames_from_bytes`, including EOF and sections.
    #[test]
    fn every_legacy_window_matches_the_whole_file() {
        let samples = [
            two_velocity_rows(),
            two_components(),
            blank_symbol(),
            {
                let mut both = two_velocity_rows();
                both.extend(two_velocity_rows());
                both
            },
            no_velocity_then_another(),
            blank_user_next_frame(),
            declared_sections(),
            b"user\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n\
Coordinates of Component 1\n0 0 0 0 0\n"
                .to_vec(),
        ];
        let mut bad = Vec::new();
        for (index, bytes) in samples.iter().enumerate() {
            for item in mismatches(bytes, &newline_ends(bytes)) {
                bad.push(format!("sample {index} {item}"));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    fn fixture(rel: &str) -> Vec<u8> {
        std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
    }

    fn crlf(bytes: &[u8]) -> Vec<u8> {
        String::from_utf8(bytes.to_vec())
            .unwrap()
            .replace('\n', "\r\n")
            .into_bytes()
    }

    fn without_final_newline(bytes: &[u8]) -> Vec<u8> {
        let mut out = bytes.to_vec();
        if out.last() == Some(&b'\n') {
            out.pop();
            if out.last() == Some(&b'\r') {
                out.pop();
            }
        }
        out
    }

    fn one_atom() -> &'static [u8] {
        b"user\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n\
Coordinates of Component 1\n0 0 0 0 0\n"
    }

    fn zero_atom_prefix(tail: &str) -> Vec<u8> {
        format!("user\n{{\"con_spec_version\":2}}\n10 10 10\n90 90 90\n\n\n0\n{tail}").into_bytes()
    }

    /// Every window size, including cuts that are not on a newline.
    fn every_window(bytes: &[u8]) -> Vec<usize> {
        (1..=bytes.len()).collect()
    }

    /// The count newline and the first blank tail line commit the frame early.
    #[test]
    fn cut_on_the_zero_atom_count_newline_keeps_the_next_frame() {
        let bytes = fixture("resources/conformance/valid/zero_atom_then_frame.con");
        assert_eq!(bytes.len(), 343);
        let bad = mismatches(&bytes, &[129, 130]);
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// Zero-atom frames match `frames_from_bytes` at every byte cut.
    ///
    /// That includes a following frame, EOF with a short tail, CRLF,
    /// a missing final newline, and declared sections.
    #[test]
    fn every_zero_atom_window_matches_the_whole_file() {
        let then_frame = fixture("resources/conformance/valid/zero_atom_then_frame.con");
        let eof = fixture("resources/conformance/valid/zero_atom_eof.con");
        let alone = fixture("resources/conformance/valid/zero_atom.con");
        let mut declared = zero_atom_prefix("\n\n");
        declared.extend(declared_sections());
        let declared_crlf = crlf(&declared);
        let mut between = one_atom().to_vec();
        between.extend(zero_atom_prefix("\n\n"));
        between.extend(one_atom());
        let spaced = format!(
            "user\n{{\"con_spec_version\":2}}\n10 10 10\n90 90 90\n\n\n0\n \n\t\n{}",
            std::str::from_utf8(one_atom()).unwrap()
        );
        let empty_sections = b"user\n{\"con_spec_version\":2,\"sections\":[]}\n\
10 10 10\n90 90 90\n\n\n0\n\n\n";
        let mut empty_then = empty_sections.to_vec();
        empty_then.extend(one_atom());
        let at_count = zero_atom_prefix("");
        let samples = [
            ("then-frame", then_frame.clone()),
            ("then-frame-crlf", crlf(&then_frame)),
            ("then-frame-no-final-nl", without_final_newline(&then_frame)),
            ("eof-short", eof.clone()),
            ("eof-short-crlf", crlf(&eof)),
            ("eof-short-no-final-nl", without_final_newline(&eof)),
            ("eof-complete", alone),
            ("eof-one-blank", zero_atom_prefix("\n")),
            ("eof-at-count", at_count.clone()),
            ("eof-no-newline", without_final_newline(&at_count)),
            ("declared-after", declared),
            ("declared-after-crlf", declared_crlf),
            ("between", between),
            ("spaced-tail", spaced.into_bytes()),
            ("empty-sections", empty_then),
        ];
        let mut bad = Vec::new();
        for (name, bytes) in samples {
            assert!(!bytes.is_empty(), "{name}");
            for item in mismatches(&bytes, &every_window(&bytes)) {
                bad.push(format!("{name} {item}"));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[test]
    fn shortfall_counts_missing_velocity_rows_only() {
        let partial = "\
user
{\"con_spec_version\":2}
10 10 10
90 90 90


1
2
1.0
H
Coordinates of Component 1
0 0 0 0 1
1 0 0 0 2

H
Velocities of Component 1
0.1 0.2 0.3 0 1
";
        assert_eq!(
            super::legacy_confirmed_shortfall(partial).map(|need| need.missing()),
            Some(1)
        );
        let complete = format!("{partial}0.4 0.5 0.6 0 2\n");
        assert!(super::legacy_confirmed_shortfall(&complete).is_none());
        let at_coords = "\
user
{\"con_spec_version\":2}
10 10 10
90 90 90


1
2
1.0
H
Coordinates of Component 1
0 0 0 0 1
1 0 0 0 2
";
        assert_eq!(
            super::legacy_confirmed_shortfall(at_coords).map(|need| need.missing()),
            None
        );
    }

    /// The velocity block is longer than three windows, and a later frame follows.
    #[test]
    fn velocity_across_three_windows_matches_the_whole_file() {
        let natoms = 4usize;
        let mut text = String::from(
            "user\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n4\n1.0\nH\n\
Coordinates of Component 1\n",
        );
        for id in 1..=natoms {
            text.push_str(&format!("0 0 0 0 {id}\n"));
        }
        let block_at = text.len();
        text.push_str("\nH\nVelocities of Component 1\n");
        let label_end = text.len();
        let num = format!("0.{}", "123456789".repeat(12));
        for id in 1..=natoms {
            text.push_str(&format!("{num} {num} {num} 0 {id}\n"));
        }
        let block_len = text.len() - block_at;
        assert!(
            block_len >= 3 * label_end,
            "block {block_len} label_end {label_end}"
        );
        text.push_str(
            "next\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n\
Coordinates of Component 1\n3 0 0 0 9\n",
        );
        let bytes = text.into_bytes();
        let want = frames_from_bytes(&bytes, Some(1)).expect("whole file");
        assert_eq!(want.len(), 2);
        assert!(want[0].has_velocities());
        assert!(!want[1].has_velocities());
        let got = read_window(&bytes, label_end);
        assert_eq!(got, want);
    }

    struct ProbeRead<'a> {
        data: &'a [u8],
        reads: usize,
        pulled: usize,
    }

    impl std::io::Read for ProbeRead<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            let n = buf.len().min(self.data.len());
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            self.pulled += n;
            Ok(n)
        }
    }

    fn legacy_header(natoms: usize) -> String {
        format!(
            "user\n{{\"con_spec_version\":2}}\n10 10 10\n90 90 90\n\n\n1\n{natoms}\n1.0\nH\n\
Coordinates of Component 1\n"
        )
    }

    /// A finished non-row that starts on the next window must not pull the
    /// declared remainder. The newline count used to do that.
    #[test]
    fn bad_velocity_line_past_the_label_stops_within_one_window() {
        for closer in ["{yyyyyyyyyyyyyyyy\n", "0.1 0.2\n", "nope\n", "STOP\n"] {
            let natoms = 80usize;
            let mut text = legacy_header(natoms);
            for id in 1..=natoms {
                text.push_str(&format!("0 0 0 0 {id}\n"));
            }
            text.push_str("\nH\nVelocities of Component 1\n");
            let window = text.len();
            text.push_str(closer);
            while text.len() < window * 6 {
                text.push_str("0.1 0.2 0.3 0 1\n");
            }
            let bytes = text.into_bytes();
            let want = frames_from_bytes(&bytes, Some(1)).unwrap_err();
            let mut src = ProbeRead {
                data: &bytes,
                reads: 0,
                pulled: 0,
            };
            let got = stream_reader(&mut src, &[], bytes.len() as u64, window, false).unwrap_err();
            assert_eq!(got.to_string(), want.to_string(), "{closer}");
            assert!(
                src.reads <= 2,
                "{closer} reads {} pulled {}",
                src.reads,
                src.pulled
            );
            assert!(src.pulled <= window * 2, "{closer} pulled {}", src.pulled);
        }
    }

    /// Frame equality cannot see a shortfall that was forced off.
    /// A block several windows long is parsed in one pass after the label.
    #[test]
    fn long_velocity_block_is_parsed_once() {
        let mut text = legacy_header(6);
        for id in 1..=6 {
            text.push_str(&format!("0 0 0 0 {id}\n"));
        }
        text.push_str("\nH\nVelocities of Component 1\n");
        let window = text.len();
        let mut row = String::from("0.1 0.2 0.3 0 1");
        row.push_str(&" ".repeat(window - row.len() - 1));
        row.push('\n');
        assert_eq!(row.len(), window);
        assert_eq!(row.split_ascii_whitespace().count(), 5);
        for _ in 0..6 {
            text.push_str(&row);
        }
        text.push_str(
            "next\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n\
Coordinates of Component 1\n3 0 0 0 9\n",
        );
        let bytes = text.into_bytes();
        let want = frames_from_bytes(&bytes, Some(1)).expect("whole file");
        assert!(want[0].has_velocities());
        super::TAKE_COMPLETE_CALLS.with(|calls| calls.set(0));
        let mut src = ProbeRead {
            data: &bytes,
            reads: 0,
            pulled: 0,
        };
        let got = stream_reader(&mut src, &[], bytes.len() as u64, window, false).expect("stream");
        let calls = super::TAKE_COMPLETE_CALLS.with(|calls| calls.get());
        assert_eq!(got, want);
        assert!(
            calls <= 4,
            "take_complete_frames calls {calls}, reads {}",
            src.reads
        );
    }

    /// A finished `abc` cell is `InvalidNumberFormat` on a prefix and at EOF.
    /// The prefix must not ask for another read.
    #[test]
    fn abc_header_does_not_ask_for_more_input() {
        let text = "user\n{\"con_spec_version\":2}\nabc\n";
        let mut prefix = super::ConFrameIterator::new(text);
        prefix.mark_prefix();
        let err = prefix.next().unwrap().unwrap_err();
        assert_eq!(err.class_name(), "InvalidNumberFormat");
        assert!(!prefix.needs_more());
        let mut done = super::ConFrameIterator::new(text);
        let err = done.next().unwrap().unwrap_err();
        assert_eq!(err.class_name(), "InvalidNumberFormat");
        assert!(!done.needs_more());
    }

    /// Six newline-terminated lines stay a bad number. Five is the short tail.
    /// Raising the cutoff from 6 to 7 flips the six-line file.
    #[test]
    fn six_line_legacy_tail_stays_invalid_number_format() {
        let head = "\
user
{\"con_spec_version\":2}
10 10 10
90 90 90


1
2
1.0
H
Coordinates of Component 1
0 0 0 0 1
1 0 0 0 2
";
        let five = format!("{head}\nH\nVelocities of Component 1\n0 0 0 0 0\npad\n");
        let six = format!("{five}pad\n");
        let class = |text: &str| {
            super::ConFrameIterator::new(text)
                .nth(1)
                .unwrap()
                .unwrap_err()
                .class_name()
                .to_string()
        };
        assert_eq!(class(&five), "IncompleteFrame");
        assert_eq!(class(&six), "InvalidNumberFormat");
    }

    /// A finished bad cell stays `InvalidNumberFormat`.
    ///
    /// `IncompleteFrame` is the EOF class of a short legacy velocity tail:
    /// a blank line after a frame with no `sections` key, and fewer than
    /// six lines from that blank to EOF. `sections: []` makes the blank
    /// the next frame (`CON-section.1`, `CON-frame.7`), and line 3 is not
    /// a decimal (`CON-num.8`). A file that starts on that cell is a
    /// header (`CON-frame.9`), not a tail.
    #[test]
    fn finished_bad_cell_stays_invalid_number_format() {
        let whitespace = " \n\t\n\u{3000}\n";
        assert_eq!(
            class_at(whitespace, 0),
            ("InvalidNumberFormat".to_string(), 3)
        );
        let sections = "\
frame1
{\"con_spec_version\":3,\"con_spec_minor\":1,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"},\"sections\":[]}
10 10 10
90 90 90
a
b
1
1
1.0
H
Coordinates of Component 1
0 0 0 0 1

H
Velocities of Component 1
0 0 0 0 1
";
        assert_eq!(
            class_at(sections, 1),
            ("InvalidNumberFormat".to_string(), 15)
        );
        assert_eq!(stream_class(whitespace), "InvalidNumberFormat");
        assert_eq!(stream_class(sections), "InvalidNumberFormat");

        let head = "\
user
{\"con_spec_version\":2}
10 10 10
90 90 90


1
1
1.0
H
Coordinates of Component 1
0 0 0 0 1
";
        let tail = format!("{head}\nH\nVelocities of Component 1\n0 0 0 0\n");
        assert_eq!(class_at(&tail, 1).0, "IncompleteFrame");
        let later = format!("{tail}{head}");
        assert_eq!(class_at(&later, 1).0, "InvalidNumberFormat");

        #[cfg(feature = "parallel")]
        {
            let parallel = |text: &str| {
                frames_from_bytes(text.as_bytes(), Some(8))
                    .unwrap_err()
                    .class_name()
                    .to_string()
            };
            assert_eq!(parallel(whitespace), "InvalidNumberFormat");
            assert_eq!(parallel(sections), "InvalidNumberFormat");
            assert_eq!(parallel(&tail), "IncompleteFrame");
            assert_eq!(parallel(&later), "InvalidNumberFormat");
        }
    }

    /// The short tail is `IncompleteFrame` only at EOF. A prefix that ends
    /// on it may still grow, and a span cut at the next frame start has a
    /// later frame, so both keep `InvalidNumberFormat`.
    #[test]
    fn short_tail_before_eof_stays_invalid_number_format() {
        let head = "\
user
{\"con_spec_version\":2}
10 10 10
90 90 90


1
1
1.0
H
Coordinates of Component 1
0 0 0 0 1
";
        let tail = format!("{head}\nH\nVelocities of Component 1\n0 0 0 0\n");
        let mut prefix = super::ConFrameIterator::new(&tail);
        prefix.mark_prefix();
        assert!(prefix.next().unwrap().is_ok());
        assert_eq!(
            prefix.next().unwrap().unwrap_err().class_name(),
            "InvalidNumberFormat"
        );

        let mut skip = super::ConFrameIterator::new(&tail);
        assert!(skip.forward().unwrap().is_ok());
        assert_eq!(
            skip.next().unwrap().unwrap_err().class_name(),
            "IncompleteFrame"
        );
        let mut stream =
            crate::stream::ConFrameReader::with_read_size(std::io::Cursor::new(tail.as_bytes()), 1);
        assert!(stream.forward().unwrap().is_ok());
        let err = stream.next().unwrap().unwrap_err();
        assert_eq!(
            err.downcast_ref::<crate::error::ParseError>()
                .map(|err| err.class_name()),
            Some("IncompleteFrame")
        );

        // A frame that opens with a user line or a metadata line 2 is a
        // header, not a velocity tail.
        let user = format!("{head}user\n\nabc\n");
        assert_eq!(class_at(&user, 1).0, "InvalidNumberFormat");
        let metadata = format!("{head}\n{{\"con_spec_version\":2}}\nabc\n");
        assert_eq!(class_at(&metadata, 1).0, "InvalidNumberFormat");

        #[cfg(feature = "parallel")]
        {
            let later = format!("{tail}{head}");
            for threads in [Some(1), Some(2)] {
                let whole = super::parse_frames_at_offsets(&tail, &[0, head.len()], threads);
                assert_eq!(
                    whole[1].as_ref().unwrap_err().class_name(),
                    "IncompleteFrame"
                );
                let cut =
                    super::parse_frames_at_offsets(&later, &[0, head.len(), tail.len()], threads);
                assert_eq!(
                    cut[1].as_ref().unwrap_err().class_name(),
                    "InvalidNumberFormat"
                );
                assert!(cut[2].is_ok());
            }
        }
    }

    fn class_at(text: &str, nth: usize) -> (String, u32) {
        let mut iter = super::ConFrameIterator::new(text);
        let err = iter.nth(nth).unwrap().unwrap_err();
        let line = iter.error_line(&err);
        (err.class_name().to_string(), line)
    }

    fn stream_class(text: &str) -> String {
        let err =
            crate::stream::ConFrameReader::with_read_size(std::io::Cursor::new(text.as_bytes()), 1)
                .find_map(|item| item.err())
                .expect("stream error");
        err.downcast_ref::<crate::error::ParseError>()
            .map(|err| err.class_name().to_string())
            .unwrap_or_else(|| err.to_string())
    }

    /// A header token that cannot become a number decides the error.
    /// Bytes after that token on the same line stay unread.
    #[test]
    fn qbad_header_stops_in_the_first_window() {
        let head = b"user\n{\"con_spec_version\":2}\nbad bad bad ";
        let window = head.len();
        let mut bytes = head.to_vec();
        bytes.extend(std::iter::repeat_n(b'Q', window * 8));
        let want = frames_from_bytes(&bytes, Some(1)).unwrap_err();
        let mut src = ProbeRead {
            data: &bytes,
            reads: 0,
            pulled: 0,
        };
        let got = stream_reader(&mut src, &[], bytes.len() as u64, window, false).unwrap_err();
        assert_eq!(got.to_string(), want.to_string());
        assert!(
            src.reads <= 2 && src.pulled <= window * 2,
            "closed token reads {} pulled {} window {window}",
            src.reads,
            src.pulled
        );

        // `Q` right after the malformed header, then a long run of `Q`.
        // The unfinished token is long enough to decide. A short field is
        // still read to its end.
        let head = b"bad bad bad\nQ\n";
        let window = head.len() + super::OPEN_DOOMED_TOKEN_MIN;
        let mut bytes = head.to_vec();
        bytes.extend(std::iter::repeat_n(b'Q', window * 8));
        let mut src = ProbeRead {
            data: &bytes,
            reads: 0,
            pulled: 0,
        };
        let got = stream_reader(&mut src, &[], bytes.len() as u64, window, false).unwrap_err();
        let msg = got.to_string();
        assert!(msg.contains("invalid float: Q") && msg.len() < 80, "{msg}");
        assert!(
            src.reads <= 2 && src.pulled <= window * 2,
            "open Q reads {} pulled {} window {window}",
            src.reads,
            src.pulled
        );

        // A long legacy line 2 that starts with `Q` can still be a frame.
        let mut salvage = b"bad bad bad\n".to_vec();
        salvage.extend(std::iter::repeat_n(b'Q', 40));
        salvage.extend_from_slice(
            b"\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 1\n",
        );
        let want = frames_from_bytes(&salvage, Some(1)).expect("salvage");
        assert_eq!(read_window(&salvage, 7), want);
    }

    /// A carriage return followed by a line feed finishes a header line.
    /// A bad cell stops without the rest of the file. When the line feed is
    /// already in the window, that is one read. A window that ends on the
    /// carriage return reads the next window.
    #[test]
    fn crlf_bad_header_stops_in_the_first_window() {
        let heads: &[(&[u8], &str)] = &[
            (b"user\r\n{\"con_spec_version\":2}\r\nbad bad bad\r", "box"),
            (
                b"user\r\n{\"con_spec_version\":2}\r\n10 10 nope\r",
                "box nope",
            ),
            (
                b"user\r\n{\"con_spec_version\":2}\r\n10 10 10\r\n90 90 nope\r",
                "angles",
            ),
        ];
        for (head, label) in heads {
            let window = head.len();
            let mut bytes = head.to_vec();
            bytes.push(b'\n');
            bytes.extend(std::iter::repeat_n(b'Q', 1 << 20));
            let want = frames_from_bytes(&bytes, Some(1)).unwrap_err();
            for file_len in [bytes.len() as u64, 0] {
                let mut src = ProbeRead {
                    data: &bytes,
                    reads: 0,
                    pulled: 0,
                };
                let got = stream_reader(&mut src, &[], file_len, window, false).unwrap_err();
                assert_eq!(
                    got.to_string(),
                    want.to_string(),
                    "{label} file_len {file_len}"
                );
                assert_eq!(
                    src.reads, 2,
                    "{label} file_len {file_len} reads {}",
                    src.reads
                );
                assert_eq!(
                    src.pulled,
                    window * 2,
                    "{label} file_len {file_len} pulled {}",
                    src.pulled
                );
            }

            let mut with_lf = head.to_vec();
            with_lf.push(b'\n');
            let held = with_lf.len();
            with_lf.extend(std::iter::repeat_n(b'Q', 1 << 20));
            for file_len in [with_lf.len() as u64, 0] {
                let mut src = ProbeRead {
                    data: &with_lf,
                    reads: 0,
                    pulled: 0,
                };
                let got = stream_reader(&mut src, &[], file_len, held, false).unwrap_err();
                assert_eq!(
                    got.to_string(),
                    want.to_string(),
                    "{label} with line feed file_len {file_len}"
                );
                assert_eq!(src.reads, 1, "{label} with line feed file_len {file_len}");
                assert_eq!(
                    src.pulled, held,
                    "{label} with line feed file_len {file_len}"
                );
            }
        }

        let valid = b"user\r\n{\"con_spec_version\":2}\r\n10 10 10\r\n90 90 90\r\n\r\n\r\n1\r\n1\r\n1.0\r\nH\r\nCoordinates of Component 1\r\n0 0 0 0 1\r\n";
        let want = frames_from_bytes(valid, Some(1)).expect("valid crlf");
        for marker in [b"10 10 10\r".as_slice(), b"90 90 90\r".as_slice()] {
            let window = valid
                .windows(marker.len())
                .position(|chunk| chunk == marker)
                .expect("marker")
                + marker.len();
            assert_eq!(valid[window - 1], b'\r');
            assert_eq!(read_window(valid, window), want, "window {window}");
        }
    }

    /// A window that ends on the CR of a coordinate line is not a header
    /// decision. With the length known, the unfinished first frame reads
    /// the rest of the file and parses it once, as when the window ends
    /// on the line feed.
    #[test]
    fn crlf_coordinate_cr_on_the_window_edge_keeps_the_known_length_read() {
        let raw = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test/tiny_cuh2.con"
        ))
        .expect("tiny fixture");
        let mut frame = Vec::with_capacity(raw.len() * 2);
        for byte in raw {
            if byte == b'\n' {
                frame.push(b'\r');
            }
            frame.push(byte);
        }
        let mut bytes = Vec::new();
        for _ in 0..32 {
            bytes.extend_from_slice(&frame);
        }
        let want = frames_from_bytes(&bytes, Some(1)).expect("crlf frames");
        let marker = b"Coordinates of Component 2\r";
        let on_cr = bytes
            .windows(marker.len())
            .position(|chunk| chunk == marker)
            .expect("marker")
            + marker.len();
        assert!(on_cr < frame.len());
        assert_eq!(bytes[on_cr - 1], b'\r');
        let mut calls = Vec::new();
        for window in [on_cr, on_cr + 1] {
            super::TAKE_COMPLETE_CALLS.with(|calls| calls.set(0));
            assert_eq!(read_window(&bytes, window), want, "window {window}");
            calls.push(super::TAKE_COMPLETE_CALLS.with(|calls| calls.get()));
        }
        assert_eq!(calls[0], calls[1], "take_complete_frames calls {calls:?}");
    }

    fn header_cell(cell: &[u8]) -> Vec<u8> {
        let mut bytes = b"user\n{\"con_spec_version\":2}\n".to_vec();
        bytes.extend_from_slice(cell);
        bytes
    }

    /// Class, line, and message of a windowed read against the whole buffer.
    fn window_error_matches(bytes: &[u8], window: usize, file_len: u64) -> Result<(), String> {
        let want = match frames_from_bytes_located(bytes, Some(1)) {
            Err(err) => err,
            Ok(_) => return Err(format!("window {window}: whole file parsed")),
        };
        let mut src = ProbeRead {
            data: bytes,
            reads: 0,
            pulled: 0,
        };
        let got = match stream_reader(&mut src, &[], file_len, window, false) {
            Err(LoadError::Parse(err)) => err,
            Err(err) => return Err(format!("window {window}: {err}")),
            Ok(_) => return Err(format!("window {window}: stream parsed")),
        };
        if got.error.class_name() != want.error.class_name()
            || got.line != want.line
            || got.frame_index != want.frame_index
            || got.to_string() != want.to_string()
        {
            return Err(format!(
                "window {window} file_len {file_len}: stream {} line {} frame {} {:?} vs whole {} line {} frame {} {:?}",
                got.error.class_name(),
                got.line,
                got.frame_index,
                got.to_string(),
                want.error.class_name(),
                want.line,
                want.frame_index,
                want.to_string()
            ));
        }
        Ok(())
    }

    /// A CR inside a token is not a line end. The window reader must report
    /// the same error as the whole buffer, including a window that ends on
    /// that CR and a window of 8 MiB that ends on it.
    #[test]
    fn interior_cr_matches_the_whole_file() {
        let mut missed = Vec::new();
        for cell in [b"10 10\r10".as_slice(), b"10 10 nan\rX".as_slice()] {
            let bytes = header_cell(cell);
            let on_cr = bytes.iter().position(|byte| *byte == b'\r').unwrap() + 1;
            assert_eq!(bytes[on_cr - 1], b'\r');
            for file_len in [bytes.len() as u64, 0] {
                for window in 1..=bytes.len() {
                    if let Err(err) = window_error_matches(&bytes, window, file_len) {
                        missed.push(format!("{} {err}", String::from_utf8_lossy(cell)));
                    }
                }
            }
        }

        let cr_at = (8 << 20) - 1;
        let mut wide = vec![b' '; cr_at + 1 + 3 + 64];
        let head = b"user\n{\"con_spec_version\":2}\n10 10";
        wide[..head.len()].copy_from_slice(head);
        wide[cr_at] = b'\r';
        wide[cr_at + 1] = b'1';
        wide[cr_at + 2] = b'0';
        wide[cr_at + 3] = b'\n';
        for byte in &mut wide[cr_at + 4..] {
            *byte = b'Q';
        }
        assert_eq!(wide[cr_at], b'\r');
        if let Err(err) = window_error_matches(&wide, 8 << 20, 0) {
            missed.push(format!("wide {err}"));
        }
        assert!(missed.is_empty(), "{}", missed.join("\n"));
    }

    /// A window that ends on CR, then a long CR run, then a token.
    /// The stream error must name the whole token. Growth is whole
    /// windows: seven reads at window 64, three at 8 MiB.
    ///
    /// A pad after the newline stays unread. Dropping the trailing-CR
    /// read slurps that pad when the length is known.
    #[test]
    fn long_cr_run_matches_the_located_reader() {
        let box_head = b"user\n{\"con_spec_version\":2}\n10 10 ";
        let angle_head = b"user\n{\"con_spec_version\":2}\n10 10 10\n90 90 ";
        let mut missed = Vec::new();
        for (label, head, window, extra, tail, reads_at) in [
            (
                "box-small-x",
                box_head.as_slice(),
                64usize,
                300usize,
                b"X\nQ".as_slice(),
                7usize,
            ),
            ("box-small-10", box_head, 64, 300, b"10\nQ", 7),
            ("angles-small-x", angle_head, 64, 300, b"X\nQ", 7),
            ("box-wide-x", box_head, 8 << 20, 300, b"X\nQ", 3),
        ] {
            let bytes = cr_run_bytes(head, window, extra, tail);
            assert_eq!(bytes[window - 1], b'\r', "{label}");
            for file_len in [bytes.len() as u64, 0] {
                let mut src = ProbeRead {
                    data: &bytes,
                    reads: 0,
                    pulled: 0,
                };
                let got = match stream_reader(&mut src, &[], file_len, window, false) {
                    Err(LoadError::Parse(err)) => err,
                    Err(err) => {
                        missed.push(format!("{label} file_len {file_len}: {err}"));
                        continue;
                    }
                    Ok(_) => {
                        missed.push(format!("{label} file_len {file_len}: stream parsed"));
                        continue;
                    }
                };
                let want = match frames_from_bytes_located(&bytes, Some(1)) {
                    Err(err) => err,
                    Ok(_) => {
                        missed.push(format!("{label} file_len {file_len}: whole file parsed"));
                        continue;
                    }
                };
                if got.error.class_name() != want.error.class_name()
                    || got.line != want.line
                    || got.frame_index != want.frame_index
                    || got.to_string() != want.to_string()
                {
                    missed.push(format!(
                        "{label} file_len {file_len} reads {} pulled {}: stream {} line {} {:?} vs whole {} line {} {:?}",
                        src.reads,
                        src.pulled,
                        got.error.class_name(),
                        got.line,
                        got.to_string(),
                        want.error.class_name(),
                        want.line,
                        want.to_string()
                    ));
                }
                if src.reads != reads_at || src.pulled != bytes.len() {
                    missed.push(format!(
                        "{label} file_len {file_len} reads {} pulled {} want reads {reads_at} pulled {}",
                        src.reads,
                        src.pulled,
                        bytes.len()
                    ));
                }
            }
        }
        let mut pad = b"X\n".to_vec();
        pad.extend(std::iter::repeat_n(b'Q', 64 * 40));
        let padded = cr_run_bytes(box_head, 64, 300, &pad);
        assert!(padded.len() > 384, "pad {}", padded.len());
        for file_len in [padded.len() as u64, 0] {
            let mut src = ProbeRead {
                data: &padded,
                reads: 0,
                pulled: 0,
            };
            let got = match stream_reader(&mut src, &[], file_len, 64, false) {
                Err(LoadError::Parse(err)) => err,
                Err(err) => {
                    missed.push(format!("pad file_len {file_len}: {err}"));
                    continue;
                }
                Ok(_) => {
                    missed.push(format!("pad file_len {file_len}: stream parsed"));
                    continue;
                }
            };
            let want = match frames_from_bytes_located(&padded, Some(1)) {
                Err(err) => err,
                Ok(_) => {
                    missed.push(format!("pad file_len {file_len}: whole file parsed"));
                    continue;
                }
            };
            if got.to_string() != want.to_string()
                || got.line != want.line
                || got.frame_index != want.frame_index
                || src.reads != 6
                || src.pulled != 384
            {
                missed.push(format!(
                    "pad file_len {file_len} reads {} pulled {} line {} {:?} vs line {} {:?}",
                    src.reads,
                    src.pulled,
                    got.line,
                    got.to_string(),
                    want.line,
                    want.to_string()
                ));
            }
        }
        assert!(missed.is_empty(), "{}", missed.join("\n"));
    }

    fn cr_run_bytes(head: &[u8], window: usize, extra: usize, tail: &[u8]) -> Vec<u8> {
        assert!(window > head.len());
        let mut bytes = vec![b' '; window];
        bytes[..head.len()].copy_from_slice(head);
        bytes[window - 1] = b'\r';
        bytes.extend(std::iter::repeat_n(b'\r', extra));
        bytes.extend_from_slice(tail);
        bytes
    }

    /// Every window of a valid file whose newlines are CRLF agrees with
    /// the whole-buffer parse. Length zero uses the same reader.
    ///
    /// A trailing CR is still open. A bad box whose window ends on CR
    /// reads one more window and then stops, including when the length
    /// is known.
    #[test]
    fn crlf_file_agrees_at_every_byte() {
        let complete = b"user\n{\"con_spec_version\":2}\n";
        for partial in [
            b"10 10\r".as_slice(),
            b"10 10 nope\r".as_slice(),
            b"10 10 nope \r".as_slice(),
            b"bad bad bad\r".as_slice(),
        ] {
            assert!(
                super::decided_header_error(complete, partial).is_none(),
                "{}",
                String::from_utf8_lossy(partial)
            );
        }

        let raw = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test/tiny_cuh2.con"
        ))
        .expect("tiny fixture");
        let mut bytes = Vec::with_capacity(raw.len() * 2);
        for byte in raw {
            if byte == b'\n' {
                bytes.push(b'\r');
            }
            bytes.push(byte);
        }
        let want = frames_from_bytes(&bytes, Some(1)).expect("crlf fixture");
        for file_len in [bytes.len() as u64, 0] {
            for window in 1..=bytes.len() {
                let mut src = ProbeRead {
                    data: &bytes,
                    reads: 0,
                    pulled: 0,
                };
                let got = stream_reader(&mut src, &[], file_len, window, false)
                    .unwrap_or_else(|err| panic!("window {window} file_len {file_len}: {err}"));
                assert_eq!(got, want, "window {window} file_len {file_len}");
            }
        }

        let head = b"user\r\n{\"con_spec_version\":2}\r\n10 10 nope\r";
        let window = head.len();
        let mut bad = head.to_vec();
        bad.push(b'\n');
        bad.extend(std::iter::repeat_n(b'Q', 1 << 20));
        let want_err = frames_from_bytes_located(&bad, Some(1)).unwrap_err();
        for file_len in [bad.len() as u64, 0] {
            let mut src = ProbeRead {
                data: &bad,
                reads: 0,
                pulled: 0,
            };
            let got = stream_reader(&mut src, &[], file_len, window, false).unwrap_err();
            assert_eq!(got.to_string(), want_err.to_string(), "file_len {file_len}");
            assert_eq!(src.reads, 2, "file_len {file_len} reads {}", src.reads);
            assert_eq!(
                src.pulled,
                window * 2,
                "file_len {file_len} pulled {}",
                src.pulled
            );
        }
    }

    struct CountRead<R> {
        inner: R,
        reads: usize,
        pulled: usize,
    }

    impl<R: std::io::Read> std::io::Read for CountRead<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            let n = self.inner.read(buf)?;
            self.pulled += n;
            Ok(n)
        }
    }

    fn parse_stop(bytes: &[u8], file_len: u64, window: usize) -> (LoadError, usize, usize) {
        let mut src = ProbeRead {
            data: bytes,
            reads: 0,
            pulled: 0,
        };
        let err = stream_reader(&mut src, &[], file_len, window, false).unwrap_err();
        (err, src.reads, src.pulled)
    }

    /// A closed token that contains CR, and an open token of 256 bytes
    /// that contains CR, stop in the window that already holds them.
    #[test]
    fn closed_or_doomed_cr_token_stops_in_the_first_window() {
        let float_cr = "invalid number format: invalid float: \r";
        let float_q = "invalid number format: invalid float: Q";
        let mut q_cr_x = b"10 10 ".to_vec();
        q_cr_x.extend(std::iter::repeat_n(b'Q', 256));
        q_cr_x.push(b'\r');
        q_cr_x.push(b'X');
        let mut cr_q = b"10 10 \r".to_vec();
        cr_q.extend(std::iter::repeat_n(b'Q', 400));
        let mut angles = b"10 10 10\n90 90 \r".to_vec();
        angles.extend(std::iter::repeat_n(b'Q', 400));
        let cases: &[(&str, &[u8], &str, u32, bool)] = &[
            ("bad", b"bad\r ", "", 3, true),
            ("split", b"10 10\r10 ", "", 3, true),
            ("nope", b"10 10 nope\r ", "", 3, true),
            ("q-cr-x", &q_cr_x, float_q, 3, false),
            ("cr-q", &cr_q, float_cr, 3, false),
            ("angles-cr-q", &angles, float_cr, 4, false),
        ];
        for &(label, cell, short_msg, line, match_located) in cases {
            let prefix = header_cell(cell);
            let window = prefix.len();
            let mut bytes = prefix.clone();
            bytes.extend(std::iter::repeat_n(b'Z', window * 8));
            let located = frames_from_bytes_located(&bytes, Some(1)).unwrap_err();
            for file_len in [bytes.len() as u64, 0] {
                let (got, reads, pulled) = parse_stop(&bytes, file_len, window);
                let LoadError::Parse(err) = &got else {
                    panic!("{label} file_len {file_len}: {got}");
                };
                assert_eq!(err.line, line, "{label} file_len {file_len}");
                assert_eq!(err.frame_index, 0, "{label} file_len {file_len}");
                assert_eq!(reads, 1, "{label} file_len {file_len}");
                assert_eq!(pulled, window, "{label} file_len {file_len}");
                if match_located {
                    assert_eq!(
                        got.to_string(),
                        located.to_string(),
                        "{label} file_len {file_len}"
                    );
                } else {
                    assert_eq!(got.to_string(), *short_msg, "{label} file_len {file_len}");
                    assert_ne!(
                        got.to_string(),
                        located.to_string(),
                        "{label} file_len {file_len} named the whole token"
                    );
                    assert_eq!(got.to_string().len(), 39, "{label}");
                }
            }
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(format!("{label}.con"));
            std::fs::write(&path, &bytes).unwrap();
            let file = std::fs::File::open(&path).unwrap();
            let mut src = CountRead {
                inner: file,
                reads: 0,
                pulled: 0,
            };
            let got = stream_reader(&mut src, &[], bytes.len() as u64, window, false).unwrap_err();
            assert_eq!(src.reads, 1, "{label} file");
            assert_eq!(src.pulled, window, "{label} file pulled {}", src.pulled);
            if match_located {
                assert_eq!(got.to_string(), located.to_string(), "{label} file");
            } else {
                assert_eq!(got.to_string(), *short_msg, "{label} file");
            }
        }

        let mut gradual = b"user\n{\"con_spec_version\":2}\n10 10 \r".to_vec();
        assert_eq!(gradual.len(), 35);
        let cr_at = gradual.len() - 1;
        gradual.extend(std::iter::repeat_n(b'Q', 4096));
        let window = 64usize;
        let reads_need = (cr_at + super::OPEN_DOOMED_TOKEN_MIN).div_ceil(window);
        assert_eq!(reads_need, 5);
        let (got, reads, pulled) = parse_stop(&gradual, 0, window);
        assert_eq!(reads, 5);
        assert_eq!(pulled, 320);
        assert_eq!(got.to_string(), float_cr);
        let LoadError::Parse(err) = got else {
            panic!("gradual");
        };
        assert_eq!(err.line, 3);
        assert_eq!(err.frame_index, 0);

        let located = frames_from_bytes_located(&gradual, Some(1)).unwrap_err();
        let (got, _reads, pulled) = parse_stop(&gradual, gradual.len() as u64, window);
        assert_eq!(pulled, gradual.len());
        assert_eq!(got.to_string(), located.to_string());
        assert!(got.to_string().len() > 39);
    }

    /// A zero read after a buffer that ends in CR marks end of file.
    /// Further zero reads are an error from this reader, so a missing
    /// end flag fails the test instead of spinning.
    ///
    /// With the length known, that zero is the one-byte confirm read.
    /// With length 0, it is the window read, which must set the flag
    /// itself rather than leave it to a second, one-byte read.
    #[test]
    fn trailing_cr_sets_eof_and_matches_the_located_reader() {
        struct EndWatch<'a> {
            data: &'a [u8],
            zeros: usize,
        }
        impl std::io::Read for EndWatch<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.data.is_empty() {
                    self.zeros += 1;
                    if self.zeros > 1 {
                        return Err(std::io::Error::other("eof flag was not set"));
                    }
                    return Ok(0);
                }
                let n = buf.len().min(self.data.len());
                buf[..n].copy_from_slice(&self.data[..n]);
                self.data = &self.data[n..];
                Ok(n)
            }
        }
        let bytes = header_cell(b"10 10 nope\r");
        let want = frames_from_bytes_located(&bytes, Some(1)).unwrap_err();
        for file_len in [bytes.len() as u64, 0] {
            let mut src = EndWatch {
                data: &bytes,
                zeros: 0,
            };
            let got = stream_reader(&mut src, &[], file_len, bytes.len(), false).unwrap_err();
            assert_eq!(got.to_string(), want.to_string(), "file_len {file_len}");
            assert_eq!(src.zeros, 1, "file_len {file_len}");
            let LoadError::Parse(err) = got else {
                panic!("file_len {file_len}");
            };
            assert_eq!(err.line, 3);
            assert_eq!(err.frame_index, 0);
        }
    }

    /// Box lengths are line 3 and angles are line 4.
    /// A long token that can still become a number is read to its end,
    /// and so is one that turns bad past its inspected head.
    #[test]
    fn long_header_tokens_match_the_whole_file() {
        let frame = |boxl: &str, angles: &str| {
            format!(
                "user\n{{\"con_spec_version\":2}}\n{boxl}\n{angles}\nfree text\n\n\
1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 1\n"
            )
        };
        let zeros = "0".repeat(300);
        let ones = "1".repeat(300);
        for text in [
            frame(&format!("1{zeros} 10 10"), "90 90 90"),
            frame("10 10 10", &format!("9.{zeros}e1 90 90")),
            frame("10 10 10", &format!("90 90 +{zeros}90")),
        ] {
            let bytes = text.into_bytes();
            let want = frames_from_bytes(&bytes, Some(1)).expect("long valid token");
            for window in 1..=bytes.len() + 1 {
                assert_eq!(read_window(&bytes, window), want, "window {window}");
            }
        }

        let bytes = frame(&format!("10 {ones}Q 10"), "90 90 90").into_bytes();
        let want = frames_from_bytes(&bytes, Some(1)).unwrap_err().to_string();
        for window in 1..=bytes.len() + 1 {
            assert_eq!(
                try_read(&bytes, window),
                Err(want.clone()),
                "window {window}"
            );
        }

        for (head, line) in [
            (&b"user\n{\"con_spec_version\":2}\n"[..], 3),
            (&b"user\n{\"con_spec_version\":2}\n10 10 10\n"[..], 4),
        ] {
            let window = head.len() + super::OPEN_DOOMED_TOKEN_MIN;
            let mut bytes = head.to_vec();
            bytes.extend(std::iter::repeat_n(b'Q', window * 8));
            let mut src = ProbeRead {
                data: &bytes,
                reads: 0,
                pulled: 0,
            };
            match stream_reader(&mut src, &[], bytes.len() as u64, window, false) {
                Err(super::LoadError::Parse(located)) => {
                    assert_eq!(located.line, line);
                    assert_eq!(
                        located.to_string(),
                        "invalid number format: invalid float: Q"
                    );
                }
                other => panic!("line {line}: {other:?}"),
            }
            assert!(
                src.reads <= 2 && src.pulled <= window * 2,
                "line {line} reads {} pulled {} window {window}",
                src.reads,
                src.pulled
            );
        }
    }

    /// A bad cell in the first window must not pull the rest of a long file.
    #[test]
    fn sparse_bad_number_stops_in_the_first_window() {
        let head = b"user\n{\"con_spec_version\":2}\n10 10 nope\n";
        let window = head.len();
        let mut bytes = head.to_vec();
        bytes.extend(std::iter::repeat_n(b'b', window * 8));
        let want = frames_from_bytes(&bytes, Some(1)).unwrap_err();
        let mut src = ProbeRead {
            data: &bytes,
            reads: 0,
            pulled: 0,
        };
        let got = stream_reader(&mut src, &[], 200 * 1024 * 1024, window, false).unwrap_err();
        assert_eq!(got.to_string(), want.to_string());
        assert!(src.reads <= 2, "reads {} pulled {}", src.reads, src.pulled);
        assert!(src.pulled <= window * 2, "pulled {}", src.pulled);
    }

    /// A finished bad label must not pull a later gap. The in-memory parse
    /// of the whole file is `IncompleteFrame` only because EOF is known.
    /// The stream stops at the label and stays `InvalidNumberFormat`.
    #[test]
    fn forces_label_does_not_pull_the_following_gap() {
        let head = "\
user
{\"con_spec_version\":2}
10 10 10
90 90 90


1
1
1.0
H
Coordinates of Component 1
0 0 0 0 1

Pt
Forces of Component 1
0 0 0 0 0
";
        let window = head.len();
        let mut bytes = head.as_bytes().to_vec();
        bytes.extend(std::iter::repeat_n(b'x', window * 6));
        let whole = frames_from_bytes(&bytes, Some(1)).unwrap_err();
        assert!(whole.to_string().contains("ended unexpectedly"), "{whole}");
        let mut src = ProbeRead {
            data: &bytes,
            reads: 0,
            pulled: 0,
        };
        let got = stream_reader(&mut src, &[], bytes.len() as u64, window, false).unwrap_err();
        assert!(got.to_string().contains("invalid float: Forces"), "{got}");
        assert!(src.reads <= 2, "reads {} pulled {}", src.reads, src.pulled);
        assert!(src.pulled <= window * 2, "pulled {}", src.pulled);
    }

    /// The tail can sit in the buffer before EOF is known. One more read
    /// that returns nothing makes the class `IncompleteFrame`, matching
    /// the in-memory parse.
    #[test]
    fn short_tail_stream_reader_waits_until_eof() {
        let text = "\
user
{\"con_spec_version\":2}
10 10 10
90 90 90


1
2
1.0
H
Coordinates of Component 1
0 0 0 0 1
1 0 0 0 2

H
Velocities of Component 1
0 0 0 0 0
";
        let bytes = text.as_bytes();
        let want = frames_from_bytes(bytes, Some(1)).unwrap_err();
        assert!(want.to_string().contains("ended unexpectedly"), "{want}");
        let marker = b"Velocities of Component 1\n";
        let window = bytes
            .windows(marker.len())
            .position(|chunk| chunk == marker)
            .expect("label")
            + marker.len();
        assert!(window < bytes.len());
        let mut src = ProbeRead {
            data: bytes,
            reads: 0,
            pulled: 0,
        };
        let got = stream_reader(&mut src, &[], bytes.len() as u64, window, false).unwrap_err();
        assert_eq!(got.to_string(), want.to_string());
    }

    /// The EOF confirm must not zero-fill `window`. A file that ends on a
    /// short velocity row takes that read, and it returns nothing.
    #[test]
    fn eof_confirm_reads_one_byte() {
        let text = "\
user
{\"con_spec_version\":2}
10 10 10
90 90 90


1
2
1.0
H
Coordinates of Component 1
0 0 0 0 1
1 0 0 0 2

H
Velocities of Component 1
0 0 0 0 0
";
        let bytes = text.as_bytes();
        let marker = b"Velocities of Component 1\n";
        let window = bytes
            .windows(marker.len())
            .position(|chunk| chunk == marker)
            .expect("label")
            + marker.len();
        assert!(window < bytes.len());
        let want = frames_from_bytes(bytes, Some(1)).unwrap_err();
        struct Watch<'a> {
            data: &'a [u8],
            calls: Vec<(usize, usize)>,
        }
        impl std::io::Read for Watch<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.data.is_empty() {
                    self.calls.push((buf.len(), 0));
                    return Ok(0);
                }
                let n = buf.len().min(self.data.len());
                buf[..n].copy_from_slice(&self.data[..n]);
                self.data = &self.data[n..];
                self.calls.push((buf.len(), n));
                Ok(n)
            }
        }
        let mut src = Watch {
            data: bytes,
            calls: Vec::new(),
        };
        let got = stream_reader(&mut src, &[], bytes.len() as u64, window, false).unwrap_err();
        assert_eq!(got.to_string(), want.to_string());
        assert!(
            src.calls.iter().all(|&(asked, got)| got > 0 || asked == 1),
            "window {window} calls {:?}",
            src.calls
        );

        // The whole file filled one window, so that read was not short.
        // The confirm still has to be one byte: `buf` already holds
        // `file_len`.
        let mut exact = Watch {
            data: bytes,
            calls: Vec::new(),
        };
        let got =
            stream_reader(&mut exact, &[], bytes.len() as u64, bytes.len(), false).unwrap_err();
        assert_eq!(got.to_string(), want.to_string());
        assert!(
            exact
                .calls
                .iter()
                .all(|&(asked, got)| got > 0 || asked == 1),
            "exact calls {:?}",
            exact.calls
        );

        // A finished frame ahead of the tail leaves `buf`, so `buf` never
        // holds `file_len`. Only the short last read marks the confirm.
        let lead = &text[..text.find("\nH\nVelocities").expect("blank")];
        let drained = format!("{lead}{text}");
        let bytes = drained.as_bytes();
        let want = frames_from_bytes(bytes, Some(1)).unwrap_err();
        assert!(want.to_string().contains("ended unexpectedly"), "{want}");
        let window = bytes.len() - 5;
        let mut src = Watch {
            data: bytes,
            calls: Vec::new(),
        };
        let got = stream_reader(&mut src, &[], bytes.len() as u64, window, false).unwrap_err();
        assert_eq!(got.to_string(), want.to_string());
        assert!(
            src.calls.iter().all(|&(asked, got)| got > 0 || asked == 1),
            "drained calls {:?}",
            src.calls
        );
    }

    /// A read can come back short before EOF. The next read then opens
    /// with the one-byte probe, and the byte it gets belongs to the file.
    #[test]
    fn short_reads_keep_the_probed_byte() {
        let bytes = include_bytes!("../resources/test/tiny_multi_cuh2.con").repeat(4);
        let want = frames_from_bytes(&bytes, Some(1)).expect("whole file");
        assert!(want.len() >= 4);
        struct Chunked<'a> {
            data: &'a [u8],
            cap: usize,
        }
        impl std::io::Read for Chunked<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(self.data.len()).min(self.cap);
                buf[..n].copy_from_slice(&self.data[..n]);
                self.data = &self.data[n..];
                Ok(n)
            }
        }
        for (window, cap) in [(64, 23), (200, 7), (bytes.len(), 100)] {
            let mut src = Chunked { data: &bytes, cap };
            let got = stream_reader(&mut src, &[], bytes.len() as u64, window, false)
                .unwrap_or_else(|err| panic!("window {window} cap {cap}: {err}"));
            assert_eq!(got, want, "window {window} cap {cap}");
        }
    }

    /// Deleting the `needs_more` hold in `take_complete_frames` stops on
    /// the cut. The duplicate id is a hard error, and the velocity probe
    /// still asks for the next window, so the hold must read it.
    #[test]
    fn need_more_hold_reads_the_next_window() {
        let coords = "\
user
{\"con_spec_version\":2,\"ids_persistent\":true}
10 10 10
90 90 90


1
2
1.0
H
Coordinates of Component 1
0 0 0 0 1
1 0 0 0 1
";
        let window = coords.len();
        let mut text = coords.to_string();
        text.push_str("\nH\nVelocities of Component 1\n0.1 0.2 0.3 0 1\n0.4 0.5 0.6 0 1\n");
        text.push_str(&"x".repeat(window * 8));
        let bytes = text.into_bytes();
        let mut prefix = super::ConFrameIterator::from_bytes(coords.as_bytes());
        prefix.mark_prefix();
        let err = prefix.next().unwrap().unwrap_err();
        assert_eq!(err.class_name(), "ValidationError");
        assert!(prefix.needs_more(), "{err}");
        let mut src = ProbeRead {
            data: &bytes,
            reads: 0,
            pulled: 0,
        };
        let got = stream_reader(&mut src, &[], bytes.len() as u64, window, false).unwrap_err();
        assert!(got.to_string().contains("ids_persistent"), "{got}");
        assert!(
            src.pulled > window,
            "hold did not read the next window: pulled {} window {window}",
            src.pulled
        );
        assert!(
            src.pulled <= window * 3,
            "hold pulled the gap: pulled {} window {window}",
            src.pulled
        );
    }
}

/// Positions of every frame, one row-major `f64` buffer.
#[derive(Debug)]
///
/// A parse failure is the [`error::LocatedParseError`] from the boundary
/// scan or the span parse that failed. The path is not opened again.
///
/// The boundary walk records each frame start. Each worker then parses
/// only its span and writes that frame's coordinates at
/// `frame * n_atoms * 3`. The returned buffer is the only retained
/// coordinate storage. A file whose frames do not share one atom count
/// is rejected, because the buffer is rectangular.
/// Rectangular coordinates for every frame of one file.
///
/// `values` is row-major `x, y, z`, index `frame * n_atoms * 3 + atom * 3`.
/// That `Vec` is the only coordinate allocation. Python `read_positions`
/// moves it into the NumPy array and does not copy the doubles again.
pub struct PositionBlock {
    pub n_frames: usize,
    pub n_atoms: usize,
    pub values: Vec<f64>,
}

/// Read every frame's coordinates through the column walker.
///
/// `num_threads` of `None`, `Some(0)`, and `Some(1)` stay on the calling
/// thread. `Some(n)` with `n >= 2` uses that many workers when `parallel`
/// is enabled. The buffer is rectangular: frames that do not share one
/// atom count are an error. The returned [`PositionBlock`] owns the parse
/// buffer. Python `read_positions` moves `values` into NumPy.
///
/// # Examples
///
/// ```
/// # use std::path::Path;
/// let block = readcon_core::iterators::read_positions_with_threads(
///     Path::new("resources/test/tiny_cuh2.con"),
///     None,
/// )
/// .unwrap();
/// assert_eq!(
///     (block.n_frames, block.n_atoms, block.values.len()),
///     (1, 4, 12)
/// );
/// ```
pub fn read_positions_with_threads(
    path: &Path,
    num_threads: Option<usize>,
) -> Result<PositionBlock, Box<dyn std::error::Error>> {
    // Bytes, not a UTF-8 `String`. A bad numeric token is the same class the
    // frame reader reports; rejecting the whole file as invalid UTF-8 hid it.
    let bytes = crate::compression::read_file_bytes(path)?;
    Ok(fill_position_block(&bytes, num_threads)?)
}

/// Masses and cell that belong with [`read_positions_with_threads`].
///
/// The column walker fills these when it certifies the file. Otherwise they
/// come from the frame parser, which is the same source as before.
pub struct CoordColumns {
    pub block: PositionBlock,
    pub masses: Vec<f64>,
    pub cells: Vec<f64>,
    /// Column 5, file order, length `n_frames * n_atoms` when identity was read.
    pub atom_ids: Vec<u64>,
    /// Decoded column-4 bitmask, same length as `atom_ids` when identity was read.
    pub fixed: Vec<u8>,
    /// One run-length element list when every frame matches, otherwise one per frame.
    ///
    /// Each run is `(symbol, count)` in file order. An empty list means identity
    /// was not collected.
    pub species: Vec<Vec<(String, usize)>>,
    pub has_section: bool,
    /// True when any atom is held on some axes and free on others.
    pub partial_fixed: bool,
}

/// `true` when the column walker certified `bytes`.
///
/// With `identity`, the per-frame component runs must partition every
/// frame. A short components vector makes this return `false`, and the
/// reader then rebuilds the file with the frame parser.
#[doc(hidden)]
pub fn column_walk_certified(bytes: &[u8], num_threads: Option<usize>, identity: bool) -> bool {
    matches!(certified_columns(bytes, num_threads, identity), Ok(Some(_)))
}

/// Positions, masses, and cells for a stock CON or convel file.
///
/// A certified file is one coordinate pass. Anything else uses the frame
/// reader. Python `read_coords` returns these columns.
pub fn read_coord_columns(
    path: &Path,
    num_threads: Option<usize>,
) -> Result<CoordColumns, Box<dyn std::error::Error>> {
    read_coord_columns_with_metadata(path, num_threads).map(|(columns, _)| columns)
}

type ColumnsWithMetadata = (CoordColumns, Option<Vec<types::FrameMeta>>);

/// [`read_coord_columns`] and the line-2 metadata of every frame.
///
/// The metadata is `None` for a certified file. The column walker certifies
/// a frame only when line 2 is no JSON or holds the version alone, or with
/// the units angstrom and eV.
pub(crate) fn read_coord_columns_with_metadata(
    path: &Path,
    num_threads: Option<usize>,
) -> Result<ColumnsWithMetadata, Box<dyn std::error::Error>> {
    let bytes = crate::compression::read_file_bytes(path)?;
    if !persistent_ids_declared(&bytes) {
        match certified_columns(&bytes, num_threads, true) {
            Ok(Some(columns)) => return Ok((columns, None)),
            Ok(None) => {}
            Err(err) => return Err(err.into()),
        }
    }
    let frames = frames_from_bytes_located(&bytes, num_threads)?;
    if let Some(first) = frames.first() {
        let n_atoms = first.positions.nrows();
        if let Some((index, _)) = frames
            .iter()
            .enumerate()
            .find(|(_, frame)| frame.positions.nrows() != n_atoms)
        {
            return Err(error::LocatedParseError::new(
                error::ParseError::InvalidCount(
                    "frame atom count does not match the first frame".into(),
                ),
                0,
                index as u64,
            )
            .into());
        }
    }
    let metadata = frames
        .iter()
        .map(|frame| frame.header.metadata.clone())
        .collect();
    Ok((columns_from_frames(&frames), Some(metadata)))
}

/// True when a frame sets `ids_persistent` to true.
///
/// The column walk does not apply CON-id.11. Those files use the frame parser,
/// which does.
pub(crate) fn persistent_ids_declared(bytes: &[u8]) -> bool {
    let key = b"\"ids_persistent\"";
    let mut start = 0;
    while let Some(at) = bytes[start..]
        .windows(key.len())
        .position(|window| window == key)
    {
        let mut i = start + at + key.len();
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if bytes.get(i) == Some(&b':') {
            i += 1;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            if i < bytes.len() && bytes[i..].starts_with(b"true") {
                return true;
            }
        }
        start += at + key.len();
    }
    false
}

fn certified_columns(
    bytes: &[u8],
    num_threads: Option<usize>,
    identity: bool,
) -> Result<Option<CoordColumns>, error::LocatedParseError> {
    let mut parsed = {
        let parsed = if parallel_column_threads(num_threads) {
            #[cfg(feature = "parallel")]
            {
                crate::columns::positions_parallel(bytes, num_threads.unwrap_or(1), identity)
            }
            #[cfg(not(feature = "parallel"))]
            {
                let _ = num_threads;
                if identity {
                    crate::columns::positions_with_identity(bytes)
                } else {
                    crate::columns::positions_from_con_bytes(bytes)
                }
            }
        } else if identity {
            crate::columns::positions_with_identity(bytes)
        } else {
            crate::columns::positions_from_con_bytes(bytes)
        };
        match parsed {
            Ok(parsed) if parsed.stock => parsed,
            _ => return Ok(None),
        }
    };
    if parsed.n_frames == 0 {
        return Ok(Some(CoordColumns {
            block: PositionBlock {
                n_frames: 0,
                n_atoms: 0,
                values: Vec::new(),
            },
            masses: Vec::new(),
            cells: Vec::new(),
            atom_ids: Vec::new(),
            fixed: Vec::new(),
            species: Vec::new(),
            has_section: false,
            partial_fixed: false,
        }));
    }
    let Some(n_atoms) = parsed.rectangular_atoms() else {
        let first = parsed.counts[0];
        let index = parsed
            .counts
            .iter()
            .position(|count| *count != first)
            .unwrap_or(0);
        let line = file_line_at_bytes(
            bytes,
            parsed.spans.get(index).map(|span| span.start).unwrap_or(0),
        );
        return Err(error::LocatedParseError::new(
            error::ParseError::InvalidCount(
                "frame atom count does not match the first frame".into(),
            ),
            line,
            index as u64,
        ));
    };
    let ColumnIdentity {
        atom_ids,
        fixed,
        species,
        partial_fixed,
    } = if identity {
        match frame_identity(&parsed, n_atoms) {
            Some(identity) => identity,
            None => return Ok(None),
        }
    } else {
        ColumnIdentity::default()
    };
    let has_section = parsed.has_section;
    let values = std::mem::take(&mut parsed.positions);
    Ok(Some(CoordColumns {
        block: PositionBlock {
            n_frames: parsed.n_frames,
            n_atoms,
            values,
        },
        masses: parsed.masses,
        cells: parsed.cells,
        atom_ids,
        fixed,
        species,
        has_section,
        partial_fixed,
    }))
}

/// Column 5, the fixed mask, and the element runs for one coordinate read.
#[derive(Default)]
struct ColumnIdentity {
    atom_ids: Vec<u64>,
    fixed: Vec<u8>,
    species: Vec<Vec<(String, usize)>>,
    partial_fixed: bool,
}

/// Column 5, the fixed mask, and element runs. `None` when the rich columns
/// do not partition the frames, so the caller uses the frame parser.
fn frame_identity(parsed: &crate::columns::ConPositions, n_atoms: usize) -> Option<ColumnIdentity> {
    let n = parsed.n_frames.saturating_mul(n_atoms);
    if parsed.ids.len() != n || parsed.flags.len() != n {
        return None;
    }
    let mut runs = Vec::with_capacity(parsed.n_frames);
    let mut components = parsed.components.iter();
    for &count in &parsed.counts {
        let mut left = count;
        let mut frame_runs = Vec::new();
        while left > 0 {
            let (symbol, width) = components.next()?;
            if *width == 0 || *width > left {
                return None;
            }
            frame_runs.push((symbol.to_string(), *width));
            left -= *width;
        }
        runs.push(frame_runs);
    }
    if components.next().is_some() {
        return None;
    }
    let partial_fixed = parsed.flags.iter().any(|flag| *flag != 0 && *flag != 7);
    let species = if runs.windows(2).all(|pair| pair[0] == pair[1]) {
        runs.into_iter().take(1).collect()
    } else {
        runs
    };
    Some(ColumnIdentity {
        atom_ids: parsed.ids.clone(),
        fixed: parsed.flags.clone(),
        species,
        partial_fixed,
    })
}

fn parallel_column_threads(num_threads: Option<usize>) -> bool {
    // `None`, `Some(0)`, and `Some(1)` stay on the calling thread. A pool
    // runs only for an explicit count of two or more.
    #[cfg(feature = "parallel")]
    {
        matches!(num_threads, Some(n) if n >= 2)
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = num_threads;
        false
    }
}

fn columns_from_frames(frames: &[types::ConFrame]) -> CoordColumns {
    let n_frames = frames.len();
    let n_atoms = frames
        .first()
        .map(|frame| frame.positions.nrows())
        .unwrap_or(0);
    let mut values = Vec::with_capacity(n_frames * n_atoms * 3);
    let mut masses = Vec::with_capacity(n_frames * n_atoms);
    let mut cells = Vec::with_capacity(n_frames * 6);
    let mut atom_ids = Vec::with_capacity(n_frames * n_atoms);
    let mut fixed = Vec::with_capacity(n_frames * n_atoms);
    let mut runs = Vec::with_capacity(n_frames);
    let mut has_section = false;
    let mut partial_fixed = false;
    for frame in frames {
        cells.extend_from_slice(&frame.header.boxl);
        cells.extend_from_slice(&frame.header.angles);
        if let Some(src) = frame.positions.f64_slice() {
            values.extend_from_slice(src);
        } else {
            for row in 0..frame.positions.nrows() {
                values.extend_from_slice(&frame.positions.as_f64_row(row));
            }
        }
        for (type_index, &count) in frame.header.natms_per_type.iter().enumerate() {
            let mass = frame
                .header
                .masses_per_type
                .get(type_index)
                .copied()
                .unwrap_or(0.0);
            masses.extend(std::iter::repeat_n(mass, count));
        }
        has_section |= frame.section_flags().iter().any(|present| *present);
        let mut frame_runs: Vec<(String, usize)> = Vec::new();
        for atom in &frame.atom_data {
            atom_ids.push(atom.atom_id);
            let mask = crate::types::encode_fixed_bitmask(atom.fixed());
            if mask != 0 && mask != 7 {
                partial_fixed = true;
            }
            fixed.push(mask);
            if let Some((symbol, count)) = frame_runs.last_mut()
                && symbol == atom.symbol.as_ref()
            {
                *count += 1;
                continue;
            }
            frame_runs.push((atom.symbol.to_string(), 1));
        }
        runs.push(frame_runs);
    }
    let species = if runs.windows(2).all(|pair| pair[0] == pair[1]) {
        runs.into_iter().take(1).collect()
    } else {
        runs
    };
    CoordColumns {
        block: PositionBlock {
            n_frames,
            n_atoms,
            values,
        },
        masses,
        cells,
        atom_ids,
        fixed,
        species,
        has_section,
        partial_fixed,
    }
}

/// 1-based file line of the line that contains `byte`.
fn file_line_at_bytes(bytes: &[u8], byte: usize) -> u32 {
    let end = byte.min(bytes.len());
    1 + memchr::memchr_iter(b'\n', &bytes[..end]).count() as u32
}

/// File line of a cursor that counted from the start of a share.
///
/// `local` is 1-based inside the share. A cursor that never moved still
/// names the share's first line.
fn share_cursor(local: u32, bytes: &[u8], share_start: usize) -> u32 {
    let base = file_line_at_bytes(bytes, share_start);
    if local == 0 {
        base
    } else {
        base.saturating_add(local.saturating_sub(1))
    }
}

fn frame_starts(bytes: &[u8]) -> Result<Vec<usize>, error::LocatedParseError> {
    let mut scanner = ConFrameIterator::from_bytes(bytes);
    let mut boundaries = Vec::new();
    loop {
        scanner.lines.clear_peek();
        let start = scanner.lines.pos;
        if no_frame_at(bytes, start) {
            break;
        }
        boundaries.push(start);
        match scanner.forward_fast() {
            // A skip error is not the verdict. The start stays, and the
            // span parser reads the frame.
            Some(Ok(())) => {}
            Some(Err(_)) | None => break,
        }
    }
    Ok(boundaries)
}

/// Parse one span. The error keeps this frame's file line.
fn parse_span_located(
    bytes: &[u8],
    boundaries: &[usize],
    start: usize,
    end: usize,
    frame_index: u64,
) -> Result<types::ConFrame, error::LocatedParseError> {
    let mut iter = ConFrameIterator::from_bytes(&bytes[start..end]);
    arm_span_at(&mut iter, bytes, boundaries, start, end);
    match iter.next() {
        Some(Ok(frame)) => Ok(frame),
        Some(Err(err)) => {
            let line = iter.error_line(&err);
            Err(error::LocatedParseError::new(
                err,
                share_cursor(line, bytes, start),
                frame_index,
            ))
        }
        None => Err(error::LocatedParseError::new(
            error::ParseError::IncompleteFrame,
            file_line_at_bytes(bytes, start),
            frame_index,
        )),
    }
}

fn copy_positions(frame: &types::ConFrame, dest: &mut [f64]) -> Result<(), error::ParseError> {
    if frame.positions.nrows().saturating_mul(3) != dest.len() {
        return Err(error::ParseError::InvalidCount(
            "frame atom count does not match the first frame".into(),
        ));
    }
    if let Some(src) = frame.positions.f64_slice() {
        dest.copy_from_slice(src);
        return Ok(());
    }
    for (i, slot) in dest.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        slot.copy_from_slice(&frame.positions.as_f64_row(i));
    }
    Ok(())
}

fn fill_position_block(
    bytes: &[u8],
    num_threads: Option<usize>,
) -> Result<PositionBlock, error::LocatedParseError> {
    if persistent_ids_declared(bytes) {
        // The column walk never sees CON-id.11. The frame iterator does.
        let frames = frames_from_bytes_located(bytes, num_threads)?;
        return Ok(columns_from_frames(&frames).block);
    }
    match certified_columns(bytes, num_threads, false) {
        Ok(Some(columns)) => return Ok(columns.block),
        Ok(None) => {}
        Err(err) => return Err(err),
    }
    let boundaries = frame_starts(bytes)?;
    if boundaries.is_empty() {
        return Ok(PositionBlock {
            n_frames: 0,
            n_atoms: 0,
            values: Vec::new(),
        });
    }
    let end0 = boundaries.get(1).copied().unwrap_or(bytes.len());
    let first = parse_span_located(bytes, &boundaries, boundaries[0], end0, 0)?;
    let n_atoms = first.positions.nrows();
    let n_frames = boundaries.len();
    let stride = n_atoms.saturating_mul(3);
    let mut values = vec![0.0_f64; n_frames.saturating_mul(stride)];
    if stride == 0 {
        return Ok(PositionBlock {
            n_frames,
            n_atoms,
            values,
        });
    }
    fill_position_spans(bytes, &boundaries, n_atoms, num_threads, &mut values)?;
    Ok(PositionBlock {
        n_frames,
        n_atoms,
        values,
    })
}

fn fill_position_spans(
    bytes: &[u8],
    boundaries: &[usize],
    n_atoms: usize,
    num_threads: Option<usize>,
    values: &mut [f64],
) -> Result<(), error::LocatedParseError> {
    let stride = n_atoms * 3;
    let write_one = |i: usize, dest: &mut [f64]| {
        let start = boundaries[i];
        let end = boundaries.get(i + 1).copied().unwrap_or(bytes.len());
        let frame = parse_span_located(bytes, boundaries, start, end, i as u64)?;
        copy_positions(&frame, dest).map_err(|error| {
            error::LocatedParseError::new(error, file_line_at_bytes(bytes, start), i as u64)
        })
    };
    #[cfg(feature = "parallel")]
    {
        let parallel = !matches!(num_threads, Some(n) if n <= 1);
        if parallel {
            use rayon::prelude::*;
            // The serial walk reports the earliest failing span. A pool
            // that stops on the first finished failure can hand back a
            // later span of the same file. `find_map_first` keeps the
            // earliest slot and still stops spans to its right.
            let mut run = || match values
                .par_chunks_mut(stride)
                .enumerate()
                .find_map_first(|(i, dest)| write_one(i, dest).err())
            {
                Some(err) => Err(err),
                None => Ok(()),
            };
            return match num_threads {
                Some(n) if n >= 2 => {
                    let pool = rayon::ThreadPoolBuilder::new()
                        .num_threads(n)
                        .build()
                        .map_err(|err| {
                            error::LocatedParseError::new(
                                error::ParseError::ValidationError(err.to_string()),
                                0,
                                0,
                            )
                        })?;
                    pool.install(run)
                }
                _ => run(),
            };
        }
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = num_threads;
    }
    for (i, dest) in values.chunks_mut(stride).enumerate() {
        write_one(i, dest)?;
    }
    Ok(())
}

/// [`frames_from_text`] for bytes that may not be UTF-8 yet.
pub fn frames_from_bytes(
    bytes: &[u8],
    num_threads: Option<usize>,
) -> Result<Vec<types::ConFrame>, error::ParseError> {
    #[cfg(feature = "parallel")]
    {
        if let Some(n) = num_threads.filter(|n| *n >= 2) {
            let parts = parse_frames_parallel_bytes(bytes, Some(n));
            let mut frames = Vec::with_capacity(parts.len());
            for r in parts {
                frames.push(r?);
            }
            if crate::types::persistent_ids_requested(&frames) {
                return frames_from_bytes(bytes, Some(1));
            }
            return Ok(frames);
        }
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = num_threads;
    }
    let mut frames = Vec::new();
    for r in ConFrameIterator::from_bytes(bytes) {
        frames.push(r?);
    }
    Ok(frames)
}

/// [`frames_from_bytes`] that keeps the line and frame of the first error.
fn frames_from_bytes_located(
    bytes: &[u8],
    num_threads: Option<usize>,
) -> Result<Vec<types::ConFrame>, error::LocatedParseError> {
    #[cfg(feature = "parallel")]
    {
        if let Some(n) = num_threads.filter(|n| *n >= 2) {
            let timed = parse_bytes_timed(bytes, Some(n));
            let frames = collect_located_slots(timed.slots, &timed.fail_lines)?;
            if crate::types::persistent_ids_requested(&frames) {
                return frames_from_bytes_located(bytes, Some(1));
            }
            return Ok(frames);
        }
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = num_threads;
    }
    collect_bytes_located(bytes)
}

/// Serial byte parse. The cursor is the iterator's file line.
///
/// Species shells are built in this pass. Wrapping a finished column walk
/// in a second shell pass was slower on a million-atom frame, so
/// `read_positions` stays on the column walk and a full frame stays here.
fn collect_bytes_located(bytes: &[u8]) -> Result<Vec<types::ConFrame>, error::LocatedParseError> {
    let mut frames = Vec::new();
    let mut iter = ConFrameIterator::from_bytes(bytes);
    while let Some(item) = iter.next() {
        match item {
            Ok(frame) => frames.push(frame),
            Err(error) => {
                let line = iter.error_line(&error);
                return Err(error::LocatedParseError::new(
                    error,
                    line,
                    iter.frame_index(),
                ));
            }
        }
    }
    Ok(frames)
}

/// First failed slot, with the file line its worker stored.
#[cfg(feature = "parallel")]
fn collect_located_slots(
    slots: Vec<Result<types::ConFrame, error::ParseError>>,
    fail_lines: &[(usize, u32)],
) -> Result<Vec<types::ConFrame>, error::LocatedParseError> {
    let mut frames = Vec::with_capacity(slots.len());
    for (index, part) in slots.into_iter().enumerate() {
        match part {
            Ok(frame) => frames.push(frame),
            Err(error) => {
                let line = fail_lines
                    .iter()
                    .find(|(slot, _)| *slot == index)
                    .map(|(_, line)| *line)
                    .unwrap_or(0);
                return Err(error::LocatedParseError::new(error, line, index as u64));
            }
        }
    }
    Ok(frames)
}

#[cfg(feature = "parallel")]
fn span_end(boundaries: &[usize], index: usize, len: usize) -> usize {
    if index + 1 < boundaries.len() {
        boundaries[index + 1]
    } else {
        len
    }
}

/// Pointer to slot storage shared by the workers that claim chunks.
///
/// Each claimed index is written by one thread, so the alias is the
/// partition. The pointer stays valid until those workers join.
#[cfg(feature = "parallel")]
#[derive(Copy, Clone)]
struct SlotWritePtr(*mut std::mem::MaybeUninit<Result<types::ConFrame, error::ParseError>>);

#[cfg(feature = "parallel")]
impl SlotWritePtr {
    /// # Safety
    /// `index` is in range and this call is the only write of that slot.
    unsafe fn write_slot(self, index: usize, value: Result<types::ConFrame, error::ParseError>) {
        unsafe {
            (*self.0.add(index)).write(value);
        }
    }
}

// SAFETY: `SlotWritePtr` is copied into the claim loop, and that loop
// writes each slot index from exactly one worker. The allocation
// outlives the join.
#[cfg(feature = "parallel")]
unsafe impl Send for SlotWritePtr {}

// SAFETY: same partition as `Send`. Workers do not read a slot another
// worker is writing.
#[cfg(feature = "parallel")]
unsafe impl Sync for SlotWritePtr {}

/// Minor faults of the calling thread.
///
/// `RUSAGE_THREAD` is Linux. Other hosts report 0; the counter is
/// diagnostic and the parse result does not depend on it.
#[cfg(feature = "parallel")]
fn thread_minflt() -> i64 {
    // Diagnostic. Miri has no `getrusage`; the parse does not use this count.
    #[cfg(all(target_os = "linux", not(miri)))]
    {
        unsafe {
            let mut usage = std::mem::zeroed::<libc::rusage>();
            libc::getrusage(libc::RUSAGE_THREAD, &mut usage);
            usage.ru_minflt
        }
    }
    #[cfg(not(all(target_os = "linux", not(miri))))]
    {
        0
    }
}

/// Hardware LLC-miss counter for this process.
///
/// `-1` means the guest refused the event. This KVM guest returns
/// `EPERM` for `perf_event_open`, so the parse explanation uses the
/// per-worker minor faults instead.
#[cfg(feature = "parallel")]
fn sample_llc_misses() -> i64 {
    // `perf_event_open` is Linux. `-1` is the existing "counter refused" value.
    // Miri cannot make that syscall.
    #[cfg(not(all(target_os = "linux", not(miri))))]
    {
        -1
    }
    #[cfg(all(target_os = "linux", not(miri)))]
    {
        #[repr(C)]
        struct PerfEventAttr {
            typ: u32,
            size: u32,
            config: u64,
            rest: [u64; 14],
        }
        let attr = PerfEventAttr {
            typ: 3,
            size: std::mem::size_of::<PerfEventAttr>() as u32,
            // PERF_COUNT_HW_CACHE_LL, OP_READ, RESULT_MISS.
            config: 2 | (1 << 16),
            rest: [0; 14],
        };
        let fd = unsafe {
            libc::syscall(
                libc::SYS_perf_event_open,
                &attr as *const PerfEventAttr,
                0i32,
                -1i32,
                -1i32,
                0u64,
            )
        };
        if fd < 0 {
            return -1;
        }
        let fd = fd as libc::c_int;
        let mut value = 0u64;
        let n = unsafe { libc::read(fd, &mut value as *mut u64 as *mut libc::c_void, 8) };
        unsafe {
            libc::close(fd);
        }
        if n == 8 { value as i64 } else { -1 }
    }
}

/// Pages that do not sit on node 0.
///
/// A guest with one memory node has no remote pages. The count is 0
/// in that case. A wider node list sums the pages `numa_maps` records
/// on every node other than 0.
#[cfg(feature = "parallel")]
fn numa_remote_pages() -> i64 {
    let online = std::fs::read_to_string("/sys/devices/system/node/online").unwrap_or_default();
    let online = online.trim();
    let nodes = if let Some((start, end)) = online.split_once('-') {
        let start: i64 = start.parse().unwrap_or(0);
        let end: i64 = end.parse().unwrap_or(0);
        end - start + 1
    } else {
        1
    };
    if nodes <= 1 {
        return 0;
    }
    let text = std::fs::read_to_string("/proc/self/numa_maps").unwrap_or_default();
    let mut remote = 0i64;
    for line in text.lines() {
        for token in line.split_whitespace() {
            if let Some(rest) = token.strip_prefix('N')
                && let Some((node, pages)) = rest.split_once('=')
                && node != "0"
            {
                remote += pages.parse::<i64>().unwrap_or(0);
            }
        }
    }
    remote
}

/// True when `boundaries` is `0, span, 2*span, ...`.
#[cfg(feature = "parallel")]
fn equal_frame_stride(boundaries: &[usize]) -> bool {
    if boundaries.len() < 2 {
        return false;
    }
    let span = boundaries[1] - boundaries[0];
    if span == 0 || boundaries[0] != 0 {
        return false;
    }
    boundaries
        .iter()
        .enumerate()
        .all(|(index, start)| *start == index * span)
}

/// One contiguous frame run per worker.
#[cfg(feature = "parallel")]
fn one_range_per_worker(n: usize, workers: usize) -> Vec<(usize, usize)> {
    let workers = workers.max(1).min(n.max(1));
    let mut ranges = Vec::with_capacity(workers);
    let mut start = 0usize;
    for worker in 0..workers {
        let end = if worker + 1 == workers {
            n
        } else {
            ((worker as u128 + 1) * (n as u128) / workers as u128) as usize
        };
        if end > start {
            ranges.push((start, end));
            start = end;
        }
    }
    ranges
}

/// Contiguous frame ranges that cover `boundaries` and split the file
/// into similar byte lengths.
///
/// There are up to four ranges per worker, and never more ranges than
/// frames. Each range holds at least one frame. The cuts stay on frame
/// starts, so a worker parses a whole frame.
#[cfg(feature = "parallel")]
fn byte_balanced_ranges(boundaries: &[usize], len: usize, workers: usize) -> Vec<(usize, usize)> {
    let n = boundaries.len();
    if n == 0 {
        return Vec::new();
    }
    let workers = workers.max(1).min(n);
    let chunks = workers.saturating_mul(4).clamp(workers, n);
    let origin = boundaries[0];
    let total = len.saturating_sub(origin).max(1) as u128;
    let mut ranges = Vec::with_capacity(chunks);
    let mut start = 0usize;
    for chunk in 0..chunks {
        if start >= n {
            break;
        }
        let end = if chunk + 1 == chunks {
            n
        } else {
            let target = origin + ((total * (chunk as u128 + 1)) / chunks as u128) as usize;
            let mut idx = if start + 1 < n {
                boundaries[start + 1..].partition_point(|&b| b < target) + start + 1
            } else {
                n
            };
            let min_end = start + 1;
            let reserved = chunks - chunk - 1;
            let max_end = n.saturating_sub(reserved);
            if max_end >= min_end {
                idx = idx.clamp(min_end, max_end);
            } else {
                idx = min_end.min(n);
            }
            idx
        };
        if end > start {
            ranges.push((start, end));
            start = end;
        }
    }
    if start < n {
        match ranges.last_mut() {
            Some(last) => last.1 = n,
            None => ranges.push((start, n)),
        }
    }
    ranges
}

/// Parse each frame into a slot allocated before any worker runs.
///
/// Workers claim chunk indexes from an atomic counter and write only
/// those slots. The returned vector is that slot storage, in boundary
/// order, which is the serial iterator order. `workers < 2` parses on
/// the calling thread.
#[cfg(feature = "parallel")]
fn parse_into_slots<F>(
    bytes: &[u8],
    len: usize,
    boundaries: &[usize],
    workers: usize,
    parse_span: F,
) -> Vec<Result<types::ConFrame, error::ParseError>>
where
    F: Fn(usize, usize) -> Result<types::ConFrame, error::ParseError> + Sync,
{
    parse_into_slots_timed(bytes, len, boundaries, workers, parse_span).slots
}

/// Slot allocation and the worker parse, timed apart.
#[cfg(feature = "parallel")]
struct SlotParse {
    slots: Vec<Result<types::ConFrame, error::ParseError>>,
    alloc_s: f64,
    work_s: f64,
    sum_s: f64,
    max_s: f64,
    /// One entry per worker range, in worker order. This is CPU time.
    chunk_s: Vec<f64>,
    /// Minor faults on each worker during its range.
    worker_minflt: Vec<i64>,
    /// Frames in each worker's share.
    share_frames: Vec<u64>,
    /// File bytes in each worker's share.
    share_bytes: Vec<u64>,
    /// `(slot, file line)` for each parse that failed. The line is the
    /// cursor of that parse, not a later reread.
    fail_lines: Vec<(usize, u32)>,
}

/// Slot allocation and the worker parse, timed apart.
///
/// `alloc_s` is the slot vector. `work_s` is the parse wall. `sum_s` is
/// the sum of per-chunk parse times and `max_s` is the slowest chunk.
/// `chunk_s` keeps every chunk. `workers < 2` still reserves the slot
/// vector before the calling thread fills it, and that one chunk's time
/// is the sum, the max, and the only entry.
#[cfg(feature = "parallel")]
fn parse_into_slots_timed<F>(
    bytes: &[u8],
    len: usize,
    boundaries: &[usize],
    workers: usize,
    parse_span: F,
) -> SlotParse
where
    F: Fn(usize, usize) -> Result<types::ConFrame, error::ParseError> + Sync,
{
    let n = boundaries.len();
    if n == 0 {
        return SlotParse {
            slots: Vec::new(),
            alloc_s: 0.0,
            work_s: 0.0,
            sum_s: 0.0,
            max_s: 0.0,
            chunk_s: Vec::new(),
            worker_minflt: Vec::new(),
            share_frames: Vec::new(),
            share_bytes: Vec::new(),
            fail_lines: Vec::new(),
        };
    }
    if workers < 2 {
        let t_alloc = std::time::Instant::now();
        let mut slots = Vec::with_capacity(n);
        let alloc_s = t_alloc.elapsed().as_secs_f64();
        let flt0 = thread_minflt();
        let t_work = std::time::Instant::now();
        for i in 0..n {
            slots.push(parse_span(boundaries[i], span_end(boundaries, i, len)));
        }
        let work_s = t_work.elapsed().as_secs_f64();
        let worker_minflt = vec![thread_minflt().saturating_sub(flt0)];
        return SlotParse {
            slots,
            alloc_s,
            work_s,
            sum_s: work_s,
            max_s: work_s,
            chunk_s: vec![work_s],
            worker_minflt,
            share_frames: vec![n as u64],
            share_bytes: vec![len as u64],
            fail_lines: Vec::new(),
        };
    }
    let t_alloc = std::time::Instant::now();
    let mut slots = take_slot_buf(n);
    let alloc_s = t_alloc.elapsed().as_secs_f64();
    // Equal frames are one range per worker. Each range prestashes its
    // coordinate shells and drops that stash at the end, so four ranges
    // on one worker allocate the same shells four times. Unequal frames
    // keep several byte-balanced ranges so a long frame can be stolen.
    let ranges = if equal_frame_stride(boundaries) {
        one_range_per_worker(n, workers)
    } else {
        byte_balanced_ranges(boundaries, len, workers)
    };
    let chunk_ns: Vec<std::sync::atomic::AtomicU64> = (0..ranges.len())
        .map(|_| std::sync::atomic::AtomicU64::new(0))
        .collect();
    let chunk_flt: Vec<std::sync::atomic::AtomicI64> = (0..ranges.len())
        .map(|_| std::sync::atomic::AtomicI64::new(0))
        .collect();
    let slots_ptr = SlotWritePtr(slots.as_mut_ptr());
    let fail_lines = std::sync::Mutex::new(Vec::<(usize, u32)>::new());
    let t_work = std::time::Instant::now();
    {
        let parse_range = |range_index: usize, start: usize, end: usize| {
            if start >= end {
                return;
            }
            let flt0 = thread_minflt();
            let t_chunk = std::time::Instant::now();
            let byte_start = boundaries[start];
            let byte_end = span_end(boundaries, end - 1, len);
            let wide = end - start == 1 && byte_end.saturating_sub(byte_start) >= (256 << 10);
            if wide {
                crate::parser::set_wide_workers(workers);
            }
            let mut iter = ConFrameIterator::from_bytes(&bytes[byte_start..byte_end]);
            arm_span_at(&mut iter, bytes, boundaries, byte_start, byte_end);
            OWNED_RANGES.with(|ranges| {
                let generation = PARSE_GEN.load(std::sync::atomic::Ordering::Relaxed);
                let mut owned = ranges.borrow_mut();
                if owned.first().map(|(seen, _, _)| *seen) != Some(generation) {
                    owned.clear();
                }
                owned.push((generation, start, end));
            });
            let mut known_atoms = 0usize;
            let mut failed = false;
            for i in start..end {
                let frame = match iter.next() {
                    Some(Ok(frame)) => {
                        if known_atoms == 0 {
                            known_atoms = frame.atom_data.len();
                            let left = end - i - 1;
                            if known_atoms > 0 && left > 0 {
                                crate::parser::prestash_coord_shells(left, known_atoms);
                            }
                        }
                        Ok(frame)
                    }
                    Some(Err(error)) => {
                        failed = true;
                        let line = share_cursor(iter.error_line(&error), bytes, byte_start);
                        fail_lines
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push((i, line));
                        Err(error)
                    }
                    None => {
                        failed = true;
                        let line = share_cursor(iter.lines.line_no(), bytes, byte_start);
                        fail_lines
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push((i, line));
                        Err(error::ParseError::IncompleteFrame)
                    }
                };
                // SAFETY: this range owns `start..end`, so `i` has one
                // writer. `slots` outlives the join.
                unsafe {
                    slots_ptr.write_slot(i, frame);
                }
            }
            // The scan can swallow a later frame into this share. `next`
            // stops at the first frame, so a non-whitespace tail is that
            // frame and has to fail the share. A slot that already failed
            // keeps that error: the cursor is mid-frame.
            if !failed && !iter.lines.remainder_is_whitespace() {
                let i = end - 1;
                let error = match iter.next() {
                    Some(Err(error)) => error,
                    Some(Ok(_)) | None => {
                        iter.lines.prefer_utf8(error::ParseError::IncompleteFrame)
                    }
                };
                let line = share_cursor(iter.error_line(&error), bytes, byte_start);
                fail_lines
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push((i, line));
                unsafe {
                    slots_ptr.write_slot(i, Err(error));
                }
            }
            crate::parser::clear_coord_shells();
            if wide {
                crate::parser::set_wide_workers(1);
            }
            chunk_ns[range_index].store(
                t_chunk.elapsed().as_nanos() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
            chunk_flt[range_index].store(
                thread_minflt().saturating_sub(flt0),
                std::sync::atomic::Ordering::Relaxed,
            );
        };
        let run_ranges = || {
            use rayon::prelude::*;
            ranges
                .par_iter()
                .enumerate()
                .for_each(|(range_index, &(start, end))| {
                    parse_range(range_index, start, end);
                });
        };
        if rayon::current_thread_index().is_some() {
            run_ranges();
        } else {
            match rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
                Ok(pool) => pool.install(run_ranges),
                Err(_) => {
                    for (range_index, &(start, end)) in ranges.iter().enumerate() {
                        parse_range(range_index, start, end);
                    }
                }
            }
        }
    }
    let work_s = t_work.elapsed().as_secs_f64();
    let mut worker_sum_s = 0.0_f64;
    let mut worker_max_s = 0.0_f64;
    let mut chunk_s = Vec::new();
    let mut worker_minflt = Vec::new();
    let mut share_frames = Vec::new();
    let mut share_bytes = Vec::new();
    for (range_index, &(start, end)) in ranges.iter().enumerate() {
        if start >= end {
            continue;
        }
        let seconds =
            chunk_ns[range_index].load(std::sync::atomic::Ordering::Relaxed) as f64 / 1.0e9;
        chunk_s.push(seconds);
        worker_sum_s += seconds;
        worker_max_s = worker_max_s.max(seconds);
        worker_minflt.push(chunk_flt[range_index].load(std::sync::atomic::Ordering::Relaxed));
        share_frames.push((end - start) as u64);
        let nbytes = span_end(boundaries, end - 1, len).saturating_sub(boundaries[start]);
        share_bytes.push(nbytes as u64);
    }
    // Each index was written once. Reinterpreting the buffer avoids a
    // second serial walk of the frame shells after the workers join.
    let slots = unsafe {
        let mut raw = std::mem::ManuallyDrop::new(slots);
        Vec::from_raw_parts(
            raw.as_mut_ptr() as *mut Result<types::ConFrame, error::ParseError>,
            n,
            raw.capacity(),
        )
    };
    let fail_lines = fail_lines.into_inner().unwrap_or_default();
    SlotParse {
        slots,
        alloc_s,
        work_s,
        sum_s: worker_sum_s,
        max_s: worker_max_s,
        chunk_s,
        worker_minflt,
        share_frames,
        share_bytes,
        fail_lines,
    }
}

#[cfg(feature = "parallel")]
fn parse_byte_span(
    bytes: &[u8],
    boundaries: &[usize],
    start: usize,
    end: usize,
) -> Result<types::ConFrame, error::ParseError> {
    let mut iter = ConFrameIterator::from_bytes(&bytes[start..end]);
    arm_span_at(&mut iter, bytes, boundaries, start, end);
    match iter.next() {
        Some(result) => result,
        None => Err(error::ParseError::IncompleteFrame),
    }
}

#[cfg(feature = "parallel")]
fn parse_text_span(
    text: &str,
    boundaries: &[usize],
    start: usize,
    end: usize,
) -> Result<types::ConFrame, error::ParseError> {
    let mut iter = ConFrameIterator::new(&text[start..end]);
    arm_span_at(&mut iter, text.as_bytes(), boundaries, start, end);
    match iter.next() {
        Some(result) => result,
        None => Err(error::ParseError::IncompleteFrame),
    }
}

#[cfg(feature = "parallel")]
struct TimedParse {
    slots: Vec<Result<types::ConFrame, error::ParseError>>,
    /// Still alive so later phases of this read use the same workers.
    /// `None` when the call stayed on the calling thread.
    pool: Option<std::sync::Arc<rayon::ThreadPool>>,
    pool_s: f64,
    /// Zero here. The owner times the drop of its `pool` handle.
    pool_join_s: f64,
    scan_s: f64,
    scan_minflt: i64,
    slot_alloc_s: f64,
    worker_parse_s: f64,
    worker_sum_s: f64,
    worker_max_s: f64,
    chunk_s: Vec<f64>,
    worker_minflt: Vec<i64>,
    share_frames: Vec<u64>,
    share_bytes: Vec<u64>,
    /// `(slot, file line)` recorded by the worker that failed.
    fail_lines: Vec<(usize, u32)>,
    llc_misses: i64,
    numa_remote: i64,
    /// [`SCAN_SERIAL`], [`SCAN_INDEXED`], or [`SCAN_EQUAL_SPAN`].
    scan_kind: u8,
}

/// Keep freed parse pages in the heap.
///
/// Eight workers otherwise return those pages to the kernel, and the
/// next file faults them again. One worker already keeps a smaller set.
/// The same policy on every width leaves the parse fault count flat.
#[cfg(feature = "parallel")]
fn keep_parse_pages() {
    // glibc `M_MMAP_MAX` and `M_TRIM_THRESHOLD`. macOS and Windows have
    // no `mallopt`; leaving the pages to the system allocator is enough
    // for the parse to be correct.
    #[cfg(all(target_os = "linux", not(miri)))]
    unsafe {
        libc::mallopt(-4, 0);
        libc::mallopt(-1, i32::MAX);
    }
}

/// Slot storage kept between parses.
///
/// Eight workers write one `ConFrame` shell per frame into this buffer.
/// A fresh buffer is a new mapping, and those writes are the repeating
/// minor faults. The next parse reuses the same pages.
#[cfg(feature = "parallel")]
type SlotResult = std::mem::MaybeUninit<Result<types::ConFrame, error::ParseError>>;

#[cfg(feature = "parallel")]
type SlotCache = std::sync::Mutex<Vec<SlotResult>>;

#[cfg(feature = "parallel")]
fn take_slot_buf(n: usize) -> Vec<SlotResult> {
    let mut buf = slot_cache()
        .lock()
        .map(|mut slot| std::mem::take(&mut *slot))
        .unwrap_or_default();
    if buf.capacity() < n {
        buf = Vec::with_capacity(n);
    }
    unsafe { buf.set_len(n) };
    buf
}

#[cfg(feature = "parallel")]
fn slot_cache() -> &'static SlotCache {
    static CACHE: crate::parser::PerProcess<SlotCache> = crate::parser::PerProcess::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

#[cfg(feature = "parallel")]
thread_local! {
    static OWNED_RANGES: std::cell::RefCell<Vec<(usize, usize, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Bumped at the start of each parallel parse. Workers record it with
/// their frame ranges. Releasing frames only frees ranges from this
/// generation, so a parse does not have to wake every pool thread first.
#[cfg(feature = "parallel")]
static PARSE_GEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

/// Drop `frames` on the threads that allocated them.
///
/// A parallel parse hands each worker a contiguous range. Freeing those
/// frames on the same workers keeps the pages in that worker's heap for
/// the next file. `workers < 2` drops on the calling thread.
pub fn release_parsed_frames(frames: Vec<types::ConFrame>, workers: usize) {
    #[cfg(feature = "parallel")]
    {
        if workers >= 2
            && let Some(pool) = shared_pool(workers)
        {
            let mut slots: Vec<Option<types::ConFrame>> = frames.into_iter().map(Some).collect();
            let ptr = slots.as_mut_ptr() as usize;
            let len = slots.len();
            let generation = PARSE_GEN.load(std::sync::atomic::Ordering::Relaxed);
            pool.broadcast(|_| {
                let ranges = OWNED_RANGES.with(|ranges| std::mem::take(&mut *ranges.borrow_mut()));
                for (seen, start, end) in ranges {
                    if seen != generation {
                        continue;
                    }
                    let end = end.min(len);
                    let start = start.min(end);
                    for index in start..end {
                        unsafe {
                            drop((*((ptr as *mut Option<types::ConFrame>).add(index))).take());
                        }
                    }
                }
            });
            drop(slots);
            return;
        }
    }
    let _ = workers;
    drop(frames);
}

#[cfg(all(feature = "parallel", test, loom))]
use loom::sync::{Condvar as GateCondvar, Mutex as GateMutex};
#[cfg(all(feature = "parallel", not(all(test, loom))))]
use std::sync::{Condvar as GateCondvar, Mutex as GateMutex};

/// Counts the workers of a new pool that have started.
///
/// Every worker calls [`StartGate::arrive`] once. The builder blocks in
/// [`StartGate::wait_for`] until all of them have. In the lib tests under
/// `--cfg loom` the lock and the condition variable are loom's, so the
/// handshake can be model-checked; see `start_gate_loom`.
#[cfg(feature = "parallel")]
struct StartGate {
    started: GateMutex<usize>,
    ready: GateCondvar,
}

#[cfg(feature = "parallel")]
impl StartGate {
    fn new() -> Self {
        Self {
            started: GateMutex::new(0),
            ready: GateCondvar::new(),
        }
    }

    fn arrive(&self) {
        // The count changes under the lock the waiter checks it under, so
        // the notify cannot fall between its check and its wait.
        *self.started.lock().unwrap_or_else(|err| err.into_inner()) += 1;
        self.ready.notify_one();
    }

    fn wait_for(&self, workers: usize) {
        let mut started = self.started.lock().unwrap_or_else(|err| err.into_inner());
        while *started < workers {
            started = self
                .ready
                .wait(started)
                .unwrap_or_else(|err| err.into_inner());
        }
    }
}

/// `RUSTFLAGS="--cfg loom" cargo test --release --features parallel --lib start_gate_loom`
///
/// Only these tests run under `--cfg loom`. The real pools would use the
/// loom gate outside a model.
#[cfg(all(test, loom, feature = "parallel"))]
mod start_gate_loom {
    use super::StartGate;
    use loom::sync::Arc;

    /// In every interleaving the builder gets past the gate, and only
    /// after both workers have arrived. Loom fails a model that deadlocks.
    #[test]
    fn the_builder_returns_after_every_worker_arrives() {
        loom::model(|| {
            let gate = Arc::new(StartGate::new());
            let workers: Vec<_> = (0..2)
                .map(|_| {
                    let gate = Arc::clone(&gate);
                    loom::thread::spawn(move || gate.arrive())
                })
                .collect();
            gate.wait_for(2);
            assert_eq!(*gate.started.lock().unwrap(), 2);
            for worker in workers {
                worker.join().unwrap();
            }
        });
    }
}

/// One pool per worker count, kept for the life of the process.
///
/// A fresh pool on every file made each worker fault its frames again.
/// Reusing the workers lets the allocator hand back the pages just freed.
///
/// The pools are never dropped, so their workers are never joined. They
/// park between jobs and end with the process. Rayon has no way to wait
/// for a pool's workers to exit; dropping a `ThreadPool` only tells them
/// to. A forked child builds its own pools; see
/// [`crate::parser::PerProcess`].
///
/// A new pool is returned once every worker has started. Until then the
/// only owner of a worker's thread handle is std's start box on the
/// global allocator, which LeakSanitizer does not scan, so a process
/// that exited first reported the handle as leaked.
#[cfg(feature = "parallel")]
#[allow(clippy::type_complexity)]
fn shared_pool(workers: usize) -> Option<std::sync::Arc<rayon::ThreadPool>> {
    use std::sync::{Arc, Mutex};
    static CACHE: crate::parser::PerProcess<Mutex<Vec<(usize, Arc<rayon::ThreadPool>)>>> =
        crate::parser::PerProcess::new();
    let mut guard = CACHE.get_or_init(|| Mutex::new(Vec::new())).lock().ok()?;
    if let Some((_, pool)) = guard.iter().find(|(count, _)| *count == workers) {
        return Some(Arc::clone(pool));
    }
    keep_parse_pages();
    let gate = Arc::new(StartGate::new());
    let signal = Arc::clone(&gate);
    let pool = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .start_handler(move |_| signal.arrive())
            .build()
            .ok()?,
    );
    gate.wait_for(pool.current_num_threads());
    guard.push((workers, Arc::clone(&pool)));
    Some(pool)
}

/// Minor faults of this process.
///
/// `getrusage` is Unix. Windows reports 0.
#[cfg(feature = "parallel")]
pub fn process_minflt() -> i64 {
    // Diagnostic. Miri has no `getrusage`; the parse does not use this count.
    #[cfg(all(unix, not(miri)))]
    {
        unsafe {
            let mut usage = std::mem::zeroed::<libc::rusage>();
            libc::getrusage(libc::RUSAGE_SELF, &mut usage);
            usage.ru_minflt
        }
    }
    #[cfg(not(all(unix, not(miri))))]
    {
        0
    }
}

/// Page size from `sysconf`, with the POSIX page as the fallback.
#[cfg(feature = "parallel")]
fn host_page_size() -> usize {
    #[cfg(all(unix, not(miri)))]
    {
        let raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if raw > 0 { raw as usize } else { 4096 }
    }
    #[cfg(not(all(unix, not(miri))))]
    {
        4096
    }
}

/// Fault one word on each page of `values`.
///
/// The page count is split by the worker count. The step is the host
/// page, so the slice a worker faults is its own. No extra chunk size.
#[cfg(feature = "parallel")]
fn first_touch_f64(values: &mut [f64], workers: usize) {
    use rayon::prelude::*;
    if values.is_empty() || workers < 2 {
        return;
    }
    let page = host_page_size().max(std::mem::size_of::<f64>());
    let step = (page / std::mem::size_of::<f64>()).max(1);
    let pages = values.len().div_ceil(step);
    let share = pages.div_ceil(workers);
    if rayon::current_thread_index().is_some() {
        // One chunk per page. The installed pool hands each page to one
        // worker, so that worker faults its own slice.
        values.par_chunks_mut(step).for_each(|chunk| {
            if let Some(slot) = chunk.first_mut() {
                *slot = 0.0;
            }
        });
        return;
    }
    std::thread::scope(|scope| {
        let mut rest = values;
        for worker in 0..workers {
            if rest.is_empty() {
                break;
            }
            let pages_here = share.min(rest.len().div_ceil(step));
            let take = (pages_here * step).min(rest.len());
            let (head, tail) = rest.split_at_mut(take);
            rest = tail;
            let _ = worker;
            scope.spawn(move || {
                let mut at = 0;
                while at < head.len() {
                    head[at] = 0.0;
                    at += step;
                }
            });
        }
    });
}

/// Move every `Ok` frame on the read's pool.
///
/// A serial walk of the slot vector grows with the frame count. The
/// pool that parsed the frames does this move. One thread still walks
/// the slots when that pool is absent.
#[cfg(feature = "parallel")]
fn finish_results(
    pool: Option<&rayon::ThreadPool>,
    slots: Vec<Result<types::ConFrame, error::ParseError>>,
) -> Result<Vec<types::ConFrame>, error::ParseError> {
    let Some(pool) = pool.filter(|_| slots.len() >= 2) else {
        let mut frames = Vec::with_capacity(slots.len());
        for part in slots {
            frames.push(part?);
        }
        return Ok(frames);
    };
    pool.install(|| {
        use rayon::prelude::*;
        if let Some(index) = slots.par_iter().position_first(|item| item.is_err()) {
            return Err(match slots.into_iter().nth(index) {
                Some(Err(err)) => err,
                _ => error::ParseError::IncompleteFrame,
            });
        }
        Ok(slots.into_par_iter().filter_map(Result::ok).collect())
    })
}

/// Header walk on the calling thread.
pub const SCAN_SERIAL: u8 = 0;
/// Newline index in chunks, then a header walk on the calling thread.
///
/// Frames that do not share one byte length take this path. The newline
/// bytes are split across the pool. The header walk is not, because a
/// later frame start is the end of the skip, and that end is not known
/// until the skip runs.
pub const SCAN_INDEXED: u8 = 1;
/// Equal-length frames. Each worker boundary is checked.
pub const SCAN_EQUAL_SPAN: u8 = 2;

/// Frame starts when every frame occupies the same number of bytes.
///
/// The first frame sets the span. Each worker boundary is skipped on
/// its own slice. A span that does not tile the
/// buffer, or a skip that does not land on the next span, returns
/// `None` and the caller keeps the serial walk. The starts are
/// `0, span, 2*span, ...` and match [`collect_frame_starts`].
#[cfg(feature = "parallel")]
#[cfg_attr(not(test), allow(dead_code))]
fn equal_span_boundaries(bytes: &[u8], workers: usize) -> Option<Vec<usize>> {
    if workers < 2 || bytes.len() < 2 {
        return None;
    }
    let mut first = ConFrameIterator::from_bytes(bytes);
    match first.forward_fast() {
        Some(Ok(())) => {}
        _ => return None,
    }
    let span = first.lines.pos;
    if span < 2 {
        return None;
    }
    let n = bytes.len() / span;
    if n < 2 {
        return None;
    }
    // Bytes after the last full span are a tail, not another frame.
    // The serial walk ignores a whitespace tail.
    let tiled = n * span;
    if bytes[tiled..].iter().any(|b| !b.is_ascii_whitespace()) {
        return None;
    }
    // Equal byte ranges. A cut that falls inside a frame resyncs to the
    // next frame start, and only that header is checked. The checks stay
    // on this worker: a nested pool wake was larger than the checks.
    let byte_share = tiled.div_ceil(workers);
    for worker in 0..workers {
        let byte_cut = worker.saturating_mul(byte_share).min(tiled);
        if byte_cut >= tiled {
            continue;
        }
        let index = if worker == 0 {
            0
        } else {
            byte_cut.div_ceil(span).min(n - 1)
        };
        let start = index.saturating_mul(span);
        if start >= tiled {
            continue;
        }
        let end = (start + span).min(tiled);
        let mut iter = ConFrameIterator::from_bytes(&bytes[start..end]);
        match iter.forward_fast() {
            Some(Ok(())) if iter.lines.pos == end - start => {}
            _ => return None,
        }
    }
    Some(arithmetic_starts(span, n))
}

/// Starts `0, span, 2*span, ...` from a buffer kept between files.
///
/// Building that buffer from a fresh allocation stalled for milliseconds
/// after a large free. The next file fills the same pages.
#[cfg(feature = "parallel")]
fn start_cache() -> &'static std::sync::Mutex<Vec<usize>> {
    static CACHE: crate::parser::PerProcess<std::sync::Mutex<Vec<usize>>> =
        crate::parser::PerProcess::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

#[cfg(feature = "parallel")]
#[cfg_attr(not(test), allow(dead_code))]
fn arithmetic_starts(span: usize, n: usize) -> Vec<usize> {
    let mut starts = start_cache()
        .lock()
        .map(|mut slot| std::mem::take(&mut *slot))
        .unwrap_or_default();
    if starts.len() != n {
        starts.resize(n, 0);
    }
    for (index, slot) in starts.iter_mut().enumerate() {
        *slot = index * span;
    }
    starts
}

#[cfg(feature = "parallel")]
fn recycle_starts(starts: Vec<usize>) {
    if let Ok(mut slot) = start_cache().lock()
        && starts.capacity() >= slot.capacity()
    {
        *slot = starts;
    }
}

#[cfg(feature = "parallel")]
fn parse_frames_parallel_bytes(
    bytes: &[u8],
    num_threads: Option<usize>,
) -> Vec<Result<types::ConFrame, error::ParseError>> {
    parse_bytes_timed(bytes, num_threads).slots
}

/// Frame starts for a pool of `workers`.
///
/// Equal byte spans stay arithmetic. Anything else builds the newline
/// index on the pool and walks headers by line count, so the walk does
/// not reread atom rows. One worker keeps the serial byte walk.
#[cfg(feature = "parallel")]
fn parallel_boundaries(bytes: &[u8], workers: usize) -> (Vec<usize>, u8) {
    if workers >= 2 {
        if let Some(bounds) = equal_span_boundaries(bytes, workers) {
            return (bounds, SCAN_EQUAL_SPAN);
        }
        let newlines = newline_positions(bytes, workers);
        let mut scanner = ConFrameIterator::from_bytes(bytes);
        scanner.lines.index_line = 0;
        scanner.lines.newlines = Some(newlines);
        return (collect_frame_starts(scanner, true), SCAN_INDEXED);
    }
    (
        collect_frame_starts(ConFrameIterator::from_bytes(bytes), true),
        SCAN_SERIAL,
    )
}

/// Scan, slot allocation, and worker parse of `bytes`.
///
/// `Some(n)` with `n >= 2` uses a pool of that size. Every other count
/// stays on the calling thread. `None` follows [`scan_thread_count`].
/// The pool lookup or build is `pool_s`. `pool_join_s` is zero, and the
/// caller that drops the pool handle times that drop. Neither one is
/// inside the scan or the parse.
#[cfg(feature = "parallel")]
fn parse_bytes_timed(bytes: &[u8], num_threads: Option<usize>) -> TimedParse {
    let parse_workers = match num_threads {
        Some(n) if n >= 2 => n,
        _ => 1,
    };
    let run = || {
        let fault0 = process_minflt();
        let t_scan = std::time::Instant::now();
        // Equal-length frames skip the serial header walk. Anything else
        // still walks headers on this thread. Workers then parse the
        // spans in file order.
        let (boundaries, scan_kind) = parallel_boundaries(bytes, parse_workers);
        let scan_s = t_scan.elapsed().as_secs_f64();
        let scan_minflt = process_minflt().saturating_sub(fault0);
        let parsed = parse_into_slots_timed(
            bytes,
            bytes.len(),
            &boundaries,
            parse_workers,
            |start, end| parse_byte_span(bytes, &boundaries, start, end),
        );
        recycle_starts(boundaries);
        (parsed, scan_s, scan_kind, scan_minflt)
    };
    let (pool_s, pool, packed) = match num_threads {
        None => (0.0, None, run()),
        Some(n) if n <= 1 => {
            let _ = n;
            keep_parse_pages();
            let fault0 = process_minflt();
            let t_scan = std::time::Instant::now();
            let boundaries = collect_frame_starts(ConFrameIterator::from_bytes(bytes), true);
            let scan_s = t_scan.elapsed().as_secs_f64();
            let scan_minflt = process_minflt().saturating_sub(fault0);
            let parsed =
                parse_into_slots_timed(bytes, bytes.len(), &boundaries, 1, |start, end| {
                    parse_byte_span(bytes, &boundaries, start, end)
                });
            (0.0, None, (parsed, scan_s, SCAN_SERIAL, scan_minflt))
        }
        Some(n) => {
            let t_pool = std::time::Instant::now();
            match shared_pool(n) {
                Some(pool) => {
                    let built = t_pool.elapsed().as_secs_f64();
                    PARSE_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let t_wake = std::time::Instant::now();
                    let (wake, body) = pool.install(|| {
                        let wake = t_wake.elapsed().as_secs_f64();
                        (wake, run())
                    });
                    // The same workers serve later files of this width.
                    // Their freed blocks stay warm for the next parse.
                    (built + wake, Some(pool), body)
                }
                None => (t_pool.elapsed().as_secs_f64(), None, run()),
            }
        }
    };
    let (parsed, scan_s, scan_kind, scan_minflt) = packed;
    TimedParse {
        slots: parsed.slots,
        pool,
        pool_s,
        pool_join_s: 0.0,
        scan_s,
        scan_minflt,
        slot_alloc_s: parsed.alloc_s,
        worker_parse_s: parsed.work_s,
        worker_sum_s: parsed.sum_s,
        worker_max_s: parsed.max_s,
        chunk_s: parsed.chunk_s,
        worker_minflt: parsed.worker_minflt,
        share_frames: parsed.share_frames,
        share_bytes: parsed.share_bytes,
        fail_lines: parsed.fail_lines,
        llc_misses: sample_llc_misses(),
        numa_remote: numa_remote_pages(),
        scan_kind,
    }
}

/// Count frames by parsing them.
///
/// The count uses the same checks as a full read, so a file the reader
/// rejects is not reported as that many frames. A rejected frame is
/// [`LoadError::Parse`] with that frame's file line and 0-based index,
/// including when the failure is after the first frame.
///
/// A long file that is not mapped is parsed as it is read.
pub fn count_frames(path: &Path) -> Result<usize, LoadError> {
    crate::fsclass::retry_stale(load_is_stale, || {
        // The same parse as a full read. A header walk accepts files whose rows
        // the reader rejects, so the count and the read would disagree.
        let mut n = 0usize;
        match crate::compression::open_text(path).map_err(load_error_from_box)? {
            Ok(text) => {
                let mut reader = crate::stream::ConFrameReader::new(text);
                while let Some(frame) = reader.next() {
                    frame.map_err(|err| reader.located(err))?;
                    n += 1;
                }
            }
            Err(source) => {
                let mut iter = ConFrameIterator::from_bytes(source.as_slice());
                while let Some(frame) = iter.next() {
                    frame.map_err(|err| LoadError::Parse(iter.located(err)))?;
                    n += 1;
                }
            }
        }
        Ok(n)
    })
}

/// The frame `parse` finds in the lines at the start of a file, unless the
/// lines after them could change it.
fn frame_of_head<E>(
    head: &[u8],
    parse: impl Fn(&mut ConFrameIterator<'_>) -> Result<types::ConFrame, E>,
) -> Option<types::ConFrame> {
    let mut iter = ConFrameIterator::from_bytes(head);
    iter.mark_prefix();
    parse(&mut iter).ok().filter(|_| !iter.needs_more())
}

/// The frame that `parse` finds in the file at `path`.
///
/// A file that is not mapped is read only as far as [`frame_of_head`] needs.
/// An error comes from the whole file.
fn parse_one<E>(
    path: &Path,
    load_error: impl Fn(Box<dyn std::error::Error>) -> E,
    parse: impl Fn(&mut ConFrameIterator<'_>) -> Result<types::ConFrame, E>,
) -> Result<types::ConFrame, E> {
    let head = crate::compression::read_head(path, |head| frame_of_head(head, &parse));
    match head.map_err(load_error)? {
        Ok(frame) => Ok(frame),
        Err(source) => parse(&mut ConFrameIterator::from_bytes(source.as_slice())),
    }
}

/// Reads only the first frame from a file.
///
/// More efficient than `read_all_frames` for single-frame access because it
/// stops parsing after the first frame rather than collecting all of them.
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use readcon_core::iterators::read_first_frame;
/// let frame = read_first_frame(std::path::Path::new("resources/test/tiny_cuh2.con"))?;
/// println!("{:?} {}", frame.header.boxl, frame.atom_data.len());
/// assert!(!frame.atom_data.is_empty());
/// # Ok(())
/// # }
/// ```
pub fn read_first_frame(path: &Path) -> Result<types::ConFrame, Box<dyn std::error::Error>> {
    parse_one(
        path,
        |err| err,
        |iter| match iter.next() {
            Some(Ok(frame)) => Ok(frame),
            Some(Err(e)) => {
                let line = iter.error_line(&e);
                Err(error::LocatedParseError::new(e, line, 0).into())
            }
            None => Err("No frames found in file".into()),
        },
    )
}

/// Skip `index` frames (no atom parse), then parse the next one.
///
/// `index == 0` is [`read_first_frame`]. Out of range is an error.
pub fn read_nth_frame(
    path: &Path,
    index: usize,
) -> Result<types::ConFrame, Box<dyn std::error::Error>> {
    let parse = |iter: &mut ConFrameIterator<'_>| {
        let skipped = iter.skip_frames(index)?;
        if skipped < index {
            return Err(format!("frame {index} out of range (only {skipped} frames)").into());
        }
        match iter.next() {
            Some(Ok(frame)) => Ok(frame),
            Some(Err(e)) => {
                let line = iter.error_line(&e);
                Err(error::LocatedParseError::new(e, line, index as u64).into())
            }
            None => Err(format!("frame {index} out of range").into()),
        }
    };
    parse_one(path, |err| err, parse)
}

/// Same as [`read_nth_frame`] on an already-loaded buffer.
pub fn read_nth_frame_from_text(
    text: &str,
    index: usize,
) -> Result<types::ConFrame, Box<dyn std::error::Error>> {
    let mut iter = ConFrameIterator::new(text);
    let skipped = iter.skip_frames(index)?;
    if skipped < index {
        return Err(format!("frame {index} out of range (only {skipped} frames)").into());
    }
    match iter.next() {
        Some(Ok(frame)) => Ok(frame),
        Some(Err(e)) => Err(Box::new(e)),
        None => Err(format!("frame {index} out of range").into()),
    }
}

/// Reads all frames using the checked `.rcidx` sidecar next to `path`.
///
/// Uncompressed input uses (and refreshes) `path.rcidx`; compressed
/// input is scanned in memory each time. UTF-8 is validated in
/// newline-aligned slices.
#[cfg(feature = "parallel")]
pub fn read_all_frames_indexed(
    path: &Path,
    num_threads: Option<usize>,
) -> Result<Vec<types::ConFrame>, Box<dyn std::error::Error>> {
    let contents = match crate::compression::read_file_contents(path) {
        Ok(contents) => contents,
        Err(err) => {
            // A whole-buffer UTF-8 rejection hides the line the parser
            // would name. The byte reader is the same verdict as a full read.
            // A pipe already spent its bytes on that first read. They ride
            // on the error, because a second open waits for a new writer.
            let err = match err.downcast::<std::io::Error>() {
                Ok(io_err) => {
                    if let Some(rejected) = io_err
                        .get_ref()
                        .and_then(|inner| inner.downcast_ref::<crate::compression::RejectedBytes>())
                    {
                        let bytes = rejected.bytes.clone();
                        return Ok(frames_from_bytes_located(&bytes, num_threads)?);
                    }
                    let message = io_err.to_string();
                    if message.contains("UTF-8") || message.contains("utf-8") {
                        let source = crate::compression::read_bytes_owned(path)?;
                        return Ok(frames_from_bytes_located(source.as_slice(), num_threads)?);
                    }
                    return Err(io_err);
                }
                Err(err) => err,
            };
            let message = err.to_string();
            if message.contains("UTF-8") || message.contains("utf-8") {
                let source = crate::compression::read_bytes_owned(path)?;
                return Ok(frames_from_bytes_located(source.as_slice(), num_threads)?);
            }
            return Err(err);
        }
    };
    // Set when the stat this read already does says the path is not a file.
    // The fallback below must not stat again: a regular file keeps its
    // old stat count, and a pipe must not be opened a second time.
    let nonfile = std::sync::atomic::AtomicBool::new(false);
    let read = || -> Result<Vec<types::ConFrame>, Box<dyn std::error::Error + Send + Sync>> {
        let text = contents.as_str_sliced()?;
        let idx = match contents {
            crate::compression::FileContents::Mapped(_) => {
                crate::frame_index::load_or_build(path, text, true)?
            }
            crate::compression::FileContents::Owned(_) => {
                let meta = std::fs::metadata(path)?;
                nonfile.store(!meta.is_file(), std::sync::atomic::Ordering::Relaxed);
                crate::frame_index::load_or_build(path, text, meta.len() == text.len() as u64)?
            }
        };
        let offs: Vec<usize> = idx.offsets.iter().map(|&o| o as usize).collect();
        parse_frames_at_offsets(text, &offs, num_threads)
            .into_iter()
            .map(|r| r.map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>))
            .collect()
    };
    // The UTF-8 check and the sidecar check use rayon. A threaded read runs
    // them on its own pool, because rayon's global pool has no workers in a
    // forked child.
    let frames = match num_threads {
        Some(n) if n >= 2 => match shared_pool(n) {
            Some(pool) => pool.install(read),
            None => read(),
        },
        _ => read(),
    };
    // The sidecar splits on text shape. A span that is not one frame, and a
    // file that links ids across frames, is read again with the same parser
    // as every other entry point.
    match frames {
        Ok(frames) if !crate::types::persistent_ids_requested(&frames) => Ok(frames),
        _ => {
            // A pipe was consumed by the first read. Opening it again waits
            // for a writer that has finished. A regular file is opened
            // again, as before, and `nonfile` came from the stat above.
            if nonfile.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok(frames_from_bytes_located(contents.as_bytes(), num_threads)?);
            }
            let source = crate::compression::read_bytes_owned(path)?;
            Ok(frames_from_bytes_located(source.as_slice(), num_threads)?)
        }
    }
}

enum IndexStep {
    Stay(usize),
    Missing(usize),
    Landed(usize, usize),
    Short(usize, usize),
}

struct IndexedSpan {
    start: usize,
    content_end: usize,
    next_pos: usize,
}

/// Lines in `bytes`, counting a final line that has no `\n`.
fn line_count(nl: &[usize], len: usize) -> usize {
    if len == 0 {
        0
    } else if nl.last().copied() == Some(len - 1) {
        nl.len()
    } else {
        nl.len() + 1
    }
}

fn line_start_pos(nl: &[usize], len: usize, line_no: usize) -> usize {
    if line_no == 0 {
        return 0;
    }
    if line_no >= line_count(nl, len) {
        return len;
    }
    nl[line_no - 1] + 1
}

/// Line index of the line that contains `pos`, or the line count at `len`.
fn line_no_for_pos(nl: &[usize], len: usize, pos: usize) -> usize {
    if pos >= len {
        return line_count(nl, len);
    }
    nl.partition_point(|&p| p < pos)
}

fn indexed_span(nl: &[usize], bytes: &[u8], line_no: usize) -> Option<IndexedSpan> {
    let len = bytes.len();
    if line_no >= line_count(nl, len) {
        return None;
    }
    let start = if line_no == 0 { 0 } else { nl[line_no - 1] + 1 };
    let (raw_end, next_pos) = if line_no < nl.len() {
        (nl[line_no], nl[line_no] + 1)
    } else {
        (len, len)
    };
    let mut content_end = raw_end;
    if content_end > start && bytes[content_end - 1] == b'\r' {
        content_end -= 1;
    }
    Some(IndexedSpan {
        start,
        content_end,
        next_pos,
    })
}

/// `n` cuts covering `0..=len`. A cut may fall in the middle of a header line.
#[cfg(feature = "parallel")]
fn equal_cuts(len: usize, n: usize) -> Vec<usize> {
    let n = n.max(1);
    let mut cuts = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let at = ((i as u128) * (len as u128) / (n as u128)) as usize;
        let at = at.min(len);
        if cuts.last().copied() != Some(at) {
            cuts.push(at);
        }
    }
    if cuts.last().copied() != Some(len) {
        cuts.push(len);
    }
    cuts
}

/// Newline offsets in `bytes`.
///
/// `cuts` splits the buffer into `[cuts[i], cuts[i + 1])`. Each piece is
/// scanned on its own and the offsets are concatenated. A `\n` belongs to
/// the piece that contains that byte, so a header line whose body crosses
/// a cut still contributes one newline.
#[cfg(feature = "parallel")]
fn newline_positions_at_cuts(bytes: &[u8], cuts: &[usize]) -> Vec<usize> {
    let spans: Vec<(usize, usize)> = cuts
        .windows(2)
        .map(|w| (w[0].min(bytes.len()), w[1].min(bytes.len())))
        .filter(|(start, end)| start < end)
        .collect();
    if spans.len() <= 1 {
        let (start, end) = spans.first().copied().unwrap_or((0, 0));
        return memchr::memchr_iter(b'\n', &bytes[start..end])
            .map(|p| start + p)
            .collect();
    }
    // The current Rayon pool, or the global pool when the caller has not
    // installed one. Chunk count is the worker cap: two chunks do not
    // wake every core.
    use rayon::prelude::*;
    let parts: Vec<Vec<usize>> = spans
        .par_iter()
        .map(|&(start, end)| {
            memchr::memchr_iter(b'\n', &bytes[start..end])
                .map(|p| start + p)
                .collect()
        })
        .collect();
    let mut all = Vec::with_capacity(bytes.len() / 32);
    for part in parts {
        all.extend(part);
    }
    all
}

#[cfg(feature = "parallel")]
fn newline_positions(bytes: &[u8], threads: usize) -> Vec<usize> {
    newline_positions_at_cuts(bytes, &equal_cuts(bytes.len(), threads))
}

/// Worker count for a newline scan.
///
/// `Some(n)` with `n >= 2` uses that many workers at every file length.
/// A file shorter than two bytes has nothing to split, and [`equal_cuts`]
/// drops a cut that repeats the previous byte, so a short file does not
/// invent an empty chunk. `None`, `Some(0)`, and `Some(1)` stay on the
/// calling thread. An omitted count must not start the global pool:
/// that pool made a one-frame file slower. There is no byte-length
/// cutoff taken from one host.
#[cfg(feature = "parallel")]
fn scan_thread_count(num_threads: Option<usize>, len: usize) -> usize {
    let requested = match num_threads {
        Some(n) if n >= 2 => n,
        _ => return 1,
    };
    if len < 2 { 1 } else { requested }
}

/// I/O, UTF-8, or a located parse failure while loading a path.
#[derive(Debug)]
pub enum LoadError {
    Io(std::io::Error),
    Utf8(std::str::Utf8Error),
    Parse(error::LocatedParseError),
    /// The path opened and decoded, and it held no frame.
    Empty,
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Io(e) => write!(f, "{e}"),
            LoadError::Utf8(e) => write!(f, "{e}"),
            LoadError::Parse(e) => write!(f, "{e}"),
            LoadError::Empty => write!(f, "no frames found in file"),
        }
    }
}

impl std::error::Error for LoadError {}

fn load_error_from_box(err: Box<dyn std::error::Error>) -> LoadError {
    if let Some(io) = err.downcast_ref::<std::io::Error>() {
        return LoadError::Io(std::io::Error::new(io.kind(), io.to_string()));
    }
    LoadError::Io(std::io::Error::other(err.to_string()))
}

/// 1-based line number of the line that contains `byte`.
#[cfg(feature = "parallel")]
fn file_line_at(text: &str, byte: usize) -> u32 {
    let end = byte.min(text.len());
    1 + text.as_bytes()[..end]
        .iter()
        .filter(|&&b| b == b'\n')
        .count() as u32
}

/// Collect every frame, keeping the line and frame index of the first error.
pub fn frames_from_text_located(
    text: &str,
    num_threads: Option<usize>,
) -> Result<Vec<types::ConFrame>, error::LocatedParseError> {
    #[cfg(feature = "parallel")]
    {
        // A caller that does not ask for a pool stays on this thread.
        // Starting the global pool for a long file made a one-frame read slower.
        let use_parallel = matches!(num_threads, Some(n) if n >= 2);
        if use_parallel {
            let pool = num_threads.filter(|&n| n >= 2);
            return collect_parallel_located(text, pool);
        }
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = num_threads;
    }
    let mut frames = Vec::new();
    let mut iter = ConFrameIterator::new(text);
    let mut index = 0u64;
    while let Some(item) = iter.next() {
        match item {
            Ok(frame) => {
                frames.push(frame);
                index += 1;
            }
            Err(e) => {
                let line = iter.error_line(&e);
                return Err(error::LocatedParseError::new(e, line, index));
            }
        }
    }
    Ok(frames)
}

/// Read every frame from `path`, with the line and frame index of the first error.
pub fn read_all_frames_located(
    path: &Path,
    num_threads: Option<usize>,
) -> Result<Vec<types::ConFrame>, LoadError> {
    if matches!(num_threads, Some(n) if n >= 2) {
        let source = crate::compression::read_bytes_owned(path).map_err(load_error_from_box)?;
        return frames_from_bytes_located(source.as_slice(), num_threads).map_err(LoadError::Parse);
    }
    stream_frames(path)
}

/// Read the first frame from `path`, with a line number on failure.
pub fn read_first_frame_located(path: &Path) -> Result<types::ConFrame, LoadError> {
    parse_one(path, load_error_from_box, |iter| match iter.next() {
        Some(Ok(frame)) => Ok(frame),
        Some(Err(e)) => {
            let line = iter.error_line(&e);
            Err(LoadError::Parse(error::LocatedParseError::new(e, line, 0)))
        }
        None => Err(LoadError::Empty),
    })
}

/// Skip `index` frames, then parse one, with a line number on failure.
pub fn read_nth_frame_located(path: &Path, index: usize) -> Result<types::ConFrame, LoadError> {
    parse_one(path, load_error_from_box, |iter| nth_located(iter, index))
}

fn nth_located(
    iter: &mut ConFrameIterator<'_>,
    index: usize,
) -> Result<types::ConFrame, LoadError> {
    match iter.skip_frames_counted(index) {
        Ok(skipped) if skipped == index => {}
        Ok(skipped) => {
            return Err(LoadError::Parse(error::LocatedParseError::new(
                error::ParseError::IncompleteFrame,
                iter.lines.line_no(),
                skipped as u64,
            )));
        }
        Err((failed_at, e)) => {
            let line = iter.error_line(&e);
            return Err(LoadError::Parse(error::LocatedParseError::new(
                e,
                line,
                failed_at as u64,
            )));
        }
    }
    match iter.next() {
        Some(Ok(frame)) => Ok(frame),
        Some(Err(e)) => {
            let line = iter.error_line(&e);
            Err(LoadError::Parse(error::LocatedParseError::new(
                e,
                line,
                index as u64,
            )))
        }
        None => Err(LoadError::Parse(error::LocatedParseError::new(
            error::ParseError::IncompleteFrame,
            iter.lines.line_no(),
            index as u64,
        ))),
    }
}

fn collect_frame_starts(scanner: ConFrameIterator<'_>, skip_whitespace_tail: bool) -> Vec<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            // One AVX2 entry so the line skip stays in this function.
            // A separate call per block pays for an AVX/SSE transition.
            // SAFETY: the runtime check above is the AVX2 and POPCNT contract.
            return unsafe { collect_frame_starts_avx2(scanner, skip_whitespace_tail) };
        }
    }
    collect_frame_starts_inner(scanner, skip_whitespace_tail)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,popcnt")]
unsafe fn collect_frame_starts_avx2(
    scanner: ConFrameIterator<'_>,
    skip_whitespace_tail: bool,
) -> Vec<usize> {
    collect_frame_starts_inner(scanner, skip_whitespace_tail)
}

#[inline(always)]
fn collect_frame_starts_inner(
    mut scanner: ConFrameIterator<'_>,
    skip_whitespace_tail: bool,
) -> Vec<usize> {
    // Callers used to skip only an ASCII tail. Every scan now stops where
    // the sequential reader stops, so the flag no longer changes the result.
    let _ = skip_whitespace_tail;
    let mut boundaries = Vec::new();
    loop {
        scanner.lines.clear_peek();
        let start = scanner.lines.pos;
        // A whitespace tail, including Unicode space, is not another frame
        // (CON-frame.1).
        if no_frame_at(scanner.lines.bytes, start) {
            break;
        }
        boundaries.push(start);
        match scanner.scan_declared_frame(None) {
            Some(Ok(())) => {}
            Some(Err(_)) | None => break,
        }
    }
    boundaries
}

/// Serial header walk. This is the reference the chunked scan must match.
pub fn frame_start_offsets_serial(file_contents: &str) -> Vec<usize> {
    collect_frame_starts(ConFrameIterator::new(file_contents), false)
}

#[cfg(feature = "parallel")]
fn scanner_with_newlines<'a>(text: &'a str, newlines: Vec<usize>) -> ConFrameIterator<'a> {
    let mut scanner = ConFrameIterator::new(text);
    scanner.lines.index_line = 0;
    scanner.lines.newlines = Some(newlines);
    scanner
}

#[cfg(feature = "parallel")]
fn frame_start_offsets_indexed(text: &str, newlines: Vec<usize>) -> Vec<usize> {
    collect_frame_starts(scanner_with_newlines(text, newlines), false)
}

/// Frame starts for `text` when the newline scan is split at `cuts`.
///
/// `cuts` is the chunk edges, including 0 and `text.len()`. A cut inside a
/// header line is the straddling case: the stitched offsets are still the
/// serial offsets.
#[cfg(all(feature = "parallel", test))]
fn frame_start_offsets_at_cuts(text: &str, cuts: &[usize]) -> Vec<usize> {
    let newlines = newline_positions_at_cuts(text.as_bytes(), cuts);
    frame_start_offsets_indexed(text, newlines)
}

/// Frame start byte offsets via [`ConFrameIterator::forward_fast`] (no atom parse).
///
/// Stops at the first skip error (that start is still included).
///
/// With the `parallel` feature and more than one worker, the buffer is
/// split into chunks and the newline bytes are scanned together. The
/// length of the buffer does not choose the worker count. The chunks
/// are not aligned to lines. A header
/// that straddles a cut is one line, because each `\n` is recorded by the
/// chunk that holds that byte and the lists are stitched in order. The
/// returned offsets match the serial walk.
pub fn frame_start_offsets(file_contents: &str) -> Vec<usize> {
    frame_start_offsets_with_threads(file_contents, None)
}

/// [`frame_start_offsets`] using `num_threads` chunks.
///
/// `None` uses the machine's parallelism. `Some(0)` and `Some(1)` stay on
/// the calling thread. The offsets do not depend on the thread count.
///
/// The timed work includes the cut setup, the per-chunk scans, the
/// stitch, and the frame walk that reads the stitched newline index.
pub fn frame_start_offsets_with_threads(
    file_contents: &str,
    num_threads: Option<usize>,
) -> Vec<usize> {
    #[cfg(feature = "parallel")]
    {
        let threads = scan_thread_count(num_threads, file_contents.len());
        if threads >= 2 {
            let newlines = newline_positions(file_contents.as_bytes(), threads);
            return frame_start_offsets_indexed(file_contents, newlines);
        }
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = num_threads;
    }
    frame_start_offsets_serial(file_contents)
}

/// Parses frames in parallel using rayon, splitting on frame boundaries.
///
/// Phase 1: frame starts from a serial [`ConFrameIterator::forward_fast`]
/// walk. The header names each block's line count, so the walk does not
/// parse atom rows. Phase 2 parses those spans on a Rayon pool and
/// stores the frames in file order. See [`parse_frames_parallel_with_threads`].
///
/// Requires the `parallel` feature.
#[cfg(feature = "parallel")]
pub fn parse_frames_parallel(
    file_contents: &str,
) -> Vec<Result<types::ConFrame, error::ParseError>> {
    parse_frames_parallel_with_threads(file_contents, None)
}

/// Like [`parse_frames_parallel`], but `Some(n)` with `n >= 2` parses on
/// a Rayon pool of that size. `None`, `Some(0)`, and `Some(1)` stay on
/// the calling thread.
///
/// The boundary walk is serial. The parse ranges are byte-balanced and
/// the frames come back in file order, field for field with a serial
/// iterator.
///
/// Requires the `parallel` feature.
#[cfg(feature = "parallel")]
pub fn parse_frames_parallel_with_threads(
    file_contents: &str,
    num_threads: Option<usize>,
) -> Vec<Result<types::ConFrame, error::ParseError>> {
    let parse_workers = match num_threads {
        Some(n) if n >= 2 => n,
        _ => 1,
    };
    let run = || {
        // A whitespace tail is not a frame. The serial iterator stops
        // there. The offset scan used by callers still records that byte
        // when a skip error includes it.
        let (boundaries, _kind) = parallel_boundaries(file_contents.as_bytes(), parse_workers);
        parse_into_slots(
            file_contents.as_bytes(),
            file_contents.len(),
            &boundaries,
            parse_workers,
            |start, end| parse_text_span(file_contents, &boundaries, start, end),
        )
    };
    match num_threads {
        Some(n) if n >= 2 => match shared_pool(n) {
            Some(pool) => pool.install(run),
            None => run(),
        },
        _ => run(),
    }
}

/// Phase 2 of [`parse_frames_parallel_with_threads`]: parse the frames
/// that start at `boundaries` (strictly increasing byte offsets into
/// `file_contents`; frame `i` ends where frame `i + 1` starts).
///
/// Offsets may come from [`frame_start_offsets`] or from a checked
/// [`crate::frame_index::FrameIndex`]. The output slots are allocated
/// first. Each worker then fills one contiguous index range. Results
/// stay in frame order.
///
/// The timer for this function starts after `boundaries` exist. It
/// includes slot allocation and the worker parse. It does not include
/// the newline scan or the stitch.
///
/// Requires the `parallel` feature.
#[cfg(feature = "parallel")]
pub fn parse_frames_at_offsets(
    file_contents: &str,
    boundaries: &[usize],
    num_threads: Option<usize>,
) -> Vec<Result<types::ConFrame, error::ParseError>> {
    let workers = match num_threads {
        Some(n) if n <= 1 => 1,
        Some(n) => n,
        None => rayon::current_num_threads().max(1),
    };
    let run = || {
        parse_into_slots(
            file_contents.as_bytes(),
            file_contents.len(),
            boundaries,
            workers,
            |start, end| parse_text_span(file_contents, boundaries, start, end),
        )
    };
    match num_threads {
        Some(n) if n >= 2 => match shared_pool(n) {
            Some(pool) => pool.install(run),
            None => run(),
        },
        _ => run(),
    }
}

/// Seconds for one phased read. The open time is the file read or the
/// map. Scan, slot allocation, and the worker parse are separate.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReadPhaseTimes {
    pub open_mmap_s: f64,
    /// Finding the shared pool, and building it on the first read at this
    /// width. Zero when the call stays on one thread.
    pub pool_s: f64,
    /// Dropping this read's handle to the shared pool after the scan and
    /// the parse. The pool stays for the process and its workers are not
    /// joined, so this is the handle drop only. Zero when the call stays
    /// on one thread.
    pub pool_join_s: f64,
    pub scan_s: f64,
    pub slot_alloc_s: f64,
    pub worker_parse_s: f64,
    /// Moving each parsed `Result` into the frame vector.
    pub finish_s: f64,
    /// Sum of per-chunk parse times. This is CPU time, not wall time.
    pub worker_sum_s: f64,
    /// Slowest parse chunk. This is inside `worker_parse_s`.
    pub worker_max_s: f64,
    /// Drop of the mapped or owned file buffer after the parse.
    pub close_s: f64,
    /// Wake of the worker pool and the other gaps inside the read.
    pub schedule_s: f64,
    /// Minor faults during the scan.
    pub scan_minflt: i64,
    /// Sum of per-worker minor faults during the parse.
    pub parse_minflt: i64,
    /// LLC read misses, or `-1` when the guest refuses the counter.
    pub llc_misses: i64,
    /// Pages on a node other than node 0. Zero on a one-node guest.
    pub numa_remote: i64,
    /// Minor faults while the coordinate slab is filled.
    pub slab_minflt: i64,
    /// Minor faults during the touch checksum.
    pub touch_minflt: i64,
    /// True when the bytes came from a map rather than an owned buffer.
    pub mapped: bool,
}

/// Frames from one phased read, plus the byte length of the buffer.
pub struct PhasedFrames {
    pub frames: Vec<types::ConFrame>,
    pub phases: ReadPhaseTimes,
    pub n_bytes: usize,
    /// Per-chunk parse seconds, in claim order.
    pub chunk_s: Vec<f64>,
    /// [`SCAN_SERIAL`], [`SCAN_INDEXED`], or [`SCAN_EQUAL_SPAN`] when
    /// `parallel` is on. Zero otherwise.
    pub scan_kind: u8,
    /// Minor faults on each parse worker.
    pub worker_minflt: Vec<i64>,
    /// Frames in each worker share.
    pub share_frames: Vec<u64>,
    /// File bytes in each worker share.
    pub share_bytes: Vec<u64>,
    /// Pool kept for the slab, the touch, and frame teardown.
    #[cfg(feature = "parallel")]
    pub pool: Option<std::sync::Arc<rayon::ThreadPool>>,
}

/// Read `path` and time open, scan, slot allocation, and the worker parse.
///
/// Plain text at or above the map threshold is mapped. Smaller files and
/// compressed files are owned buffers. `Some(n)` with `n >= 2` parses on
/// that many workers. Every other count parses on the calling thread.
/// The frame list matches [`frames_from_bytes`].
///
#[cfg(feature = "parallel")]
type PipedFrames = (Vec<types::ConFrame>, f64, f64);

/// A parse failure is the [`error::LocatedParseError`] from the parse
/// that failed. The path is not opened again.
/// Inflate each indexed member and parse its coordinate rows on that same
/// worker, with no barrier between the two. Old indexes without a row
/// table return `None` and the caller keeps the full-buffer parser.
#[cfg(feature = "parallel")]
fn piped_stock_frames(
    file: &[u8],
    threads: usize,
) -> Result<Option<PipedFrames>, Box<dyn std::error::Error>> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let Some(index) = crate::compression::indexed_members(file) else {
        return Ok(None);
    };
    if threads < 2 {
        return Ok(None);
    }
    // A flipped length or row count must not overflow the sum or reserve
    // a buffer the compressed file cannot hold. The full parser reads it.
    let Some(plain_total) = crate::compression::trusted_plain_total(file.len(), &index.plain)
    else {
        return Ok(None);
    };
    let Some(n) = crate::compression::trusted_row_total(plain_total, &index.rows) else {
        return Ok(None);
    };
    if n == 0 {
        return Ok(None);
    }
    let t_alloc = std::time::Instant::now();
    let mut offset = Vec::with_capacity(index.plain.len());
    let mut cursor = 0usize;
    for len in &index.plain {
        offset.push(cursor);
        cursor += *len;
    }
    let mut ends = index.starts[1..].to_vec();
    ends.push(file.len());
    let header: std::sync::Mutex<Option<types::FrameHeader>> = std::sync::Mutex::new(None);
    let symbols: std::sync::Mutex<Vec<(std::sync::Arc<str>, usize)>> =
        std::sync::Mutex::new(Vec::new());
    let ready = AtomicBool::new(false);
    let failed = AtomicBool::new(false);
    let all_plain = AtomicBool::new(true);
    let spec = std::sync::atomic::AtomicU32::new(0);
    let row_origin = std::sync::atomic::AtomicUsize::new(0);
    let mut xyz = Vec::<f64>::with_capacity(n.saturating_mul(3));
    let mut ids = Vec::<u64>::with_capacity(n);
    let mut flags = Vec::<[bool; 3]>::with_capacity(n);
    let mut atoms = crate::types::take_atom_spare(n);
    unsafe { atoms.set_len(n) };
    let error: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let alloc_s = t_alloc.elapsed().as_secs_f64();
    let nworkers = threads.min(index.plain.len()).max(1);
    let t_scope = std::time::Instant::now();
    let xyz_addr = xyz.as_mut_ptr() as usize;
    let ids_addr = ids.as_mut_ptr() as usize;
    let flags_addr = flags.as_mut_ptr() as usize;
    let atoms_addr = atoms.as_mut_ptr() as usize;
    crate::parser::on_pool(nworkers, || {
        rayon::scope(|scope| {
            for worker in 0..nworkers {
                let index = &index;
                let offset = &offset;
                let ends = &ends;
                let header = &header;
                let symbols = &symbols;
                let error = &error;
                let ready = &ready;
                let failed = &failed;
                let all_plain = &all_plain;
                let spec = &spec;
                let row_origin = &row_origin;
                scope.spawn(move |_| {
                    let xyz_ptr = xyz_addr as *mut f64;
                    let ids_ptr = ids_addr as *mut u64;
                    let flags_ptr = flags_addr as *mut [bool; 3];
                    let atoms_ptr = atoms_addr as *mut std::mem::MaybeUninit<types::AtomDatum>;
                    // One inflate buffer per pool thread, kept after the first file.
                    thread_local! {
                        static INFLATE_BUF: std::cell::RefCell<Vec<u8>> =
                            const { std::cell::RefCell::new(Vec::new()) };
                    }
                    crate::parser::pin_worker(worker);
                    let mut symbol: Option<std::sync::Arc<str>> = None;
                    let mut member = worker;
                    while member < index.plain.len() {
                        let src = &file[index.starts[member]..ends[member]];
                        let plain_len = index.plain[member];
                        let parsed = INFLATE_BUF.with(|cell| {
                            let mut buf = cell.borrow_mut();
                            buf.clear();
                            if buf.capacity() < plain_len {
                                let extra = plain_len - buf.len();
                                buf.reserve(extra);
                            }
                            unsafe { buf.set_len(plain_len) };
                            if let Err(err) = crate::compression::inflate_member(
                                index.gzip,
                                src,
                                &mut buf[..plain_len],
                            ) {
                                return Err(err.to_string());
                            }
                            if member == 0 {
                                match stock_header(&buf[..plain_len]) {
                                    Some((parsed, syms, origin)) => {
                                        spec.store(parsed.spec_version, Ordering::Release);
                                        row_origin.store(origin, Ordering::Release);
                                        *symbols.lock().unwrap_or_else(|p| p.into_inner()) = syms;
                                        *header.lock().unwrap_or_else(|p| p.into_inner()) =
                                            Some(parsed);
                                        ready.store(true, Ordering::Release);
                                    }
                                    None => {
                                        // More than one species, or a header this
                                        // fast path does not own. Stop the other
                                        // workers and let the full parser read
                                        // the concatenated members.
                                        failed.store(true, Ordering::Release);
                                        return Ok(());
                                    }
                                }
                            }
                            let (base, count) = index.rows[member];
                            if count == 0 {
                                return Ok(());
                            }
                            while !ready.load(Ordering::Acquire) {
                                if failed.load(Ordering::Acquire) {
                                    return Ok(());
                                }
                                std::thread::yield_now();
                            }
                            if symbol.is_none() {
                                symbol = symbols
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .first()
                                    .map(|(sym, _)| sym.clone());
                            }
                            let Some(symbol) = symbol.as_ref() else {
                                return Err("indexed frame has no species".into());
                            };
                            let spec_v = spec.load(Ordering::Acquire);
                            let origin = row_origin.load(Ordering::Acquire);
                            let local = origin.saturating_sub(offset[member]);
                            let row = base as usize;
                            let nrows = count as usize;
                            if row.checked_add(nrows).map(|end| end <= n) != Some(true) {
                                return Err("indexed row is outside the frame".into());
                            }
                            if let Err(err) = crate::parser::parse_coord_run(
                                &buf[..plain_len],
                                local,
                                nrows,
                                spec_v,
                                row,
                                Some(symbol),
                                crate::parser::CoordRunOut {
                                    xyz: xyz_ptr,
                                    ids: ids_ptr,
                                    flags: flags_ptr,
                                    atoms: atoms_ptr,
                                    all_plain,
                                },
                            ) {
                                return Err(err.to_string());
                            }
                            Ok(())
                        });
                        if let Err(err) = parsed {
                            *error.lock().unwrap_or_else(|p| p.into_inner()) = Some(err);
                            failed.store(true, Ordering::Release);
                            return;
                        }
                        if failed.load(Ordering::Acquire) {
                            return;
                        }
                        member += nworkers;
                    }
                });
            }
        });
    });
    let scope_s = t_scope.elapsed().as_secs_f64();
    if let Some(err) = error.into_inner().unwrap_or(None) {
        release_uninit_atoms(atoms);
        return Err(err.into());
    }
    let Some(header) = header.into_inner().unwrap_or(None) else {
        release_uninit_atoms(atoms);
        return Ok(None);
    };
    // Every coordinate, id, and flag was written. The length stayed 0
    // until here, so an error does not drop an uninitialised bool.
    unsafe {
        xyz.set_len(n.saturating_mul(3));
        ids.set_len(n);
        flags.set_len(n);
    }
    let positions = crate::storage_dtype::FloatArray2::from_f64_row_major(n, 3, xyz);
    let atoms = owned_initialized_atoms(atoms, n);
    crate::types::mark_uniform_symbol_drop(&atoms);
    // The frame reads this flag from the calling thread, not from the
    // workers that parsed the rows.
    crate::parser::reset_sequential_plain();
    if !all_plain.load(Ordering::Relaxed) {
        crate::parser::note_not_sequential_plain();
    }
    let frame = crate::types::con_frame_coords_only_with_ids(header, atoms, positions, ids);
    Ok(Some((vec![frame], alloc_s, scope_s)))
}

/// The spare was `set_len`'d before the workers filled it. Dropping it
/// would run `AtomDatum`'s destructor on uninitialised slots. Setting the
/// length back to zero frees the allocation and drops nothing.
#[cfg(feature = "parallel")]
fn release_uninit_atoms(mut raw: Vec<std::mem::MaybeUninit<types::AtomDatum>>) {
    unsafe { raw.set_len(0) };
}

/// `raw` is `n` initialized atoms in a buffer that may be larger than `n`.
///
/// The spare reused across frames keeps its real capacity. Passing `n` as
/// the capacity frees that allocation with the wrong layout.
#[cfg(feature = "parallel")]
fn owned_initialized_atoms(
    mut raw: Vec<std::mem::MaybeUninit<types::AtomDatum>>,
    n: usize,
) -> Vec<types::AtomDatum> {
    let cap = raw.capacity();
    debug_assert!(cap >= n);
    let ptr = raw.as_mut_ptr() as *mut types::AtomDatum;
    std::mem::forget(raw);
    unsafe { Vec::from_raw_parts(ptr, n, cap) }
}

#[cfg(all(test, feature = "parallel"))]
mod spare_capacity {
    #[test]
    fn a_reused_spare_keeps_its_capacity() {
        let mut raw = crate::types::take_atom_spare(32);
        let cap = raw.capacity();
        assert!(cap >= 32);
        unsafe { raw.set_len(4) };
        for (index, slot) in raw.iter_mut().take(4).enumerate() {
            slot.write(crate::types::AtomDatum::coords(
                "Cu",
                0.0,
                0.0,
                0.0,
                [false, false, false],
                index as u64,
            ));
        }
        let atoms = super::owned_initialized_atoms(raw, 4);
        assert_eq!(atoms.capacity(), cap);
    }
}

#[cfg(feature = "parallel")]
type StockHead = (types::FrameHeader, Vec<(std::sync::Arc<str>, usize)>, usize);

#[cfg(feature = "parallel")]
fn stock_header(bytes: &[u8]) -> Option<StockHead> {
    // The member is several megabytes. The header is the first few dozen
    // lines; scanning the whole member as UTF-8 sat on the critical path.
    let header_region = {
        let mut seen = 0usize;
        let mut end = bytes.len();
        for (index, byte) in bytes.iter().enumerate() {
            if *byte == b'\n' {
                seen += 1;
                if seen == 64 {
                    end = index + 1;
                    break;
                }
            }
        }
        &bytes[..end]
    };
    let text = std::str::from_utf8(header_region).ok()?;
    let mut lines = text.lines();
    let header = crate::parser::parse_frame_header(&mut lines).ok()?;
    if header.natm_types != 1 || header.natms_per_type.len() != 1 {
        return None;
    }
    let mut symbols = Vec::with_capacity(header.natm_types);
    for &count in &header.natms_per_type {
        let symbol = lines.next()?.trim();
        let _label = lines.next()?;
        if symbol.is_empty() || count == 0 {
            return None;
        }
        symbols.push((std::sync::Arc::from(symbol), count));
    }
    let header_lines = 9 + header.natm_types * 2;
    let mut seen = 0usize;
    let mut origin = 0usize;
    for index in memchr::memchr_iter(b'\n', bytes) {
        seen += 1;
        if seen == header_lines {
            origin = index + 1;
            break;
        }
    }
    if seen != header_lines {
        return None;
    }
    Some((header, symbols, origin))
}

fn read_compressed_phased(
    path: &Path,
    num_threads: Option<usize>,
) -> Result<PhasedFrames, Box<dyn std::error::Error>> {
    let t_open = std::time::Instant::now();
    let file = crate::fsclass::read_file(path)?;
    let open_s = t_open.elapsed().as_secs_f64();
    compressed_bytes_phased(&file, open_s, num_threads)
}

fn compressed_bytes_phased(
    file: &[u8],
    open_s: f64,
    num_threads: Option<usize>,
) -> Result<PhasedFrames, Box<dyn std::error::Error>> {
    let t_all = std::time::Instant::now();
    #[cfg(feature = "parallel")]
    let piped_threads = match num_threads {
        Some(n) if n >= 2 => n,
        _ => {
            let budget = crate::compression::decode_thread_budget();
            if budget >= 2 { budget } else { 1 }
        }
    };
    #[cfg(feature = "parallel")]
    if piped_threads >= 2
        && let Some((frames, alloc_s, scope_s)) = piped_stock_frames(file, piped_threads)?
    {
        let elapsed = t_all.elapsed().as_secs_f64();
        let n_frames = frames.len() as u64;
        return Ok(PhasedFrames {
            frames,
            n_bytes: file.len(),
            chunk_s: vec![scope_s],
            scan_kind: SCAN_SERIAL,
            worker_minflt: Vec::new(),
            share_frames: vec![n_frames],
            share_bytes: Vec::new(),
            phases: ReadPhaseTimes {
                open_mmap_s: open_s,
                slot_alloc_s: alloc_s,
                worker_parse_s: scope_s,
                worker_sum_s: scope_s,
                worker_max_s: scope_s,
                finish_s: (elapsed - alloc_s - scope_s).max(0.0),
                ..ReadPhaseTimes::default()
            },
            pool: None,
        });
    }
    crate::compression::with_inflated_plain(file, |plain| {
        let open_mmap_s = open_s + t_all.elapsed().as_secs_f64();
        let n_bytes = plain.len();
        let phased = frames_from_bytes_phased_located(plain, num_threads)
            .map_err(|err| Box::new(err) as Box<dyn std::error::Error>)?;
        let elapsed = t_all.elapsed().as_secs_f64();
        let parse = phased.worker_parse_s
            + phased.scan_s
            + phased.slot_alloc_s
            + phased.finish_s
            + phased.pool_s
            + phased.pool_join_s;
        let schedule_s = (elapsed - open_mmap_s - parse).max(0.0);
        let parse_minflt = phased.worker_minflt.iter().sum();
        Ok(PhasedFrames {
            frames: phased.frames,
            n_bytes,
            chunk_s: phased.chunk_s,
            scan_kind: phased.scan_kind,
            worker_minflt: phased.worker_minflt,
            share_frames: phased.share_frames,
            share_bytes: phased.share_bytes,
            phases: ReadPhaseTimes {
                open_mmap_s,
                pool_s: phased.pool_s,
                pool_join_s: phased.pool_join_s,
                scan_s: phased.scan_s,
                slot_alloc_s: phased.slot_alloc_s,
                worker_parse_s: phased.worker_parse_s,
                finish_s: phased.finish_s,
                worker_sum_s: phased.worker_sum_s,
                worker_max_s: phased.worker_max_s,
                schedule_s,
                scan_minflt: phased.scan_minflt,
                parse_minflt,
                llc_misses: phased.llc_misses,
                numa_remote: phased.numa_remote,
                ..ReadPhaseTimes::default()
            },
            #[cfg(feature = "parallel")]
            pool: phased.pool,
        })
    })
}

/// Phased read of a pipe or other non-file.
///
/// The path is opened once. The probe is filled until four bytes or end
/// of file, and those bytes stay in front of the rest of that handle.
/// One `read` is not enough: a pipe can return the bytes already queued.
/// A plain input with fewer than two threads uses the window reader.
/// Two or more threads, and any compressed input, read the chained bytes
/// into one buffer.
fn read_phased_nonfile(
    path: &Path,
    num_threads: Option<usize>,
) -> Result<PhasedFrames, Box<dyn std::error::Error>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    // gzip needs 2 magic bytes and zstd needs 4. A pipe read returns only
    // what is queued, so fill the probe until four bytes or end of file.
    let probe = crate::compression::probe_magic(&mut file)?;
    let magic = probe.bytes();
    let compression = crate::compression::detect_compression(magic);
    if !matches!(compression, crate::compression::Compression::None) {
        let t_open = std::time::Instant::now();
        let mut bytes = magic.to_vec();
        file.read_to_end(&mut bytes)?;
        let open_s = t_open.elapsed().as_secs_f64();
        return compressed_bytes_phased(&bytes, open_s, num_threads);
    }
    if !matches!(num_threads, Some(count) if count >= 2) {
        let t_all = std::time::Instant::now();
        // A pipe has no file length. Zero keeps the window reader from
        // treating a reported length of 0 as a known end, and from
        // slurping. The pipe flag is separate: this path is only a
        // non-file, so a zero length is not what selects the pipe parser.
        // Fewer than four bytes is the whole pipe: the probe stopped at
        // end of file. That pipe uses the same one-buffer parser as a
        // regular file of that size.
        let frames = if magic.len() < 4 {
            match frames_from_short_pipe(magic) {
                Ok(frames) => frames,
                Err(err) => return Err(public_load_error(err)),
            }
        } else {
            stream_reader(&mut file, magic, 0, 8 << 20, true).map_err(public_load_error)?
        };
        let elapsed = t_all.elapsed().as_secs_f64();
        let n_frames = frames.len() as u64;
        return Ok(PhasedFrames {
            frames,
            n_bytes: 0,
            chunk_s: vec![elapsed],
            scan_kind: SCAN_SERIAL,
            worker_minflt: Vec::new(),
            share_frames: vec![n_frames],
            share_bytes: Vec::new(),
            phases: ReadPhaseTimes {
                worker_parse_s: elapsed,
                worker_sum_s: elapsed,
                worker_max_s: elapsed,
                ..ReadPhaseTimes::default()
            },
            #[cfg(feature = "parallel")]
            pool: None,
        });
    }
    let t_open = std::time::Instant::now();
    let mut bytes = magic.to_vec();
    file.read_to_end(&mut bytes)?;
    let open_mmap_s = t_open.elapsed().as_secs_f64();
    let n_bytes = bytes.len();
    let phased = frames_from_bytes_phased_located(&bytes, num_threads)?;
    let parse_minflt = phased.worker_minflt.iter().sum();
    Ok(PhasedFrames {
        frames: phased.frames,
        n_bytes,
        chunk_s: phased.chunk_s,
        scan_kind: phased.scan_kind,
        worker_minflt: phased.worker_minflt,
        share_frames: phased.share_frames,
        share_bytes: phased.share_bytes,
        phases: ReadPhaseTimes {
            open_mmap_s,
            pool_s: phased.pool_s,
            pool_join_s: phased.pool_join_s,
            scan_s: phased.scan_s,
            slot_alloc_s: phased.slot_alloc_s,
            worker_parse_s: phased.worker_parse_s,
            finish_s: phased.finish_s,
            worker_sum_s: phased.worker_sum_s,
            worker_max_s: phased.worker_max_s,
            scan_minflt: phased.scan_minflt,
            parse_minflt,
            llc_misses: phased.llc_misses,
            numa_remote: phased.numa_remote,
            ..ReadPhaseTimes::default()
        },
        #[cfg(feature = "parallel")]
        pool: phased.pool,
    })
}

pub fn read_all_frames_phased(
    path: &Path,
    num_threads: Option<usize>,
) -> Result<PhasedFrames, Box<dyn std::error::Error>> {
    // A named pipe or other non-file cannot be opened twice. Probing
    // for compression and then opening the path again drops the first
    // four bytes. Keep them on this handle.
    if let Ok(meta) = std::fs::metadata(path)
        && !meta.is_file()
    {
        return read_phased_nonfile(path, num_threads);
    }
    if crate::compression::path_is_compressed(path).unwrap_or(false) {
        return read_compressed_phased(path, num_threads);
    }
    if !matches!(num_threads, Some(n) if n >= 2) {
        let t_all = std::time::Instant::now();
        let frames = stream_frames(path).map_err(public_load_error)?;
        let elapsed = t_all.elapsed().as_secs_f64();
        let n_frames = frames.len() as u64;
        return Ok(PhasedFrames {
            frames,
            n_bytes: 0,
            chunk_s: vec![elapsed],
            scan_kind: SCAN_SERIAL,
            worker_minflt: Vec::new(),
            share_frames: vec![n_frames],
            share_bytes: Vec::new(),
            phases: ReadPhaseTimes {
                worker_parse_s: elapsed,
                worker_sum_s: elapsed,
                worker_max_s: elapsed,
                ..ReadPhaseTimes::default()
            },
            #[cfg(feature = "parallel")]
            pool: None,
        });
    }
    let t_all = std::time::Instant::now();
    let t_open = std::time::Instant::now();
    // Bytes, not a UTF-8 string. A bad byte inside a numeric field is
    // InvalidNumberFormat (CON-num.10), which a whole-buffer decode would hide.
    let source = crate::compression::read_bytes_owned(path)?;
    let open_mmap_s = t_open.elapsed().as_secs_f64();
    let mapped = matches!(source, crate::compression::ByteSource::Map(_));
    let n_bytes = source.as_slice().len();
    let bytes = source.as_slice();
    let phased = frames_from_bytes_phased_located(bytes, num_threads)?;
    let workers = match num_threads {
        Some(n) if n >= 2 => n,
        _ => 1,
    };
    let t_close = std::time::Instant::now();
    if let crate::compression::ByteSource::Map(map) = &source {
        // The serial unmap of a fully resident file is the multi-worker
        // tail. Advise the pages away on the read's pool first.
        // One worker unmaps directly, so a serial read does not walk
        // the pages twice.
        if workers >= 2 {
            #[cfg(feature = "parallel")]
            {
                if let Some(pool) = phased.pool.as_ref() {
                    pool.install(|| {
                        crate::compression::advise_dontneed_parallel(map, workers);
                    });
                }
            }
            #[cfg(not(feature = "parallel"))]
            {
                let _ = (map, workers);
            }
        }
    }
    drop(source);
    let close_s = t_close.elapsed().as_secs_f64();
    let elapsed = t_all.elapsed().as_secs_f64();
    let named = open_mmap_s
        + phased.pool_s
        + phased.pool_join_s
        + phased.scan_s
        + phased.slot_alloc_s
        + phased.worker_parse_s
        + phased.finish_s
        + close_s;
    let schedule_s = (elapsed - named).max(0.0);
    let parse_minflt = phased.worker_minflt.iter().sum();
    Ok(PhasedFrames {
        frames: phased.frames,
        n_bytes,
        chunk_s: phased.chunk_s,
        scan_kind: phased.scan_kind,
        worker_minflt: phased.worker_minflt,
        share_frames: phased.share_frames,
        share_bytes: phased.share_bytes,
        phases: ReadPhaseTimes {
            open_mmap_s,
            pool_s: phased.pool_s,
            pool_join_s: phased.pool_join_s,
            scan_s: phased.scan_s,
            slot_alloc_s: phased.slot_alloc_s,
            worker_parse_s: phased.worker_parse_s,
            finish_s: phased.finish_s,
            worker_sum_s: phased.worker_sum_s,
            worker_max_s: phased.worker_max_s,
            close_s,
            schedule_s,
            scan_minflt: phased.scan_minflt,
            parse_minflt,
            llc_misses: phased.llc_misses,
            numa_remote: phased.numa_remote,
            mapped,
            ..ReadPhaseTimes::default()
        },
        #[cfg(feature = "parallel")]
        pool: phased.pool,
    })
}

/// [`frames_from_bytes`] with scan, slot allocation, and worker-parse times.
///
/// `Some(n)` with `n >= 2` uses that pool. Every other count, including
/// `None`, stays on the calling thread. That is the `read_con` policy:
/// an omitted count does not start a pool.
pub struct PhasedByteTimes {
    pub frames: Vec<types::ConFrame>,
    pub pool_s: f64,
    pub pool_join_s: f64,
    pub scan_s: f64,
    pub slot_alloc_s: f64,
    pub worker_parse_s: f64,
    pub finish_s: f64,
    pub worker_sum_s: f64,
    pub worker_max_s: f64,
    /// Per-chunk parse seconds, in claim order.
    pub chunk_s: Vec<f64>,
    /// [`SCAN_SERIAL`], [`SCAN_INDEXED`], or [`SCAN_EQUAL_SPAN`] when
    /// `parallel` is on. Zero otherwise.
    pub scan_kind: u8,
    /// Minor faults during the scan.
    pub scan_minflt: i64,
    /// Minor faults on each parse worker, in worker order.
    pub worker_minflt: Vec<i64>,
    pub share_frames: Vec<u64>,
    pub share_bytes: Vec<u64>,
    /// LLC read misses, or `-1` when the guest refuses the counter.
    pub llc_misses: i64,
    /// Pages on a node other than node 0.
    pub numa_remote: i64,
    /// Pool kept for the slab, the touch, and frame teardown.
    #[cfg(feature = "parallel")]
    pub pool: Option<std::sync::Arc<rayon::ThreadPool>>,
}

/// The first frame declares at least 4096 atoms and the file is too
/// small to hold a second copy of that frame.
///
/// The row parser then owns the threads. A frame split would walk the
/// same lines and leave every atom on one worker.
#[cfg(feature = "parallel")]
fn declared_wide_frame(bytes: &[u8]) -> bool {
    let mut pos = 0usize;
    let mut natypes = 0usize;
    for line_no in 0..8 {
        if pos >= bytes.len() {
            return false;
        }
        let end = memchr::memchr(b'\n', &bytes[pos..])
            .map(|rel| pos + rel)
            .unwrap_or(bytes.len());
        let line = &bytes[pos..end];
        if line_no == 6 {
            natypes = match first_header_usize(line) {
                Some(n) if (1..=64).contains(&n) => n,
                _ => return false,
            };
        } else if line_no == 7 {
            let mut sum = 0usize;
            let mut seen = 0usize;
            for field in line
                .split(|byte| byte.is_ascii_whitespace())
                .filter(|field| !field.is_empty())
            {
                let Some(n) = first_header_usize(field) else {
                    return false;
                };
                if n == 0 {
                    return false;
                }
                sum = sum.saturating_add(n);
                seen += 1;
            }
            if seen != natypes || sum < 4096 {
                return false;
            }
            return bytes.len() <= sum.saturating_mul(64).saturating_add(4096);
        }
        pos = end.saturating_add(1);
    }
    false
}

#[cfg(feature = "parallel")]
fn first_header_usize(line: &[u8]) -> Option<usize> {
    let field = line
        .split(|byte| byte.is_ascii_whitespace())
        .find(|field| !field.is_empty())?;
    std::str::from_utf8(field).ok()?.parse().ok()
}

#[cfg(feature = "parallel")]
fn wide_frame_phased(
    bytes: &[u8],
    workers: usize,
) -> Result<PhasedByteTimes, error::LocatedParseError> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            crate::parser::set_wide_workers(1);
        }
    }
    crate::parser::set_wide_workers(workers);
    let _reset = Reset;
    let flt0 = thread_minflt();
    let t_work = std::time::Instant::now();
    let frames = collect_bytes_located(bytes)?;
    let worker_parse_s = t_work.elapsed().as_secs_f64();
    let worker_flt = thread_minflt().saturating_sub(flt0);
    let n_frames = frames.len() as u64;
    Ok(PhasedByteTimes {
        frames,
        pool_s: 0.0,
        pool_join_s: 0.0,
        scan_s: 0.0,
        slot_alloc_s: 0.0,
        worker_parse_s,
        finish_s: 0.0,
        worker_sum_s: worker_parse_s,
        worker_max_s: worker_parse_s,
        chunk_s: vec![worker_parse_s],
        scan_kind: SCAN_SERIAL,
        scan_minflt: 0,
        worker_minflt: vec![worker_flt],
        share_frames: vec![n_frames],
        share_bytes: vec![bytes.len() as u64],
        llc_misses: sample_llc_misses(),
        numa_remote: numa_remote_pages(),
        pool: None,
    })
}

pub fn frames_from_bytes_phased(
    bytes: &[u8],
    num_threads: Option<usize>,
) -> Result<PhasedByteTimes, error::ParseError> {
    frames_from_bytes_phased_located(bytes, num_threads).map_err(|err| err.error)
}

fn frames_from_bytes_phased_located(
    bytes: &[u8],
    num_threads: Option<usize>,
) -> Result<PhasedByteTimes, error::LocatedParseError> {
    #[cfg(feature = "parallel")]
    {
        // One thread walks the file once. A scan plus a second parse made
        // a short file slower than the plain iterator.
        if !matches!(num_threads, Some(n) if n >= 2) {
            let flt0 = thread_minflt();
            let t_work = std::time::Instant::now();
            let frames = collect_bytes_located(bytes)?;
            let worker_parse_s = t_work.elapsed().as_secs_f64();
            let worker_flt = thread_minflt().saturating_sub(flt0);
            let n_frames = frames.len() as u64;
            return Ok(PhasedByteTimes {
                frames,
                pool_s: 0.0,
                pool_join_s: 0.0,
                scan_s: 0.0,
                slot_alloc_s: 0.0,
                worker_parse_s,
                finish_s: 0.0,
                worker_sum_s: worker_parse_s,
                worker_max_s: worker_parse_s,
                chunk_s: vec![worker_parse_s],
                scan_kind: SCAN_SERIAL,
                scan_minflt: 0,
                worker_minflt: vec![worker_flt],
                share_frames: vec![n_frames],
                share_bytes: vec![bytes.len() as u64],
                llc_misses: sample_llc_misses(),
                numa_remote: numa_remote_pages(),
                pool: None,
            });
        }
        // One wide frame has nothing for a frame split to divide. The
        // boundary walk would read every atom line and then the parse
        // would read them again, on a second pool. Parse it once, with
        // the row workers on the pinned pool.
        if let Some(workers) = num_threads.filter(|n| *n >= 2 && declared_wide_frame(bytes)) {
            return wide_frame_phased(bytes, workers);
        }
        let requested = num_threads;
        let timed = parse_bytes_timed(bytes, requested);
        let t_finish = std::time::Instant::now();
        let frames = if timed.slots.iter().any(|item| item.is_err()) {
            collect_located_slots(timed.slots, &timed.fail_lines)?
        } else {
            finish_results(timed.pool.as_deref(), timed.slots)
                .map_err(|error| error::LocatedParseError::new(error, 0, 0))?
        };
        // Cross-frame id checks run during the serial iterator. A parallel
        // span parse does not see the other frames, so a file that asked
        // for persistent ids is read again on one thread (CON-id.11).
        if crate::types::persistent_ids_requested(&frames) {
            return frames_from_bytes_phased_located(bytes, Some(1));
        }
        let finish_s = t_finish.elapsed().as_secs_f64();
        Ok(PhasedByteTimes {
            frames,
            pool_s: timed.pool_s,
            pool_join_s: timed.pool_join_s,
            scan_s: timed.scan_s,
            slot_alloc_s: timed.slot_alloc_s,
            worker_parse_s: timed.worker_parse_s,
            finish_s,
            worker_sum_s: timed.worker_sum_s,
            worker_max_s: timed.worker_max_s,
            chunk_s: timed.chunk_s,
            scan_kind: timed.scan_kind,
            scan_minflt: timed.scan_minflt,
            worker_minflt: timed.worker_minflt,
            share_frames: timed.share_frames,
            share_bytes: timed.share_bytes,
            llc_misses: timed.llc_misses,
            numa_remote: timed.numa_remote,
            pool: timed.pool,
        })
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = num_threads;
        let t_work = std::time::Instant::now();
        let frames = collect_bytes_located(bytes)?;
        let worker_parse_s = t_work.elapsed().as_secs_f64();
        Ok(PhasedByteTimes {
            frames,
            pool_s: 0.0,
            pool_join_s: 0.0,
            scan_s: 0.0,
            slot_alloc_s: 0.0,
            worker_parse_s,
            finish_s: 0.0,
            worker_sum_s: worker_parse_s,
            worker_max_s: worker_parse_s,
            chunk_s: vec![worker_parse_s],
            scan_kind: 0,
            scan_minflt: 0,
            worker_minflt: Vec::new(),
            share_frames: Vec::new(),
            share_bytes: Vec::new(),
            llc_misses: -1,
            numa_remote: 0,
        })
    }
}

/// Copy every frame's coordinates into one row-major buffer.
///
/// `None` means the frames do not share one atom count. `workers >= 2`
/// writes disjoint frame runs. The copy is bit-identical to reading
/// each frame's `f64` positions in order. A frame whose positions column
/// is projected to another type contributes the coordinates of its atoms.
pub fn pack_position_slab(frames: &[types::ConFrame], workers: usize) -> Option<Vec<f64>> {
    if frames.is_empty() {
        return None;
    }
    let n_atoms = frames[0].positions.nrows();
    if frames
        .iter()
        .any(|frame| frame.positions.nrows() != n_atoms)
    {
        return None;
    }
    let stride = n_atoms.saturating_mul(3);
    let total = frames.len().saturating_mul(stride);
    let mut values = Vec::<f64>::with_capacity(total);
    if total > 0 {
        // The parallel writers are the first touch of these pages.
        // A zeroed allocation would fault the whole slab on this thread.
        // SAFETY: every index is overwritten before the buffer is read.
        unsafe {
            values.set_len(total);
        }
    }
    if stride == 0 {
        return Some(values);
    }
    let write = |frame: &types::ConFrame, dest: &mut [f64]| {
        if let Some(src) = frame.positions.f64_slice() {
            dest.copy_from_slice(src);
        } else if frame.atom_data.len() == n_atoms {
            // A projected column holds the rounding of the values the atoms
            // keep, and the writer spells the atoms.
            for (index, slot) in dest.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                *slot = frame.xyz_at(index);
            }
        } else {
            for (row, slot) in dest.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                slot.copy_from_slice(&frame.positions.as_f64_row(row));
            }
        }
    };
    #[cfg(feature = "parallel")]
    {
        if workers >= 2 {
            let chunk_frames = frames.len().div_ceil(workers).max(1);
            let chunk_vals = chunk_frames.saturating_mul(stride);
            let copy_chunks = |dest_all: &mut [f64]| {
                use rayon::prelude::*;
                dest_all
                    .par_chunks_mut(chunk_vals)
                    .enumerate()
                    .for_each(|(chunk_index, dest)| {
                        let base = chunk_index * chunk_frames;
                        for (offset, slot) in dest.chunks_exact_mut(stride).enumerate() {
                            let index = base + offset;
                            if index < frames.len() {
                                write(&frames[index], slot);
                            }
                        }
                    });
            };
            // `par_chunks_mut` follows the installed pool. Outside one,
            // a private scope of `workers` threads keeps the global pool
            // out of this phase.
            if rayon::current_thread_index().is_some() {
                first_touch_f64(&mut values, workers);
                copy_chunks(&mut values);
            } else {
                first_touch_f64(&mut values, workers);
                std::thread::scope(|scope| {
                    let mut rest = &mut values[..];
                    let mut base = 0usize;
                    let mut handles = Vec::new();
                    while base < frames.len() {
                        let take_frames = chunk_frames.min(frames.len() - base);
                        let take_vals = take_frames * stride;
                        let (dest, tail) = rest.split_at_mut(take_vals);
                        rest = tail;
                        let frame_slice = &frames[base..base + take_frames];
                        handles.push(scope.spawn(move || {
                            for (frame, slot) in
                                frame_slice.iter().zip(dest.chunks_exact_mut(stride))
                            {
                                write(frame, slot);
                            }
                        }));
                        base += take_frames;
                    }
                    for handle in handles {
                        handle
                            .join()
                            .unwrap_or_else(|err| std::panic::resume_unwind(err));
                    }
                });
            }
            return Some(values);
        }
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = workers;
    }
    for (frame, dest) in frames.iter().zip(values.chunks_exact_mut(stride)) {
        write(frame, dest);
    }
    Some(values)
}

fn mix_touch(hash: u64, value: u64) -> u64 {
    hash.wrapping_mul(0x9E3779B185EBCA87) ^ value
}

fn one_frame_touch(frame: &types::ConFrame, coords: &[f64], index: u64) -> u64 {
    let mut hash = index;
    for value in frame.header.boxl {
        hash = mix_touch(hash, value.to_bits());
    }
    for atom in &frame.atom_data {
        hash = mix_touch(hash, atom.symbol.len() as u64);
        for byte in atom.symbol.as_bytes() {
            hash = mix_touch(hash, u64::from(*byte));
        }
    }
    for value in coords {
        hash = mix_touch(hash, value.to_bits());
    }
    hash
}

/// XOR of positions, cell lengths, and atom-type symbols.
///
/// `positions` is frame-major `[frames, atoms, 3]`. `None` means the
/// slice does not match the frames. `workers >= 2` folds disjoint
/// frame runs on that many threads. Each frame's hash includes its
/// index, and the returned word is the XOR of those hashes.
pub fn touch_frame_checksum(
    frames: &[types::ConFrame],
    positions: &[f64],
    workers: usize,
) -> Option<u64> {
    if frames.is_empty() {
        return Some(0);
    }
    let n_atoms = frames[0].atom_data.len();
    let stride = n_atoms.saturating_mul(3);
    if stride == 0 || positions.len() != frames.len().saturating_mul(stride) {
        return None;
    }
    if frames.iter().any(|frame| frame.atom_data.len() != n_atoms) {
        return None;
    }
    let one = |index: usize| {
        let start = index * stride;
        one_frame_touch(
            &frames[index],
            &positions[start..start + stride],
            index as u64,
        )
    };
    Some(reduce_touch(frames.len(), workers, one))
}

/// [`touch_frame_checksum`] for frames still sitting in optional slots.
///
/// `None` means a slot is empty or the position slice does not match.
pub fn touch_option_checksum(
    frames: &[Option<types::ConFrame>],
    positions: &[f64],
    workers: usize,
) -> Option<u64> {
    if frames.is_empty() {
        return Some(0);
    }
    if frames.iter().any(Option::is_none) {
        return None;
    }
    let n_atoms = frames[0].as_ref()?.atom_data.len();
    let stride = n_atoms.saturating_mul(3);
    if stride == 0 || positions.len() != frames.len().saturating_mul(stride) {
        return None;
    }
    if frames
        .iter()
        .any(|frame| frame.as_ref().map(|item| item.atom_data.len()) != Some(n_atoms))
    {
        return None;
    }
    let one = |index: usize| {
        let start = index * stride;
        match frames[index].as_ref() {
            Some(frame) => one_frame_touch(frame, &positions[start..start + stride], index as u64),
            None => 0,
        }
    };
    Some(reduce_touch(frames.len(), workers, one))
}

fn reduce_touch(n: usize, workers: usize, one: impl Fn(usize) -> u64 + Sync) -> u64 {
    #[cfg(feature = "parallel")]
    if workers >= 2 {
        let fold_range = |first: usize, last: usize| {
            let mut acc = 0u64;
            for index in first..last {
                acc ^= one(index);
            }
            acc
        };
        let chunk = n.div_ceil(workers).max(1);
        // Reuse the installed read pool. A fresh pool per touch is the
        // build this phase used to pay on every call.
        if rayon::current_thread_index().is_some() {
            use rayon::prelude::*;
            return (0..workers)
                .into_par_iter()
                .map(|worker| {
                    let first = worker * chunk;
                    let last = (first + chunk).min(n);
                    fold_range(first, last)
                })
                .reduce(|| 0u64, |left, right| left ^ right);
        }
        let mut acc = 0u64;
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for worker in 0..workers {
                handles.push(scope.spawn(move || {
                    let first = worker * chunk;
                    let last = (first + chunk).min(n);
                    fold_range(first, last)
                }));
            }
            for handle in handles {
                acc ^= handle.join().unwrap_or(0);
            }
        });
        return acc;
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = workers;
    }
    (0..n).map(one).fold(0, |acc, item| acc ^ item)
}

/// Time a newline scan of `text`.
///
/// `chunked` with `threads >= 2` splits the buffer into that many
/// chunks, stitches the newline index, and walks frame starts. The
/// pool is built before the timer starts. The serial walk is
/// [`frame_start_offsets_serial`]. The returned offsets are the frame
/// starts. The caller chooses the worker count. File length does not.
pub fn measure_newline_scan(text: &str, threads: usize, chunked: bool) -> (Vec<usize>, f64) {
    #[cfg(feature = "parallel")]
    {
        if chunked && threads >= 2 {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build();
            let t_scan = std::time::Instant::now();
            let offsets = match pool {
                Ok(pool) => pool.install(|| {
                    let newlines = newline_positions(text.as_bytes(), threads);
                    frame_start_offsets_indexed(text, newlines)
                }),
                Err(_) => {
                    let newlines = newline_positions(text.as_bytes(), threads);
                    frame_start_offsets_indexed(text, newlines)
                }
            };
            return (offsets, t_scan.elapsed().as_secs_f64());
        }
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = (threads, chunked);
    }
    let t_scan = std::time::Instant::now();
    let offsets = frame_start_offsets_serial(text);
    (offsets, t_scan.elapsed().as_secs_f64())
}

/// Parallel parse that keeps the file line of the first error.
/// Workers return the error. They do not write thread-local error state.
#[cfg(feature = "parallel")]
fn collect_parallel_located(
    file_contents: &str,
    num_threads: Option<usize>,
) -> Result<Vec<types::ConFrame>, error::LocatedParseError> {
    use rayon::prelude::*;

    let boundaries = frame_start_offsets(file_contents);
    let parse_chunks = || -> Result<Vec<types::ConFrame>, error::LocatedParseError> {
        let num_frames = boundaries.len();
        let parts: Vec<Result<types::ConFrame, error::LocatedParseError>> = (0..num_frames)
            .into_par_iter()
            .map(|i| {
                let start = boundaries[i];
                let end = if i + 1 < num_frames {
                    boundaries[i + 1]
                } else {
                    file_contents.len()
                };
                let chunk = &file_contents[start..end];
                let mut iter = ConFrameIterator::new(chunk);
                arm_span_at(&mut iter, file_contents.as_bytes(), &boundaries, start, end);
                match iter.next() {
                    Some(Ok(frame)) => Ok(frame),
                    Some(Err(e)) => {
                        let local = iter.lines.line_no();
                        let base = file_line_at(file_contents, start);
                        let cursor = if local == 0 { base } else { base + local - 1 };
                        Err(error::LocatedParseError::new(e, cursor, i as u64))
                    }
                    None => Err(error::LocatedParseError::new(
                        error::ParseError::IncompleteFrame,
                        file_line_at(file_contents, start),
                        i as u64,
                    )),
                }
            })
            .collect();
        let mut frames = Vec::with_capacity(parts.len());
        for part in parts {
            frames.push(part?);
        }
        Ok(frames)
    };
    match num_threads {
        None => parse_chunks(),
        Some(n) => match shared_pool(n.max(1)) {
            Some(pool) => pool.install(parse_chunks),
            None => parse_chunks(),
        },
    }
}

#[cfg(all(test, feature = "parallel"))]
mod parallel_strong_scale_tests {
    use super::*;
    use std::path::PathBuf;

    fn multi_frame_fixture() -> String {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/test/tiny_cuh2.con");
        let one = std::fs::read_to_string(p).expect("fixture");
        // Enough frames for >1 worker to exercise the pool.
        one.repeat(8)
    }

    fn sequential_frames(text: &str) -> Vec<types::ConFrame> {
        ConFrameIterator::new(text)
            .map(|r| r.expect("seq frame"))
            .collect()
    }

    fn frames_payload_key(f: &types::ConFrame) -> (usize, Vec<(String, f64, f64, f64)>) {
        let atoms: Vec<_> = f
            .atom_data
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let xyz = f.xyz_at(i);
                (a.symbol.to_string(), xyz[0], xyz[1], xyz[2])
            })
            .collect();
        (f.atom_data.len(), atoms)
    }

    #[test]
    fn parallel_workers_match_sequential_payloads() {
        let text = multi_frame_fixture();
        let seq = sequential_frames(&text);
        assert!(seq.len() >= 8);
        let seq_keys: Vec<_> = seq.iter().map(frames_payload_key).collect();

        for workers in [1usize, 2, 4] {
            let par = parse_frames_parallel_with_threads(&text, Some(workers));
            assert_eq!(par.len(), seq.len(), "workers={workers}");
            let par_keys: Vec<_> = par
                .into_iter()
                .map(|r| frames_payload_key(&r.expect("par frame")))
                .collect();
            assert_eq!(par_keys, seq_keys, "workers={workers} frame payloads");
        }

        // Global pool path agrees too.
        let par_default = parse_frames_parallel(&text);
        let def_keys: Vec<_> = par_default
            .into_iter()
            .map(|r| frames_payload_key(&r.expect("par")))
            .collect();
        assert_eq!(def_keys, seq_keys);
    }

    fn live_threads() -> usize {
        std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find(|line| line.starts_with("Threads:"))
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap()
    }

    /// A file past the old map and pool gates stays on this thread.
    #[test]
    fn default_read_of_a_wide_file_stays_on_the_calling_thread() {
        const CHILD: &str = "READCON_DEFAULT_THREAD_CHILD";
        const NAME: &str = "iterators::parallel_strong_scale_tests::default_read_of_a_wide_file_stays_on_the_calling_thread";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([NAME, "--exact", "--test-threads=1"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("test result: ok. 1 passed;"),
                "{stdout}{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.con");
        let one = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/test/tiny_cuh2.con"),
        )
        .unwrap();
        std::fs::write(&path, one.repeat(200)).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 64 * 1024);
        let before = live_threads();
        let frames = super::read_all_frames(&path).unwrap();
        let after = live_threads();
        assert_eq!(before, after, "default read started worker threads");
        assert!(frames.len() > 1);
        let text = std::fs::read_to_string(&path).unwrap();
        let sequential = super::frames_from_text(&text, None).unwrap();
        assert_eq!(sequential.len(), frames.len());
        assert_eq!(
            sequential[0].x_at(0),
            frames[0].x_at(0),
            "default read changed a coordinate"
        );
    }
}

#[cfg(all(test, feature = "parallel"))]
mod parallel_header_scan_tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources/test")
            .join(name);
        std::fs::read_to_string(path).expect(name)
    }

    /// A cut on the byte between `\r` and `\n`. The `\n` is in the next chunk.
    fn assert_crlf_gap_cut(text: &str) {
        let bytes = text.as_bytes();
        let mut found = 0usize;
        let mut i = 0usize;
        while i + 1 < bytes.len() && found < 6 {
            if bytes[i] == b'\r' && bytes[i + 1] == b'\n' {
                let cut = i + 1;
                assert_eq!(bytes[cut - 1], b'\r');
                assert_eq!(bytes[cut], b'\n');
                assert_cuts_match(text, &[0, cut, bytes.len()]);
                found += 1;
                i += 2;
                continue;
            }
            i += 1;
        }
        assert!(found > 0, "fixture has no CRLF pair");
    }

    fn assert_cuts_match(text: &str, cuts: &[usize]) {
        let serial_nl: Vec<usize> = memchr::memchr_iter(b'\n', text.as_bytes()).collect();
        let stitched = newline_positions_at_cuts(text.as_bytes(), cuts);
        assert_eq!(stitched, serial_nl, "newline stitch at {cuts:?}");
        let serial = frame_start_offsets_serial(text);
        let parallel = frame_start_offsets_at_cuts(text, cuts);
        assert_eq!(parallel, serial, "frame offsets at {cuts:?}");
    }

    fn header_straddle_cuts(text: &str) -> Vec<Vec<usize>> {
        let serial = frame_start_offsets_serial(text);
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        // Equal splits, plus a cut forced into a header line of every frame.
        for n in [2usize, 3, 4, 8] {
            out.push(equal_cuts(bytes.len(), n));
        }
        for (index, &start) in serial.iter().enumerate() {
            let next = serial.get(index + 1).copied().unwrap_or(bytes.len());
            // The header ends at the coordinate label. The window is that
            // header, not a fixed count of bytes past the frame start.
            let window = super::header_window_end(bytes, start, next);
            let mut line = start;
            while line < window {
                let Some(rel) = memchr::memchr(b'\n', &bytes[line..window]) else {
                    break;
                };
                let end = line + rel;
                if end - line > 1 {
                    let mid = line + (end - line) / 2;
                    // mid is inside the line, so the header byte sits across two chunks.
                    assert!(mid > line && mid < end);
                    out.push(vec![0, mid, bytes.len()]);
                }
                line = end + 1;
            }
        }
        out
    }

    fn assert_slab(text: &str) {
        assert!(!text.is_empty());
        for cuts in header_straddle_cuts(text) {
            assert_cuts_match(text, &cuts);
        }
        let bare = text.trim_end_matches(['\n', '\r']);
        if !bare.is_empty() {
            assert_cuts_match(bare, &equal_cuts(bare.len(), 4));
            let mid = bare.len() / 2;
            let line_start = bare[..mid].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let line_end = bare[mid..]
                .find('\n')
                .map(|i| mid + i)
                .unwrap_or(bare.len());
            if line_end - line_start > 1 {
                let cut = line_start + (line_end - line_start) / 2;
                assert_cuts_match(bare, &[0, cut, bare.len()]);
            }
        }
        let tailed = format!("{text}\n   \n\t\n");
        assert_cuts_match(
            &tailed,
            &[0, 3, tailed.len() / 2, tailed.len() - 1, tailed.len()],
        );
        let crlf = text.replace('\n', "\r\n");
        assert_cuts_match(&crlf, &equal_cuts(crlf.len(), 5));
        assert_crlf_gap_cut(&crlf);
        let serial = frame_start_offsets_serial(text);
        if serial.len() >= 2 {
            let second = serial[1];
            let next = serial.get(2).copied().unwrap_or(text.len());
            let broken_at = second + (next - second) / 2;
            let broken = &text[..broken_at.max(1)];
            assert_cuts_match(broken, &[0, 1.max(broken.len() / 3), broken.len()]);
        }
    }

    #[test]
    fn chunked_header_scan_matches_serial_offsets() {
        assert_eq!(frame_start_offsets_serial(""), frame_start_offsets(""));
        assert_cuts_match("\n", &[0, 1]);
        assert_cuts_match("   \n\n", &[0, 2, 5]);
        for name in [
            "tiny_cuh2.con",
            "tiny_cuh2.convel",
            "tiny_cuh2_forces.con",
            "tiny_cuh2_vel_forces.con",
            "cuh2.con",
        ] {
            let one = fixture(name);
            assert_slab(&one);
            assert_slab(&one.repeat(3));
        }
        // The bytes parser (the read_con path) uses the same stitch.
        // The single frame is the short file. The repeat is a wider file.
        // Both use the requested worker count. There is no length cutoff.
        let one = fixture("cuh2.con");
        for wide in [one.clone(), one.repeat(8)] {
            let serial = frame_start_offsets_serial(&wide);
            for workers in [2usize, 3, 4, 8] {
                let parallel = frame_start_offsets_with_threads(&wide, Some(workers));
                assert_eq!(parallel, serial, "workers={workers} bytes={}", wide.len());
                let parsed =
                    frames_from_bytes(wide.as_bytes(), Some(workers)).expect("bytes parse");
                assert_eq!(parsed.len(), serial.len());
                let seq = frames_from_text(&wide, Some(1)).expect("serial parse");
                assert_eq!(parsed.len(), seq.len());
                assert_eq!(parsed[0].x_at(0), seq[0].x_at(0));
                assert_eq!(
                    parsed
                        .last()
                        .unwrap()
                        .z_at(parsed.last().unwrap().atom_data.len() - 1),
                    seq.last()
                        .unwrap()
                        .z_at(seq.last().unwrap().atom_data.len() - 1)
                );
            }
        }
    }
}

/// End of the header window used by straddle cuts.
///
/// The header runs up to the line that starts the coordinate block.
/// When that label is absent the window is the next frame start.
#[cfg(all(test, feature = "parallel"))]
fn header_window_end(bytes: &[u8], start: usize, limit: usize) -> usize {
    let limit = limit.min(bytes.len());
    let marker = b"Coordinates";
    let mut line = start;
    while line < limit {
        let rest = &bytes[line..limit];
        let rel = memchr::memchr(b'\n', rest).unwrap_or(rest.len());
        let content_end = line + rel;
        let content = &bytes[line..content_end];
        let trimmed = match content.iter().position(|byte| !byte.is_ascii_whitespace()) {
            Some(index) => &content[index..],
            None => b"",
        };
        if trimmed.starts_with(marker) {
            return line;
        }
        if content_end >= limit {
            break;
        }
        line = content_end + 1;
    }
    limit
}

#[cfg(all(test, feature = "parallel"))]
mod parallel_frame_parse_tests {
    use super::*;
    use std::path::PathBuf;

    const ZERO_ATOM: &str = "\
zero-atom frame
{\"con_spec_version\":3,\"con_spec_minor\":1,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"}}
10.0 10.0 10.0
90.0 90.0 90.0


0


";

    fn fixture(name: &str) -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources/test")
            .join(name);
        std::fs::read_to_string(path).expect(name)
    }

    fn serial_results(text: &str) -> Vec<Result<types::ConFrame, error::ParseError>> {
        ConFrameIterator::new(text).collect()
    }

    fn written(frame: &types::ConFrame) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut writer = crate::writer::ConFrameWriter::new(&mut out);
            writer.write_frame(frame).expect("write");
            writer.flush().expect("flush");
        }
        out
    }

    fn assert_same_results(
        label: &str,
        serial: Vec<Result<types::ConFrame, error::ParseError>>,
        parallel: Vec<Result<types::ConFrame, error::ParseError>>,
    ) {
        assert_eq!(serial.len(), parallel.len(), "{label} count");
        for (i, (left, right)) in serial.into_iter().zip(parallel).enumerate() {
            match (left, right) {
                (Ok(a), Ok(b)) => {
                    assert_eq!(written(&a), written(&b), "{label} bytes frame {i}");
                    assert_eq!(a, b, "{label} fields frame {i}");
                }
                (Err(a), Err(b)) => {
                    assert_eq!(
                        format!("{a:?}"),
                        format!("{b:?}"),
                        "{label} error frame {i}"
                    );
                }
                (Ok(_), Err(err)) => panic!("{label} frame {i} serial ok parallel {err:?}"),
                (Err(err), Ok(_)) => panic!("{label} frame {i} serial {err:?} parallel ok"),
            }
        }
    }

    fn assert_workers(label: &str, text: &str) {
        let serial_ok = serial_results(text).iter().all(|item| item.is_ok());
        for workers in [1usize, 2, 3, 4, 8] {
            let parallel = parse_frames_parallel_with_threads(text, Some(workers));
            assert_same_results(
                &format!("{label} workers {workers}"),
                serial_results(text),
                parallel,
            );
            let bounds = collect_frame_starts(ConFrameIterator::new(text), true);
            let at = parse_frames_at_offsets(text, &bounds, Some(workers));
            assert_same_results(
                &format!("{label} offsets workers {workers}"),
                serial_results(text),
                at,
            );
        }
        if serial_ok {
            for workers in [2usize, 3, 8] {
                let bytes = frames_from_bytes(text.as_bytes(), Some(workers)).expect(label);
                let seq = frames_from_text(text, Some(1)).expect(label);
                assert_eq!(bytes.len(), seq.len(), "{label} byte count");
                for (i, (a, b)) in bytes.iter().zip(seq.iter()).enumerate() {
                    assert_eq!(written(a), written(b), "{label} byte path frame {i}");
                    assert_eq!(a, b, "{label} byte path fields frame {i}");
                }
            }
        }
    }

    fn crlf_gap_offsets(text: &str) -> Vec<usize> {
        let bytes = text.as_bytes();
        let mut cut = None;
        let mut i = 0usize;
        while i + 1 < bytes.len() {
            if bytes[i] == b'\r' && bytes[i + 1] == b'\n' {
                cut = Some(i + 1);
                break;
            }
            i += 1;
        }
        let cut = cut.expect("crlf");
        frame_start_offsets_at_cuts(text, &[0, cut, bytes.len()])
    }

    #[test]
    fn parallel_slots_match_serial_frames() {
        assert_workers("empty", "");
        assert_workers("blank", "\n");
        assert_workers("space", "   \n\n");
        assert_workers("zero", ZERO_ATOM);
        assert_workers("zero-repeat", &ZERO_ATOM.repeat(5));
        for name in [
            "tiny_cuh2.con",
            "tiny_cuh2.convel",
            "tiny_cuh2_forces.con",
            "tiny_cuh2_vel_forces.con",
            "tiny_cuh2_charges_spins_magmoms.con",
            "tiny_cuh2_displacements.con",
            "tiny_cuh2_spreads.con",
            "cuh2.con",
        ] {
            let one = fixture(name);
            assert_workers(name, &one);
            assert_workers(&format!("{name} x5"), &one.repeat(5));
            let bare = one.trim_end_matches(['\n', '\r']);
            assert_workers(&format!("{name} bare"), bare);
            let tailed = format!("{one}\n   \n\t\n");
            assert_workers(&format!("{name} tail"), &tailed);
            let crlf = one.replace('\n', "\r\n");
            assert_workers(&format!("{name} crlf"), &crlf);
            let gap = crlf_gap_offsets(&crlf);
            assert_eq!(
                gap,
                frame_start_offsets_serial(&crlf),
                "{name} crlf gap offsets"
            );
            let parsed = parse_frames_at_offsets(&crlf, &gap, Some(4));
            assert_same_results(
                &format!("{name} crlf gap parse"),
                serial_results(&crlf),
                parsed,
            );
            let serial_offs = frame_start_offsets_serial(&one);
            let broken: &str = if serial_offs.len() >= 2 {
                let second = serial_offs[1];
                let next = serial_offs.get(2).copied().unwrap_or(one.len());
                &one[..second + (next - second) / 2]
            } else if one.len() > 8 {
                &one[..one.len() / 2]
            } else {
                ""
            };
            if !broken.is_empty() {
                let serial_err = frames_from_text(broken, Some(1))
                    .err()
                    .map(|e| format!("{e:?}"));
                assert!(serial_err.is_some(), "{name} chopped still parsed");
                for workers in [1usize, 2, 4, 8] {
                    let parallel_err = frames_from_text(broken, Some(workers))
                        .err()
                        .map(|e| format!("{e:?}"));
                    assert_eq!(parallel_err, serial_err, "{name} chopped workers {workers}");
                    let byte_err = frames_from_bytes(broken.as_bytes(), Some(workers))
                        .err()
                        .map(|e| format!("{e:?}"));
                    assert_eq!(
                        byte_err, serial_err,
                        "{name} chopped bytes workers {workers}"
                    );
                }
            }
        }
    }
}

#[cfg(all(test, feature = "parallel"))]
mod phased_read_tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources/test")
            .join(name);
        std::fs::read_to_string(path).expect(name)
    }

    #[test]
    fn phased_bytes_match_serial_frames() {
        let text = fixture("cuh2.con").repeat(4);
        let serial = frames_from_text(&text, Some(1)).expect("serial");
        for workers in [1usize, 2, 4, 8] {
            let phased = frames_from_bytes_phased(text.as_bytes(), Some(workers)).expect("phased");
            let parallel = phased.frames;
            assert_eq!(parallel.len(), serial.len(), "workers={workers}");
            assert!(
                phased.scan_s >= 0.0 && phased.slot_alloc_s >= 0.0 && phased.worker_parse_s >= 0.0
            );
            assert_eq!(parallel[0], serial[0], "workers={workers} first");
            assert_eq!(
                parallel.last().unwrap(),
                serial.last().unwrap(),
                "workers={workers} last"
            );
            let slab = pack_position_slab(&serial, workers).expect("slab");
            let stride = serial[0].positions.nrows() * 3;
            let src = serial[0].positions.f64_slice().expect("f64");
            assert_eq!(&slab[..stride], src);
            let (chunked, _) = measure_newline_scan(&text, workers.max(2), true);
            let (plain, _) = measure_newline_scan(&text, 1, false);
            if workers >= 2 {
                assert_eq!(chunked, plain);
            }
        }
    }

    #[test]
    fn phased_file_matches_serial_and_maps_a_wide_file() {
        let _scratch = tempfile::tempdir().unwrap();
        let text = fixture("cuh2.con").repeat(5);
        let dir = _scratch.path();
        let path = dir.join("readcon-phased-wide.con");
        std::fs::write(&path, &text).expect("write");
        let phased = read_all_frames_phased(&path, Some(4)).expect("phased");
        let serial = frames_from_text(&text, Some(1)).expect("serial");
        assert_eq!(phased.frames, serial);
        assert!(phased.phases.mapped, "a file past 64 KiB is mapped");
        assert!(phased.phases.worker_parse_s >= 0.0);
        assert_eq!(phased.n_bytes, text.len());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn equal_span_boundaries_match_the_serial_walk() {
        let text = fixture("cuh2.con").repeat(8);
        let bytes = text.as_bytes();
        let got = equal_span_boundaries(bytes, 4).expect("equal span");
        let expect = collect_frame_starts(ConFrameIterator::from_bytes(bytes), true);
        assert_eq!(got, expect);
        assert_eq!(got.len(), 8);
        let phased = frames_from_bytes_phased(bytes, Some(4)).expect("phased");
        assert_eq!(phased.scan_kind, SCAN_EQUAL_SPAN);
        let wide = fixture("cuh2.con").repeat(32);
        let ranges = frames_from_bytes_phased(wide.as_bytes(), Some(4)).expect("ranges");
        assert_eq!(ranges.frames.len(), 32);
        assert_eq!(
            ranges.chunk_s.len(),
            4,
            "equal frames are one range per worker, so the shell stash is one burst"
        );
        assert_eq!(
            ranges.frames,
            frames_from_text(&wide, Some(1)).expect("wide serial")
        );
        assert_eq!(
            phased.frames,
            frames_from_text(&text, Some(1)).expect("serial")
        );
        let tailed = format!("{text}\n\n  \n");
        let tail_phased = frames_from_bytes_phased(tailed.as_bytes(), Some(4)).expect("tail");
        assert_eq!(tail_phased.scan_kind, SCAN_EQUAL_SPAN);
        assert_eq!(
            tail_phased.frames,
            frames_from_text(&tailed, Some(1)).expect("tail serial")
        );
    }

    #[test]
    fn a_wide_frame_matches_the_serial_parse() {
        let n = 5000usize;
        let mut text = String::new();
        text.push_str(
            "grid\n{\"con_spec_version\":2}\n10.0 10.0 10.0\n90.0 90.0 90.0\n0 0\n0 0\n1\n",
        );
        text.push_str(&format!("{n}\n63.546\nCu\nCoordinates of Component 1\n"));
        for i in 0..n {
            text.push_str(&format!("{i}.125000 0.250000 0.500000 0 {i}\n"));
        }
        let serial = frames_from_text(&text, Some(1)).expect("serial");
        let parallel = frames_from_bytes_phased(text.as_bytes(), Some(4)).expect("parallel");
        assert_eq!(parallel.frames, serial);
    }

    fn one_species_frame(n: usize) -> String {
        let mut text = String::new();
        text.push_str(
            "grid\n{\"con_spec_version\":2}\n10.0 10.0 10.0\n90.0 90.0 90.0\n0 0\n0 0\n1\n",
        );
        text.push_str(&format!("{n}\n63.546\nCu\nCoordinates of Component 1\n"));
        for i in 0..n {
            text.push_str(&format!("{i}.125000 0.250000 0.500000 0 {i}\n"));
        }
        text
    }

    fn two_species_frame(n_cu: usize, n_h: usize) -> String {
        let mut text = String::new();
        text.push_str(
            "grid\n{\"con_spec_version\":2}\n10.0 10.0 10.0\n90.0 90.0 90.0\n0 0\n0 0\n2\n",
        );
        text.push_str(&format!("{n_cu} {n_h}\n63.546 1.008\n"));
        text.push_str("Cu\nCoordinates of Component 1\n");
        for i in 0..n_cu {
            text.push_str(&format!("{i}.125000 0.250000 0.500000 0 {i}\n"));
        }
        text.push_str("H\nCoordinates of Component 2\n");
        for i in 0..n_h {
            text.push_str(&format!("1.500000 2.250000 {i}.125000 0 {}\n", n_cu + i));
        }
        text
    }

    /// Drop the coordinate-row table from a gzip RC extra field.
    ///
    /// The plain lengths stay, which is the index written before the row
    /// spans existed. Member starts move back by the bytes removed.
    fn strip_gzip_row_table(bytes: &mut Vec<u8>) {
        assert_eq!(&bytes[0..2], b"\x1f\x8b");
        let xlen = u16::from_le_bytes([bytes[10], bytes[11]]) as usize;
        assert_eq!(&bytes[12..14], b"RC");
        let sub = u16::from_le_bytes([bytes[14], bytes[15]]) as usize;
        assert!(bytes[16..].starts_with(b"RCZ1"));
        let count = u16::from_le_bytes([bytes[20], bytes[21]]) as usize;
        let row_bytes = 8 * count;
        let payload_at = 16usize;
        assert_eq!(sub, xlen - 4);
        assert!(sub >= 6 + 16 * count + row_bytes);
        let row_at = payload_at + sub - row_bytes;
        bytes.drain(row_at..row_at + row_bytes);
        let new_sub = (sub - row_bytes) as u16;
        let new_xlen = (xlen - row_bytes) as u16;
        bytes[10..12].copy_from_slice(&new_xlen.to_le_bytes());
        bytes[14..16].copy_from_slice(&new_sub.to_le_bytes());
        for index in 1..count {
            let at = payload_at + 6 + 8 * index;
            let start = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
            let start = start - row_bytes as u64;
            bytes[at..at + 8].copy_from_slice(&start.to_le_bytes());
        }
    }

    #[test]
    fn indexed_gzip_read_matches_the_serial_frame() {
        let text = one_species_frame(5000);
        let serial = frames_from_text(&text, Some(1)).expect("serial");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.con.gz");
        let members = crate::compression::write_gzip_members_n(&path, text.as_bytes(), 4).unwrap();
        assert!(members > 1);
        let piped = read_all_frames_phased(&path, Some(4)).expect("piped");
        assert_eq!(piped.frames, serial);
        let mixed = two_species_frame(3000, 2000);
        let mixed_serial = frames_from_text(&mixed, Some(1)).expect("mixed serial");
        let mixed_path = dir.path().join("mixed.con.gz");
        crate::compression::write_gzip_members_n(&mixed_path, mixed.as_bytes(), 4).unwrap();
        let mixed_read = read_all_frames_phased(&mixed_path, Some(4)).expect("mixed");
        assert_eq!(mixed_read.frames, mixed_serial);
        let mut old = std::fs::read(&path).unwrap();
        strip_gzip_row_table(&mut old);
        let old_path = dir.path().join("old.con.gz");
        std::fs::write(&old_path, &old).unwrap();
        let fallback = read_all_frames_phased(&old_path, Some(4)).expect("old index");
        assert_eq!(fallback.frames, serial);
    }

    #[cfg(feature = "zstd")]
    #[test]
    fn indexed_zstd_read_matches_the_serial_frame() {
        let text = one_species_frame(5000);
        let serial = frames_from_text(&text, Some(1)).expect("serial");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.con.zst");
        let members = crate::compression::write_zstd_members_n(&path, text.as_bytes(), 4).unwrap();
        assert!(members > 1);
        let piped = read_all_frames_phased(&path, Some(4)).expect("piped");
        assert_eq!(piped.frames, serial);
    }

    #[test]
    fn unequal_byte_spans_use_the_indexed_header_walk() {
        let one = fixture("cuh2.con");
        let mut longer = one.clone();
        longer.insert_str(0, "pad ");
        let text = format!("{one}{longer}{one}");
        let serial = frames_from_text(&text, Some(1)).expect("serial");
        let phased = frames_from_bytes_phased(text.as_bytes(), Some(4)).expect("phased");
        assert_eq!(phased.scan_kind, SCAN_INDEXED);
        assert_eq!(phased.frames, serial);
        assert!(equal_span_boundaries(text.as_bytes(), 4).is_none());
    }

    #[test]
    fn a_whitespace_tail_uses_the_equal_span_walk() {
        let mut text = fixture("cuh2.con").repeat(3);
        text.push('\n');
        assert!(equal_span_boundaries(text.as_bytes(), 4).is_some());
        let serial = frames_from_text(&text, Some(1)).expect("serial");
        let parallel = frames_from_bytes_phased(text.as_bytes(), Some(4)).expect("phased");
        assert_eq!(parallel.scan_kind, SCAN_EQUAL_SPAN);
        assert_eq!(parallel.frames, serial);
    }

    #[test]
    fn touch_checksum_matches_across_worker_counts() {
        let text = fixture("cuh2.con").repeat(4);
        let serial = frames_from_bytes_phased(text.as_bytes(), Some(1)).expect("serial");
        let parallel = frames_from_bytes_phased(text.as_bytes(), Some(4)).expect("parallel");
        let slab_s = pack_position_slab(&serial.frames, 1).expect("slab");
        let slab_p = pack_position_slab(&parallel.frames, 4).expect("slab");
        let left = touch_frame_checksum(&serial.frames, &slab_s, 1).expect("touch");
        let right = touch_frame_checksum(&parallel.frames, &slab_p, 4).expect("touch");
        assert_eq!(left, right);
        assert_ne!(left, 0);
    }
}

#[cfg(test)]
mod later_frame_location_tests {
    use super::*;
    use std::fs;

    fn one_atom(coord: &str) -> String {
        format!(
            "seed\n{{\"con_spec_version\":2}}\n10 10 10\n90 90 90\n0 0\n0 0 0\n1\n1\n1.0\nH\nCoordinates of Component 1\n{coord}\n"
        )
    }

    fn bad_count_frame() -> String {
        "seed\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n0 0\n0 0 0\n1\n-1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n".into()
    }

    fn two_frames() -> String {
        format!("{}{}", one_atom("0 0 0 0 0"), bad_count_frame())
    }

    fn assert_later_count(
        err: &error::ParseError,
        line: u32,
        frame: u64,
        iter: &ConFrameIterator<'_>,
    ) {
        assert_eq!(err.class_name(), "InvalidCount", "{err}");
        assert_eq!(iter.lines.line_no(), line, "{err}");
        assert_eq!(iter.frame_index(), frame, "{err}");
    }

    fn assert_first_pass(err: Box<dyn std::error::Error>) {
        let located = err
            .downcast_ref::<error::LocatedParseError>()
            .unwrap_or_else(|| panic!("first pass lost the location: {err}"));
        assert_eq!(located.error.class_name(), "InvalidCount", "{located:?}");
        assert_eq!(located.line, 20, "{located:?}");
        assert_eq!(located.frame_index, 1, "{located:?}");
    }

    fn take_err<T>(result: Result<T, Box<dyn std::error::Error>>) -> Box<dyn std::error::Error> {
        match result {
            Err(err) => err,
            Ok(_) => panic!("expected a parse error"),
        }
    }

    /// The batch readers report the later frame from the parse that failed.
    /// A second open of the path is not required.
    #[test]
    fn batch_readers_keep_the_later_frame_on_the_first_pass() {
        let _scratch = tempfile::tempdir().unwrap();
        let path = _scratch.path().join(format!(
            "readcon-later-frame-first-{}.con",
            std::process::id()
        ));
        fs::write(&path, two_frames()).unwrap();
        for threads in [None, Some(1), Some(2)] {
            assert_first_pass(take_err(read_all_frames_with_threads(&path, threads)));
            assert_first_pass(take_err(read_all_frames_phased(&path, threads)));
            assert_first_pass(take_err(read_positions_with_threads(&path, threads)));
        }
        let _ = fs::remove_file(&path);
    }

    /// An error in the second frame keeps that frame's index and file line.
    #[test]
    fn next_forward_and_skip_locate_the_later_frame() {
        let text = two_frames();

        let mut iter = ConFrameIterator::new(&text);
        assert!(iter.next().unwrap().is_ok());
        let err = iter.next().unwrap().unwrap_err();
        assert_later_count(&err, 20, 1, &iter);

        let mut iter = ConFrameIterator::new(&text);
        assert!(iter.forward().unwrap().is_ok());
        let err = iter.forward().unwrap().unwrap_err();
        assert_later_count(&err, 20, 1, &iter);

        let mut iter = ConFrameIterator::new(&text);
        let err = iter.skip_frames(3).unwrap_err();
        assert_later_count(&err, 20, 1, &iter);
    }

    /// The blank line that opens a velocity block is a file line. A later
    /// frame's error must include it. 12 coordinate lines, the separator,
    /// and 3 velocity lines put the next frame's line 8 at file line 24.
    #[test]
    fn skip_after_a_velocity_frame_keeps_the_separator_line() {
        let text = format!(
            "{}\nH\nVelocities of Component 1\n0 0 0 0 0\n{}",
            one_atom("0 0 0 0 0"),
            bad_count_frame()
        );
        let mut iter = ConFrameIterator::new(&text);
        assert!(iter.forward().unwrap().is_ok());
        let err = iter.forward().unwrap().unwrap_err();
        assert_later_count(&err, 24, 1, &iter);
    }

    #[test]
    fn count_frames_locates_the_later_frame() {
        let _scratch = tempfile::tempdir().unwrap();
        let path = _scratch.path().join(format!(
            "readcon-later-frame-count-{}.con",
            std::process::id()
        ));
        fs::write(&path, two_frames()).unwrap();
        let err = count_frames(&path).unwrap_err();
        let _ = fs::remove_file(&path);
        match err {
            LoadError::Parse(located) => {
                assert_eq!(located.error.class_name(), "InvalidCount");
                assert_eq!(located.line, 20, "{located}");
                assert_eq!(located.frame_index, 1, "{located}");
            }
            other => panic!("expected a located parse error, got {other}"),
        }
    }

    /// Metadata on line 2 of the second frame is file line 14, not line 2.
    /// This is the serial contract the collective reader matches.
    #[test]
    fn metadata_in_a_later_frame_reports_that_frames_line() {
        let bad = "seed\n{not-json\n10 10 10\n90 90 90\n0 0\n0 0 0\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n";
        let text = format!("{}{}", one_atom("0 0 0 0 0"), bad);
        for threads in [Some(1usize), Some(2)] {
            let err = frames_from_text_located(&text, threads).unwrap_err();
            assert_eq!(
                err.error.class_name(),
                "InvalidMetadataJson",
                "{threads:?}: {err}"
            );
            assert_eq!(err.frame_index, 1, "{threads:?}");
            assert_eq!(err.line, 14, "{threads:?}: {err}");
        }
    }

    /// Several spans after the first frame fail. Serial collection keeps
    /// the earliest slot. The parallel position reader must report that
    /// same line and frame index.
    ///
    /// The first frame is large. A later worker can fail before the
    /// calling thread reaches the earliest bad span, which is the case
    /// that used to return the later slot.
    #[test]
    fn parallel_positions_report_the_earliest_failing_slot() {
        let _scratch = tempfile::tempdir().unwrap();
        const SLOW_ATOMS: usize = 20_000;
        let slow = counted_frame(SLOW_ATOMS);
        let bad = counted_frame(1);
        let text = format!("{slow}{bad}{bad}{bad}");
        let earliest_line = 1 + slow.bytes().filter(|byte| *byte == b'\n').count() as u32;
        let path = _scratch
            .path()
            .join(format!("readcon-earliest-slot-{}.con", std::process::id()));
        fs::write(&path, &text).unwrap();
        assert_earliest_slot(
            take_err(read_positions_with_threads(&path, Some(1))),
            earliest_line,
        );
        assert_earliest_slot(
            take_err(read_positions_with_threads(&path, Some(2))),
            earliest_line,
        );
        let _ = fs::remove_file(&path);
    }

    fn counted_frame(natoms: usize) -> String {
        let mut body = String::with_capacity(natoms * 10 + 96);
        body.push_str("seed\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n0 0\n0 0 0\n1\n");
        body.push_str(&natoms.to_string());
        body.push_str("\n1.0\nH\nCoordinates of Component 1\n");
        for _ in 0..natoms {
            body.push_str("0 0 0 0 0\n");
        }
        body
    }

    fn assert_earliest_slot(err: Box<dyn std::error::Error>, line: u32) {
        let located = err
            .downcast_ref::<error::LocatedParseError>()
            .unwrap_or_else(|| panic!("position read lost the location: {err}"));
        assert_eq!(located.error.class_name(), "InvalidCount", "{located:?}");
        assert_eq!(located.frame_index, 1, "{located:?}");
        assert_eq!(located.line, line, "{located:?}");
    }
}

#[cfg(test)]
mod frame_equality_tests {
    use super::ConFrameIterator;

    fn sample_con(frames: usize, long: bool) -> String {
        let mut out = String::new();
        for f in 0..frames {
            let shift = (f as f64) * 1.0e-4;
            out.push_str("Generated by benchmark\n");
            out.push_str("{\"con_spec_version\":2}\n");
            out.push_str("15.3456 21.702 100.0\n");
            out.push_str("90.0 90.0 90.0\n");
            out.push_str("0 0\n");
            out.push_str(&format!("{f} 0 1\n"));
            out.push_str("2\n6 2\n63.546 1.00793\n");
            out.push_str("Cu\nCoordinates of Component 1\n");
            for i in 0..6 {
                let x = (i as f64) * 2.557 + 0.6394 + shift;
                let y = 0.9045 + shift * 0.5;
                let z = (f as f64) * 1.0e-6 + if i == 3 { -1.25 } else { 0.0 };
                if long {
                    out.push_str(&format!("   {x:.17}    {y:.17}    {z:.17} 0    {i}\n"));
                } else {
                    out.push_str(&format!("   {x:.6}    {y:.6}    {z:.6} 0    {i}\n"));
                }
            }
            out.push_str("H\nCoordinates of Component 2\n");
            out.push_str("   8.6823    9.947   11.733 0  6\n");
            out.push_str(&format!("  -7.9421    9.947   {shift:.6} 0  7\n"));
        }
        out
    }

    fn sample_convel() -> String {
        let mut out = String::new();
        for f in 0..3 {
            let shift = (f as f64) * 1.0e-4;
            out.push_str("Generated by benchmark\n");
            out.push_str("{\"con_spec_version\":2}\n");
            out.push_str("15.3456 21.702 100.0\n");
            out.push_str("90.0 90.0 90.0\n");
            out.push_str("0 0\n");
            out.push_str(&format!("{f} 0 1\n"));
            out.push_str("2\n4 1\n63.546 1.00793\n");
            out.push_str("Cu\nCoordinates of Component 1\n");
            for i in 0..4 {
                let x = (i as f64) * 2.557 + shift;
                out.push_str(&format!("   {x:.17}    0.9045    1.0 0    {i}\n"));
            }
            out.push_str("H\nCoordinates of Component 2\n");
            out.push_str("   1.5    2.5    3.5 0  4\n");
            out.push_str("\nCu\nVelocities of Component 1\n");
            for i in 0..4 {
                let vx = (i as f64) * 1.0e-4 - shift;
                out.push_str(&format!("   {vx:.17}    -0.5    0.25 0    {i}\n"));
            }
            out.push_str("H\nVelocities of Component 2\n");
            out.push_str("   0.1    -0.2    0.3 0  4\n");
        }
        out
    }

    fn reference_f64(token: &str) -> f64 {
        let (val, n) = fast_float2::parse_partial::<f64, _>(token).expect(token);
        assert_eq!(n, token.len(), "{token}");
        val
    }

    fn assert_rows_match(text: &str, positions: bool) {
        let frames: Vec<_> = ConFrameIterator::new(text)
            .map(|frame| frame.expect("parse"))
            .collect();
        assert!(frames.len() >= 2);
        let mut frame_i = 0usize;
        let mut row = 0usize;
        let mut in_section = false;
        for line in text.lines() {
            let token = line.trim();
            if token.is_empty() {
                in_section = true;
                row = 0;
                continue;
            }
            if token.starts_with("Generated") {
                if row > 0 || in_section {
                    frame_i += 1;
                }
                row = 0;
                in_section = false;
                continue;
            }
            let cols: Vec<&str> = token.split_whitespace().collect();
            if cols.len() < 4 || reference_ok(cols[0]).is_none() {
                continue;
            }
            if cols[3].parse::<u64>().is_err() {
                continue;
            }
            let got = if in_section {
                frames[frame_i].atom_data[row].velocity().expect("velocity")
            } else if positions {
                let p = frames[frame_i].positions.as_f64_row(row);
                [p[0], p[1], p[2]]
            } else {
                continue;
            };
            for (k, token) in cols.iter().take(3).enumerate() {
                assert_eq!(
                    got[k].to_bits(),
                    reference_f64(token).to_bits(),
                    "frame {frame_i} row {row} col {k} token {token} section {in_section}"
                );
            }
            let aos = if in_section {
                frames[frame_i].atom_data[row].velocity().unwrap()
            } else {
                frames[frame_i].xyz_at(row)
            };
            for k in 0..3 {
                assert_eq!(aos[k].to_bits(), got[k].to_bits());
            }
            row += 1;
        }
    }

    fn reference_ok(token: &str) -> Option<f64> {
        let (val, n) = fast_float2::parse_partial::<f64, _>(token).ok()?;
        (n == token.len()).then_some(val)
    }

    #[test]
    fn frames_match_general_decimal_parser() {
        assert_rows_match(&sample_con(4, true), true);
        assert_rows_match(&sample_con(4, false), true);
        let text = sample_convel();
        let frames: Vec<_> = ConFrameIterator::new(&text)
            .map(|frame| frame.expect("convel"))
            .collect();
        assert_eq!(frames.len(), 3);
        assert!(
            frames
                .iter()
                .all(|frame| frame.atom_data[0].velocity().is_some())
        );
        assert_eq!(frames[0].positions.nrows(), 5);
        // Every stored coordinate and velocity bit matches the general parser.
        let mut frame_i = 0usize;
        let mut coord_row = 0usize;
        let mut vel_row = 0usize;
        let mut velocities = false;
        for line in text.lines() {
            let token = line.trim();
            if token.starts_with("Generated") && (coord_row > 0 || velocities) {
                frame_i += 1;
                coord_row = 0;
                vel_row = 0;
                velocities = false;
            }
            if token.starts_with("Velocities") {
                velocities = true;
                continue;
            }
            let cols: Vec<&str> = token.split_whitespace().collect();
            if cols.len() < 5 {
                continue;
            }
            if reference_ok(cols[0]).is_none() || cols[3].parse::<u64>().is_err() {
                continue;
            }
            let row = if velocities { vel_row } else { coord_row };
            let got = if velocities {
                frames[frame_i].atom_data[row].velocity().unwrap()
            } else {
                let p = frames[frame_i].positions.as_f64_row(row);
                [p[0], p[1], p[2]]
            };
            for (k, col) in cols.iter().take(3).enumerate() {
                assert_eq!(got[k].to_bits(), reference_f64(col).to_bits(), "{token}");
            }
            if velocities {
                let soa = frames[frame_i].velocities.as_f64_row(row);
                for k in 0..3 {
                    assert_eq!(soa[k].to_bits(), got[k].to_bits());
                }
                vel_row += 1;
            } else {
                coord_row += 1;
            }
        }
        assert_eq!(frame_i, 2);
        assert_eq!(vel_row, 5);
    }
}

#[cfg(test)]
mod newline_skip_tests {
    use super::ConFrameIterator;

    /// The per-line search [`ConFrameIterator::advance_lines`] used before
    /// the counted skip. Positions and errors are the oracle.
    fn naive(bytes: &[u8], n: usize) -> Result<usize, ()> {
        let mut pos = 0usize;
        for i in 0..n {
            let rest = &bytes[pos..];
            match memchr::memchr(b'\n', rest) {
                Some(at) => pos += at + 1,
                None => {
                    if rest.is_empty() {
                        return Err(());
                    }
                    pos = bytes.len();
                    if i + 1 == n {
                        return Ok(pos);
                    }
                    return Err(());
                }
            }
        }
        Ok(pos)
    }

    #[test]
    fn counted_skip_matches_per_line_memchr() {
        let mut samples = vec![
            String::new(),
            "a".into(),
            "a\n".into(),
            "a\nb".into(),
            "\n".into(),
            "\n\n".into(),
            "abc\ndef\nghi".into(),
            "a\r\nb\r\n".into(),
            "x".repeat(100) + "\n" + &"y".repeat(40),
        ];
        let path =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/test/cuh2.con");
        let one = std::fs::read_to_string(&path).unwrap();
        samples.push(one.repeat(2));
        let bare = one.trim_end_matches(['\n', '\r']).to_string();
        samples.push(bare);
        for text in samples {
            let bytes = text.as_bytes();
            for n in [0usize, 1, 2, 3, 6, 7, 9, 40, 200, 450, 1000, 5000] {
                let expect = naive(bytes, n);
                let mut it = ConFrameIterator::from_bytes(bytes);
                let got = it.advance_lines(n).map(|_| it.byte_pos()).map_err(|_| ());
                assert_eq!(got, expect, "n={n} len={}", bytes.len());
            }
        }
    }
}

#[cfg(test)]
mod cached_unit_table_read_paths {
    use super::*;

    const FRAME: &str = "\
v3
{\"con_spec_version\":3,\"con_spec_minor\":1,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"}}
10 10 10
90 90 90


1
1
1.0
H
Coordinates of Component 1
0.5 0.25 0.125 0 7
";

    fn coords(frame: &types::ConFrame) -> [f64; 3] {
        frame.positions.as_f64_row(0)
    }

    /// The serial iterator, the byte reader behind the C API, and the phased
    /// reader behind `read_con` all validate units through the one table.
    #[test]
    fn read_paths_share_the_cached_unit_table() {
        let addr = crate::units::cached_unit_table_addr();
        let serial = ConFrameIterator::new(FRAME)
            .next()
            .expect("frame")
            .expect("parse");
        let from_bytes = frames_from_bytes(FRAME.as_bytes(), Some(1)).expect("bytes");
        let phased = frames_from_bytes_phased(FRAME.as_bytes(), Some(1)).expect("phased");
        assert_eq!(from_bytes.len(), 1);
        assert_eq!(phased.frames.len(), 1);
        assert_eq!(coords(&from_bytes[0]), coords(&serial));
        assert_eq!(coords(&phased.frames[0]), coords(&serial));
        assert_eq!(crate::units::cached_unit_table_addr(), addr);
        let bad = FRAME.replace("angstrom", "not-a-unit");
        assert!(ConFrameIterator::new(&bad).next().unwrap().is_err());
        assert!(frames_from_bytes(bad.as_bytes(), Some(1)).is_err());
        assert!(frames_from_bytes_phased(bad.as_bytes(), Some(1)).is_err());
        assert_eq!(crate::units::cached_unit_table_addr(), addr);
    }
}

#[cfg(all(test, unix))]
mod nonfile_phased {
    use super::{frames_from_bytes, read_all_frames_phased};
    #[cfg(target_os = "linux")]
    use super::{read_all_frames, stream_reader};
    use std::io::Write;
    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    /// The wait for a step that only a blocked reader leaves out.
    ///
    /// Such a reader waits for as long as the pipe is held, so this limit
    /// ends a failing test and decides nothing else. A machine with several
    /// runnable threads per processor holds a reader back for up to about a
    /// second, which is why the limit is far above that.
    #[cfg(target_os = "linux")]
    const BLOCKED: std::time::Duration = std::time::Duration::from_secs(60);

    /// One atomic write must fit even when the per-user pipe quota is full.
    /// A single page also exercises the writer when the tail spans many pages.
    #[cfg(target_os = "linux")]
    fn prepare_prefix(out: &std::fs::File, prefix: &[u8]) -> usize {
        assert!(prefix.len() <= libc::PIPE_BUF);
        // SAFETY: `out` is the open write end. Only this FIFO is resized.
        let rc = unsafe { libc::fcntl(out.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) };
        let rc = if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) {
            // SAFETY: `out` is the open write end. `F_GETPIPE_SZ` only queries capacity.
            unsafe { libc::fcntl(out.as_raw_fd(), libc::F_GETPIPE_SZ) }
        } else {
            rc
        };
        assert!(
            rc >= 4096,
            "F_SETPIPE_SZ: {}",
            std::io::Error::last_os_error()
        );
        let capacity = usize::try_from(rc).expect("positive capacity");
        assert!(prefix.len() <= capacity);
        capacity
    }

    fn plain_fixture() -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/test/tiny_cuh2.con"))
            .expect("fixture")
    }

    fn make_fifo(dir: &Path, name: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        let mut raw = path.as_os_str().as_bytes().to_vec();
        raw.push(0);
        // SAFETY: `raw` is a NUL-terminated path. `mkfifo` only creates that node.
        let rc = unsafe { libc::mkfifo(raw.as_ptr().cast(), 0o600) };
        assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());
        path
    }

    /// Write `first`, wait `pause`, then write `rest`.
    ///
    /// A pipe returns only the bytes queued at the moment of a `read`.
    /// The pause leaves the first chunk alone so a one-shot probe can see
    /// a short count.
    fn write_paused(
        path: &std::path::Path,
        first: Vec<u8>,
        rest: Vec<u8>,
        pause: std::time::Duration,
    ) -> std::thread::JoinHandle<std::io::Result<()>> {
        let path = path.to_path_buf();
        std::thread::spawn(move || {
            let mut out = std::fs::File::create(&path)?;
            #[cfg(target_os = "linux")]
            {
                // SAFETY: `out` is the write end of this fifo. The call only
                // changes that pipe's capacity.
                let rc = unsafe { libc::fcntl(out.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) };
                if rc < 4096 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            out.write_all(&first)?;
            if !rest.is_empty() {
                std::thread::sleep(pause);
                out.write_all(&rest)?;
            }
            Ok(())
        })
    }

    fn read_fifo(
        dir: &Path,
        name: &str,
        bytes: &[u8],
        threads: Option<usize>,
    ) -> Vec<crate::types::ConFrame> {
        let path = dir.join(name);
        let mut raw = path.as_os_str().as_bytes().to_vec();
        raw.push(0);
        // SAFETY: `raw` is a NUL-terminated path. `mkfifo` only creates that node.
        let rc = unsafe { libc::mkfifo(raw.as_ptr().cast(), 0o600) };
        assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());
        let path_w = path.clone();
        let payload = bytes.to_vec();
        let writer = std::thread::spawn(move || {
            let mut out = std::fs::File::create(&path_w).expect("open fifo for write");
            // A payload that fits in the pipe can be written and closed
            // before a second open. Bytes still buffered are discarded, and
            // that open waits forever. Shrink the pipe so the write blocks
            // with the unread tail still available.
            #[cfg(target_os = "linux")]
            {
                // SAFETY: `out` is the write end of this fifo. The call only
                // changes that pipe's capacity.
                let rc = unsafe { libc::fcntl(out.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) };
                assert!(
                    rc >= 4096,
                    "F_SETPIPE_SZ: {}",
                    std::io::Error::last_os_error()
                );
            }
            out.write_all(&payload).expect("write fifo");
        });
        let phased = read_all_frames_phased(&path, threads).expect("phased fifo");
        writer.join().expect("writer thread");
        phased.frames
    }

    /// A named pipe is not opened twice. The four probe bytes stay in the
    /// frame, for a plain stream and for gzip.
    #[test]
    fn phased_fifo_keeps_the_probed_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let plain = plain_fixture();
        let mut many = Vec::new();
        for _ in 0..32 {
            many.extend_from_slice(&plain);
        }
        assert!(many.len() > 8192, "payload {}", many.len());
        let want = frames_from_bytes(&many, Some(1)).expect("plain");
        assert!(
            want[0].header.prebox_header.user.starts_with("Rand"),
            "fixture user line"
        );
        assert_eq!(want.len(), 32);
        for (name, threads) in [("plain-none", None), ("plain-two", Some(2))] {
            let got = read_fifo(dir.path(), name, &many, threads);
            assert_eq!(
                got[0].header.prebox_header.user, want[0].header.prebox_header.user,
                "{name} dropped the probed bytes"
            );
            assert_eq!(got.len(), want.len(), "{name}");
            assert_eq!(got, want, "{name}");
        }

        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
        gzip.write_all(&many).unwrap();
        let gzip = gzip.finish().unwrap();
        assert_eq!(&gzip[..2], b"\x1f\x8b");
        assert!(gzip.len() > 8192, "gzip {}", gzip.len());
        let got = read_fifo(dir.path(), "gzip-none", &gzip, None);
        assert_eq!(got, want, "gzip fifo");

        let regular = dir.path().join("regular.con");
        std::fs::write(&regular, &plain).unwrap();
        let one = frames_from_bytes(&plain, Some(1)).expect("one");
        let got = read_all_frames_phased(&regular, None).expect("regular");
        assert_eq!(got.frames, one);
    }

    /// The first gzip byte is queued alone. The probe waits for the rest.
    #[test]
    fn phased_fifo_gzip_split_magic_matches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let plain = plain_fixture();
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
        gzip.write_all(&plain).unwrap();
        let gzip = gzip.finish().unwrap();
        assert_eq!(&gzip[..2], b"\x1f\x8b");
        let want = frames_from_bytes(&plain, Some(1)).expect("plain");
        let pause = std::time::Duration::from_millis(200);
        for (name, threads) in [("gz-none", None), ("gz-one", Some(1)), ("gz-two", Some(2))] {
            let path = make_fifo(dir.path(), name);
            let writer = write_paused(&path, gzip[..1].to_vec(), gzip[1..].to_vec(), pause);
            let got = read_all_frames_phased(&path, threads);
            let wrote = writer.join().expect("writer thread");
            let got = got.unwrap_or_else(|err| panic!("{name}: {err}"));
            wrote.unwrap_or_else(|err| panic!("{name} writer: {err}"));
            assert_eq!(got.frames, want, "{name}");
        }
    }

    /// Three zstd magic bytes are not a frame yet. The fourth arrives later.
    #[cfg(feature = "zstd")]
    #[test]
    fn phased_fifo_zstd_split_magic_matches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let plain = plain_fixture();
        let compressed = zstd::stream::encode_all(plain.as_slice(), 3).expect("zstd");
        assert!(compressed.len() > 4, "zstd {}", compressed.len());
        assert_eq!(&compressed[..4], &[0x28, 0xb5, 0x2f, 0xfd]);
        let want = frames_from_bytes(&plain, Some(1)).expect("plain");
        let pause = std::time::Duration::from_millis(200);
        for (name, threads) in [
            ("zst-none", None),
            ("zst-one", Some(1)),
            ("zst-two", Some(2)),
        ] {
            let path = make_fifo(dir.path(), name);
            let writer = write_paused(
                &path,
                compressed[..3].to_vec(),
                compressed[3..].to_vec(),
                pause,
            );
            let got = read_all_frames_phased(&path, threads);
            let wrote = writer.join().expect("writer thread");
            let got = got.unwrap_or_else(|err| panic!("{name}: {err}"));
            wrote.unwrap_or_else(|err| panic!("{name} writer: {err}"));
            assert_eq!(got.frames, want, "{name}");
        }
    }

    /// A short zstd magic plus junk is the same error as that regular file.
    #[test]
    fn phased_fifo_zstd_junk_split_matches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut junk = vec![0x28, 0xb5, 0x2f, 0xfd];
        junk.extend(std::iter::repeat_n(0x11, 64));
        let pause = std::time::Duration::from_millis(200);
        for (name, threads) in [("junk-none", None), ("junk-two", Some(2))] {
            let path = make_fifo(dir.path(), name);
            let writer = write_paused(&path, junk[..3].to_vec(), junk[3..].to_vec(), pause);
            let fifo = read_all_frames_phased(&path, threads);
            let _wrote = writer.join().expect("writer thread");
            let regular = dir.path().join(format!("{name}.bin"));
            std::fs::write(&regular, &junk).unwrap();
            let file_err = match read_all_frames_phased(&regular, threads) {
                Err(err) => err.to_string(),
                Ok(_) => panic!("{name}: regular junk parsed"),
            };
            let fifo_err = match fifo {
                Err(err) => err.to_string(),
                Ok(_) => panic!("{name}: junk pipe parsed"),
            };
            assert_eq!(fifo_err, file_err, "{name}");
            assert!(
                !fifo_err.contains("utf-8") && !fifo_err.contains("UTF-8"),
                "{fifo_err}"
            );
        }
    }

    /// Fewer than two threads stay on the window reader. Two threads slurp.
    ///
    /// Swapping that condition reports the other byte count.
    #[test]
    fn phased_fifo_thread_branch_sets_the_byte_count() {
        let dir = tempfile::tempdir().unwrap();
        let plain = plain_fixture();
        let cases = [
            ("branch-none", None, 0usize),
            ("branch-one", Some(1), 0),
            ("branch-two", Some(2), plain.len()),
        ];
        for (name, threads, n_bytes) in cases {
            let path = make_fifo(dir.path(), name);
            let writer = write_paused(&path, plain.clone(), Vec::new(), std::time::Duration::ZERO);
            let got = read_all_frames_phased(&path, threads)
                .unwrap_or_else(|err| panic!("{name}: {err}"));
            writer
                .join()
                .expect("writer thread")
                .unwrap_or_else(|err| panic!("{name} writer: {err}"));
            assert_eq!(got.frames.len(), 1, "{name}");
            assert_eq!(got.n_bytes, n_bytes, "{name}");
        }
    }

    /// The serial pipe passes length 0 into the window reader.
    ///
    /// Length 1 slurps a still-open header. The window path stops once the
    /// open token cannot become a number, and the writer's tail sees a
    /// broken pipe. Two or more threads slurp as well.
    #[cfg(target_os = "linux")]
    #[test]
    fn serial_pipe_stops_on_a_doomed_open_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = make_fifo(dir.path(), "doomed");
        let mut prefix = b"user\n{\"con_spec_version\":2}\n".to_vec();
        prefix.extend(std::iter::repeat_n(b'Q', 200));
        let tail = vec![b'Q'; 256 * 1024];
        let path_w = path.clone();
        let writer = std::thread::spawn(move || {
            let mut out = std::fs::File::create(&path_w).expect("open fifo for write");
            assert!(prepare_prefix(&out, &prefix) < tail.len());
            out.write_all(&prefix).expect("prefix");
            let start = std::time::Instant::now();
            loop {
                let mut avail: libc::c_int = 0;
                // SAFETY: `out` is open. `FIONREAD` stores how many bytes are queued.
                let rc = unsafe { libc::ioctl(out.as_raw_fd(), libc::FIONREAD, &mut avail) };
                assert_eq!(rc, 0, "FIONREAD: {}", std::io::Error::last_os_error());
                if avail == 0 {
                    break;
                }
                assert!(start.elapsed() < BLOCKED, "reader left the prefix queued");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            // An older kernel lets one long `read` wait for a writer that
            // sleeps on the full pipe, and that read then takes the whole
            // tail. This writer never sleeps in the kernel, so the capacity
            // of the pipe bounds each read.
            // SAFETY: `out` is open. The calls read and set its status flags.
            let rc = unsafe {
                let status = libc::fcntl(out.as_raw_fd(), libc::F_GETFL);
                libc::fcntl(out.as_raw_fd(), libc::F_SETFL, status | libc::O_NONBLOCK)
            };
            assert_eq!(rc, 0, "F_SETFL: {}", std::io::Error::last_os_error());
            let mut left = tail.as_slice();
            while !left.is_empty() {
                match out.write(left) {
                    Ok(written) => left = &left[written..],
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Err(err) => return Err(err),
                }
            }
            Ok(())
        });
        let err = match read_all_frames_phased(&path, None) {
            Err(err) => err,
            Ok(_) => panic!("doomed pipe parsed"),
        };
        let wrote = writer.join().expect("writer thread");
        assert!(err.to_string().contains("invalid float"), "{err}");
        let wrote = wrote.expect_err("tail should be unread");
        assert_eq!(wrote.kind(), std::io::ErrorKind::BrokenPipe, "{wrote}");
    }

    #[cfg(target_os = "linux")]
    struct CountRead<R> {
        inner: R,
        reads: usize,
        pulled: usize,
    }

    #[cfg(target_os = "linux")]
    impl<R: std::io::Read> std::io::Read for CountRead<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            let n = self.inner.read(buf)?;
            self.pulled += n;
            Ok(n)
        }
    }

    /// Read ends of `out`'s fifo that this process still holds.
    ///
    /// The write end is not counted. A child created by `fork` is another
    /// process, so an inherited descriptor is not counted either.
    /// Opening `/proc/self/fd` would create a new read end, so the status
    /// comes from `fstat` and `fcntl` on the number already listed.
    #[cfg(target_os = "linux")]
    fn other_read_ends(out: &std::fs::File) -> std::io::Result<usize> {
        use std::os::linux::fs::MetadataExt;
        let meta = out.metadata()?;
        let dev = meta.st_dev();
        let ino = meta.st_ino();
        let own = out.as_raw_fd();
        let mut extra = 0usize;
        for entry in std::fs::read_dir("/proc/self/fd")? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(text) = name.to_str() else {
                continue;
            };
            let Ok(num) = text.parse::<libc::c_int>() else {
                continue;
            };
            if num == own {
                continue;
            }
            let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
            // SAFETY: `num` is a descriptor listed for this process. `fstat`
            // only writes `st`. A close racing this loop makes `fstat` fail.
            let rc = unsafe { libc::fstat(num, st.as_mut_ptr()) };
            if rc != 0 {
                continue;
            }
            // SAFETY: `fstat` returned 0, so `st` is initialized.
            let st = unsafe { st.assume_init() };
            if st.st_dev != dev || st.st_ino != ino {
                continue;
            }
            // SAFETY: `num` is still the descriptor just statted, or `fcntl` fails.
            let flags = unsafe { libc::fcntl(num, libc::F_GETFL) };
            if flags >= 0 && (flags & libc::O_ACCMODE) != libc::O_WRONLY {
                extra += 1;
            }
        }
        Ok(extra)
    }

    #[cfg(target_os = "linux")]
    fn queued_bytes(out: &std::fs::File) -> std::io::Result<i64> {
        let mut avail: libc::c_int = 0;
        // SAFETY: `out` is open. `FIONREAD` stores how many bytes are queued.
        let rc = unsafe { libc::ioctl(out.as_raw_fd(), libc::FIONREAD, &mut avail) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(i64::from(avail))
    }

    /// `Err(BrokenPipe)` when every accepted byte of `tail` is still queued.
    ///
    /// An open read end in this process is not an unread tail. A `fork`
    /// while the fifo is open keeps a read end in the child, so the write
    /// can succeed and the bytes sit in the pipe. They stay unread while
    /// that count does not fall. A byte that leaves the queue was read.
    /// Closing the last read end does not discard the queued bytes, so
    /// `POLLERR` with the same count is still unread.
    #[cfg(target_os = "linux")]
    fn finish_tail(out: &mut std::fs::File, tail: &[u8]) -> std::io::Result<()> {
        if other_read_ends(out)? != 0 {
            return Ok(());
        }
        let before = queued_bytes(out)?;
        // SAFETY: `out` is the write end. The call reads its status flags.
        let flags = unsafe { libc::fcntl(out.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `out` is the write end. Non-blocking stops a full pipe
        // from waiting on a forked child that never reads.
        if unsafe { libc::fcntl(out.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut off = 0usize;
        let unread = || std::io::Error::new(std::io::ErrorKind::BrokenPipe, "tail still queued");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            // A reader may drain the tail in several pipefuls. Keep offering
            // bytes until the entire tail fits or the last reader closes.
            while off < tail.len() {
                match out.write(&tail[off..]) {
                    Ok(0) => return Ok(()),
                    Ok(n) => off += n,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe && off == 0 => {
                        return Err(err);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => break,
                    Err(err) => return Err(err),
                }
            }
            let accepted = i64::try_from(off).expect("tail len");
            if off == tail.len() && queued_bytes(out)? - before != accepted {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(unread());
            }
            let slice = left.min(std::time::Duration::from_millis(50));
            let millis = libc::c_int::try_from(slice.as_millis()).unwrap_or(libc::c_int::MAX);
            let mut pfd = libc::pollfd {
                fd: out.as_raw_fd(),
                events: if off < tail.len() { libc::POLLOUT } else { 0 },
                revents: 0,
            };
            // SAFETY: `pfd` is one valid `pollfd` for the open descriptor
            // of `out`. The call only fills in `revents`.
            let rc = unsafe { libc::poll(&mut pfd, 1, millis) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if rc > 0 && pfd.revents & libc::POLLERR != 0 {
                if queued_bytes(out)? - before != accepted {
                    return Ok(());
                }
                return Err(unread());
            }
        }
    }

    /// `reader` runs against a fifo whose writer has queued `prefix` and
    /// is still holding the pipe. The writer goes on only when it is
    /// released, and that happens after the reader has returned. The value
    /// therefore shows that the reader needed neither the tail nor the end
    /// of the pipe. A blocked reader fails here and then unblocks. A tail
    /// that stays queued is unread. A byte that leaves the queue is a read.
    #[cfg(target_os = "linux")]
    fn held_prefix<T: Send + 'static>(
        name: &str,
        prefix: &[u8],
        reader: impl FnOnce(&std::path::Path) -> T + Send + 'static,
    ) -> (T, std::io::Result<()>) {
        let dir = tempfile::tempdir().unwrap();
        let path = make_fifo(dir.path(), name);
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let path_w = path.clone();
        let prefix = prefix.to_vec();
        let writer = std::thread::spawn(move || {
            let mut out = std::fs::File::create(&path_w).expect("open fifo for write");
            prepare_prefix(&out, &prefix);
            out.write_all(&prefix).expect("prefix");
            // The sender lives until the reader has returned or the wait is
            // over, so this cannot hang.
            let _ = release_rx.recv();
            let tail = vec![b'Z'; 64 * 1024];
            finish_tail(&mut out, &tail)
        });
        let path_r = path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let _ = tx.send(reader(&path_r));
        });
        let outcome = rx.recv_timeout(BLOCKED);
        let _ = release_tx.send(());
        let wrote = writer.join().expect("writer thread");
        reader.join().expect("reader thread");
        // The fifo node lives in `dir`. Keep the directory until both
        // threads have joined.
        drop(dir);
        let value = outcome.expect("reader blocked while the writer held the pipe");
        (value, wrote)
    }

    #[cfg(target_os = "linux")]
    fn read_ne_u64(fd: i32) -> Option<u64> {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is one valid `pollfd`. The call only fills `revents`.
        let rc = unsafe { libc::poll(&mut pfd, 1, 2000) };
        if rc <= 0 {
            return None;
        }
        let mut buf = [0u8; 8];
        // SAFETY: `buf` is 8 bytes and `fd` is the report pipe's read end.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n != 8 {
            return None;
        }
        Some(u64::from_ne_bytes(buf))
    }

    /// An open read end in this process is not an unread tail.
    #[cfg(target_os = "linux")]
    #[test]
    fn finish_tail_sees_an_open_read_end() {
        use std::os::fd::FromRawFd;
        let tail = vec![b'Z'; 4096];
        let mut held = [0; 2];
        // SAFETY: `held` is a two-int buffer. `pipe` only writes those slots.
        assert_eq!(unsafe { libc::pipe(held.as_mut_ptr()) }, 0);
        // SAFETY: `held[1]` is the write end `pipe` just created.
        let mut write = unsafe { std::fs::File::from_raw_fd(held[1]) };
        // SAFETY: `held[0]` is the read end `pipe` just created.
        let read = unsafe { std::fs::File::from_raw_fd(held[0]) };
        let open = finish_tail(&mut write, &tail);
        assert!(open.is_ok(), "open read end: {open:?}");
        drop(read);
        drop(write);
    }

    /// A child that inherits the read end and exits without reading leaves
    /// the tail queued. That tail is unread.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_forked_copy_that_exits_leaves_the_tail_queued() {
        use std::os::fd::FromRawFd;
        let tail = vec![b'Z'; 4096];
        let mut held = [0; 2];
        // SAFETY: `held` is a two-int buffer. `pipe` only writes those slots.
        assert_eq!(unsafe { libc::pipe(held.as_mut_ptr()) }, 0);
        let read_fd = held[0];
        let write_fd = held[1];
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork");
        if pid == 0 {
            unsafe {
                libc::close(write_fd);
                let req = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 200_000_000,
                };
                libc::nanosleep(&req, std::ptr::null_mut());
                libc::_exit(0);
            }
        }
        // SAFETY: the parent drops its read end. The child still holds one.
        unsafe { libc::close(read_fd) };
        // SAFETY: `write_fd` is the write end `pipe` just created.
        let mut write = unsafe { std::fs::File::from_raw_fd(write_fd) };
        let unread = finish_tail(&mut write, &tail).expect_err("tail should be unread");
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
        assert_eq!(unread.kind(), std::io::ErrorKind::BrokenPipe, "{unread}");
    }

    /// A child that reads the tail takes those bytes out of the queue.
    /// The tail is not unread.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_forked_reader_of_the_tail_is_not_unread() {
        use std::os::fd::FromRawFd;
        let tail = vec![b'Z'; 4096];
        let mut held = [0; 2];
        // SAFETY: `held` is a two-int buffer. `pipe` only writes those slots.
        assert_eq!(unsafe { libc::pipe(held.as_mut_ptr()) }, 0);
        let read_fd = held[0];
        let write_fd = held[1];
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork");
        if pid == 0 {
            unsafe {
                libc::close(write_fd);
                let mut buf = [0u8; 4096];
                let mut z = 0usize;
                loop {
                    let n = libc::read(read_fd, buf.as_mut_ptr().cast(), buf.len());
                    if n <= 0 {
                        break;
                    }
                    let mut i = 0isize;
                    while i < n {
                        if buf[i as usize] == b'Z' {
                            z += 1;
                        }
                        i += 1;
                    }
                    if z >= tail.len() {
                        break;
                    }
                }
                libc::_exit(0);
            }
        }
        // SAFETY: the parent drops its read end. The child still holds one.
        unsafe { libc::close(read_fd) };
        // SAFETY: `write_fd` is the write end `pipe` just created.
        let mut write = unsafe { std::fs::File::from_raw_fd(write_fd) };
        let wrote = finish_tail(&mut write, &tail);
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
        assert!(wrote.is_ok(), "a read tail must not look unread: {wrote:?}");
    }

    /// A forked child keeps a copy of the read end after the reader has
    /// closed its own. The tail must still meet a broken pipe once that
    /// child exits.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_forked_copy_of_the_read_end_does_not_hide_the_broken_pipe() {
        let prefix = b"user\n{\"con_spec_version\":2}\n10 10 nope\r ".to_vec();
        let (pid, wrote) = held_prefix("forked-copy", &prefix, |path| {
            let file = std::fs::File::open(path).expect("open fifo");
            // SAFETY: the child calls only `nanosleep` and `_exit`.
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0, "fork");
            if pid == 0 {
                unsafe {
                    let req = libc::timespec {
                        tv_sec: 0,
                        tv_nsec: 200_000_000,
                    };
                    libc::nanosleep(&req, std::ptr::null_mut());
                    libc::_exit(0);
                }
            }
            drop(file);
            pid
        });
        let mut status = 0;
        // SAFETY: `pid` is this test's own child.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        let wrote = wrote.expect_err("tail should be unread");
        assert_eq!(wrote.kind(), std::io::ErrorKind::BrokenPipe, "{wrote}");
    }

    /// A forked child that reads the tail is not an unread tail.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_forked_reader_through_held_prefix_is_not_unread() {
        struct ForkedReader {
            pid: libc::pid_t,
            report_rd: libc::c_int,
        }

        impl Drop for ForkedReader {
            fn drop(&mut self) {
                // SAFETY: `pid` and `report_rd` belong exclusively to this guard.
                unsafe {
                    libc::close(self.report_rd);
                    libc::kill(self.pid, libc::SIGKILL);
                    libc::waitpid(self.pid, std::ptr::null_mut(), 0);
                }
            }
        }

        let prefix = b"user\n{\"con_spec_version\":2}\n10 10 nope\r ".to_vec();
        let (child, wrote) = held_prefix("fork-reads", &prefix, |path| {
            let file = std::fs::File::open(path).expect("open fifo");
            let read_fd = file.as_raw_fd();
            let mut report = [0i32; 2];
            // SAFETY: `report` is a two-int buffer. `pipe` only writes those slots.
            assert_eq!(unsafe { libc::pipe(report.as_mut_ptr()) }, 0);
            // SAFETY: the child calls `read`, `write`, and `_exit` only.
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0, "fork");
            if pid == 0 {
                unsafe {
                    libc::close(report[0]);
                    let mut buf = [0u8; 4096];
                    let mut z: u64 = 0;
                    loop {
                        let n = libc::read(read_fd, buf.as_mut_ptr().cast(), buf.len());
                        if n <= 0 {
                            break;
                        }
                        let mut i = 0isize;
                        while i < n {
                            if buf[i as usize] == b'Z' {
                                z += 1;
                            }
                            i += 1;
                        }
                        if z >= 65536 {
                            break;
                        }
                    }
                    let bytes = z.to_ne_bytes();
                    libc::write(report[1], bytes.as_ptr().cast(), bytes.len());
                    libc::_exit(0);
                }
            }
            unsafe { libc::close(report[1]) };
            drop(file);
            ForkedReader {
                pid,
                report_rd: report[0],
            }
        });
        let z = read_ne_u64(child.report_rd);
        drop(child);
        assert_eq!(z, Some(65536), "child z count");
        assert!(wrote.is_ok(), "a read tail must not look unread: {wrote:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cr_token_on_a_held_fifo_stops() {
        let float_cr = "invalid number format: invalid float: \r";
        let float_q = "invalid number format: invalid float: Q";
        let mut bodies: Vec<(&str, Vec<u8>, &str)> = vec![
            ("bad", b"bad\r ".to_vec(), "invalid float: bad\r"),
            ("split", b"10 10\r10 ".to_vec(), "invalid float: 10\r10"),
            ("nope", b"10 10 nope\r ".to_vec(), "invalid float: nope\r"),
        ];
        let mut cr_q = b"10 10 \r".to_vec();
        cr_q.extend(std::iter::repeat_n(b'Q', 400));
        bodies.push(("cr-q", cr_q, float_cr));
        let mut q_cr_x = b"10 10 ".to_vec();
        q_cr_x.extend(std::iter::repeat_n(b'Q', 256));
        q_cr_x.push(b'\r');
        q_cr_x.push(b'X');
        bodies.push(("q-cr-x", q_cr_x, float_q));
        let mut plain_q = b"10 10 ".to_vec();
        plain_q.extend(std::iter::repeat_n(b'Q', 400));
        bodies.push(("plain-q", plain_q, float_q));

        for (label, cell, fragment) in &bodies {
            let mut prefix = b"user\n{\"con_spec_version\":2}\n".to_vec();
            prefix.extend_from_slice(cell);
            let prefix_len = prefix.len();
            let (counts, wrote) = held_prefix(label, &prefix, move |path| {
                let file = std::fs::File::open(path).expect("open fifo");
                let mut src = CountRead {
                    inner: file,
                    reads: 0,
                    pulled: 0,
                };
                let err = stream_reader(&mut src, &[], 0, 8 << 20, true).expect_err("parsed");
                (err.to_string(), src.reads, src.pulled)
            });
            let (message, reads, pulled) = counts;
            assert!(
                message.contains(fragment),
                "{label} {message} missing {fragment}"
            );
            assert!(message.len() < 80, "{label} message len {}", message.len());
            assert_eq!(reads, 1, "{label}");
            assert_eq!(pulled, prefix_len, "{label} pulled {pulled}");
            let wrote = wrote.expect_err("tail should be unread");
            assert_eq!(
                wrote.kind(),
                std::io::ErrorKind::BrokenPipe,
                "{label} {wrote}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn public_readers_stop_on_a_held_cr_token() {
        let mut cr_q = b"user\n{\"con_spec_version\":2}\n10 10 \r".to_vec();
        cr_q.extend(std::iter::repeat_n(b'Q', 400));
        let mut plain_q = b"user\n{\"con_spec_version\":2}\n10 10 ".to_vec();
        plain_q.extend(std::iter::repeat_n(b'Q', 400));
        let closed = b"user\n{\"con_spec_version\":2}\n10 10 nope\r ".to_vec();
        let cases = [
            ("cr-q-all", cr_q.clone(), "all", "invalid float: \r"),
            ("cr-q-phased", cr_q.clone(), "phased", "invalid float: \r"),
            ("cr-q-one", cr_q, "one", "invalid float: \r"),
            ("plain-all", plain_q.clone(), "all", "invalid float: Q"),
            ("plain-phased", plain_q, "phased", "invalid float: Q"),
            ("closed-all", closed.clone(), "all", "invalid float: nope\r"),
            ("closed-phased", closed, "phased", "invalid float: nope\r"),
        ];
        for (label, prefix, which, fragment) in cases {
            let (message, wrote) = held_prefix(label, &prefix, move |path| {
                if which == "all" {
                    match read_all_frames(path) {
                        Err(err) => err.to_string(),
                        Ok(_) => panic!("parsed"),
                    }
                } else if which == "one" {
                    match read_all_frames_phased(path, Some(1)) {
                        Err(err) => err.to_string(),
                        Ok(_) => panic!("parsed"),
                    }
                } else {
                    match read_all_frames_phased(path, None) {
                        Err(err) => err.to_string(),
                        Ok(_) => panic!("parsed"),
                    }
                }
            });
            assert!(
                message.contains(fragment),
                "{label} {message} missing {fragment}"
            );
            assert!(message.len() < 80, "{label} message len {}", message.len());
            let wrote = wrote.expect_err("tail should be unread");
            assert_eq!(
                wrote.kind(),
                std::io::ErrorKind::BrokenPipe,
                "{label} {wrote}"
            );
        }
    }

    /// One byte at a time, so a probe that stops after two reads has
    /// only `28 b5` and disagrees with the regular file.
    #[cfg(target_os = "linux")]
    #[test]
    fn phased_fifo_zstd_junk_one_byte_reads_all_four() {
        let dir = tempfile::tempdir().unwrap();
        let mut junk = vec![0x28, 0xb5, 0x2f, 0xfd];
        junk.extend(std::iter::repeat_n(0x11, 64));
        let path = make_fifo(dir.path(), "junk-bytes");
        let path_w = path.clone();
        let payload = junk.clone();
        let writer = std::thread::spawn(move || {
            let mut out = std::fs::File::create(&path_w).expect("open fifo for write");
            // SAFETY: `out` is the write end of this fifo. The call only
            // changes that pipe's capacity.
            let rc = unsafe { libc::fcntl(out.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) };
            assert!(
                rc >= 4096,
                "F_SETPIPE_SZ: {}",
                std::io::Error::last_os_error()
            );
            let cuts = [1usize, 2, 3, payload.len()];
            let mut from = 0usize;
            for (i, end) in cuts.into_iter().enumerate() {
                out.write_all(&payload[from..end]).expect("byte");
                from = end;
                if i + 1 == cuts.len() {
                    break;
                }
                let start = std::time::Instant::now();
                loop {
                    let mut avail: libc::c_int = 0;
                    // SAFETY: `out` is open. `FIONREAD` stores how many bytes are queued.
                    let rc = unsafe { libc::ioctl(out.as_raw_fd(), libc::FIONREAD, &mut avail) };
                    assert_eq!(rc, 0, "FIONREAD: {}", std::io::Error::last_os_error());
                    if avail == 0 {
                        break;
                    }
                    assert!(start.elapsed() < BLOCKED, "byte {i} stayed queued");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        });
        let fifo = read_all_frames_phased(&path, None);
        writer.join().expect("writer thread");
        let regular = dir.path().join("junk.bin");
        std::fs::write(&regular, &junk).unwrap();
        let file_err = match read_all_frames_phased(&regular, None) {
            Err(err) => err.to_string(),
            Ok(_) => panic!("regular junk parsed"),
        };
        let fifo_err = match fifo {
            Err(err) => err.to_string(),
            Ok(_) => panic!("junk pipe parsed"),
        };
        assert_eq!(fifo_err, file_err);
        assert!(
            !fifo_err.contains("utf-8") && !fifo_err.contains("UTF-8"),
            "{fifo_err}"
        );
    }

    /// A fifo and the same bytes in a regular file.
    ///
    /// The reader runs on its own thread. A second open of a fifo waits for
    /// a new writer, so a hang is a timeout here instead of a stuck test.
    #[cfg(target_os = "linux")]
    mod fifo_file_match {
        use super::super::{
            LoadError, read_all_frames, read_all_frames_located, read_all_frames_phased,
        };
        use super::{BLOCKED, make_fifo, plain_fixture};
        use std::io::Write;
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        use std::path::Path;
        use std::time::Duration;

        #[derive(Clone, Copy)]
        enum Which {
            All,
            Located(Option<usize>),
            Phased(Option<usize>),
        }

        fn explain_box(err: &(dyn std::error::Error + 'static)) -> String {
            if let Some(located) = err.downcast_ref::<crate::error::LocatedParseError>() {
                format!(
                    "{} line {} frame {}: {}",
                    located.error.class_name(),
                    located.line,
                    located.frame_index,
                    located
                )
            } else {
                format!("other: {err}")
            }
        }

        fn explain_load(err: &LoadError) -> String {
            match err {
                LoadError::Parse(located) => format!(
                    "{} line {} frame {}: {}",
                    located.error.class_name(),
                    located.line,
                    located.frame_index,
                    located
                ),
                other => format!("other: {other}"),
            }
        }

        fn run_reader(
            path: &Path,
            which: Which,
        ) -> Result<(Vec<crate::types::ConFrame>, usize), String> {
            match which {
                Which::All => match read_all_frames(path) {
                    Ok(frames) => Ok((frames, 0)),
                    Err(err) => Err(explain_box(err.as_ref())),
                },
                Which::Located(threads) => match read_all_frames_located(path, threads) {
                    Ok(frames) => Ok((frames, 0)),
                    Err(err) => Err(explain_load(&err)),
                },
                Which::Phased(threads) => match read_all_frames_phased(path, threads) {
                    Ok(got) => Ok((got.frames, got.n_bytes)),
                    Err(err) => Err(explain_box(err.as_ref())),
                },
            }
        }

        fn read_timed(
            path: &Path,
            which: Which,
        ) -> Result<(Vec<crate::types::ConFrame>, usize), String> {
            let path = path.to_path_buf();
            let kick = path.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let handle = std::thread::spawn(move || {
                let _ = tx.send(run_reader(&path, which));
            });
            match rx.recv_timeout(BLOCKED) {
                Ok(value) => {
                    handle.join().expect("reader thread");
                    value
                }
                Err(_) => {
                    // A second open is waiting for a writer. `O_NONBLOCK`
                    // returns at once when no reader is in `open`.
                    let _ = std::fs::OpenOptions::new()
                        .write(true)
                        .custom_flags(libc::O_NONBLOCK)
                        .open(&kick);
                    let _ = handle.join();
                    Err("timeout".to_string())
                }
            }
        }

        fn wait_drained(out: &std::fs::File) -> std::io::Result<()> {
            let start = std::time::Instant::now();
            loop {
                let mut avail: libc::c_int = 0;
                // SAFETY: `out` is the write end. `FIONREAD` stores the queued count.
                let rc = unsafe { libc::ioctl(out.as_raw_fd(), libc::FIONREAD, &mut avail) };
                if rc != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if avail == 0 {
                    return Ok(());
                }
                if start.elapsed() > BLOCKED {
                    return Err(std::io::Error::other("queued bytes were not read"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        fn spawn_writer(
            path: &Path,
            bytes: Vec<u8>,
            cut: Option<usize>,
        ) -> std::thread::JoinHandle<std::io::Result<()>> {
            let path = path.to_path_buf();
            std::thread::spawn(move || {
                let mut out = std::fs::File::create(&path)?;
                let cut = cut.unwrap_or(bytes.len()).min(bytes.len());
                out.write_all(&bytes[..cut])?;
                if cut < bytes.len() {
                    wait_drained(&out)?;
                    out.write_all(&bytes[cut..])?;
                }
                Ok(())
            })
        }

        fn mismatch(
            label: &str,
            fifo: Result<(Vec<crate::types::ConFrame>, usize), String>,
            file: Result<(Vec<crate::types::ConFrame>, usize), String>,
            compare_bytes: bool,
        ) -> Option<String> {
            match (fifo, file) {
                (Ok((left, left_n)), Ok((right, right_n))) => {
                    if left != right {
                        return Some(format!(
                            "{label} frames differ: fifo {} file {}",
                            left.len(),
                            right.len()
                        ));
                    }
                    if compare_bytes && left_n != right_n {
                        return Some(format!("{label} nbytes fifo {left_n} file {right_n}"));
                    }
                    None
                }
                (Err(left), Err(right)) if left == right => None,
                (Err(left), Err(right)) => Some(format!("{label}\n  fifo {left}\n  file {right}")),
                (Ok((frames, n)), Err(err)) => Some(format!(
                    "{label} fifo ok n={} nbytes={n} file {err}",
                    frames.len()
                )),
                (Err(err), Ok((frames, n))) => Some(format!(
                    "{label} fifo {err} file ok n={} nbytes={n}",
                    frames.len()
                )),
            }
        }

        /// Readers that stay on one thread. `Some(2)` is a different open path.
        fn serial_readers() -> [(&'static str, Which, bool); 5] {
            [
                ("all", Which::All, false),
                ("located", Which::Located(None), false),
                ("located1", Which::Located(Some(1)), false),
                ("phased", Which::Phased(None), true),
                ("one", Which::Phased(Some(1)), true),
            ]
        }

        fn check_readers(
            dir: &Path,
            name: &str,
            bytes: &[u8],
            cut: Option<usize>,
            readers: &[(&str, Which, bool)],
        ) -> Vec<String> {
            let mut failures = Vec::new();
            for &(reader, which, compare_bytes) in readers {
                let label = format!("{name}/{reader}");
                let path = make_fifo(dir, &label.replace('/', "-"));
                let writer = spawn_writer(&path, bytes.to_vec(), cut);
                let fifo = read_timed(&path, which);
                let wrote = writer.join().expect("writer thread");
                let regular = dir.join(format!("{}.bin", label.replace('/', "-")));
                std::fs::write(&regular, bytes).unwrap();
                let file = run_reader(&regular, which);
                let mut diff = mismatch(&label, fifo, file, compare_bytes);
                if diff.is_none()
                    && let Err(err) = wrote
                {
                    diff = Some(format!("{label} writer {err}"));
                }
                if let Some(diff) = diff {
                    failures.push(diff);
                }
            }
            failures
        }

        fn check_bytes(dir: &Path, name: &str, bytes: &[u8], cut: Option<usize>) -> Vec<String> {
            let readers = [
                ("all", Which::All, false),
                ("located", Which::Located(None), false),
                ("phased", Which::Phased(None), true),
                ("one", Which::Phased(Some(1)), true),
                ("two", Which::Phased(Some(2)), true),
            ];
            check_readers(dir, name, bytes, cut, &readers)
        }

        fn assert_cases(cases: &[(&str, Vec<u8>, Option<usize>)]) {
            let dir = tempfile::tempdir().unwrap();
            let mut failures = Vec::new();
            for (name, bytes, cut) in cases {
                failures.extend(check_bytes(dir.path(), name, bytes, *cut));
            }
            assert!(failures.is_empty(), "{}", failures.join("\n"));
        }

        /// Empty, one byte, a short prefix, and a plain stream split after
        /// the first byte. Each reader matches that regular file.
        #[test]
        fn fifo_plain_reads_match_the_regular_file() {
            let plain = plain_fixture();
            assert!(plain.len() > 8, "fixture {}", plain.len());
            let cases = [
                ("empty", Vec::new(), None),
                ("one", plain[..1].to_vec(), None),
                ("two", plain[..2].to_vec(), None),
                ("three", plain[..3].to_vec(), None),
                ("early8", plain[..8].to_vec(), None),
                ("early40", plain[..40].to_vec(), None),
                ("split1", plain.clone(), Some(1)),
                ("split3", plain, Some(3)),
            ];
            assert_cases(&cases);
        }

        /// Gzip on a fifo, including a magic byte that arrives alone.
        #[test]
        fn fifo_gzip_reads_match_the_regular_file() {
            let plain = plain_fixture();
            let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gzip.write_all(&plain).unwrap();
            let gzip = gzip.finish().unwrap();
            assert_eq!(&gzip[..2], b"\x1f\x8b");
            assert!(gzip.len() > 8, "gzip {}", gzip.len());
            let cases = [
                ("whole", gzip.clone(), None),
                ("split1", gzip.clone(), Some(1)),
                ("early1", gzip[..1].to_vec(), None),
                ("early2", gzip[..2].to_vec(), None),
                ("early3", gzip[..3].to_vec(), None),
                ("early8", gzip[..8].to_vec(), None),
            ];
            assert_cases(&cases);
        }

        /// Three zstd magic bytes are not a frame. The pipe and the file
        /// report the same error. A fourth byte makes it compressed input.
        #[test]
        fn fifo_zstd_magic_reads_match_the_regular_file() {
            let three = vec![0x28, 0xb5, 0x2f];
            let mut four = vec![0x28, 0xb5, 0x2f, 0xfd];
            four.extend(std::iter::repeat_n(0x11, 64));
            let cases = [
                ("three", three.clone(), None),
                ("three-split1", three, Some(1)),
                ("four-junk", four.clone(), None),
                ("four-split1", four.clone(), Some(1)),
                ("four-split3", four, Some(3)),
            ];
            assert_cases(&cases);
        }

        /// `\n{` plus every third byte. A regular file reports invalid UTF-8
        /// when that byte is not UTF-8. The pipe must report that too.
        #[test]
        fn fifo_nl_brace_byte_matches_the_regular_file() {
            let dir = tempfile::tempdir().unwrap();
            let readers = serial_readers();
            let mut failures = Vec::new();
            for byte in 0u16..=255 {
                let bytes = [b'\n', b'{', byte as u8];
                let name = format!("nl-brace-{byte:02x}");
                failures.extend(check_readers(dir.path(), &name, &bytes, None, &readers));
            }
            assert!(failures.is_empty(), "{}", failures.join("\n"));
        }

        fn parse_eq(left: &crate::error::ParseError, right: &crate::error::ParseError) -> bool {
            use crate::error::ParseError::{
                IncompleteEnergySection, IncompleteForceSection, IncompleteFrame, IncompleteHeader,
                IncompleteSection, IncompleteVelocitySection, IndexOutOfBounds, InvalidCount,
                InvalidFixedFlag, InvalidMetadataJson, InvalidNumberFormat, InvalidUnits,
                InvalidVectorLength, Io, MassMismatch, MissingSpecVersion, NonFiniteValue,
                UnknownSection, UnsupportedSpecVersion, UnsupportedVersion, ValidationError,
            };
            match (left, right) {
                (IncompleteHeader, IncompleteHeader)
                | (IncompleteFrame, IncompleteFrame)
                | (IncompleteVelocitySection, IncompleteVelocitySection)
                | (MissingSpecVersion, MissingSpecVersion)
                | (IncompleteForceSection, IncompleteForceSection)
                | (IncompleteEnergySection, IncompleteEnergySection) => true,
                (
                    InvalidVectorLength {
                        expected: a,
                        found: b,
                    },
                    InvalidVectorLength {
                        expected: c,
                        found: d,
                    },
                ) => a == c && b == d,
                (InvalidNumberFormat(a), InvalidNumberFormat(b))
                | (InvalidMetadataJson(a), InvalidMetadataJson(b))
                | (IncompleteSection(a), IncompleteSection(b))
                | (UnknownSection(a), UnknownSection(b))
                | (ValidationError(a), ValidationError(b))
                | (NonFiniteValue(a), NonFiniteValue(b))
                | (InvalidFixedFlag(a), InvalidFixedFlag(b))
                | (InvalidCount(a), InvalidCount(b))
                | (InvalidUnits(a), InvalidUnits(b))
                | (Io(a), Io(b)) => a == b,
                (UnsupportedSpecVersion(a), UnsupportedSpecVersion(b))
                | (UnsupportedVersion(a), UnsupportedVersion(b)) => a == b,
                (IndexOutOfBounds { index: a, len: b }, IndexOutOfBounds { index: c, len: d }) => {
                    a == c && b == d
                }
                (
                    MassMismatch {
                        symbol: a,
                        first_mass: b,
                        found_mass: c,
                        atom_index: d,
                    },
                    MassMismatch {
                        symbol: e,
                        first_mass: f,
                        found_mass: g,
                        atom_index: h,
                    },
                ) => a == e && b.to_bits() == f.to_bits() && c.to_bits() == g.to_bits() && d == h,
                _ => false,
            }
        }

        fn load_eq(left: &LoadError, right: &LoadError) -> bool {
            match (left, right) {
                (LoadError::Parse(left), LoadError::Parse(right)) => {
                    left.line == right.line
                        && left.frame_index == right.frame_index
                        && parse_eq(&left.error, &right.error)
                }
                (LoadError::Io(left), LoadError::Io(right)) => {
                    left.kind() == right.kind() && left.to_string() == right.to_string()
                }
                (LoadError::Utf8(left), LoadError::Utf8(right)) => {
                    left.valid_up_to() == right.valid_up_to()
                        && left.error_len() == right.error_len()
                }
                (LoadError::Empty, LoadError::Empty) => true,
                _ => false,
            }
        }

        /// Verdict shared by the serial readers.
        ///
        /// A short regular file and a short pipe both end here. Plain bytes
        /// use the one-buffer parser. Gzip and zstd use the same inflate
        /// as a finished file of those bytes.
        fn short_verdict(
            bytes: &[u8],
            pipe: bool,
        ) -> Result<Vec<crate::types::ConFrame>, LoadError> {
            use crate::compression::Compression;
            match crate::compression::detect_compression(bytes) {
                Compression::None => {
                    if pipe {
                        super::super::frames_from_short_pipe(bytes)
                    } else {
                        super::super::frames_from_bytes_located(bytes, Some(1))
                            .map_err(LoadError::Parse)
                    }
                }
                Compression::Gzip | Compression::Zstd => {
                    let plain = crate::compression::inflate_owned(bytes.to_vec())
                        .map_err(super::super::load_error_from_box)?;
                    super::super::parse_inflated(&plain)
                }
            }
        }

        /// A plain pipe of four bytes or more, against the one-buffer parser.
        ///
        /// The production window is 8 MiB. These inputs fit in it. A smaller
        /// window is the same read when it still holds the whole buffer.
        /// Length 0 means the end is not known. The pipe flag is separate.
        fn pipe_plain(
            bytes: &[u8],
            window: usize,
        ) -> Result<Vec<crate::types::ConFrame>, LoadError> {
            if bytes.len() < 4 {
                return super::super::frames_from_short_pipe(bytes);
            }
            let mut cur = std::io::Cursor::new(&bytes[4..]);
            super::super::stream_reader(&mut cur, &bytes[..4], 0, window.max(1), true)
        }

        fn file_plain(bytes: &[u8]) -> Result<Vec<crate::types::ConFrame>, LoadError> {
            super::super::frames_from_bytes_located(bytes, Some(1)).map_err(LoadError::Parse)
        }

        fn assert_pipe_file(bytes: &[u8], window: usize) {
            let pipe = pipe_plain(bytes, window);
            let file = file_plain(bytes);
            let same = match (&pipe, &file) {
                (Ok(left), Ok(right)) => left == right,
                (Err(left), Err(right)) => load_eq(left, right),
                _ => false,
            };
            assert!(
                same,
                "window {window} {bytes:02x?}\n  pipe {}\n  file {}",
                pipe.as_ref()
                    .err()
                    .map(explain_load)
                    .unwrap_or_else(|| { format!("ok n={}", pipe.as_ref().unwrap().len()) }),
                file.as_ref()
                    .err()
                    .map(explain_load)
                    .unwrap_or_else(|| { format!("ok n={}", file.as_ref().unwrap().len()) })
            );
        }

        /// Invalid UTF-8 at several offsets, including a byte past `\n{`,
        /// a finished frame, and a pad longer than a few words.
        #[test]
        fn plain_pipe_utf8_matches_the_file_parser() {
            let mut samples: Vec<Vec<u8>> = Vec::new();
            for byte in 0u16..=255 {
                samples.push(vec![b'\n', b'{', 0x80, byte as u8]);
            }
            samples.push(b"\n{\x80AA".to_vec());
            samples.push(vec![0x80, 0x80, 0x80, 0x80]);
            samples.push(vec![0x80, 0x81, 0x82, 0x83, 0x84]);
            samples.push(vec![0x0a, 0x0a, 0x00, 0x80]);
            samples.push(vec![0x0a, 0x0a, 0x0a, 0x80]);
            samples.push(vec![0x0a, 0x7b, 0x7d, 0x80]);
            samples.push(vec![0x0a, 0x7b, 0x00, 0xff]);
            let fixture = plain_fixture();
            let mut tail = fixture.clone();
            tail.push(0x80);
            samples.push(tail);
            let mut at20 = fixture.clone();
            at20[20] = 0x80;
            samples.push(at20);
            for offset in [0usize, 4, 20, 40, fixture.len() - 1] {
                let mut marked = fixture.clone();
                marked[offset] = 0x80;
                samples.push(marked);
            }
            let mut pad = vec![b'\n', b'{', 0x80];
            pad.extend(std::iter::repeat_n(b'A', 16384));
            assert_eq!(pad.len(), 16387);
            samples.push(pad);
            let mut second = fixture.clone();
            second.extend_from_slice(&fixture);
            let at = fixture.len() + 20;
            second[at] = 0x80;
            samples.push(second);

            for bytes in &samples {
                let fit = (bytes.len() - 4).max(1);
                assert_pipe_file(bytes, fit);
                if bytes.len() <= 64 {
                    assert_pipe_file(bytes, 8 << 20);
                }
            }
            // The bad byte sits in a later window. The line is still the file's.
            let long = samples.last().unwrap();
            assert_pipe_file(long, 64);

            // Four-byte cube over the bytes that showed up in the mismatch,
            // plus a fixed-seed set with one non-UTF-8 byte in the middle.
            let alphabet = [0x00u8, 0x0a, 0x20, 0x7b, 0x7d, 0x41, 0x80, 0xff];
            for &a in &alphabet {
                for &b in &alphabet {
                    for &c in &alphabet {
                        for &d in &alphabet {
                            assert_pipe_file(&[a, b, c, d], 8);
                        }
                    }
                }
            }
            let mut state = 0x00c0_ffee_u64;
            for len in [4usize, 5, 8, 16, 32, 64, 128] {
                for _ in 0..64 {
                    let mut bytes = vec![0u8; len];
                    for slot in &mut bytes {
                        state = state
                            .wrapping_mul(6_364_136_223_846_793_005)
                            .wrapping_add(1);
                        *slot = (state >> 33) as u8;
                    }
                    bytes[len / 2] = 0x80;
                    assert_pipe_file(&bytes, len);
                }
            }
        }

        /// The five readers, on a real fifo, for the same bytes.
        #[test]
        fn fifo_plain_utf8_matches_the_regular_file() {
            let dir = tempfile::tempdir().unwrap();
            let readers = serial_readers();
            let mut failures = Vec::new();
            let mut cases: Vec<(&str, Vec<u8>)> = vec![
                ("nl80A", b"\n{\x80A".to_vec()),
                ("nl80-nl", b"\n{\x80\n".to_vec()),
                ("nl80-ff", vec![b'\n', b'{', 0x80, 0xff]),
                ("five", b"\n{\x80AA".to_vec()),
                ("raw80", vec![0x80, 0x80, 0x80, 0x80]),
                ("vec", vec![0x0a, 0x0a, 0x0a, 0x80]),
                ("float", vec![0x0a, 0x0a, 0x00, 0x80]),
                ("spec", vec![0x0a, 0x7b, 0x7d, 0x80]),
            ];
            let fixture = plain_fixture();
            let mut tail = fixture.clone();
            tail.push(0x80);
            cases.push(("frame-tail", tail));
            let mut at20 = fixture;
            at20[20] = 0x80;
            cases.push(("idx20", at20));
            let mut pad = vec![b'\n', b'{', 0x80];
            pad.extend(std::iter::repeat_n(b'A', 16384));
            cases.push(("pad-16387", pad));
            for (name, bytes) in &cases {
                failures.extend(check_readers(dir.path(), name, bytes, None, &readers));
            }
            assert!(failures.is_empty(), "{}", failures.join("\n"));
        }

        /// A regular file past the one-buffer cutoff keeps the raw UTF-8 error.
        ///
        /// The file is sparse: one byte past 128 MiB, with byte 20 replaced.
        /// The same prefix as its own file stays on the one-buffer parser.
        #[test]
        fn large_regular_file_keeps_the_raw_utf8_error() {
            let dir = tempfile::tempdir().unwrap();
            let mut prefix = plain_fixture();
            prefix[20] = 0x80;
            let wide = dir.path().join("wide.con");
            let mut file = std::fs::File::create(&wide).unwrap();
            let wide_len = 128 * 1024 * 1024 + 1;
            file.set_len(wide_len).unwrap();
            file.write_all(&prefix).unwrap();
            drop(file);
            assert!(std::fs::metadata(&wide).unwrap().len() > 128 * 1024 * 1024);
            let small = dir.path().join("small.con");
            std::fs::write(&small, &prefix).unwrap();
            let utf8 = "other: invalid utf-8 sequence of 1 bytes from index 20";
            for (name, which, _) in serial_readers() {
                let wide_err = run_reader(&wide, which).expect_err(name);
                assert!(wide_err.starts_with(utf8), "{name} wide {wide_err}");
                let small_err = run_reader(&small, which).expect_err(name);
                assert!(
                    small_err.starts_with("ValidationError line 2 frame 0:"),
                    "{name} small {small_err}"
                );
            }
        }

        /// A regular file whose reported length is 0 keeps the raw UTF-8 error.
        ///
        /// `/proc/self/auxv` is a regular file, `st_size` is 0, and the body
        /// is not UTF-8. Each of the five readers returns [`LoadError::Utf8`].
        #[cfg(target_os = "linux")]
        #[test]
        fn zero_length_regular_file_keeps_the_raw_utf8_error() {
            let path = std::path::Path::new("/proc/self/auxv");
            let meta = std::fs::metadata(path).expect("auxv metadata");
            assert!(meta.file_type().is_file(), "auxv is not a regular file");
            assert_eq!(meta.len(), 0, "auxv st_size");
            let body = std::fs::read(path).expect("auxv body");
            assert!(
                std::str::from_utf8(&body).is_err(),
                "auxv was valid UTF-8 ({} bytes)",
                body.len()
            );

            let mut missed = Vec::new();
            for (name, which, _) in serial_readers() {
                let class = match which {
                    Which::All => match read_all_frames(path) {
                        Ok(frames) => format!("ok n={}", frames.len()),
                        Err(err) => match err.downcast_ref::<LoadError>() {
                            Some(LoadError::Utf8(_)) => String::new(),
                            Some(load) => explain_load(load),
                            None => explain_box(err.as_ref()),
                        },
                    },
                    Which::Located(threads) => match read_all_frames_located(path, threads) {
                        Ok(frames) => format!("ok n={}", frames.len()),
                        Err(LoadError::Utf8(_)) => String::new(),
                        Err(load) => explain_load(&load),
                    },
                    Which::Phased(threads) => match read_all_frames_phased(path, threads) {
                        Ok(got) => format!("ok n={}", got.frames.len()),
                        Err(err) => match err.downcast_ref::<LoadError>() {
                            Some(LoadError::Utf8(_)) => String::new(),
                            Some(load) => explain_load(load),
                            None => explain_box(err.as_ref()),
                        },
                    },
                };
                if !class.is_empty() {
                    missed.push(format!("{name} {class}"));
                }
            }
            assert!(missed.is_empty(), "{}", missed.join("\n"));
        }

        /// `frames_from_short_pipe` stays the parser of a short regular file.
        ///
        /// Every input of one or two bytes. Three bytes use the bytes that
        /// pick a decoder, start a UTF-8 sequence, or shape a header line.
        /// The full cube is 16.8M inputs, too slow for the library run.
        #[test]
        fn every_short_input_matches_the_regular_file() {
            let alphabet = [
                0x00u8, 0x0a, 0x0d, 0x20, 0x30, 0x41, 0x7b, 0x7d, 0x1f, 0x8b, 0x28, 0xb5, 0x2f,
                0xfd, 0x80, 0xc3, 0xe2, 0xff,
            ];
            let mut inputs: Vec<Vec<u8>> = Vec::new();
            for a in 0..=255u8 {
                inputs.push(vec![a]);
                for b in 0..=255u8 {
                    inputs.push(vec![a, b]);
                }
            }
            for &a in &alphabet {
                for &b in &alphabet {
                    for &c in &alphabet {
                        inputs.push(vec![a, b, c]);
                    }
                }
            }
            let mut checked = 0u64;
            for bytes in &inputs {
                let bytes = bytes.as_slice();
                let pipe = short_verdict(bytes, true);
                let file = short_verdict(bytes, false);
                if !match (&pipe, &file) {
                    (Ok(left), Ok(right)) => left == right,
                    (Err(left), Err(right)) => load_eq(left, right),
                    _ => false,
                } {
                    panic!(
                        "{bytes:02x?} after {checked}\n  pipe {}\n  file {}",
                        pipe.as_ref().err().map(explain_load).unwrap_or_else(|| {
                            format!("ok n={}", pipe.as_ref().unwrap().len())
                        }),
                        file.as_ref().err().map(explain_load).unwrap_or_else(|| {
                            format!("ok n={}", file.as_ref().unwrap().len())
                        })
                    );
                }
                checked += 1;
            }
            assert_eq!(checked, 256 + 65536 + 18 * 18 * 18);
        }

        /// A real zstd frame, whole and with the magic split.
        #[cfg(feature = "zstd")]
        #[test]
        fn fifo_zstd_frame_reads_match_the_regular_file() {
            let plain = plain_fixture();
            let compressed = zstd::stream::encode_all(plain.as_slice(), 3).expect("zstd");
            assert_eq!(&compressed[..4], &[0x28, 0xb5, 0x2f, 0xfd]);
            let cases = [
                ("whole", compressed.clone(), None),
                ("split1", compressed.clone(), Some(1)),
                ("split3", compressed, Some(3)),
            ];
            assert_cases(&cases);
        }
    }
}

#[cfg(test)]
mod plain_file_reopen {
    use super::{PLAIN_FILE_REOPEN_MAX, reopen_plain_file};

    #[test]
    fn a_pipe_stays_off_the_size_reopen() {
        assert!(reopen_plain_file(1, false));
        assert!(!reopen_plain_file(0, false));
        assert!(!reopen_plain_file(PLAIN_FILE_REOPEN_MAX + 1, false));
        assert!(reopen_plain_file(PLAIN_FILE_REOPEN_MAX, false));
        assert!(!reopen_plain_file(1, true));
        assert!(!reopen_plain_file(PLAIN_FILE_REOPEN_MAX, true));
        assert!(!reopen_plain_file(0, true));
    }
}

/// One frame of a file that is not mapped, read from its start.
#[cfg(all(test, not(miri)))]
mod one_frame_of_a_long_file {
    use super::*;

    /// Texts of several frames, with and without blank lines between them.
    fn texts() -> impl Iterator<Item = Vec<u8>> {
        [
            &include_bytes!("../resources/test/tiny_cuh2.con")[..],
            include_bytes!("../resources/test/tiny_cuh2.convel"),
            include_bytes!("../resources/test/tiny_cuh2_vel_forces.con"),
            b"u\n{\"con_spec_version\":2,\"sections\":[\"velocities\"]}\n9 9 9\n90 90 90\n\n\n1\n1\n1.0\n\
              H\nCoordinates of Component 1\n0 0 0 0 0\n\nH\nVelocities of Component 1\n1 2 3 0 0\n",
            b"u\n{\"con_spec_version\":2}\n9 9 9\n90 90 90\n\n\n0\n\n\n",
        ]
        .into_iter()
        .flat_map(|text| [text.repeat(4), [text, text, b"\n", text, text].concat()])
    }

    /// Wherever the head ends, its frame is the one of the whole text.
    #[test]
    fn no_line_after_the_head_changes_its_frame() {
        let mut found = 0;
        for text in texts() {
            for at in (0..=text.len()).step_by(text.len() / 41 + 1) {
                let mut text = text.clone();
                if let Some(byte) = text.get_mut(at) {
                    *byte = b'\n';
                }
                for index in 0..3 {
                    let parse = |iter: &mut ConFrameIterator<'_>| nth_located(iter, index);
                    let whole = parse(&mut ConFrameIterator::from_bytes(&text)).ok();
                    for end in memchr::memchr_iter(b'\n', &text) {
                        if let Some(frame) = frame_of_head(&text[..=end], parse) {
                            assert!(whole.as_ref() == Some(&frame), "{index} {at} {end}");
                            found += 1;
                        }
                    }
                }
            }
        }
        assert!(found > 1000, "{found}");
    }

    /// The error of every cut, and of a bad byte anywhere, is the one of the
    /// whole file. The first read is shorter than a header.
    #[test]
    fn a_frame_read_from_the_head_is_the_one_of_the_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frames.con");
        let check = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            for index in [0, 1, 2, 5, usize::MAX] {
                let whole = nth_located(&mut ConFrameIterator::from_bytes(bytes), index);
                let head = read_nth_frame_located(&path, index);
                let same = match (&head, &whole) {
                    (Ok(head), Ok(whole)) => head == whole,
                    (Err(head), Err(whole)) => format!("{head:?}") == format!("{whole:?}"),
                    _ => false,
                };
                assert!(same, "{index} {}", bytes.escape_ascii());
            }
        };
        for text in texts() {
            for at in (0..text.len()).step_by(text.len() / 41 + 1) {
                check(&text[..at]);
                for byte in [b'x', b'\n', b' ', 0xff] {
                    let mut bad = text.clone();
                    bad[at] = byte;
                    check(&bad);
                }
            }
            check(&text);
        }
    }

    /// The frames of `bytes` before the first error, and that error.
    fn frames_and_error(bytes: &[u8]) -> (Vec<types::ConFrame>, Option<String>) {
        let mut iter = ConFrameIterator::from_bytes(bytes);
        let mut frames = Vec::new();
        while let Some(frame) = iter.next() {
            match frame {
                Ok(frame) => frames.push(frame),
                Err(err) => {
                    let err = LoadError::Parse(iter.located(err));
                    return (frames, Some(format!("{err:?}")));
                }
            }
        }
        (frames, None)
    }

    /// Frames, and the class, message, line and index of the first error, do
    /// not depend on where a read ends.
    #[test]
    fn a_text_parsed_as_it_is_read_is_the_one_of_the_whole_file() {
        use crate::fsclass::{FsClass, forced};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frames.con");
        let check = |bytes: &[u8]| {
            let whole = frames_and_error(bytes);
            for size in [29, 200] {
                let mut reader = crate::stream::ConFrameReader::with_read_size(bytes, size);
                let mut read = (Vec::new(), None);
                while let Some(frame) = reader.next() {
                    match frame {
                        Ok(frame) => read.0.push(frame),
                        Err(err) => read.1 = Some(format!("{:?}", reader.located(err))),
                    }
                }
                assert!(
                    read == whole,
                    "{size} {} {:?} {:?}",
                    bytes.escape_ascii(),
                    read.1,
                    whole.1
                );
            }
            std::fs::write(&path, bytes).unwrap();
            for class in [FsClass::Local, FsClass::Network] {
                let count = forced(class, None, || count_frames(&path));
                match whole.1.as_ref() {
                    Some(err) => assert_eq!(&format!("{:?}", count.unwrap_err()), err),
                    None => assert_eq!(count.unwrap(), whole.0.len()),
                }
            }
        };
        let persistent = |id: usize| {
            format!(
                "u\n{{\"con_spec_version\":2,\"ids_persistent\":true}}\n9 9 9\n90 90 90\n\n\n\
                 1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 {id}\n"
            )
        };
        let moved = [1, 1, 2, 1].map(persistent).concat().into_bytes();
        let (_, err) = frames_and_error(&moved);
        assert!(err.as_ref().unwrap().contains("frame_index: 2"), "{err:?}");
        for text in texts().chain([moved]) {
            for at in (0..text.len()).step_by(text.len() / 17 + 1) {
                check(&text[..at]);
                for byte in [b'x', b'\n', b' ', 0xff] {
                    let mut bad = text.clone();
                    bad[at] = byte;
                    check(&bad);
                }
            }
            check(&text);
        }
    }

    /// The new file has other frames than the old one, so a walk that went on
    /// in it would give neither count.
    #[test]
    fn a_count_starts_again_when_the_file_is_replaced() {
        use crate::fsclass::{FsClass, faulty, forced, replaced};
        use std::io::ErrorKind::{StaleNetworkFileHandle, TimedOut};
        let frame = include_bytes!("../resources/test/tiny_cuh2.con");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frames.con");
        let count = |reads, kind| {
            std::fs::write(&path, frame.repeat((3 << 20) / frame.len())).unwrap();
            let fault = replaced(&path, &frame.repeat(5), reads, kind);
            forced(FsClass::Network, None, || {
                faulty(fault, || count_frames(&path))
            })
        };
        // The probe, its bytes again, and the first two windows.
        for reads in 0..4 {
            assert_eq!(count(reads, StaleNetworkFileHandle).unwrap(), 5);
            let err = count(reads, TimedOut).unwrap_err();
            assert!(matches!(err, LoadError::Io(err) if err.kind() == TimedOut));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_rest_of_the_file_is_not_read() {
        use crate::fsclass::{FsClass, forced};
        /// Bytes this thread has read.
        fn read_so_far() -> u64 {
            let io = std::fs::read_to_string("/proc/thread-self/io").unwrap();
            let count = io.lines().find_map(|line| line.strip_prefix("rchar: "));
            count.unwrap().parse().unwrap()
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long.con");
        let frame = include_bytes!("../resources/test/tiny_cuh2.con");
        std::fs::write(&path, frame.repeat((1 << 20) / frame.len())).unwrap();
        let reads: [(&str, &dyn Fn() -> bool); _] = [
            ("first", &|| read_first_frame(&path).is_ok()),
            ("nth", &|| read_nth_frame(&path, 3).is_ok()),
            ("first, located", &|| {
                read_first_frame_located(&path).is_ok()
            }),
            ("nth, located", &|| read_nth_frame_located(&path, 3).is_ok()),
        ];
        for (label, read) in reads {
            let before = read_so_far();
            assert!(forced(FsClass::Network, None, read), "{label}");
            assert!(read_so_far() - before < 1 << 16, "{label}");
        }
    }

    #[test]
    fn a_read_that_a_signal_interrupts_goes_on() {
        struct Interrupted<'a>(&'a [u8], bool);
        impl std::io::Read for Interrupted<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.1 = !self.1;
                if self.1 {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                self.0.read(buf)
            }
        }
        let text = include_bytes!("../resources/test/tiny_cuh2.con").repeat(3);
        let mut reader = Interrupted(&text, false);
        let frames = stream_reader(&mut reader, &[], text.len() as u64, 100, false).unwrap();
        assert_eq!(frames.len(), 3);
    }
}
