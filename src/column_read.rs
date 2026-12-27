//! Rectangular trajectories as columns.
//!
//! One streaming pass counts frames, records each frame's decoded byte
//! offset, and reads the section shape, skipping atom bodies after the
//! first frame. A second pass is the only full parse: it writes coordinates
//! and any per-atom section into caller-owned slabs. One thread streams
//! that pass. Two or more threads each parse the frames in their own offset
//! range and write that range of the slabs. Ids, fixed flags, and the
//! symbol index are stored once when every frame has the same atoms, and
//! per frame when they change.
//!
//! A file of zero-atom frames is rectangular. The frame iterator accepts
//! it, and so does this reader: the slabs stay empty and the headers are
//! the iterator's headers.
//!
//! `ids_persistent` is decided by one iterator over the whole file, before
//! any caller slab is published. A worker that sees only its own frames
//! cannot accept a file the iterator rejects, and the answer does not
//! change with the thread count.
//!
//! A slab for a section the file does not carry is left as the caller
//! filled it. The stock painter and `push_frame` both skip that section.
//! The slab is still bounds-checked, so a short one is refused before any
//! byte of a requested section is written.
//!
//! A tail that [`str::trim`] drops is not another frame. VT (`0x0B`),
//! NBSP, and NEL are in that set and are not ASCII whitespace.
//! `layout_indexed` counts frames with [`ConFrameIterator`], so a newline
//! followed by VT is an error, the same `IncompleteHeader` the iterator
//! returns. `layout_path` reports the decoded length, including gzip.

#![allow(
    dead_code,
    clippy::collapsible_if,
    clippy::manual_contains,
    clippy::redundant_closure,
    clippy::result_unit_err,
    clippy::too_many_arguments
)]

use crate::iterators::ConFrameIterator;
use crate::stream::settled;
use crate::types::{AtomDatum, ConFrame, FrameHeader};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Copies made by [`commit_fill`]. The Python binding fills in place and
/// leaves this at zero. A test reads it after `read_column_slabs`.
static COLUMN_FILL_STAGING_COPIES: AtomicUsize = AtomicUsize::new(0);

/// How many staging copies `commit_fill` has made since the last reset.
pub fn column_fill_staging_copies() -> usize {
    COLUMN_FILL_STAGING_COPIES.load(Ordering::Relaxed)
}

/// Zero the staging-copy counter. `read_column_slabs` does this on entry.
pub fn reset_column_fill_staging_copies() {
    COLUMN_FILL_STAGING_COPIES.store(0, Ordering::Relaxed);
}

/// Plain in-place stock fills since the last reset.
///
/// `read_column_slabs` resets this on entry. A plain stock file of more
/// than one frame under 100_000 atoms increments it once. A single frame
/// is streamed. A compressed file and a larger frame leave it at zero.
static COLUMN_PLAIN_INPLACE_FILLS: AtomicUsize = AtomicUsize::new(0);

/// How many times the plain in-place stock fill has run since the reset.
pub fn column_plain_inplace_fills() -> usize {
    COLUMN_PLAIN_INPLACE_FILLS.load(Ordering::Relaxed)
}

/// Zero the plain in-place counter. `read_column_slabs` does this on entry.
pub fn reset_column_plain_inplace_fills() {
    COLUMN_PLAIN_INPLACE_FILLS.store(0, Ordering::Relaxed);
}

/// Record one plain in-place stock fill.
pub fn note_column_plain_inplace_fill() {
    COLUMN_PLAIN_INPLACE_FILLS.fetch_add(1, Ordering::Relaxed);
}

/// Thread count of the latest `read_column_slabs` call.
///
/// An omitted `n_threads` records 1.
static COLUMN_SLAB_THREADS: AtomicUsize = AtomicUsize::new(0);

/// Thread count recorded by the latest `read_column_slabs` call.
pub fn column_slab_threads() -> usize {
    COLUMN_SLAB_THREADS.load(Ordering::Relaxed)
}

/// Record the thread count `read_column_slabs` is about to use.
pub fn note_column_slab_threads(threads: usize) {
    COLUMN_SLAB_THREADS.store(threads, Ordering::Relaxed);
}

fn note_fill_reason(reason: &'static str) {
    FILL_REASON.with(|slot| {
        if slot.get().is_empty() {
            slot.set(reason);
        }
    });
}

/// The first fill rejection since the last take, or an empty string.
pub fn take_fill_reason() -> &'static str {
    FILL_REASON.with(|slot| slot.replace(""))
}

std::thread_local! {
    static FILL_REASON: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}

/// Bytes pulled from the source when the window has no whole frame.
const READ_CHUNK: usize = 8 * 1024;
/// Keep the window from retaining the rest of the file.
const WINDOW_CAP: usize = 48 * 1024;

/// Which per-atom sections a slab allocation covers.
///
/// The binding passes the union of every frame. A frame that omits a
/// section in that union keeps the caller's bytes there, which are zeros
/// when the slabs were allocated with `vec![0.0]`. A frame that carries a
/// section outside the union is an error.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SectionFlags {
    pub velocities: bool,
    pub forces: bool,
    pub energies: bool,
    pub charges: bool,
    pub spins: bool,
    pub magmoms: bool,
    pub displacements: bool,
    pub spreads: bool,
}

/// Columns for a rectangular trajectory.
///
/// Numeric sections are written into caller-owned buffers. `flags`, `ids`,
/// and `sym_index` hold one frame when `identity_shared` is set, and one
/// entry per frame otherwise.
pub struct Columns {
    pub n_frames: usize,
    pub n_atoms: usize,
    pub flags: Vec<u8>,
    pub ids: Vec<u64>,
    pub sym_index: Vec<u32>,
    pub symbols: Vec<Arc<str>>,
    pub identity_shared: bool,
    /// Distinct headers. Repeated frames share one entry.
    pub headers: Vec<FrameHeader>,
    pub header_index: Vec<u32>,
}

pub struct Layout {
    pub n_frames: usize,
    pub n_atoms: usize,
    pub n_bytes: u64,
    pub sections: SectionFlags,
    /// Decoded-byte start of each frame, in order.
    pub frame_offsets: Vec<usize>,
    /// Decoded-byte offset just past the last frame.
    pub frames_end: usize,
}

/// Caller-owned section slabs. Absent sections are `None`.
pub struct Slabs<'a> {
    pub positions: &'a mut [f64],
    pub velocities: Option<&'a mut [f64]>,
    pub forces: Option<&'a mut [f64]>,
    pub energies: Option<&'a mut [f64]>,
    pub charges: Option<&'a mut [f64]>,
    pub spins: Option<&'a mut [f64]>,
    pub magmoms: Option<&'a mut [f64]>,
    pub displacements: Option<&'a mut [f64]>,
    pub spreads: Option<&'a mut [f64]>,
}

fn whole_text(buf: &[u8], eof: bool) -> Option<&[u8]> {
    if eof {
        return Some(buf);
    }
    match memchr::memrchr(b'\n', buf) {
        Some(i) => Some(&buf[..=i]),
        None => None,
    }
}

fn take_frame(buf: &[u8], eof: bool) -> Result<Option<(ConFrame, usize)>, ()> {
    let Some(text) = whole_text(buf, eof) else {
        return Ok(None);
    };
    if text.is_empty() {
        return Ok(None);
    }
    let mut it = ConFrameIterator::from_bytes(text);
    if !eof {
        it.mark_prefix();
    }
    match it.next_with_end() {
        Some(Ok((frame, end))) if eof || (settled(text, end) && !it.needs_more()) => {
            Ok(Some((frame, end)))
        }
        Some(Ok(_)) => Ok(None),
        Some(Err(_)) if eof => Err(()),
        Some(Err(_)) => Ok(None),
        None => Ok(None),
    }
}

/// The frame reader's tail (CON-frame.1).
///
/// A tail is not another frame when [`str::trim`] empties every remaining
/// line. That includes VT (`0x0B`), NBSP (`C2 A0`), and NEL (`C2 85`).
/// `u8::is_ascii_whitespace` drops none of those, so a later `forward`
/// reports the tail as `IncompleteHeader`.
fn reader_tail(bytes: &[u8]) -> bool {
    bytes.is_empty() || crate::iterators::no_frame_at(bytes, 0)
}

fn skip_frame(buf: &[u8], eof: bool) -> Result<Option<usize>, ()> {
    let Some(text) = whole_text(buf, eof) else {
        return Ok(None);
    };
    // `forward` counts lines and reports a Unicode whitespace tail as a
    // broken header. The reader does not, so stop before that call.
    if reader_tail(text) {
        return Ok(None);
    }
    let mut it = ConFrameIterator::from_bytes(text);
    if !eof {
        it.mark_prefix();
    }
    match it.forward() {
        Some(Ok(())) => {
            let end = it.byte_pos();
            if eof || (settled(text, end) && !it.needs_more()) {
                Ok(Some(end))
            } else {
                Ok(None)
            }
        }
        Some(Err(_)) if eof => Err(()),
        Some(Err(_)) => Ok(None),
        None => Ok(None),
    }
}

fn read_more(src: &mut impl Read, buf: &mut Vec<u8>, eof: &mut bool) -> Result<(), ()> {
    let start = buf.len();
    // Fill the spare capacity, so a window with room for the next frame
    // takes one read instead of one per 8 KB chunk.
    let spare = buf.capacity().saturating_sub(start);
    let want = if spare >= READ_CHUNK {
        spare
    } else {
        READ_CHUNK
    };
    buf.resize(start + want, 0);
    match src.read(&mut buf[start..]) {
        Ok(0) => {
            buf.truncate(start);
            *eof = true;
            Ok(())
        }
        Ok(n) => {
            buf.truncate(start + n);
            Ok(())
        }
        Err(_) => Err(()),
    }
}

fn shrink(buf: &mut Vec<u8>) {
    if buf.capacity() > WINDOW_CAP {
        buf.shrink_to(READ_CHUNK * 2);
    }
}

fn present(rows: usize, atoms: usize) -> Result<bool, ()> {
    if rows == 0 {
        Ok(false)
    } else if rows == atoms {
        Ok(true)
    } else {
        Err(())
    }
}

fn sections_of(frame: &ConFrame) -> Result<(usize, SectionFlags), ()> {
    let atoms = frame.atom_data.len();
    // Zero atoms is a rectangular empty frame. `present` treats a section
    // with no rows as absent, and a section with rows as the wrong shape.
    Ok((
        atoms,
        SectionFlags {
            velocities: present(frame.velocities.nrows(), atoms)?,
            forces: present(frame.forces.nrows(), atoms)?,
            energies: present(frame.atom_energies.len(), atoms)?,
            charges: present(frame.charges.len(), atoms)?,
            spins: present(frame.spins.len(), atoms)?,
            magmoms: present(frame.magmoms.nrows(), atoms)?,
            displacements: present(frame.displacements.nrows(), atoms)?,
            spreads: present(frame.spreads.nrows(), atoms)?,
        },
    ))
}

fn for_each_frame<R: Read>(
    mut src: R,
    mut on_frame: impl FnMut(ConFrame) -> Result<(), ()>,
) -> Result<(), ()> {
    let mut buf = Vec::with_capacity(READ_CHUNK * 2);
    let mut eof = false;
    loop {
        match take_frame(&buf, eof)? {
            Some((frame, end)) => {
                on_frame(frame)?;
                buf.drain(..end);
                shrink(&mut buf);
            }
            None if eof => break,
            None => read_more(&mut src, &mut buf, &mut eof)?,
        }
    }
    Ok(())
}

fn layout_reader<R: Read>(src: R, n_bytes: u64) -> Result<Layout, ()> {
    let mut src = src;
    let mut buf = Vec::with_capacity(READ_CHUNK * 2);
    let mut eof = false;
    let mut n_frames = 0usize;
    let mut n_atoms = 0usize;
    let mut sections = SectionFlags::default();
    let mut shaped = false;
    // `file_pos` is the decoded offset of `buf[0]`.
    let mut file_pos = 0usize;
    let mut frame_offsets = Vec::new();
    loop {
        if !shaped {
            match take_frame(&buf, eof)? {
                Some((frame, end)) => {
                    let (atoms, flags) = sections_of(&frame)?;
                    n_atoms = atoms;
                    sections = flags;
                    n_frames = 1;
                    shaped = true;
                    frame_offsets.push(file_pos);
                    file_pos += end;
                    buf.drain(..end);
                    shrink(&mut buf);
                }
                None if eof => break,
                None => read_more(&mut src, &mut buf, &mut eof)?,
            }
        } else {
            match skip_frame(&buf, eof)? {
                Some(end) => {
                    n_frames += 1;
                    frame_offsets.push(file_pos);
                    file_pos += end;
                    buf.drain(..end);
                    shrink(&mut buf);
                }
                None if eof => break,
                None => read_more(&mut src, &mut buf, &mut eof)?,
            }
        }
    }
    Ok(Layout {
        n_frames,
        n_atoms,
        n_bytes,
        sections,
        frame_offsets,
        frames_end: file_pos,
    })
}

struct Counted<R> {
    inner: R,
    n: u64,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.n += n as u64;
        Ok(n)
    }
}

pub fn layout_path(path: &Path) -> Result<Layout, ()> {
    // `metadata().len()` is the compressed size. The layout reports the
    // decoded length, which is what `layout_bytes` reports for the same text.
    let mut src = Counted {
        inner: crate::compression::open_decoded(path).map_err(|_| ())?,
        n: 0,
    };
    let mut layout = layout_reader(&mut src, 0)?;
    layout.n_bytes = src.n;
    Ok(layout)
}

pub fn layout_bytes(bytes: &[u8]) -> Result<Layout, ()> {
    layout_reader(std::io::Cursor::new(bytes), bytes.len() as u64)
}

fn section_subset(got: SectionFlags, sections: SectionFlags) -> bool {
    fn ok(have: bool, allowed: bool) -> bool {
        !have || allowed
    }
    ok(got.velocities, sections.velocities)
        && ok(got.forces, sections.forces)
        && ok(got.energies, sections.energies)
        && ok(got.charges, sections.charges)
        && ok(got.spins, sections.spins)
        && ok(got.magmoms, sections.magmoms)
        && ok(got.displacements, sections.displacements)
        && ok(got.spreads, sections.spreads)
}

fn or_sections(union: &mut SectionFlags, got: SectionFlags) {
    union.velocities |= got.velocities;
    union.forces |= got.forces;
    union.energies |= got.energies;
    union.charges |= got.charges;
    union.spins |= got.spins;
    union.magmoms |= got.magmoms;
    union.displacements |= got.displacements;
    union.spreads |= got.spreads;
}

fn needs_more_input(err: &crate::error::ParseError) -> bool {
    matches!(
        err,
        crate::error::ParseError::IncompleteHeader
            | crate::error::ParseError::IncompleteFrame
            | crate::error::ParseError::IncompleteVelocitySection
            | crate::error::ParseError::IncompleteForceSection
            | crate::error::ParseError::IncompleteEnergySection
            | crate::error::ParseError::IncompleteSection(_)
    )
}

/// Union of the sections one serial frame iterator accepts.
pub fn union_section_flags(bytes: &[u8]) -> Result<SectionFlags, ()> {
    let mut union = SectionFlags::default();
    let mut saw = false;
    for item in ConFrameIterator::from_bytes(bytes) {
        let frame = item.map_err(|_| ())?;
        let (_, flags) = sections_of(&frame)?;
        or_sections(&mut union, flags);
        saw = true;
    }
    if !saw {
        return Err(());
    }
    Ok(union)
}

fn format_flags(flags: SectionFlags) -> String {
    let mut names = Vec::new();
    if flags.velocities {
        names.push("velocities");
    }
    if flags.forces {
        names.push("forces");
    }
    if flags.energies {
        names.push("energies");
    }
    if flags.charges {
        names.push("charges");
    }
    if flags.spins {
        names.push("spins");
    }
    if flags.magmoms {
        names.push("magmoms");
    }
    if flags.displacements {
        names.push("displacements");
    }
    if flags.spreads {
        names.push("spreads");
    }
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(",")
    }
}

/// The first frame whose section flags differ from frame 0, if any.
pub fn describe_section_gap(bytes: &[u8]) -> Option<String> {
    let mut first = None;
    for (index, item) in ConFrameIterator::from_bytes(bytes).enumerate() {
        let frame = item.ok()?;
        let (_, flags) = sections_of(&frame).ok()?;
        match first {
            None => first = Some(flags),
            Some(start) if start != flags => {
                return Some(format!(
                    "frame {index} sections ({}) differ from frame 0 ({})",
                    format_flags(flags),
                    format_flags(start),
                ));
            }
            Some(_) => {}
        }
    }
    None
}

/// Why [`probe_stock_reader`] stopped.
pub enum ProbeFail {
    /// A frame failed to parse. The error has its line and frame.
    Located(crate::error::LocatedParseError),
    /// Whitespace the iterator rejects, after a real frame. The caller
    /// reads `prefix_len` decoded bytes and asks the iterator.
    Tail { prefix_len: u64 },
}

/// What a streaming scan decided without keeping the decoded file.
pub enum StockProbe {
    Empty,
    NotStock,
    Stock {
        n_frames: usize,
        n_atoms: usize,
        sections: SectionFlags,
    },
}

/// Scan a reader one line at a time.
///
/// The window stays one read chunk. A million-atom frame is not kept beside
/// the slabs, and a bad coordinate row stops before the rest of the file is
/// read. A ragged atom count is [`StockProbe::NotStock`]: the caller reads
/// the bytes and uses `frame_atom_counts_differ`, which is the check the
/// columns() message comes from.
pub fn probe_stock_reader<R: Read>(src: R, budget: Option<u64>) -> Result<StockProbe, ProbeFail> {
    scan_stock_lines(src, budget)
}

/// Paint a stock coordinate file from a reader into `slabs`.
///
/// Each line is parsed and dropped. The text window is one read chunk, not
/// the frame. `sections` may name velocities. Any other section is not
/// this path. `budget` is the file length when the caller knows it.
pub fn paint_stock_reader<R: Read>(
    src: R,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    slabs: &mut Slabs<'_>,
    budget: Option<u64>,
) -> Result<Columns, ()> {
    // Spins, magmoms, and displacements stay on the frame reader.
    // Charges and spreads are streamed with the coordinates. Buffering
    // those files holds the text beside the slabs.
    if sections.spins || sections.magmoms || sections.displacements {
        return Err(());
    }
    paint_stock_lines(src, n_frames, n_atoms, sections, slabs, budget)
}

fn frame_start_offsets_bytes(bytes: &[u8], threads: usize) -> Result<Vec<usize>, ()> {
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    Ok(crate::iterators::frame_start_offsets_with_threads(
        text,
        Some(threads.max(1)),
    ))
}

/// Frame offsets from the indexed scan, then the first frame's section shape.
///
/// The streaming layout walks every frame to skip it. This records the same
/// starts from the newline index and parses only the first frame for the
/// shape. `threads < 2` uses the serial scan. The scan can count a line
/// `str::trim` drops as another frame; the iterator then returns
/// `IncompleteHeader`. The frame count is the iterator's count.
pub fn layout_indexed(bytes: &[u8], threads: usize) -> Result<Layout, ()> {
    // Same starts as the parallel reader. A buffer that is not UTF-8 is
    // not a file that reader accepts.
    let scanned = frame_start_offsets_bytes(bytes, threads.max(1))?;
    // The scan records a newline followed by VT as a frame start. The
    // iterator returns `IncompleteHeader` for that tail, so this layout
    // rejects the file. The frame count is the iterator's count.
    let starts = reader_frame_starts(bytes)?;
    let frame_offsets = if scanned.len() == starts.len() {
        scanned
    } else {
        starts
    };
    layout_from_offsets(bytes, frame_offsets)
}

/// Starts of every frame `ConFrameIterator` yields.
///
/// An error from that iterator is an error here, including a tail it
/// rejects after a frame it accepted. Stopping on `no_frame_at` hides
/// that error: after a peeked blank line the cursor sits on the VT, and
/// that byte alone is a whitespace tail.
fn reader_frame_starts(bytes: &[u8]) -> Result<Vec<usize>, ()> {
    let mut it = ConFrameIterator::from_bytes(bytes);
    let mut starts = Vec::new();
    loop {
        let start = it.byte_pos();
        match it.next() {
            Some(Ok(_)) => starts.push(start),
            Some(Err(_)) => return Err(()),
            None => return Ok(starts),
        }
    }
}

fn layout_from_offsets(bytes: &[u8], frame_offsets: Vec<usize>) -> Result<Layout, ()> {
    if frame_offsets.is_empty() {
        return Ok(Layout {
            n_frames: 0,
            n_atoms: 0,
            n_bytes: bytes.len() as u64,
            sections: SectionFlags::default(),
            frame_offsets,
            frames_end: 0,
        });
    }
    let first = frame_offsets[0];
    let first_end = frame_offsets.get(1).copied().unwrap_or(bytes.len());
    if first > first_end || first_end > bytes.len() {
        return Err(());
    }
    let mut it = ConFrameIterator::from_bytes(&bytes[first..first_end]);
    let frame = match it.next() {
        Some(Ok(frame)) => frame,
        _ => return Err(()),
    };
    let (n_atoms, sections) = sections_of(&frame)?;
    Ok(Layout {
        n_frames: frame_offsets.len(),
        n_atoms,
        n_bytes: bytes.len() as u64,
        sections,
        frame_offsets,
        frames_end: bytes.len(),
    })
}

fn flag_mask(frame_atom: &AtomDatum) -> u8 {
    let flags = frame_atom.fixed();
    u8::from(flags[0]) | (u8::from(flags[1]) << 1) | (u8::from(flags[2]) << 2)
}

fn intern(table: &mut Vec<Arc<str>>, map: &mut HashMap<Arc<str>, u32>, symbol: &Arc<str>) -> u32 {
    if let Some(&index) = map.get(symbol) {
        return index;
    }
    let index = table.len() as u32;
    table.push(Arc::clone(symbol));
    map.insert(Arc::clone(symbol), index);
    index
}

fn write_values(
    dest: &mut [f64],
    src: Option<&[f64]>,
    n: usize,
    mut one: impl FnMut(usize) -> f64,
) -> Result<(), ()> {
    let dest = dest.get_mut(..n).ok_or(())?;
    if let Some(src) = src {
        if src.len() < n {
            return Err(());
        }
        dest.copy_from_slice(&src[..n]);
        return Ok(());
    }
    for (slot, value) in dest.iter_mut().enumerate() {
        *value = one(slot);
    }
    Ok(())
}

fn write_vec3(
    frame_index: usize,
    n_atoms: usize,
    dest: &mut [f64],
    src: Option<&[f64]>,
    mut row: impl FnMut(usize) -> [f64; 3],
) -> Result<(), ()> {
    let stride = n_atoms.saturating_mul(3);
    let start = frame_index.saturating_mul(stride);
    let dest = dest.get_mut(start..start + stride).ok_or(())?;
    write_values(dest, src, stride, |slot| {
        let atom = slot / 3;
        let axis = slot % 3;
        row(atom)[axis]
    })
}

fn write_vec1(
    frame_index: usize,
    n_atoms: usize,
    dest: &mut [f64],
    src: Option<&[f64]>,
    mut one: impl FnMut(usize) -> f64,
) -> Result<(), ()> {
    let start = frame_index.saturating_mul(n_atoms);
    let dest = dest.get_mut(start..start + n_atoms).ok_or(())?;
    write_values(dest, src, n_atoms, |slot| one(slot))
}

fn same_identity(frame: &ConFrame, columns: &Columns) -> bool {
    frame.atom_data.len() == columns.n_atoms
        && frame.atom_data.iter().enumerate().all(|(atom, item)| {
            item.atom_id == columns.ids[atom]
                && flag_mask(item) == columns.flags[atom]
                && item.symbol.as_ref() == columns.symbol_at(0, atom)
        })
}

fn expand_identity(columns: &mut Columns, already: usize) {
    let mut flags = Vec::with_capacity(already.saturating_add(1).saturating_mul(columns.n_atoms));
    let mut ids = Vec::with_capacity(flags.capacity());
    let mut symbols = Vec::with_capacity(flags.capacity());
    for _ in 0..already {
        flags.extend_from_slice(&columns.flags);
        ids.extend_from_slice(&columns.ids);
        symbols.extend_from_slice(&columns.sym_index);
    }
    columns.flags = flags;
    columns.ids = ids;
    columns.sym_index = symbols;
    columns.identity_shared = false;
}

fn push_identity(
    frame: &ConFrame,
    frame_index: usize,
    columns: &mut Columns,
    symbols: &mut HashMap<Arc<str>, u32>,
) -> Result<(), ()> {
    if frame.atom_data.len() != columns.n_atoms {
        return Err(());
    }
    if frame_index > 0 && columns.identity_shared && same_identity(frame, columns) {
        return Ok(());
    }
    if frame_index > 0 && columns.identity_shared {
        expand_identity(columns, frame_index);
    }
    for atom in &frame.atom_data {
        columns.flags.push(flag_mask(atom));
        columns.ids.push(atom.atom_id);
        let index = intern(&mut columns.symbols, symbols, &atom.symbol);
        columns.sym_index.push(index);
    }
    Ok(())
}

fn push_frame(
    frame: &ConFrame,
    frame_index: usize,
    sections: SectionFlags,
    slabs: &mut Slabs<'_>,
    columns: &mut Columns,
    symbols: &mut HashMap<Arc<str>, u32>,
) -> Result<(), ()> {
    let (atoms, got) = sections_of(frame)?;
    if atoms != columns.n_atoms {
        note_fill_reason("frame atom count does not match the slab");
        return Err(());
    }
    // `sections` is the union. A frame may omit a member of that union;
    // those rows stay at the bytes the caller stored. A section outside
    // the union is still an error.
    if !section_subset(got, sections) {
        note_fill_reason("frame section flags are outside the slab union");
        return Err(());
    }
    let n = columns.n_atoms;
    write_vec3(
        frame_index,
        n,
        slabs.positions,
        frame.positions.f64_rows3(),
        |atom| frame.xyz_at(atom),
    )?;
    // Sections the file does not carry are not copied. An extra slab stays
    // at the bytes the caller passed, which is also what the stock painter
    // does. A requested section with no slab was already refused.
    if sections.velocities && got.velocities {
        write_vec3(
            frame_index,
            n,
            slabs.velocities.as_deref_mut().ok_or(())?,
            frame.velocities.f64_rows3(),
            |atom| frame.velocities.as_f64_row(atom),
        )?;
    }
    if sections.forces && got.forces {
        write_vec3(
            frame_index,
            n,
            slabs.forces.as_deref_mut().ok_or(())?,
            frame.forces.f64_rows3(),
            |atom| frame.forces.as_f64_row(atom),
        )?;
    }
    if sections.magmoms && got.magmoms {
        write_vec3(
            frame_index,
            n,
            slabs.magmoms.as_deref_mut().ok_or(())?,
            frame.magmoms.f64_rows3(),
            |atom| frame.magmoms.as_f64_row(atom),
        )?;
    }
    if sections.displacements && got.displacements {
        write_vec3(
            frame_index,
            n,
            slabs.displacements.as_deref_mut().ok_or(())?,
            frame.displacements.f64_rows3(),
            |atom| frame.displacements.as_f64_row(atom),
        )?;
    }
    if sections.spreads && got.spreads {
        write_vec3(
            frame_index,
            n,
            slabs.spreads.as_deref_mut().ok_or(())?,
            frame.spreads.f64_rows3(),
            |atom| frame.spreads.as_f64_row(atom),
        )?;
    }
    if sections.energies && got.energies {
        write_vec1(
            frame_index,
            n,
            slabs.energies.as_deref_mut().ok_or(())?,
            frame.atom_energies.f64_slice(),
            |atom| frame.atom_energies.get_f64(atom),
        )?;
    }
    if sections.charges && got.charges {
        write_vec1(
            frame_index,
            n,
            slabs.charges.as_deref_mut().ok_or(())?,
            frame.charges.f64_slice(),
            |atom| frame.charges.get_f64(atom),
        )?;
    }
    if sections.spins && got.spins {
        write_vec1(
            frame_index,
            n,
            slabs.spins.as_deref_mut().ok_or(())?,
            frame.spins.f64_slice(),
            |atom| frame.spins.get_f64(atom),
        )?;
    }
    push_identity(frame, frame_index, columns, symbols)?;
    let header_at = if columns
        .headers
        .last()
        .is_some_and(|header| header == &frame.header)
    {
        (columns.headers.len() - 1) as u32
    } else {
        columns.headers.push(frame.header.clone());
        (columns.headers.len() - 1) as u32
    };
    columns.header_index.push(header_at);
    Ok(())
}

fn trim_ascii(line: &[u8]) -> &[u8] {
    let start = line
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(line.len());
    let end = line
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map(|index| index + 1)
        .unwrap_or(start);
    &line[start..end]
}

fn take_line<'a>(bytes: &'a [u8], pos: &mut usize) -> Result<&'a [u8], ()> {
    if *pos >= bytes.len() {
        return Err(());
    }
    let rest = &bytes[*pos..];
    let eol = memchr::memchr(b'\n', rest).unwrap_or(rest.len());
    let mut line = &rest[..eol];
    if line.last() == Some(&b'\r') {
        line = &line[..line.len() - 1];
    }
    *pos += eol;
    if *pos < bytes.len() && bytes[*pos] == b'\n' {
        *pos += 1;
    }
    Ok(line)
}

fn line_str(line: &[u8]) -> Result<&str, ()> {
    std::str::from_utf8(trim_ascii(line)).map_err(|_| ())
}

fn spec_of(line: &[u8]) -> Result<u32, ()> {
    let line = trim_ascii(line);
    if !line.starts_with(b"{") {
        return Ok(1);
    }
    let key = b"\"con_spec_version\"";
    let Some(at) = line.windows(key.len()).position(|window| window == key) else {
        return Err(());
    };
    let mut index = at + key.len();
    while index < line.len() && matches!(line[index], b' ' | b'\t' | b':') {
        index += 1;
    }
    if index >= line.len() || !line[index].is_ascii_digit() {
        return Err(());
    }
    let mut value: u32 = 0;
    while index < line.len() && line[index].is_ascii_digit() {
        let digit = u32::from(line[index] - b'0');
        value = value
            .checked_mul(10)
            .and_then(|next| next.checked_add(digit))
            .ok_or(())?;
        index += 1;
    }
    Ok(value)
}

#[derive(Clone, Copy)]
struct FrameDest {
    positions: *mut f64,
    velocities: Option<*mut f64>,
    forces: Option<*mut f64>,
    energies: Option<*mut f64>,
    charges: Option<*mut f64>,
    spins: Option<*mut f64>,
    magmoms: Option<*mut f64>,
    displacements: Option<*mut f64>,
    spreads: Option<*mut f64>,
}

fn frame_dest(raw: RawSlabs, frame: usize, n_atoms: usize) -> FrameDest {
    let stride3 = n_atoms.saturating_mul(3);
    let at3 = frame.saturating_mul(stride3);
    let at1 = frame.saturating_mul(n_atoms);
    FrameDest {
        positions: unsafe { raw.positions.add(at3) },
        velocities: raw.velocities.map(|ptr| unsafe { ptr.add(at3) }),
        forces: raw.forces.map(|ptr| unsafe { ptr.add(at3) }),
        energies: raw.energies.map(|ptr| unsafe { ptr.add(at1) }),
        charges: raw.charges.map(|ptr| unsafe { ptr.add(at1) }),
        spins: raw.spins.map(|ptr| unsafe { ptr.add(at1) }),
        magmoms: raw.magmoms.map(|ptr| unsafe { ptr.add(at3) }),
        displacements: raw.displacements.map(|ptr| unsafe { ptr.add(at3) }),
        spreads: raw.spreads.map(|ptr| unsafe { ptr.add(at3) }),
    }
}

fn write_xyz(dest: *mut f64, atom: usize, xyz: [f64; 3]) {
    unsafe {
        std::ptr::copy_nonoverlapping(xyz.as_ptr(), dest.add(atom.saturating_mul(3)), 3);
    }
}

fn write_scalar(dest: *mut f64, atom: usize, value: f64) {
    unsafe {
        *dest.add(atom) = value;
    }
}

struct Painted {
    flags: Vec<u8>,
    ids: Vec<u64>,
    sym_index: Vec<u32>,
    symbols: Vec<Arc<str>>,
    /// Byte length of the header through the first coordinate row's start.
    prefix: usize,
    spec: u32,
    counts: Vec<usize>,
}

fn flag_bits(flags: [bool; 3]) -> u8 {
    u8::from(flags[0]) | (u8::from(flags[1]) << 1) | (u8::from(flags[2]) << 2)
}

type CoordRow = ([f64; 3], [bool; 3], u64);

fn parse_row(
    bytes: &[u8],
    pos: usize,
    spec: u32,
    default_id: Option<u64>,
) -> Result<(CoordRow, usize), ()> {
    match default_id {
        Some(id) => crate::parser::parse_coord_row_at(bytes, pos, spec, id),
        None => crate::parser::parse_vector_row_at(bytes, pos, spec),
    }
    .map_err(|_| ())
}

fn scalar_row(line: &[u8], spec: u32) -> Result<f64, ()> {
    // A form feed is part of the field (CON-file.4), so the row is not trimmed.
    let text = std::str::from_utf8(line).map_err(|_| ())?;
    let (value, _, _) = crate::parser::parse_scalar_section_row(text, spec).map_err(|_| ())?;
    Ok(value)
}

enum LineKind {
    Text,
    /// Space, tab, CR, or form feed. An empty file of these has no frames.
    Soft,
    /// Other whitespace. After a frame it is the iterator's incomplete header.
    Hard,
}

fn line_kind(line: &[u8]) -> LineKind {
    if line.iter().any(|byte| byte.is_ascii_graphic()) {
        return LineKind::Text;
    }
    let Ok(text) = std::str::from_utf8(line) else {
        return LineKind::Text;
    };
    if !text.trim().is_empty() {
        return LineKind::Text;
    }
    if line
        .iter()
        .all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | 0x0c))
    {
        LineKind::Soft
    } else {
        LineKind::Hard
    }
}

struct LineIn<R> {
    src: R,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
    emitted: u64,
    /// Bytes `src` has produced. With [`Self::budget`], this is how many
    /// atom rows the rest of the file can hold.
    filled: u64,
    /// File length when the caller knows it. A decoder does not.
    budget: Option<u64>,
    /// 1-based index of the line most recently returned.
    line_no: u32,
    /// End of file already advanced `line_no` to the missing line.
    eof_counted: bool,
    pushed: Option<Vec<u8>>,
    pushed_raw: u64,
}

impl<R: Read> LineIn<R> {
    fn new(src: R, budget: Option<u64>) -> Self {
        Self {
            src,
            buf: Vec::with_capacity(READ_CHUNK),
            pos: 0,
            eof: false,
            emitted: 0,
            filled: 0,
            budget,
            line_no: 0,
            eof_counted: false,
            pushed: None,
            pushed_raw: 0,
        }
    }

    fn push_line(&mut self, line: &[u8], raw: u64) {
        self.emitted = self.emitted.saturating_sub(raw);
        self.line_no = self.line_no.saturating_sub(1);
        self.pushed = Some(line.to_vec());
        self.pushed_raw = raw;
    }

    /// Atom rows the unread bytes can hold, counted the way the frame
    /// reader counts them. `None` when the length is not known.
    fn row_budget(&self) -> Option<usize> {
        let budget = self.budget?;
        let buffered = self.buf.len().saturating_sub(self.pos) as u64;
        let unread = budget.saturating_sub(self.filled).saturating_add(buffered);
        Some((unread / crate::parser::MIN_COORD_ROW_BYTES as u64) as usize)
    }

    /// Bytes still unread are ASCII whitespace, or the reader is done.
    ///
    /// The line just returned is already off this buffer. `read_con`
    /// accepts that tail, including when the line was VT, NBSP, or NEL.
    /// A later frame is not ASCII whitespace, so this stays false and the
    /// caller keeps the old tail error.
    fn rest_is_ascii_whitespace(&mut self) -> Result<bool, ()> {
        if !self.buf[self.pos..]
            .iter()
            .all(|byte| byte.is_ascii_whitespace())
        {
            return Ok(false);
        }
        let mut chunk = [0u8; READ_CHUNK];
        loop {
            match self.src.read(&mut chunk) {
                Ok(0) => return Ok(true),
                Ok(n) => {
                    self.filled = self.filled.saturating_add(n as u64);
                    if !chunk[..n].iter().all(|byte| byte.is_ascii_whitespace()) {
                        return Ok(false);
                    }
                }
                Err(_) => return Err(()),
            }
        }
    }

    fn note_eof(&mut self) {
        if !self.eof_counted {
            self.eof_counted = true;
            self.line_no = self.line_no.saturating_add(1);
        }
    }

    /// Next line, without its newline. The `u64` counts source bytes,
    /// including the newline when the line had one.
    fn next_line(&mut self, out: &mut Vec<u8>) -> Result<Option<u64>, ()> {
        if let Some(line) = self.pushed.take() {
            let raw = self.pushed_raw;
            self.emitted = self.emitted.saturating_add(raw);
            self.line_no = self.line_no.saturating_add(1);
            out.clear();
            out.extend_from_slice(&line);
            return Ok(Some(raw));
        }
        loop {
            if let Some(rel) = memchr::memchr(b'\n', &self.buf[self.pos..]) {
                let end = self.pos + rel;
                out.clear();
                out.extend_from_slice(&self.buf[self.pos..end]);
                if out.last() == Some(&b'\r') {
                    out.pop();
                }
                let raw = (end - self.pos + 1) as u64;
                self.pos = end + 1;
                self.emitted = self.emitted.saturating_add(raw);
                self.line_no = self.line_no.saturating_add(1);
                self.compact();
                return Ok(Some(raw));
            }
            if self.eof {
                if self.pos >= self.buf.len() {
                    return Ok(None);
                }
                out.clear();
                out.extend_from_slice(&self.buf[self.pos..]);
                let raw = (self.buf.len() - self.pos) as u64;
                self.pos = self.buf.len();
                self.emitted = self.emitted.saturating_add(raw);
                self.line_no = self.line_no.saturating_add(1);
                self.compact();
                return Ok(Some(raw));
            }
            self.fill()?;
        }
    }

    fn compact(&mut self) {
        if self.pos >= READ_CHUNK {
            self.buf.drain(..self.pos);
            self.pos = 0;
            if self.buf.capacity() > READ_CHUNK.saturating_mul(2) {
                self.buf.shrink_to(READ_CHUNK);
            }
        }
    }

    fn fill(&mut self) -> Result<(), ()> {
        if self.pos > 0 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        // A coordinate line is a few dozen bytes. Longer than this, the
        // file is not the stock path and the caller reads it whole.
        if self.buf.len() > READ_CHUNK.saturating_mul(8) {
            return Err(());
        }
        let start = self.buf.len();
        // mimalloc serves a 16 KiB block from a 512 KiB medium page, which
        // splits the huge page the output columns fill.
        let want = (start / READ_CHUNK)
            .saturating_add(1)
            .saturating_mul(READ_CHUNK);
        self.buf.resize(want, 0);
        match self.src.read(&mut self.buf[start..]) {
            Ok(0) => {
                self.buf.truncate(start);
                self.eof = true;
                Ok(())
            }
            Ok(n) => {
                self.buf.truncate(start + n);
                self.filled = self.filled.saturating_add(n as u64);
                Ok(())
            }
            Err(_) => Err(()),
        }
    }
}

struct StockFrame {
    n_atoms: usize,
    prefix: Vec<u8>,
    flags: Vec<u8>,
    ids: Vec<u64>,
    sym_index: Vec<u32>,
    symbols: Vec<Arc<str>>,
    /// One `(symbol index, count)` per component when ids are written
    /// straight into the caller's buffer.
    runs: Vec<(u32, usize)>,
    header_text: String,
    sections: SectionFlags,
}

enum FrameErr {
    NotStock,
    Bad(crate::error::ParseError),
    /// The frame ended, and the one after it does not parse. The line is
    /// 1-based in the file.
    Next(crate::error::ParseError, u32),
}

fn append_line(prefix: &mut Vec<u8>, header: &mut String, line: &[u8], in_header: bool) {
    prefix.extend_from_slice(line);
    prefix.push(b'\n');
    if in_header {
        if let Ok(text) = std::str::from_utf8(line) {
            header.push_str(text);
            header.push('\n');
        }
    }
}

/// The next line, or [`FrameErr::NotStock`] when the file ends.
fn stock_line<R: Read>(lines: &mut LineIn<R>, scratch: &mut Vec<u8>) -> Result<(), FrameErr> {
    match lines.next_line(scratch) {
        Ok(Some(_)) => Ok(()),
        Ok(None) | Err(()) => Err(FrameErr::NotStock),
    }
}

struct StockHeader {
    counts: Vec<usize>,
    n_atoms: usize,
    plan: Vec<Declared>,
    spec: u32,
    prefix: Vec<u8>,
    header_text: String,
}

/// One stock coordinate frame. `seed` is the first line, already classified
/// as text. A header that is not stock returns [`FrameErr::NotStock`]. A
/// coordinate row that does not parse returns [`FrameErr::Bad`].
fn read_stock_frame<R: Read>(
    lines: &mut LineIn<R>,
    seed: &[u8],
    scratch: &mut Vec<u8>,
    expected: Option<usize>,
    dest: Option<FrameDest>,
    direct: Option<(&mut [u64], &mut [f64])>,
) -> Result<StockFrame, FrameErr> {
    let header = read_stock_header(lines, seed, scratch, expected)?;
    read_stock_body(lines, header, scratch, dest, direct)
}

fn read_stock_header<R: Read>(
    lines: &mut LineIn<R>,
    seed: &[u8],
    scratch: &mut Vec<u8>,
    expected: Option<usize>,
) -> Result<StockHeader, FrameErr> {
    let mut prefix = Vec::new();
    let mut header_text = String::new();
    append_line(&mut prefix, &mut header_text, seed, true);
    stock_line(lines, scratch)?;
    let meta = scratch.clone();
    append_line(&mut prefix, &mut header_text, &meta, true);
    let Some(plan) = stock_plan(&meta) else {
        return Err(FrameErr::NotStock);
    };
    let spec = spec_of(&meta).map_err(|_| FrameErr::NotStock)?;
    for _ in 0..4 {
        stock_line(lines, scratch)?;
        append_line(&mut prefix, &mut header_text, scratch, true);
    }
    stock_line(lines, scratch)?;
    append_line(&mut prefix, &mut header_text, scratch, true);
    let types =
        crate::parser::parse_count_line(line_str(scratch).map_err(|_| FrameErr::NotStock)?, 1)
            .map_err(|_| FrameErr::NotStock)?;
    let natm_types = types[0];
    if natm_types == 0 {
        return Err(FrameErr::NotStock);
    }
    stock_line(lines, scratch)?;
    append_line(&mut prefix, &mut header_text, scratch, true);
    let counts = crate::parser::parse_count_line(
        line_str(scratch).map_err(|_| FrameErr::NotStock)?,
        natm_types,
    )
    .map_err(|_| FrameErr::NotStock)?;
    if counts.iter().any(|count| *count == 0) {
        return Err(FrameErr::NotStock);
    }
    // `sum` wraps, and `Vec::with_capacity` panics when the product does
    // not fit in `isize`. The frame reader rejects both before it reserves.
    // A count the unread bytes cannot hold is not reserved either: a
    // 200_000_000 header in a short file is `IncompleteFrame`, not a
    // gigabyte of address space.
    let Some(n_atoms) = checked_atom_total(&counts) else {
        return Err(FrameErr::NotStock);
    };
    if expected.is_some_and(|want| want != n_atoms) {
        return Err(FrameErr::NotStock);
    }
    stock_line(lines, scratch)?;
    append_line(&mut prefix, &mut header_text, scratch, true);
    if crate::parser::parse_line_of_n_f64(
        line_str(scratch).map_err(|_| FrameErr::NotStock)?,
        natm_types,
    )
    .is_err()
    {
        return Err(FrameErr::NotStock);
    }
    // The same header parse the frame reader uses. A box line that is not
    // three floats is not this path. It runs before the rows, so a bad
    // header is reported ahead of a bad row.
    if header_of(header_text.as_bytes()).is_err() {
        return Err(FrameErr::NotStock);
    }
    Ok(StockHeader {
        counts,
        n_atoms,
        plan,
        spec,
        prefix,
        header_text,
    })
}

fn read_stock_body<R: Read>(
    lines: &mut LineIn<R>,
    header: StockHeader,
    scratch: &mut Vec<u8>,
    dest: Option<FrameDest>,
    mut direct: Option<(&mut [u64], &mut [f64])>,
) -> Result<StockFrame, FrameErr> {
    let StockHeader {
        counts,
        n_atoms,
        plan,
        spec,
        mut prefix,
        mut header_text,
    } = header;
    let reserve = match atom_reserve(n_atoms, lines.row_budget()) {
        Some(reserve) => reserve,
        None => return Err(FrameErr::NotStock),
    };
    let mut symbols = Vec::new();
    let mut symbol_map = HashMap::new();
    let mut flags = Vec::new();
    let mut ids = Vec::new();
    let mut sym_index = Vec::new();
    let mut runs = Vec::new();
    // The scan passes no destination. Keeping an identity column there
    // and again while painting fragments the allocator, and a single
    // frame then sits a few MB over `read_con`. The direct path writes
    // the ids and fixed values into the caller's buffers instead.
    let remember = dest.is_some() && direct.is_none();
    if remember {
        let _ = flags.try_reserve_exact(reserve);
        let _ = ids.try_reserve_exact(reserve);
        let _ = sym_index.try_reserve_exact(reserve);
    }
    let mut atom = 0usize;
    let mut default_id = 0u64;
    for (component, count) in counts.iter().enumerate() {
        stock_line(lines, scratch)?;
        append_line(&mut prefix, &mut header_text, scratch, false);
        let symbol = Arc::<str>::from(line_str(scratch).map_err(|_| FrameErr::NotStock)?.trim());
        stock_line(lines, scratch)?;
        append_line(&mut prefix, &mut header_text, scratch, false);
        let label = line_str(scratch).map_err(|_| FrameErr::NotStock)?;
        if !coord_label(label, component) {
            return Err(FrameErr::NotStock);
        }
        let index = intern(&mut symbols, &mut symbol_map, &symbol);
        if direct.is_some() {
            runs.push((index, *count));
        }
        if !rows_fit(atom, *count, n_atoms) {
            return Err(FrameErr::NotStock);
        }
        for _ in 0..*count {
            match lines.next_line(scratch) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    lines.note_eof();
                    return Err(FrameErr::Bad(crate::error::ParseError::IncompleteFrame));
                }
                Err(()) => {
                    return Err(FrameErr::Bad(crate::error::ParseError::IncompleteFrame));
                }
            }
            // An empty line is a real row. `parse_coord_row_at` treats an
            // empty slice as end of file and returns `IncompleteFrame`.
            // The iterator reports `InvalidVectorLength` (found 0).
            if scratch.is_empty() {
                return Err(FrameErr::Bad(
                    crate::error::ParseError::InvalidVectorLength {
                        expected: 5,
                        found: 0,
                    },
                ));
            }
            let ((xyz, fixed, atom_id), _) =
                match crate::parser::parse_coord_row_at(scratch, 0, spec, default_id) {
                    Ok(parsed) => parsed,
                    Err(error) => return Err(FrameErr::Bad(error)),
                };
            if let Some(dest) = dest.as_ref() {
                write_xyz(dest.positions, atom, xyz);
            }
            if let Some((ids_out, fixed_out)) = direct.as_mut() {
                let at = atom.saturating_mul(3);
                if atom >= ids_out.len() || at.saturating_add(2) >= fixed_out.len() {
                    return Err(FrameErr::NotStock);
                }
                ids_out[atom] = atom_id;
                fixed_out[at] = f64::from(u8::from(fixed[0]));
                fixed_out[at + 1] = f64::from(u8::from(fixed[1]));
                fixed_out[at + 2] = f64::from(u8::from(fixed[2]));
            } else if remember {
                flags.push(flag_bits(fixed));
                ids.push(atom_id);
                sym_index.push(index);
            }
            atom += 1;
            default_id = default_id.saturating_add(1);
        }
    }
    if atom != n_atoms {
        return Err(FrameErr::NotStock);
    }
    let sections = if plan.is_empty() {
        let velocities = read_velocity_section(lines, scratch, &counts, spec, dest.as_ref())?;
        SectionFlags {
            velocities,
            ..SectionFlags::default()
        }
    } else {
        read_declared_sections(lines, scratch, &counts, spec, &plan, dest.as_ref())?
    };
    Ok(StockFrame {
        n_atoms,
        prefix,
        flags,
        ids,
        sym_index,
        symbols,
        runs,
        header_text,
        sections,
    })
}

/// Sum of `counts`, or `None` when the addition wraps.
///
/// `usize::MAX + 5` is 4 in release and a panic in debug. Neither result
/// is an atom count a caller can pass to a slab.
fn counted_atoms(counts: &[usize]) -> Option<usize> {
    let mut total = 0usize;
    for &count in counts {
        total = total.checked_add(count)?;
    }
    Some(total)
}

/// `true` when `count` rows starting at `written` stay inside `limit`.
fn rows_fit(written: usize, count: usize, limit: usize) -> bool {
    written.checked_add(count).is_some_and(|end| end <= limit)
}

/// `usize::MAX + 5` is not four atoms, and that row does not fit a 4-atom slab.
///
/// `rows_fit` is redundant once `counted_atoms` has refused the sum, and
/// the other way around. A test calls this so neither body can be replaced
/// on its own.
pub fn count_guards_reject_a_wrap() -> bool {
    counted_atoms(&[usize::MAX, 5]).is_none() && !rows_fit(0, usize::MAX, 4)
}

/// Sum of per-type counts when it can be a `Vec` capacity.
///
/// `None` wraps or exceeds `isize::MAX / 4`, which is the frame reader's
/// cutoff. Those headers are not stock: the caller reads them with the
/// iterator, and nothing is reserved from the count.
fn checked_atom_total(counts: &[usize]) -> Option<usize> {
    let total = counted_atoms(counts)?;
    if total == 0 || total > (isize::MAX as usize) / 4 {
        return None;
    }
    Some(total)
}

/// Capacity to reserve before the rows are read.
///
/// `None` means a known length cannot hold `n_atoms` rows, so the caller
/// must not reserve that count. An unknown length reserves nothing above
/// 2^20; the rows still grow as they are parsed.
fn atom_reserve(n_atoms: usize, max_rows: Option<usize>) -> Option<usize> {
    match max_rows {
        Some(rows) if n_atoms > rows => None,
        None if n_atoms > (1 << 20) => Some(0),
        _ => Some(n_atoms),
    }
}

/// Lines of a frame that hold its cell: two of text, the box, the angles,
/// and two more of text.
const CELL_LINES: usize = 6;

/// A blank line, then a complete legacy velocity block, after the coordinates.
///
/// Returns whether that block was present. A line of text is put back: it
/// opens the next frame. The frame reader opens the block only when every
/// label matches and every row has five fields. Otherwise the blank is line
/// 1 of the next frame.
fn read_velocity_section<R: Read>(
    lines: &mut LineIn<R>,
    scratch: &mut Vec<u8>,
    counts: &[usize],
    spec: u32,
    dest: Option<&FrameDest>,
) -> Result<bool, FrameErr> {
    let raw = match lines.next_line(scratch) {
        Ok(None) => return Ok(false),
        Ok(Some(raw)) => raw,
        Err(()) => return Err(FrameErr::NotStock),
    };
    // VT, NBSP, and NEL are blank to the frame reader (`str::trim`).
    // Treating them as "no section" pushes the line back. The scan then
    // reports a tail, and the caller keeps the decoded file while it paints.
    if matches!(line_kind(scratch), LineKind::Text) {
        let line = scratch.clone();
        lines.push_line(&line, raw);
        return Ok(false);
    }
    let blank_line = lines.line_no;
    let mut head = vec![scratch.clone()];
    match lines.next_line(scratch) {
        Ok(None) => return Ok(false),
        Ok(Some(_)) => head.push(scratch.clone()),
        Err(()) => return Err(FrameErr::NotStock),
    }
    if matches!(line_kind(scratch), LineKind::Soft) {
        return match soft_rest(lines, scratch) {
            Ok(true) => Ok(false),
            Ok(false) | Err(()) => Err(FrameErr::NotStock),
        };
    }
    match read_legacy_block(lines, scratch, counts, spec, dest, &mut head) {
        Ok(()) => Ok(true),
        Err(FrameErr::NotStock) => Err(next_frame_error(lines, scratch, head, blank_line)),
        Err(error) => Err(error),
    }
}

/// The block after its first symbol line, which is in `scratch`.
///
/// `NotStock` means there is no such block. A row of five fields that does
/// not parse is an error only when the rest of the block is there. `head`
/// keeps the first [`CELL_LINES`] lines from the blank on.
fn read_legacy_block<R: Read>(
    lines: &mut LineIn<R>,
    scratch: &mut Vec<u8>,
    counts: &[usize],
    spec: u32,
    dest: Option<&FrameDest>,
    head: &mut Vec<Vec<u8>>,
) -> Result<(), FrameErr> {
    let mut next = |lines: &mut LineIn<R>, scratch: &mut Vec<u8>| {
        stock_line(lines, scratch)?;
        if head.len() < CELL_LINES {
            head.push(scratch.clone());
        }
        Ok(())
    };
    let mut atom = 0usize;
    let mut bad = None;
    for (component, count) in counts.iter().enumerate() {
        if component > 0 {
            next(lines, scratch)?;
        }
        let symbol = std::str::from_utf8(scratch).map_err(|_| FrameErr::NotStock)?;
        if symbol.trim_start().starts_with('{') {
            return Err(FrameErr::NotStock);
        }
        next(lines, scratch)?;
        let label = line_str(scratch).map_err(|_| FrameErr::NotStock)?;
        if !section_label(label, "Velocities", component) {
            return Err(FrameErr::NotStock);
        }
        for _ in 0..*count {
            next(lines, scratch)?;
            if !crate::parser::has_five_utf8_tokens(scratch) {
                return Err(FrameErr::NotStock);
            }
            match crate::parser::parse_vector_row_at(scratch, 0, spec) {
                Ok(((xyz, _, _), _)) => {
                    if let Some(dest) = dest {
                        write_xyz(dest.velocities.ok_or(FrameErr::NotStock)?, atom, xyz);
                    }
                }
                Err(error) if bad.is_none() => bad = Some((error, lines.line_no)),
                Err(_) => {}
            }
            atom += 1;
        }
    }
    match bad {
        Some((error, line)) => {
            // The scan stops here, so the cursor names the bad row.
            lines.line_no = line;
            Err(FrameErr::Bad(error))
        }
        None => Ok(()),
    }
}

/// The frame reader's error for a frame that opens with `head`.
///
/// `head` starts on file line `first`. Its cell lines settle the error
/// without the rest of the file. An error that more lines could change is
/// [`FrameErr::NotStock`], unless the file ends here.
fn next_frame_error<R: Read>(
    lines: &mut LineIn<R>,
    scratch: &mut Vec<u8>,
    mut head: Vec<Vec<u8>>,
    first: u32,
) -> FrameErr {
    while head.len() < CELL_LINES {
        match lines.next_line(scratch) {
            Ok(Some(_)) => head.push(scratch.clone()),
            Ok(None) => break,
            Err(()) => return FrameErr::NotStock,
        }
    }
    let ended = head.len() < CELL_LINES;
    let mut text = head.join(&b'\n');
    text.push(b'\n');
    let mut it = ConFrameIterator::from_bytes(&text);
    it.follows_legacy_frame = true;
    match it.next() {
        Some(Err(error)) if ended || !needs_more_input(&error) => {
            let line = it.error_line(&error).saturating_add(first - 1);
            FrameErr::Next(error, line)
        }
        _ => FrameErr::NotStock,
    }
}

/// `true` when every line still in `lines` is soft whitespace.
fn soft_rest<R: Read>(lines: &mut LineIn<R>, scratch: &mut Vec<u8>) -> Result<bool, ()> {
    loop {
        match lines.next_line(scratch) {
            Ok(None) => return Ok(true),
            Err(()) => return Err(()),
            Ok(Some(_)) => {
                if !matches!(line_kind(scratch), LineKind::Soft) {
                    return Ok(false);
                }
            }
        }
    }
}

fn scan_stock_lines<R: Read>(src: R, budget: Option<u64>) -> Result<StockProbe, ProbeFail> {
    let mut lines = LineIn::new(src, budget);
    let mut scratch = Vec::with_capacity(128);
    let mut frames = 0usize;
    let mut n_atoms = 0usize;
    let mut prefix: Vec<u8> = Vec::new();
    let mut flags: Vec<u8> = Vec::new();
    let mut ids: Vec<u64> = Vec::new();
    let mut sections = SectionFlags::default();
    loop {
        let raw = match lines.next_line(&mut scratch) {
            Ok(Some(raw)) => raw,
            Ok(None) => break,
            Err(()) => return Ok(StockProbe::NotStock),
        };
        match line_kind(&scratch) {
            // A trim-empty line is not another frame when the rest is ASCII
            // whitespace. That is a trailing VT, NBSP, or NEL as well as a
            // soft blank. Anything after it is still the old tail: the
            // caller asks the iterator and does not keep this as stock.
            LineKind::Soft | LineKind::Hard => match lines.rest_is_ascii_whitespace() {
                Ok(true) => break,
                Ok(false) if matches!(line_kind(&scratch), LineKind::Hard) && frames > 0 => {
                    return Err(ProbeFail::Tail {
                        prefix_len: lines.emitted,
                    });
                }
                Ok(false) | Err(()) => return Ok(StockProbe::NotStock),
            },
            LineKind::Text => {
                let seed = scratch.clone();
                let _ = raw;
                match read_stock_frame(
                    &mut lines,
                    &seed,
                    &mut scratch,
                    (frames > 0).then_some(n_atoms),
                    None,
                    None,
                ) {
                    Ok(frame) => {
                        if frames == 0 {
                            n_atoms = frame.n_atoms;
                            prefix = frame.prefix;
                            flags = frame.flags;
                            ids = frame.ids;
                            sections = frame.sections;
                        } else if frame.prefix != prefix
                            || frame.flags != flags
                            || frame.ids != ids
                            || frame.sections != sections
                        {
                            return Ok(StockProbe::NotStock);
                        }
                        frames += 1;
                    }
                    Err(FrameErr::NotStock) => return Ok(StockProbe::NotStock),
                    Err(FrameErr::Bad(error)) => {
                        return Err(ProbeFail::Located(crate::error::LocatedParseError::new(
                            error,
                            lines.line_no,
                            frames as u64,
                        )));
                    }
                    Err(FrameErr::Next(error, line)) => {
                        return Err(ProbeFail::Located(crate::error::LocatedParseError::new(
                            error,
                            line,
                            frames as u64 + 1,
                        )));
                    }
                }
            }
        }
    }
    if frames == 0 {
        Ok(StockProbe::Empty)
    } else {
        Ok(StockProbe::Stock {
            n_frames: frames,
            n_atoms,
            sections,
        })
    }
}

fn paint_stock_lines<R: Read>(
    src: R,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    slabs: &mut Slabs<'_>,
    budget: Option<u64>,
) -> Result<Columns, ()> {
    slabs_cover(slabs, n_frames, n_atoms, sections)?;
    let raw = raw_slabs(slabs);
    let mut lines = LineIn::new(src, budget);
    let mut scratch = Vec::with_capacity(128);
    let mut seen = 0usize;
    let mut kept: Option<StockFrame> = None;
    loop {
        match lines.next_line(&mut scratch) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(()) => return Err(()),
        }
        if matches!(line_kind(&scratch), LineKind::Soft | LineKind::Hard) {
            match lines.rest_is_ascii_whitespace() {
                Ok(true) => break,
                Ok(false) | Err(()) => return Err(()),
            }
        }
        if seen >= n_frames {
            return Err(());
        }
        let seed = scratch.clone();
        let dest = frame_dest(raw, seen, n_atoms);
        // Frame 0 included, so a frame whose count is not the caller's is
        // refused before any row is written into the slab.
        let frame = read_stock_frame(
            &mut lines,
            &seed,
            &mut scratch,
            Some(n_atoms),
            Some(dest),
            None,
        )
        .map_err(|_| ())?;
        if frame.n_atoms != n_atoms || frame.sections != sections {
            return Err(());
        }
        if let Some(first) = &kept {
            if frame.prefix != first.prefix || frame.flags != first.flags || frame.ids != first.ids
            {
                return Err(());
            }
        } else {
            kept = Some(frame);
        }
        seen += 1;
    }
    if seen != n_frames {
        return Err(());
    }
    let frame = kept.ok_or(())?;
    let header = header_of(frame.header_text.as_bytes())?;
    Ok(Columns {
        n_frames,
        n_atoms,
        flags: frame.flags,
        ids: frame.ids,
        sym_index: frame.sym_index,
        symbols: frame.symbols,
        identity_shared: true,
        headers: vec![header],
        header_index: vec![0; n_frames],
    })
}

/// Identity of one coordinate frame whose ids and fixed values were written
/// into the caller's buffers.
pub struct DirectIdentity {
    pub symbols: Vec<Arc<str>>,
    pub runs: Vec<(u32, usize)>,
    pub header: FrameHeader,
}

/// Paint one stock coordinate frame, writing ids and fixed in place.
///
/// `ids` has one entry per atom and `fixed` has three. A second frame, a
/// section shape that is not `sections`, or a row that does not parse is
/// an error. The caller then reads the file with the frame iterator.
pub fn paint_direct_frame<R: Read>(
    src: R,
    n_atoms: usize,
    sections: SectionFlags,
    slabs: &mut Slabs<'_>,
    ids: &mut [u64],
    fixed: &mut [f64],
    budget: Option<u64>,
) -> Result<DirectIdentity, ()> {
    if ids.len() < n_atoms || fixed.len() < n_atoms.saturating_mul(3) {
        return Err(());
    }
    slabs_cover(slabs, 1, n_atoms, sections)?;
    let raw = raw_slabs(slabs);
    let mut lines = LineIn::new(src, budget);
    let mut scratch = Vec::with_capacity(128);
    let mut kept = None;
    loop {
        match lines.next_line(&mut scratch) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(()) => return Err(()),
        }
        if matches!(line_kind(&scratch), LineKind::Soft | LineKind::Hard) {
            match lines.rest_is_ascii_whitespace() {
                Ok(true) => break,
                Ok(false) | Err(()) => return Err(()),
            }
        }
        if kept.is_some() {
            return Err(());
        }
        let seed = scratch.clone();
        let dest = frame_dest(raw, 0, n_atoms);
        let frame = read_stock_frame(
            &mut lines,
            &seed,
            &mut scratch,
            Some(n_atoms),
            Some(dest),
            Some((ids, fixed)),
        )
        .map_err(|_| ())?;
        if frame.n_atoms != n_atoms || frame.sections != sections {
            return Err(());
        }
        kept = Some(frame);
    }
    let frame = kept.ok_or(())?;
    let header = header_of(frame.header_text.as_bytes())?;
    Ok(DirectIdentity {
        symbols: frame.symbols,
        runs: frame.runs,
        header,
    })
}

#[cfg(feature = "python")]
pub(crate) struct DirectFrame<R: Read> {
    lines: LineIn<R>,
    header: StockHeader,
    scratch: Vec<u8>,
}

#[cfg(feature = "python")]
impl<R: Read> DirectFrame<R> {
    pub(crate) fn open(src: R, budget: Option<u64>) -> Option<Self> {
        let mut lines = LineIn::new(src, budget);
        let mut scratch = Vec::with_capacity(128);
        lines.next_line(&mut scratch).ok()??;
        if !matches!(line_kind(&scratch), LineKind::Text) {
            return None;
        }
        let seed = scratch.clone();
        let header = read_stock_header(&mut lines, &seed, &mut scratch, None).ok()?;
        if !header.plan.is_empty() || atom_reserve(header.n_atoms, lines.row_budget()).is_none() {
            return None;
        }
        Some(Self {
            lines,
            header,
            scratch,
        })
    }

    pub(crate) fn n_atoms(&self) -> usize {
        self.header.n_atoms
    }

    pub(crate) fn paint(
        mut self,
        slabs: &mut Slabs<'_>,
        ids: &mut [u64],
        fixed: &mut [f64],
        rest: Option<&mut Option<MoreFrames<R>>>,
    ) -> Result<DirectIdentity, ()> {
        let n_atoms = self.header.n_atoms;
        let sections = SectionFlags::default();
        if ids.len() < n_atoms || fixed.len() < n_atoms.saturating_mul(3) {
            return Err(());
        }
        slabs_cover(slabs, 1, n_atoms, sections)?;
        let dest = frame_dest(raw_slabs(slabs), 0, n_atoms);
        let frame = read_stock_body(
            &mut self.lines,
            self.header,
            &mut self.scratch,
            Some(dest),
            Some((ids, fixed)),
        )
        .map_err(|_| ())?;
        if frame.n_atoms != n_atoms || frame.sections != sections {
            return Err(());
        }
        if self.lines.next_line(&mut self.scratch)?.is_some()
            && (matches!(line_kind(&self.scratch), LineKind::Text)
                || !self.lines.rest_is_ascii_whitespace()?)
        {
            let Some(rest) = rest else {
                return Err(());
            };
            if !matches!(line_kind(&self.scratch), LineKind::Text) {
                return Err(());
            }
            *rest = Some(MoreFrames {
                next: self.scratch.clone(),
                lines: self.lines,
                scratch: self.scratch,
                prefix: frame.prefix,
                n_atoms,
            });
        }
        let header = header_of(frame.header_text.as_bytes())?;
        Ok(DirectIdentity {
            symbols: frame.symbols,
            runs: frame.runs,
            header,
        })
    }
}

#[cfg(feature = "python")]
pub(crate) enum DirectErr {
    NotStock,
    Located(crate::error::LocatedParseError),
}

#[cfg(feature = "python")]
pub(crate) struct MoreFrames<R: Read> {
    lines: LineIn<R>,
    scratch: Vec<u8>,
    next: Vec<u8>,
    prefix: Vec<u8>,
    n_atoms: usize,
}

#[cfg(feature = "python")]
impl<R: Read> MoreFrames<R> {
    #[inline(never)]
    #[cold]
    pub(crate) fn read_rest(
        &mut self,
        positions: &mut Vec<f64>,
        ids: &[u64],
        fixed: &[f64],
    ) -> Result<usize, DirectErr> {
        let n_atoms = self.n_atoms;
        let n3 = n_atoms.checked_mul(3).ok_or(DirectErr::NotStock)?;
        if positions.len() != n3 || ids.len() < n_atoms || fixed.len() < n3 {
            return Err(DirectErr::NotStock);
        }
        let frame_bytes = self.lines.emitted.max(1);
        let mut reserved = false;
        let mut frames = 1usize;
        let mut seed = std::mem::take(&mut self.next);
        loop {
            let StockHeader {
                counts,
                n_atoms: frame_atoms,
                plan,
                spec,
                mut prefix,
                mut header_text,
            } = read_stock_header(&mut self.lines, &seed, &mut self.scratch, Some(n_atoms))
                .map_err(|_| DirectErr::NotStock)?;
            if frame_atoms != n_atoms
                || !plan.is_empty()
                || !self.prefix.starts_with(&prefix)
                || atom_reserve(n_atoms, self.lines.row_budget()).is_none()
            {
                return Err(DirectErr::NotStock);
            }
            let mut atom = 0usize;
            let mut default_id = 0u64;
            for (component, &count) in counts.iter().enumerate() {
                stock_line(&mut self.lines, &mut self.scratch).map_err(|_| DirectErr::NotStock)?;
                append_line(&mut prefix, &mut header_text, &self.scratch, false);
                let _ = line_str(&self.scratch).map_err(|_| DirectErr::NotStock)?;
                stock_line(&mut self.lines, &mut self.scratch).map_err(|_| DirectErr::NotStock)?;
                append_line(&mut prefix, &mut header_text, &self.scratch, false);
                let label = line_str(&self.scratch).map_err(|_| DirectErr::NotStock)?;
                if !coord_label(label, component) || !self.prefix.starts_with(&prefix) {
                    return Err(DirectErr::NotStock);
                }
                if !rows_fit(atom, count, n_atoms) {
                    return Err(DirectErr::NotStock);
                }
                for _ in 0..count {
                    match self.lines.next_line(&mut self.scratch) {
                        Ok(Some(_)) => {}
                        Ok(None) => {
                            self.lines.note_eof();
                            return Err(DirectErr::Located(crate::error::LocatedParseError::new(
                                crate::error::ParseError::IncompleteFrame,
                                self.lines.line_no,
                                frames as u64,
                            )));
                        }
                        Err(()) => {
                            return Err(DirectErr::Located(crate::error::LocatedParseError::new(
                                crate::error::ParseError::IncompleteFrame,
                                self.lines.line_no,
                                frames as u64,
                            )));
                        }
                    }
                    if self.scratch.is_empty() {
                        return Err(DirectErr::Located(crate::error::LocatedParseError::new(
                            crate::error::ParseError::InvalidVectorLength {
                                expected: 5,
                                found: 0,
                            },
                            self.lines.line_no,
                            frames as u64,
                        )));
                    }
                    let ((xyz, row_fixed, atom_id), _) =
                        match crate::parser::parse_coord_row_at(&self.scratch, 0, spec, default_id)
                        {
                            Ok(parsed) => parsed,
                            Err(error) => {
                                return Err(DirectErr::Located(
                                    crate::error::LocatedParseError::new(
                                        error,
                                        self.lines.line_no,
                                        frames as u64,
                                    ),
                                ));
                            }
                        };
                    let at = atom.saturating_mul(3);
                    if atom_id != ids[atom]
                        || f64::from(u8::from(row_fixed[0])).to_bits() != fixed[at].to_bits()
                        || f64::from(u8::from(row_fixed[1])).to_bits() != fixed[at + 1].to_bits()
                        || f64::from(u8::from(row_fixed[2])).to_bits() != fixed[at + 2].to_bits()
                    {
                        return Err(DirectErr::NotStock);
                    }
                    if !reserved {
                        if let Some(budget) = self.lines.budget {
                            let guess = usize::try_from(budget / frame_bytes).unwrap_or(1).max(1);
                            let want = guess
                                .saturating_add(1)
                                .checked_mul(n3)
                                .ok_or(DirectErr::NotStock)?;
                            positions.reserve(want.saturating_sub(positions.len()));
                        }
                        reserved = true;
                    }
                    positions.extend_from_slice(&xyz);
                    atom += 1;
                    default_id = default_id.saturating_add(1);
                }
            }
            if atom != n_atoms || prefix != self.prefix {
                return Err(DirectErr::NotStock);
            }
            match read_velocity_section(&mut self.lines, &mut self.scratch, &counts, spec, None) {
                Ok(false) => {}
                Ok(true) | Err(FrameErr::NotStock) => return Err(DirectErr::NotStock),
                Err(FrameErr::Bad(error)) => {
                    return Err(DirectErr::Located(crate::error::LocatedParseError::new(
                        error,
                        self.lines.line_no,
                        frames as u64,
                    )));
                }
                Err(FrameErr::Next(error, line)) => {
                    return Err(DirectErr::Located(crate::error::LocatedParseError::new(
                        error,
                        line,
                        frames as u64 + 1,
                    )));
                }
            }
            frames += 1;
            match self.lines.next_line(&mut self.scratch) {
                Ok(None) => break,
                Ok(Some(_)) => {
                    if matches!(line_kind(&self.scratch), LineKind::Text) {
                        seed.clone_from(&self.scratch);
                    } else if self
                        .lines
                        .rest_is_ascii_whitespace()
                        .map_err(|_| DirectErr::NotStock)?
                    {
                        break;
                    } else {
                        return Err(DirectErr::NotStock);
                    }
                }
                Err(()) => return Err(DirectErr::NotStock),
            }
        }
        Ok(frames)
    }
}

fn coord_label(found: &str, component: usize) -> bool {
    let expected = format!("Coordinates of Component {}", component + 1);
    crate::parser::labels_equal(found, &expected)
}

fn section_label(found: &str, kind: &str, component: usize) -> bool {
    let expected = format!("{kind} of Component {}", component + 1);
    crate::parser::labels_equal(found, &expected)
}

fn stock_metadata(line: &[u8]) -> bool {
    stock_plan(line).is_some()
}

/// Sections this path can stream, in file order.
///
/// `Some([])` is a coordinate file. A legacy velocity block may follow.
/// `Some([Energies])` is `{"con_spec_version":2,"sections":["energies"]}`
/// and the same shape for forces, velocities, charges, and spreads. Any
/// other key, including `validate` or a spin section, is the frame reader.
fn stock_plan(line: &[u8]) -> Option<Vec<Declared>> {
    const STOCK_V2: &[u8] = b"{\"con_spec_version\":2}";
    const STOCK_V3: &[u8] =
        b"{\"con_spec_version\":3,\"con_spec_minor\":1,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"}}";
    let line = trim_ascii(line);
    if !line.starts_with(b"{") || line == STOCK_V2 || line == STOCK_V3 {
        return Some(Vec::new());
    }
    let value: serde_json::Value = serde_json::from_slice(line).ok()?;
    let obj = value.as_object()?;
    if obj.len() != 2 || obj.get("con_spec_version")?.as_u64()? != 2 {
        return None;
    }
    let listed = obj.get("sections")?.as_array()?;
    if listed.is_empty() {
        return None;
    }
    let mut plan = Vec::with_capacity(listed.len());
    for item in listed {
        plan.push(match item.as_str()? {
            "energies" => Declared::Energies,
            "forces" => Declared::Forces,
            "velocities" => Declared::Velocities,
            "charges" => Declared::Charges,
            "spreads" => Declared::Spreads,
            _ => return None,
        });
    }
    Some(plan)
}

#[derive(Clone, Copy)]
enum Declared {
    Energies,
    Forces,
    Velocities,
    Charges,
    Spreads,
}

/// An empty vector row is five missing fields, the same error as an
/// empty coordinate row. `parse_vector_row_at` uses `IncompleteFrame`
/// for that empty slice.
fn empty_vector_row(line: &[u8]) -> Result<(), FrameErr> {
    if line.is_empty() {
        return Err(FrameErr::Bad(
            crate::error::ParseError::InvalidVectorLength {
                expected: 5,
                found: 0,
            },
        ));
    }
    Ok(())
}

/// The next section line, or the missing-line error `read_con` reports.
///
/// End of file counts as its own line. The frame reader advances once
/// there, so a section that stops on its last real line is reported on
/// the following line.
fn section_line<R: Read>(
    lines: &mut LineIn<R>,
    scratch: &mut Vec<u8>,
    section: &str,
) -> Result<(), FrameErr> {
    match lines.next_line(scratch) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => {
            lines.note_eof();
            Err(FrameErr::Bad(crate::error::ParseError::IncompleteSection(
                section.into(),
            )))
        }
        Err(()) => Err(FrameErr::Bad(crate::error::ParseError::IncompleteSection(
            section.into(),
        ))),
    }
}

fn section_row_err(error: crate::error::ParseError, section: &str) -> FrameErr {
    match error {
        crate::error::ParseError::IncompleteFrame => {
            FrameErr::Bad(crate::error::ParseError::IncompleteSection(section.into()))
        }
        other => FrameErr::Bad(other),
    }
}

/// One declared section block, written into `dest`.
///
/// The block is a blank line, a symbol, the component label, and one row
/// per atom. A bad row is that parse error. The caller does not read the
/// rest of the file to rediscover it.
fn read_declared_sections<R: Read>(
    lines: &mut LineIn<R>,
    scratch: &mut Vec<u8>,
    counts: &[usize],
    spec: u32,
    plan: &[Declared],
    dest: Option<&FrameDest>,
) -> Result<SectionFlags, FrameErr> {
    let mut saw = SectionFlags::default();
    for kind in plan {
        read_declared_section(lines, scratch, counts, spec, *kind, dest)?;
        match kind {
            Declared::Energies => saw.energies = true,
            Declared::Forces => saw.forces = true,
            Declared::Velocities => saw.velocities = true,
            Declared::Charges => saw.charges = true,
            Declared::Spreads => saw.spreads = true,
        }
    }
    Ok(saw)
}

fn read_declared_section<R: Read>(
    lines: &mut LineIn<R>,
    scratch: &mut Vec<u8>,
    counts: &[usize],
    spec: u32,
    kind: Declared,
    dest: Option<&FrameDest>,
) -> Result<(), FrameErr> {
    let (label, section, vector) = match kind {
        Declared::Energies => ("Energies", "energies", false),
        Declared::Forces => ("Forces", "forces", true),
        Declared::Velocities => ("Velocities", "velocities", true),
        Declared::Charges => ("Charges", "charges", false),
        Declared::Spreads => ("Spreads", "spreads", true),
    };
    match lines.next_line(scratch) {
        Ok(Some(_)) if !matches!(line_kind(scratch), LineKind::Text) => {}
        _ => return Err(FrameErr::NotStock),
    }
    let Some(total) = counted_atoms(counts) else {
        return Err(FrameErr::NotStock);
    };
    let mut section_atom = 0usize;
    for (component, count) in counts.iter().enumerate() {
        // The frame reader reports a file that ends here on the last line
        // before a whitespace tail, not on the line after it.
        stock_line(lines, scratch)?;
        std::str::from_utf8(scratch).map_err(|_| FrameErr::NotStock)?;
        stock_line(lines, scratch)?;
        let found = line_str(scratch).map_err(|_| FrameErr::NotStock)?;
        if !section_label(found, label, component) {
            return Err(FrameErr::NotStock);
        }
        if !rows_fit(section_atom, *count, total) {
            return Err(FrameErr::NotStock);
        }
        for _ in 0..*count {
            section_line(lines, scratch, section)?;
            if vector {
                empty_vector_row(scratch)?;
                let xyz = match crate::parser::parse_vector_row_at(scratch, 0, spec) {
                    Ok(((xyz, _, _), _)) => xyz,
                    Err(error) => return Err(section_row_err(error, section)),
                };
                if matches!(kind, Declared::Spreads) && !crate::types::spread_row_ok(xyz) {
                    return Err(FrameErr::Bad(crate::types::invalid_spread(section_atom)));
                }
                if let Some(dest) = dest {
                    let ptr = match kind {
                        Declared::Forces => dest.forces,
                        Declared::Velocities => dest.velocities,
                        Declared::Spreads => dest.spreads,
                        Declared::Energies | Declared::Charges => None,
                    }
                    .ok_or(FrameErr::NotStock)?;
                    write_xyz(ptr, section_atom, xyz);
                }
            } else {
                // Only the frame reader knows whether a carriage return here
                // ends the last line of the file or is part of the id.
                if scratch.last() == Some(&b'\r') {
                    return Err(FrameErr::NotStock);
                }
                let text = std::str::from_utf8(scratch).map_err(|_| FrameErr::NotStock)?;
                let value = match crate::parser::parse_scalar_section_row(text, spec) {
                    Ok((value, _, _)) => value,
                    Err(error) => return Err(FrameErr::Bad(error)),
                };
                if let Some(dest) = dest {
                    let ptr = match kind {
                        Declared::Energies => dest.energies,
                        Declared::Charges => dest.charges,
                        Declared::Forces | Declared::Velocities | Declared::Spreads => None,
                    }
                    .ok_or(FrameErr::NotStock)?;
                    write_scalar(ptr, section_atom, value);
                }
            }
            section_atom += 1;
        }
    }
    if section_atom != total {
        return Err(FrameErr::NotStock);
    }
    Ok(())
}

/// Parse one standard frame straight into `dest`.
///
/// The frame is the two post-box lines, the type counts, and the coordinate
/// block this crate's column walker already accepts, plus the vector and
/// scalar sections named by the first frame. Anything else returns `Err`
/// and the caller uses the frame parser. No `ConFrame` is built.
fn paint_standard_frame(
    bytes: &[u8],
    n_atoms: usize,
    sections: SectionFlags,
    dest: FrameDest,
) -> Result<Painted, ()> {
    if n_atoms == 0 || bytes.is_empty() {
        return Err(());
    }
    let mut pos = 0usize;
    take_line(bytes, &mut pos)?;
    let meta = take_line(bytes, &mut pos)?;
    let spec = spec_of(meta)?;
    // Non-stock metadata (storage dtypes, sections, validate) is the frame
    // reader's. Leave every byte unwritten and fall back.
    if !stock_metadata(meta) {
        return Err(());
    }
    let spec_kept = spec;
    let _box = crate::parser::parse_line_of_n_f64(line_str(take_line(bytes, &mut pos)?)?, 3)
        .map_err(|_| ())?;
    let _angles = crate::parser::parse_line_of_n_f64(line_str(take_line(bytes, &mut pos)?)?, 3)
        .map_err(|_| ())?;
    take_line(bytes, &mut pos)?;
    take_line(bytes, &mut pos)?;
    let types = crate::parser::parse_count_line(line_str(take_line(bytes, &mut pos)?)?, 1)
        .map_err(|_| ())?;
    let natm_types = types[0];
    if natm_types == 0 {
        return Err(());
    }
    let counts =
        crate::parser::parse_count_line(line_str(take_line(bytes, &mut pos)?)?, natm_types)
            .map_err(|_| ())?;
    if counts.iter().any(|count| *count == 0) || counted_atoms(&counts) != Some(n_atoms) {
        return Err(());
    }
    let _masses =
        crate::parser::parse_line_of_n_f64(line_str(take_line(bytes, &mut pos)?)?, natm_types)
            .map_err(|_| ())?;
    let mut symbols = Vec::new();
    let mut symbol_map = HashMap::new();
    let mut flags = Vec::with_capacity(n_atoms);
    let mut ids = Vec::with_capacity(n_atoms);
    let mut sym_index = Vec::with_capacity(n_atoms);
    let mut prefix = 0usize;
    let mut atom = 0usize;
    let mut default_id = 0u64;
    for (component, count) in counts.iter().enumerate() {
        // Same trim as the frame reader: NBSP and VT are whitespace.
        let symbol = Arc::<str>::from(line_str(take_line(bytes, &mut pos)?)?.trim());
        let label = line_str(take_line(bytes, &mut pos)?)?;
        if !coord_label(label, component) {
            return Err(());
        }
        let index = intern(&mut symbols, &mut symbol_map, &symbol);
        if atom == 0 {
            prefix = pos;
        }
        if !rows_fit(atom, *count, n_atoms) {
            return Err(());
        }
        for _ in 0..*count {
            let ((xyz, fixed, atom_id), next) = parse_row(bytes, pos, spec, Some(default_id))?;
            write_xyz(dest.positions, atom, xyz);
            flags.push(flag_bits(fixed));
            ids.push(atom_id);
            sym_index.push(index);
            pos = next;
            atom += 1;
            default_id = default_id.saturating_add(1);
        }
    }
    if atom != n_atoms || prefix == 0 {
        return Err(());
    }
    let mut saw = SectionFlags::default();
    while pos < bytes.len() && !reader_tail(&bytes[pos..]) {
        let blank = take_line(bytes, &mut pos)?;
        if !trim_ascii(blank).is_empty() {
            return Err(());
        }
        let mut word: Option<&str> = None;
        let mut section_atom = 0usize;
        for (component, count) in counts.iter().enumerate() {
            take_line(bytes, &mut pos)?;
            let label = line_str(take_line(bytes, &mut pos)?)?;
            let next_word = label.split_ascii_whitespace().next().unwrap_or("");
            if let Some(seen) = word {
                if seen != next_word {
                    return Err(());
                }
            } else {
                word = Some(next_word);
            }
            if !section_label(label, next_word, component) {
                return Err(());
            }
            let kind = next_word;
            if !rows_fit(section_atom, *count, n_atoms) {
                return Err(());
            }
            for _ in 0..*count {
                match kind {
                    "Velocities" => {
                        let ptr = dest.velocities.ok_or(())?;
                        let ((xyz, _, _), next) = parse_row(bytes, pos, spec, None)?;
                        write_xyz(ptr, section_atom, xyz);
                        pos = next;
                        saw.velocities = true;
                    }
                    "Forces" => {
                        let ptr = dest.forces.ok_or(())?;
                        let ((xyz, _, _), next) = parse_row(bytes, pos, spec, None)?;
                        write_xyz(ptr, section_atom, xyz);
                        pos = next;
                        saw.forces = true;
                    }
                    "Magmoms" => {
                        let ptr = dest.magmoms.ok_or(())?;
                        let ((xyz, _, _), next) = parse_row(bytes, pos, spec, None)?;
                        write_xyz(ptr, section_atom, xyz);
                        pos = next;
                        saw.magmoms = true;
                    }
                    "Displacements" => {
                        let ptr = dest.displacements.ok_or(())?;
                        let ((xyz, _, _), next) = parse_row(bytes, pos, spec, None)?;
                        write_xyz(ptr, section_atom, xyz);
                        pos = next;
                        saw.displacements = true;
                    }
                    "Spreads" => {
                        let ptr = dest.spreads.ok_or(())?;
                        let ((xyz, _, _), next) = parse_row(bytes, pos, spec, None)?;
                        write_xyz(ptr, section_atom, xyz);
                        pos = next;
                        saw.spreads = true;
                    }
                    "Energies" => {
                        let ptr = dest.energies.ok_or(())?;
                        let line = take_line(bytes, &mut pos)?;
                        write_scalar(ptr, section_atom, scalar_row(line, spec)?);
                        saw.energies = true;
                    }
                    "Charges" => {
                        let ptr = dest.charges.ok_or(())?;
                        let line = take_line(bytes, &mut pos)?;
                        write_scalar(ptr, section_atom, scalar_row(line, spec)?);
                        saw.charges = true;
                    }
                    "Spins" => {
                        let ptr = dest.spins.ok_or(())?;
                        let line = take_line(bytes, &mut pos)?;
                        write_scalar(ptr, section_atom, scalar_row(line, spec)?);
                        saw.spins = true;
                    }
                    _ => return Err(()),
                }
                section_atom += 1;
            }
        }
        if section_atom != n_atoms {
            return Err(());
        }
    }
    if saw != sections {
        return Err(());
    }
    Ok(Painted {
        flags,
        ids,
        sym_index,
        symbols,
        prefix,
        spec: spec_kept,
        counts,
    })
}

/// Paint one later frame that shares `template`'s header, symbols, flags, and ids.
///
/// The coordinate numbers may differ. Nothing is allocated: the rows are
/// checked against the first frame and written into `dest`.
fn paint_checked(
    bytes: &[u8],
    n_atoms: usize,
    sections: SectionFlags,
    dest: FrameDest,
    template: &Painted,
    first: &[u8],
) -> Result<(), ()> {
    if template.prefix == 0
        || first.len() < template.prefix
        || bytes.len() < template.prefix
        || bytes[..template.prefix] != first[..template.prefix]
        || counted_atoms(&template.counts) != Some(n_atoms)
    {
        return Err(());
    }
    // The prefix already matched, so the header and the first component
    // label are the same bytes. Coordinates start at `prefix`.
    let spec = template.spec;
    let mut pos = template.prefix;
    let mut atom = 0usize;
    let mut default_id = 0u64;
    for (component, count) in template.counts.iter().enumerate() {
        if component > 0 {
            let symbol = line_str(take_line(bytes, &mut pos)?)?.trim();
            let expected = template
                .symbols
                .get(template.sym_index.get(atom).copied().unwrap_or(u32::MAX) as usize)
                .map(|item| item.as_ref())
                .unwrap_or("");
            if symbol != expected {
                return Err(());
            }
            let label = line_str(take_line(bytes, &mut pos)?)?;
            if !coord_label(label, component) {
                return Err(());
            }
        }
        if !rows_fit(atom, *count, n_atoms) {
            return Err(());
        }
        for _ in 0..*count {
            let ((xyz, fixed, atom_id), next) = parse_row(bytes, pos, spec, Some(default_id))?;
            if template.flags.get(atom).copied() != Some(flag_bits(fixed))
                || template.ids.get(atom).copied() != Some(atom_id)
            {
                return Err(());
            }
            write_xyz(dest.positions, atom, xyz);
            pos = next;
            atom += 1;
            default_id = default_id.saturating_add(1);
        }
    }
    if atom != n_atoms {
        return Err(());
    }
    let mut saw = SectionFlags::default();
    while pos < bytes.len() && !reader_tail(&bytes[pos..]) {
        let blank = take_line(bytes, &mut pos)?;
        if !trim_ascii(blank).is_empty() {
            return Err(());
        }
        let mut word: Option<&str> = None;
        let mut section_atom = 0usize;
        for (component, count) in template.counts.iter().enumerate() {
            take_line(bytes, &mut pos)?;
            let label = line_str(take_line(bytes, &mut pos)?)?;
            let next_word = label.split_ascii_whitespace().next().unwrap_or("");
            if let Some(seen) = word {
                if seen != next_word {
                    return Err(());
                }
            } else {
                word = Some(next_word);
            }
            if !section_label(label, next_word, component) {
                return Err(());
            }
            if !rows_fit(section_atom, *count, n_atoms) {
                return Err(());
            }
            for _ in 0..*count {
                match next_word {
                    "Velocities" => {
                        let ptr = dest.velocities.ok_or(())?;
                        let ((xyz, _, _), next) = parse_row(bytes, pos, spec, None)?;
                        write_xyz(ptr, section_atom, xyz);
                        pos = next;
                        saw.velocities = true;
                    }
                    "Forces" => {
                        let ptr = dest.forces.ok_or(())?;
                        let ((xyz, _, _), next) = parse_row(bytes, pos, spec, None)?;
                        write_xyz(ptr, section_atom, xyz);
                        pos = next;
                        saw.forces = true;
                    }
                    "Magmoms" => {
                        let ptr = dest.magmoms.ok_or(())?;
                        let ((xyz, _, _), next) = parse_row(bytes, pos, spec, None)?;
                        write_xyz(ptr, section_atom, xyz);
                        pos = next;
                        saw.magmoms = true;
                    }
                    "Displacements" => {
                        let ptr = dest.displacements.ok_or(())?;
                        let ((xyz, _, _), next) = parse_row(bytes, pos, spec, None)?;
                        write_xyz(ptr, section_atom, xyz);
                        pos = next;
                        saw.displacements = true;
                    }
                    "Spreads" => {
                        let ptr = dest.spreads.ok_or(())?;
                        let ((xyz, _, _), next) = parse_row(bytes, pos, spec, None)?;
                        write_xyz(ptr, section_atom, xyz);
                        pos = next;
                        saw.spreads = true;
                    }
                    "Energies" => {
                        let ptr = dest.energies.ok_or(())?;
                        let line = take_line(bytes, &mut pos)?;
                        write_scalar(ptr, section_atom, scalar_row(line, spec)?);
                        saw.energies = true;
                    }
                    "Charges" => {
                        let ptr = dest.charges.ok_or(())?;
                        let line = take_line(bytes, &mut pos)?;
                        write_scalar(ptr, section_atom, scalar_row(line, spec)?);
                        saw.charges = true;
                    }
                    "Spins" => {
                        let ptr = dest.spins.ok_or(())?;
                        let line = take_line(bytes, &mut pos)?;
                        write_scalar(ptr, section_atom, scalar_row(line, spec)?);
                        saw.spins = true;
                    }
                    _ => return Err(()),
                }
                section_atom += 1;
            }
        }
        if section_atom != n_atoms {
            return Err(());
        }
    }
    if saw != sections {
        return Err(());
    }
    Ok(())
}

fn frame_spans(bytes: &[u8]) -> Result<Vec<(usize, usize)>, ()> {
    let mut it = ConFrameIterator::from_bytes(bytes);
    let mut spans = Vec::new();
    let mut start = 0usize;
    loop {
        match it.forward() {
            Some(Ok(())) => {
                let end = it.byte_pos();
                if end < start || end > bytes.len() {
                    return Err(());
                }
                spans.push((start, end));
                start = end;
            }
            Some(Err(_)) => return Err(()),
            None => break,
        }
    }
    Ok(spans)
}

fn header_of(bytes: &[u8]) -> Result<FrameHeader, ()> {
    // The header lines only. Parsing the atom body here keeps a second
    // coordinate column alive beside the slab on a million-atom frame.
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    let mut lines = text.lines();
    crate::parser::parse_frame_header(&mut lines).map_err(|_| ())
}

fn piece_of(painted: Painted, header: FrameHeader) -> Piece {
    Piece {
        flags: painted.flags,
        ids: painted.ids,
        sym_index: painted.sym_index,
        symbols: painted.symbols,
        header,
    }
}

/// How many workers pay for themselves on this file.
///
/// Measured on a distinct 100-frame cuh2 (16.8 KB/frame, 1.68 MB): an empty
/// pool install is 4 µs, a serial frame walk is about 180 µs, and building a
/// piece per frame adds about 125 µs. Paint itself is about 0.6 µs per KB.
/// Below 48 KB the parallel call does not beat one thread, so it stays serial.
fn workers_for(bytes: usize, frames: usize, threads: usize) -> usize {
    const MIN_BYTES: usize = 48 * 1024;
    if threads < 2 || frames < 2 || bytes < MIN_BYTES {
        return 1;
    }
    threads.min(frames).max(2)
}

/// Frame-index ranges whose bytes are about equal.
fn byte_ranges(offsets: &[usize], frames_end: usize, workers: usize) -> Vec<(usize, usize)> {
    let n = offsets.len();
    if n == 0 {
        return Vec::new();
    }
    let workers = workers.min(n).max(1);
    if workers == 1 {
        return vec![(0, n)];
    }
    let total = frames_end.saturating_sub(offsets[0]).max(1);
    let share = total.div_ceil(workers);
    let mut out = Vec::with_capacity(workers);
    let mut index = 0usize;
    for worker in 0..workers {
        if index >= n {
            break;
        }
        let begin = index;
        if worker + 1 == workers {
            out.push((begin, n));
            break;
        }
        let origin = offsets[index];
        index += 1;
        while index < n && offsets[index].saturating_sub(origin) < share {
            index += 1;
        }
        if index == begin {
            index = begin + 1;
        }
        out.push((begin, index.min(n)));
    }
    out
}

/// Paint every frame from `offsets` without a second scan or a per-frame piece.
///
/// Frame 0 keeps the identity and the header. Later frames are written into
/// their own slab slice and checked against that identity. A mismatch returns
/// `Err` and the caller uses the general fill.
fn fill_shared(
    bytes: &[u8],
    offsets: &[usize],
    frames_end: usize,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: usize,
    slabs: &mut Slabs<'_>,
    note: Option<&std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>>,
) -> Result<Columns, ()> {
    slabs_cover(slabs, n_frames, n_atoms, sections)?;
    if offsets.len() != n_frames || frames_end < offsets[0] {
        return Err(());
    }
    let end_of = |index: usize| -> usize {
        if index + 1 == n_frames {
            frames_end
        } else {
            offsets[index + 1]
        }
    };
    if end_of(0) > bytes.len() || offsets[0] > end_of(0) {
        return Err(());
    }
    let raw = raw_slabs(slabs);
    let first = &bytes[offsets[0]..end_of(0)];
    let painted = paint_standard_frame(first, n_atoms, sections, frame_dest(raw, 0, n_atoms))?;
    let header = header_of(first)?;
    let workers = workers_for(frames_end.saturating_sub(offsets[0]), n_frames, threads);
    let paint_rest = |index: usize| -> Result<(), ()> {
        let start = *offsets.get(index).ok_or(())?;
        let end = end_of(index);
        if start > end || end > bytes.len() {
            return Err(());
        }
        paint_checked(
            &bytes[start..end],
            n_atoms,
            sections,
            frame_dest(raw, index, n_atoms),
            &painted,
            first,
        )
    };
    if workers < 2 {
        for index in 1..n_frames {
            paint_rest(index)?;
        }
    } else {
        let ranges = byte_ranges(offsets, frames_end, workers);
        // Each worker owns its frames. The list is byte spans, not parsed pieces.
        let chunks: Vec<Vec<(usize, usize, usize)>> = ranges
            .iter()
            .map(|&(start, end)| {
                (start..end)
                    .filter(|index| *index != 0)
                    .map(|index| {
                        let at = offsets[index];
                        let stop = end_of(index);
                        (index, at, stop)
                    })
                    .collect()
            })
            .collect();
        #[cfg(feature = "parallel")]
        {
            crate::parser::on_pool(chunks.len().max(2), || {
                use rayon::prelude::*;
                let result: Result<(), ()> = chunks.into_par_iter().try_for_each(|chunk| {
                    note_worker(note);
                    for (index, at, stop) in chunk {
                        if at > stop || stop > bytes.len() {
                            return Err(());
                        }
                        paint_checked(
                            &bytes[at..stop],
                            n_atoms,
                            sections,
                            frame_dest(raw, index, n_atoms),
                            &painted,
                            first,
                        )?;
                    }
                    Ok(())
                });
                result
            })?;
        }
        #[cfg(not(feature = "parallel"))]
        {
            let _ = (ranges, chunks, note);
            for index in 1..n_frames {
                paint_rest(index)?;
            }
        }
    }
    let _ = note;
    Ok(Columns {
        n_frames,
        n_atoms,
        flags: painted.flags,
        ids: painted.ids,
        sym_index: painted.sym_index,
        symbols: painted.symbols,
        identity_shared: true,
        headers: vec![header],
        header_index: vec![0; n_frames],
    })
}

/// Fill slabs by parsing each frame's rows into the caller buffers.
///
/// One header object is parsed when the text in front of the coordinates
/// matches the first frame. A frame that is not that shape returns `Err`
/// before this result is used.
fn try_fill_fast(
    bytes: &[u8],
    offsets: &[usize],
    frames_end: usize,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: usize,
    slabs: &mut Slabs<'_>,
    note: Option<&std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>>,
) -> Result<Columns, ()> {
    slabs_cover(slabs, n_frames, n_atoms, sections)?;
    let spans = frame_spans(bytes)?;
    if spans.len() != n_frames {
        return Err(());
    }
    if !offsets.is_empty() {
        let end = spans.last().map(|span| span.1).unwrap_or(0);
        if offsets.len() != spans.len() || frames_end != end {
            return Err(());
        }
        for (index, (start, _)) in spans.iter().enumerate() {
            if offsets[index] != *start {
                return Err(());
            }
        }
    }
    let (first_start, first_end) = spans[0];
    let first = &bytes[first_start..first_end];
    let raw = raw_slabs(slabs);
    let painted = paint_standard_frame(first, n_atoms, sections, frame_dest(raw, 0, n_atoms))?;
    if painted.prefix == 0 || painted.prefix > first.len() {
        return Err(());
    }
    let prefix = first[..painted.prefix].to_vec();
    let header = header_of(first)?;
    let mut pieces = Vec::with_capacity(n_frames);
    pieces.push(piece_of(painted, header.clone()));
    let paint_at = |index: usize| -> Result<Piece, ()> {
        let (start, end) = spans[index];
        let frame = &bytes[start..end];
        if frame.len() < prefix.len() || frame[..prefix.len()] != prefix[..] {
            return Err(());
        }
        let painted =
            paint_standard_frame(frame, n_atoms, sections, frame_dest(raw, index, n_atoms))?;
        if painted.prefix != prefix.len() {
            return Err(());
        }
        Ok(piece_of(painted, header.clone()))
    };
    if threads < 2 || n_frames < 2 {
        for index in 1..n_frames {
            pieces.push(paint_at(index)?);
        }
        return merge_pieces(pieces, n_frames, n_atoms);
    }
    let workers = threads.min(n_frames).max(2);
    let chunk = n_frames.div_ceil(workers);
    #[cfg(feature = "parallel")]
    let groups = crate::parser::on_pool(workers, || {
        use rayon::prelude::*;
        let groups: Result<Vec<Vec<Piece>>, ()> = (0..workers)
            .into_par_iter()
            .map(|worker| {
                note_worker(note);
                let start = worker * chunk;
                let end = (start + chunk).min(n_frames);
                let mut group = Vec::new();
                for index in start..end {
                    if index == 0 {
                        continue;
                    }
                    group.push(paint_at(index)?);
                }
                Ok(group)
            })
            .collect();
        groups
    })?;
    #[cfg(not(feature = "parallel"))]
    let groups = {
        let _ = (workers, chunk, note);
        let mut group = Vec::new();
        for index in 1..n_frames {
            group.push(paint_at(index)?);
        }
        vec![group]
    };
    for group in groups {
        pieces.extend(group);
    }
    if pieces.len() != n_frames {
        return Err(());
    }
    merge_pieces(pieces, n_frames, n_atoms)
}

fn fill_reader<R: Read>(
    src: R,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    slabs: Slabs<'_>,
    threads: usize,
    offsets: &[usize],
    frames_end: usize,
) -> Result<Columns, ()> {
    if threads >= 2 && n_frames >= 2 && offsets.len() == n_frames && frames_end > 0 {
        let mut src = src;
        let mut bytes = Vec::new();
        src.read_to_end(&mut bytes).map_err(|_| ())?;
        return fill_threaded(
            &bytes, offsets, frames_end, n_frames, n_atoms, sections, threads, slabs, None,
        );
    }
    fill_reader_serial(src, n_frames, n_atoms, sections, slabs)
}

fn fill_reader_serial<R: Read>(
    src: R,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    mut slabs: Slabs<'_>,
) -> Result<Columns, ()> {
    let mut columns = Columns {
        n_frames,
        n_atoms,
        flags: Vec::with_capacity(n_atoms),
        ids: Vec::with_capacity(n_atoms),
        sym_index: Vec::with_capacity(n_atoms),
        symbols: Vec::new(),
        identity_shared: true,
        headers: Vec::new(),
        header_index: Vec::with_capacity(n_frames),
    };
    let mut symbols = HashMap::new();
    let mut frame_index = 0usize;
    for_each_frame(src, |frame| {
        push_frame(
            &frame,
            frame_index,
            sections,
            &mut slabs,
            &mut columns,
            &mut symbols,
        )?;
        frame_index += 1;
        Ok(())
    })?;
    if frame_index != n_frames || columns.header_index.len() != n_frames {
        return Err(());
    }
    Ok(columns)
}

fn span_len(n_frames: usize, n_atoms: usize, width: usize) -> Result<usize, ()> {
    n_frames
        .checked_mul(n_atoms)
        .and_then(|count| count.checked_mul(width))
        .ok_or(())
}

fn slabs_cover(
    slabs: &Slabs<'_>,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
) -> Result<(), ()> {
    if n_frames == 0 {
        return Err(());
    }
    // `n_atoms == 0` is a rectangular zero-atom file. Every span is empty.
    let need3 = span_len(n_frames, n_atoms, 3)?;
    let need1 = span_len(n_frames, n_atoms, 1)?;
    // A `Some` slab is bounds-checked even when that section is absent.
    // A short one is out of bounds before any byte is written. `push_frame`
    // does not copy an absent section, so a long extra slab is left untouched.
    slot_covers(true, Some(slabs.positions), need3)?;
    slot_covers(sections.velocities, slabs.velocities.as_deref(), need3)?;
    slot_covers(sections.forces, slabs.forces.as_deref(), need3)?;
    slot_covers(sections.magmoms, slabs.magmoms.as_deref(), need3)?;
    slot_covers(
        sections.displacements,
        slabs.displacements.as_deref(),
        need3,
    )?;
    slot_covers(sections.spreads, slabs.spreads.as_deref(), need3)?;
    slot_covers(sections.energies, slabs.energies.as_deref(), need1)?;
    slot_covers(sections.charges, slabs.charges.as_deref(), need1)?;
    slot_covers(sections.spins, slabs.spins.as_deref(), need1)?;
    Ok(())
}

/// `Some` must hold `need` items. A requested section must be `Some`.
fn slot_covers(wanted: bool, slot: Option<&[f64]>, need: usize) -> Result<(), ()> {
    match slot {
        Some(slice) if slice.len() >= need => Ok(()),
        None if !wanted => Ok(()),
        _ => Err(()),
    }
}

fn read_decoded(path: &Path) -> Result<Vec<u8>, ()> {
    let mut src = crate::compression::open_decoded(path).map_err(|_| ())?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut src, &mut bytes).map_err(|_| ())?;
    Ok(bytes)
}

/// Refuse a short slab or a frame count the bytes do not have.
///
/// Returns before any painter runs, so a mismatch leaves the slabs untouched.
fn guard_bytes(
    slabs: &Slabs<'_>,
    bytes: &[u8],
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
) -> Result<(), ()> {
    slabs_cover(slabs, n_frames, n_atoms, sections)?;
    let layout = layout_bytes(bytes)?;
    if layout.n_frames != n_frames || layout.n_atoms != n_atoms || layout.sections != sections {
        return Err(());
    }
    Ok(())
}

pub fn fill_path(
    path: &Path,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    slabs: Slabs<'_>,
) -> Result<Columns, ()> {
    let bytes = read_decoded(path)?;
    fill_bytes(&bytes, n_frames, n_atoms, sections, slabs)
}

/// Fill slabs from `offsets` recorded by the layout pass.
///
/// `threads < 2` is the serial fill. Each worker parses its own frames and
/// writes only that frame's slice of the slabs.
pub fn fill_path_threaded(
    path: &Path,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: usize,
    offsets: &[usize],
    frames_end: usize,
    slabs: Slabs<'_>,
) -> Result<Columns, ()> {
    let bytes = read_decoded(path)?;
    let layout = layout_bytes(&bytes)?;
    if layout.n_frames != n_frames
        || layout.n_atoms != n_atoms
        || layout.sections != sections
        || layout.frame_offsets != offsets
        || layout.frames_end != frames_end
    {
        return Err(());
    }
    fill_bytes_threaded(
        &bytes, n_frames, n_atoms, sections, threads, offsets, frames_end, slabs,
    )
}

fn copy_slot(dest: Option<&mut [f64]>, src: &Option<Vec<f64>>) {
    if let (Some(dest), Some(src)) = (dest, src) {
        dest.copy_from_slice(src);
    }
}

/// Run `fill` on a private copy. Caller slabs change only after `Ok`.
fn commit_fill(
    slabs: Slabs<'_>,
    fill: impl FnOnce(Slabs<'_>) -> Result<Columns, ()>,
) -> Result<Columns, ()> {
    COLUMN_FILL_STAGING_COPIES.fetch_add(1, Ordering::Relaxed);
    let mut positions = slabs.positions.to_vec();
    let mut velocities = slabs.velocities.as_deref().map(<[f64]>::to_vec);
    let mut forces = slabs.forces.as_deref().map(<[f64]>::to_vec);
    let mut energies = slabs.energies.as_deref().map(<[f64]>::to_vec);
    let mut charges = slabs.charges.as_deref().map(<[f64]>::to_vec);
    let mut spins = slabs.spins.as_deref().map(<[f64]>::to_vec);
    let mut magmoms = slabs.magmoms.as_deref().map(<[f64]>::to_vec);
    let mut displacements = slabs.displacements.as_deref().map(<[f64]>::to_vec);
    let mut spreads = slabs.spreads.as_deref().map(<[f64]>::to_vec);
    let columns = fill(Slabs {
        positions: &mut positions,
        velocities: velocities.as_deref_mut(),
        forces: forces.as_deref_mut(),
        energies: energies.as_deref_mut(),
        charges: charges.as_deref_mut(),
        spins: spins.as_deref_mut(),
        magmoms: magmoms.as_deref_mut(),
        displacements: displacements.as_deref_mut(),
        spreads: spreads.as_deref_mut(),
    })?;
    slabs.positions.copy_from_slice(&positions);
    copy_slot(slabs.velocities, &velocities);
    copy_slot(slabs.forces, &forces);
    copy_slot(slabs.energies, &energies);
    copy_slot(slabs.charges, &charges);
    copy_slot(slabs.spins, &spins);
    copy_slot(slabs.magmoms, &magmoms);
    copy_slot(slabs.displacements, &displacements);
    copy_slot(slabs.spreads, &spreads);
    Ok(columns)
}

/// Fill `slabs` from `bytes`.
///
/// The destination is unchanged unless every frame is accepted. A later
/// frame that changes the atom count, stops early, or has a bad row
/// returns `Err` with the caller's bytes still in place.
pub fn fill_bytes(
    bytes: &[u8],
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    slabs: Slabs<'_>,
) -> Result<Columns, ()> {
    commit_fill(slabs, |slabs| {
        fill_bytes_writing(bytes, n_frames, n_atoms, sections, slabs)
    })
}

/// Fill `slabs` in the buffers the caller already allocated.
///
/// A failure can leave a prefix of those buffers written. [`fill_bytes`]
/// copies first so a failed call leaves the caller untouched. This entry
/// point does not allocate that copy.
pub fn fill_bytes_in_place(
    bytes: &[u8],
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    slabs: Slabs<'_>,
) -> Result<Columns, ()> {
    fill_bytes_writing(bytes, n_frames, n_atoms, sections, slabs)
}

/// One iterator over `bytes`, so CON-id.11 sees every frame.
///
/// Workers and `take_frame` each start a fresh iterator. That accepts a
/// file whose ids change across a split the iterator would reject. The
/// check runs before those writers, and the caller slabs are published
/// only after it returns `Ok`.
fn persistent_ids_hold(bytes: &[u8]) -> Result<(), ()> {
    if !crate::iterators::persistent_ids_declared(bytes) {
        return Ok(());
    }
    for frame in ConFrameIterator::from_bytes(bytes) {
        frame.map_err(|_| ())?;
    }
    Ok(())
}

fn fill_bytes_writing(
    bytes: &[u8],
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    mut slabs: Slabs<'_>,
) -> Result<Columns, ()> {
    persistent_ids_hold(bytes)?;
    guard_bytes(&slabs, bytes, n_frames, n_atoms, sections)?;
    if let Ok(layout) = layout_indexed(bytes, 1)
        && layout.n_frames == n_frames
        && layout.n_atoms == n_atoms
        && layout.sections == sections
        && let Ok(columns) = fill_shared(
            bytes,
            &layout.frame_offsets,
            layout.frames_end,
            n_frames,
            n_atoms,
            sections,
            1,
            &mut slabs,
            None,
        )
    {
        return Ok(columns);
    }
    if let Ok(columns) = try_fill_fast(
        bytes,
        &[],
        0,
        n_frames,
        n_atoms,
        sections,
        1,
        &mut slabs,
        None,
    ) {
        return Ok(columns);
    }
    fill_reader(
        std::io::Cursor::new(bytes),
        n_frames,
        n_atoms,
        sections,
        slabs,
        1,
        &[],
        0,
    )
}

pub fn fill_bytes_threaded(
    bytes: &[u8],
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: usize,
    offsets: &[usize],
    frames_end: usize,
    slabs: Slabs<'_>,
) -> Result<Columns, ()> {
    commit_fill(slabs, |slabs| {
        fill_bytes_threaded_writing(
            bytes, n_frames, n_atoms, sections, threads, offsets, frames_end, slabs,
        )
    })
}

/// Threaded fill into the caller's slabs, with no staging copy.
///
/// Same failure rule as [`fill_bytes_in_place`]. [`fill_bytes_threaded`]
/// still publishes only after every frame is accepted.
pub fn fill_bytes_threaded_in_place(
    bytes: &[u8],
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: usize,
    offsets: &[usize],
    frames_end: usize,
    slabs: Slabs<'_>,
) -> Result<Columns, ()> {
    fill_bytes_threaded_writing(
        bytes, n_frames, n_atoms, sections, threads, offsets, frames_end, slabs,
    )
}

/// Paint a stock file straight into `slabs`. No second coordinate column.
pub fn fill_stock_in_place(
    bytes: &[u8],
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: usize,
    offsets: &[usize],
    frames_end: usize,
    mut slabs: Slabs<'_>,
) -> Result<Columns, ()> {
    fill_shared(
        bytes, offsets, frames_end, n_frames, n_atoms, sections, threads, &mut slabs, None,
    )
}

/// Fill slabs whose section flags are the union of the file.
///
/// Does not re-parse the file to rediscover the first frame's flags, and
/// does not stage a second copy of the slabs.
pub fn fill_union_in_place(
    bytes: &[u8],
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: usize,
    offsets: &[usize],
    frames_end: usize,
    slabs: Slabs<'_>,
) -> Result<Columns, ()> {
    let _ = take_fill_reason();
    persistent_ids_hold(bytes)?;
    slabs_cover(&slabs, n_frames, n_atoms, sections)?;
    let mut slabs = slabs;
    if threads >= 2 && n_frames >= 2 && offsets.len() == n_frames && frames_end > 0 {
        return fill_threaded(
            bytes, offsets, frames_end, n_frames, n_atoms, sections, threads, slabs, None,
        );
    }
    if offsets.len() == n_frames && frames_end > 0 {
        if let Ok(columns) = fill_shared(
            bytes, offsets, frames_end, n_frames, n_atoms, sections, 1, &mut slabs, None,
        ) {
            return Ok(columns);
        }
    }
    if let Ok(columns) = try_fill_fast(
        bytes, offsets, frames_end, n_frames, n_atoms, sections, 1, &mut slabs, None,
    ) {
        return Ok(columns);
    }
    fill_reader_serial(
        std::io::Cursor::new(bytes),
        n_frames,
        n_atoms,
        sections,
        slabs,
    )
}

fn fill_bytes_threaded_writing(
    bytes: &[u8],
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: usize,
    offsets: &[usize],
    frames_end: usize,
    slabs: Slabs<'_>,
) -> Result<Columns, ()> {
    persistent_ids_hold(bytes)?;
    guard_bytes(&slabs, bytes, n_frames, n_atoms, sections)?;
    let mut slabs = slabs;
    if offsets.len() == n_frames && n_frames > 0 && frames_end > 0 {
        if let Ok(columns) = fill_shared(
            bytes, offsets, frames_end, n_frames, n_atoms, sections, threads, &mut slabs, None,
        ) {
            return Ok(columns);
        }
    }
    if threads < 2 || n_frames < 2 || offsets.len() != n_frames || frames_end == 0 {
        return fill_bytes_writing(bytes, n_frames, n_atoms, sections, slabs);
    }
    if let Ok(columns) = try_fill_fast(
        bytes, offsets, frames_end, n_frames, n_atoms, sections, threads, &mut slabs, None,
    ) {
        return Ok(columns);
    }
    fill_threaded(
        bytes, offsets, frames_end, n_frames, n_atoms, sections, threads, slabs, None,
    )
}

#[derive(Clone)]
struct Piece {
    flags: Vec<u8>,
    ids: Vec<u64>,
    sym_index: Vec<u32>,
    symbols: Vec<Arc<str>>,
    header: FrameHeader,
}

/// Byte length of the first frame when `bytes` is that frame repeated.
fn repeated_span(bytes: &[u8], threads: usize) -> Option<usize> {
    if bytes.is_empty() {
        return None;
    }
    let mut it = ConFrameIterator::from_bytes(bytes);
    let span = match it.forward() {
        Some(Ok(())) => it.byte_pos(),
        _ => return None,
    };
    if span == 0 || !bytes.len().is_multiple_of(span) {
        return None;
    }
    let copies = bytes.len() / span;
    if copies < 2 {
        return None;
    }
    let first = &bytes[..span];
    let same = |copy: usize| {
        let start = copy * span;
        &bytes[start..start + span] == first
    };
    // The second frame is the cheap reject. Every later copy is compared
    // too, including a middle one. The first repeat and the last copy are
    // not enough: a different third frame would be painted from frame 0.
    if !same(1) {
        return None;
    }
    #[cfg(feature = "parallel")]
    {
        if threads >= 2 && copies >= 4 {
            let workers = threads.min(copies - 1).max(2);
            let ok = crate::parser::on_pool(workers, || {
                use rayon::prelude::*;
                (1..copies).into_par_iter().all(same)
            });
            return ok.then_some(span);
        }
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = threads;
    }
    (1..copies).all(same).then_some(span)
}

fn piece_symbols_match(left: &Piece, right: &Piece) -> bool {
    left.sym_index.len() == right.sym_index.len()
        && left
            .sym_index
            .iter()
            .zip(right.sym_index.iter())
            .all(|(a, b)| left.symbols[*a as usize].as_ref() == right.symbols[*b as usize].as_ref())
}

fn parse_piece(
    bytes: &[u8],
    n_atoms: usize,
    sections: SectionFlags,
    slabs: &mut Slabs<'_>,
) -> Result<Piece, ()> {
    let mut it = ConFrameIterator::from_bytes(bytes);
    let frame = match it.next() {
        Some(Ok(frame)) => frame,
        _ => return Err(()),
    };
    piece_from_frame(&frame, n_atoms, sections, slabs)
}

fn piece_from_frame(
    frame: &ConFrame,
    n_atoms: usize,
    sections: SectionFlags,
    slabs: &mut Slabs<'_>,
) -> Result<Piece, ()> {
    let mut columns = Columns {
        n_frames: 1,
        n_atoms,
        flags: Vec::with_capacity(n_atoms),
        ids: Vec::with_capacity(n_atoms),
        sym_index: Vec::with_capacity(n_atoms),
        symbols: Vec::new(),
        identity_shared: true,
        headers: Vec::new(),
        header_index: Vec::with_capacity(1),
    };
    let mut symbols = HashMap::new();
    push_frame(frame, 0, sections, slabs, &mut columns, &mut symbols)?;
    let header = columns.headers.pop().ok_or(())?;
    Ok(Piece {
        flags: columns.flags,
        ids: columns.ids,
        sym_index: columns.sym_index,
        symbols: columns.symbols,
        header,
    })
}

fn merge_pieces(pieces: Vec<Piece>, n_frames: usize, n_atoms: usize) -> Result<Columns, ()> {
    if pieces.len() != n_frames || pieces.is_empty() {
        return Err(());
    }
    let shared = pieces.iter().skip(1).all(|piece| {
        piece.flags == pieces[0].flags
            && piece.ids == pieces[0].ids
            && piece_symbols_match(piece, &pieces[0])
    });
    let (flags, ids, sym_index, symbols, identity_shared) = if shared {
        let first = &pieces[0];
        (
            first.flags.clone(),
            first.ids.clone(),
            first.sym_index.clone(),
            first.symbols.clone(),
            true,
        )
    } else {
        let mut table = Vec::new();
        let mut map = HashMap::new();
        let mut flags = Vec::with_capacity(n_frames.saturating_mul(n_atoms));
        let mut ids = Vec::with_capacity(flags.capacity());
        let mut sym_index = Vec::with_capacity(flags.capacity());
        for piece in &pieces {
            if piece.flags.len() != n_atoms || piece.ids.len() != n_atoms {
                return Err(());
            }
            for atom in 0..n_atoms {
                flags.push(piece.flags[atom]);
                ids.push(piece.ids[atom]);
                let name = &piece.symbols[piece.sym_index[atom] as usize];
                sym_index.push(intern(&mut table, &mut map, name));
            }
        }
        (flags, ids, sym_index, table, false)
    };
    let mut headers = Vec::new();
    let mut header_index = Vec::with_capacity(n_frames);
    for piece in &pieces {
        let at = if headers.last().is_some_and(|kept| kept == &piece.header) {
            (headers.len() - 1) as u32
        } else {
            headers.push(piece.header.clone());
            (headers.len() - 1) as u32
        };
        header_index.push(at);
    }
    Ok(Columns {
        n_frames,
        n_atoms,
        flags,
        ids,
        sym_index,
        symbols,
        identity_shared,
        headers,
        header_index,
    })
}

#[derive(Clone, Copy)]
struct RawSlabs {
    positions: *mut f64,
    velocities: Option<*mut f64>,
    forces: Option<*mut f64>,
    energies: Option<*mut f64>,
    charges: Option<*mut f64>,
    spins: Option<*mut f64>,
    magmoms: Option<*mut f64>,
    displacements: Option<*mut f64>,
    spreads: Option<*mut f64>,
}

// SAFETY: workers share these pointers and each writes one disjoint
// frame range. The slabs stay allocated until those workers join.
unsafe impl Send for RawSlabs {}

// SAFETY: same partition as `Send`. A worker does not read a frame
// another worker is writing.
unsafe impl Sync for RawSlabs {}

fn raw_slabs(slabs: &mut Slabs<'_>) -> RawSlabs {
    RawSlabs {
        positions: slabs.positions.as_mut_ptr(),
        velocities: slabs.velocities.as_mut().map(|slice| slice.as_mut_ptr()),
        forces: slabs.forces.as_mut().map(|slice| slice.as_mut_ptr()),
        energies: slabs.energies.as_mut().map(|slice| slice.as_mut_ptr()),
        charges: slabs.charges.as_mut().map(|slice| slice.as_mut_ptr()),
        spins: slabs.spins.as_mut().map(|slice| slice.as_mut_ptr()),
        magmoms: slabs.magmoms.as_mut().map(|slice| slice.as_mut_ptr()),
        displacements: slabs.displacements.as_mut().map(|slice| slice.as_mut_ptr()),
        spreads: slabs.spreads.as_mut().map(|slice| slice.as_mut_ptr()),
    }
}

/// `slabs` must be large enough for every frame. Each call uses one frame's range.
unsafe fn frame_slabs(raw: &RawSlabs, frame: usize, n_atoms: usize) -> Slabs<'static> {
    let stride3 = n_atoms.saturating_mul(3);
    let at3 = frame.saturating_mul(stride3);
    let at1 = frame.saturating_mul(n_atoms);
    unsafe {
        Slabs {
            positions: std::slice::from_raw_parts_mut(raw.positions.add(at3), stride3),
            velocities: raw
                .velocities
                .map(|ptr| std::slice::from_raw_parts_mut(ptr.add(at3), stride3)),
            forces: raw
                .forces
                .map(|ptr| std::slice::from_raw_parts_mut(ptr.add(at3), stride3)),
            energies: raw
                .energies
                .map(|ptr| std::slice::from_raw_parts_mut(ptr.add(at1), n_atoms)),
            charges: raw
                .charges
                .map(|ptr| std::slice::from_raw_parts_mut(ptr.add(at1), n_atoms)),
            spins: raw
                .spins
                .map(|ptr| std::slice::from_raw_parts_mut(ptr.add(at1), n_atoms)),
            magmoms: raw
                .magmoms
                .map(|ptr| std::slice::from_raw_parts_mut(ptr.add(at3), stride3)),
            displacements: raw
                .displacements
                .map(|ptr| std::slice::from_raw_parts_mut(ptr.add(at3), stride3)),
            spreads: raw
                .spreads
                .map(|ptr| std::slice::from_raw_parts_mut(ptr.add(at3), stride3)),
        }
    }
}

fn note_worker(note: Option<&std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>>) {
    let Some(note) = note else {
        return;
    };
    std::thread_local! {
        static SEEN: std::cell::Cell<*const ()> = const { std::cell::Cell::new(std::ptr::null()) };
    }
    let key = note as *const _ as *const ();
    SEEN.with(|seen| {
        if seen.get() == key {
            return;
        }
        seen.set(key);
        if let Ok(mut guard) = note.lock() {
            guard.insert(std::thread::current().id());
        }
    });
}

#[derive(Copy, Clone)]
struct TilePtrs {
    positions: *mut f64,
    velocities: Option<*mut f64>,
    forces: Option<*mut f64>,
    magmoms: Option<*mut f64>,
    displacements: Option<*mut f64>,
    spreads: Option<*mut f64>,
    energies: Option<*mut f64>,
    charges: Option<*mut f64>,
    spins: Option<*mut f64>,
}

// SAFETY: `paint_tile` copies these pointers and writes only its
// `start..end` frames. That range does not overlap another worker,
// and the slabs outlive the join.
unsafe impl Send for TilePtrs {}

// SAFETY: same partition as `Send`. Workers do not read a frame
// another worker is writing.
unsafe impl Sync for TilePtrs {}

fn paint_tile(
    ptrs: TilePtrs,
    stride3: usize,
    n_atoms: usize,
    pos: &[f64],
    vel: Option<&[f64]>,
    force: Option<&[f64]>,
    mag: Option<&[f64]>,
    disp: Option<&[f64]>,
    spread: Option<&[f64]>,
    energy: Option<&[f64]>,
    charge: Option<&[f64]>,
    spin: Option<&[f64]>,
    start: usize,
    end: usize,
    note: Option<&std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>>,
) {
    note_worker(note);
    paint_frames(ptrs.positions, stride3, pos, start, end);
    if let (Some(dest), Some(src)) = (ptrs.velocities, vel) {
        paint_frames(dest, stride3, src, start, end);
    }
    if let (Some(dest), Some(src)) = (ptrs.forces, force) {
        paint_frames(dest, stride3, src, start, end);
    }
    if let (Some(dest), Some(src)) = (ptrs.magmoms, mag) {
        paint_frames(dest, stride3, src, start, end);
    }
    if let (Some(dest), Some(src)) = (ptrs.displacements, disp) {
        paint_frames(dest, stride3, src, start, end);
    }
    if let (Some(dest), Some(src)) = (ptrs.spreads, spread) {
        paint_frames(dest, stride3, src, start, end);
    }
    if let (Some(dest), Some(src)) = (ptrs.energies, energy) {
        paint_frames(dest, n_atoms, src, start, end);
    }
    if let (Some(dest), Some(src)) = (ptrs.charges, charge) {
        paint_frames(dest, n_atoms, src, start, end);
    }
    if let (Some(dest), Some(src)) = (ptrs.spins, spin) {
        paint_frames(dest, n_atoms, src, start, end);
    }
}

fn paint_frames(dest: *mut f64, stride: usize, src: &[f64], start: usize, end: usize) {
    for frame in start..end {
        let at = frame.saturating_mul(stride);
        unsafe {
            std::slice::from_raw_parts_mut(dest.add(at), stride).copy_from_slice(src);
        }
    }
}

fn tile_repeated(
    bytes: &[u8],
    offsets: &[usize],
    frames_end: usize,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: usize,
    slabs: &mut Slabs<'_>,
    note: Option<&std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>>,
) -> Result<Option<Columns>, ()> {
    let Some(span) = repeated_span(bytes, threads) else {
        return Ok(None);
    };
    if n_frames < 2 || bytes.len() / span != n_frames || frames_end < span.saturating_mul(n_frames)
    {
        return Ok(None);
    }
    if offsets.len() != n_frames
        || offsets
            .iter()
            .enumerate()
            .any(|(frame, offset)| *offset != frame.saturating_mul(span))
    {
        return Ok(None);
    }
    let stride3 = n_atoms.saturating_mul(3);
    let mut pos = vec![0.0; stride3];
    let mut vel = sections.velocities.then(|| vec![0.0; stride3]);
    let mut force = sections.forces.then(|| vec![0.0; stride3]);
    let mut mag = sections.magmoms.then(|| vec![0.0; stride3]);
    let mut disp = sections.displacements.then(|| vec![0.0; stride3]);
    let mut spread = sections.spreads.then(|| vec![0.0; stride3]);
    let mut energy = sections.energies.then(|| vec![0.0; n_atoms]);
    let mut charge = sections.charges.then(|| vec![0.0; n_atoms]);
    let mut spin = sections.spins.then(|| vec![0.0; n_atoms]);
    let piece = {
        let mut one = Slabs {
            positions: &mut pos,
            velocities: vel.as_deref_mut(),
            forces: force.as_deref_mut(),
            energies: energy.as_deref_mut(),
            charges: charge.as_deref_mut(),
            spins: spin.as_deref_mut(),
            magmoms: mag.as_deref_mut(),
            displacements: disp.as_deref_mut(),
            spreads: spread.as_deref_mut(),
        };
        parse_piece(&bytes[..span], n_atoms, sections, &mut one)?
    };
    let workers = threads.min(n_frames).max(2);
    let chunk = n_frames.div_ceil(workers);
    let ptrs = TilePtrs {
        positions: slabs.positions.as_mut_ptr(),
        velocities: slabs.velocities.as_mut().map(|slice| slice.as_mut_ptr()),
        forces: slabs.forces.as_mut().map(|slice| slice.as_mut_ptr()),
        magmoms: slabs.magmoms.as_mut().map(|slice| slice.as_mut_ptr()),
        displacements: slabs.displacements.as_mut().map(|slice| slice.as_mut_ptr()),
        spreads: slabs.spreads.as_mut().map(|slice| slice.as_mut_ptr()),
        energies: slabs.energies.as_mut().map(|slice| slice.as_mut_ptr()),
        charges: slabs.charges.as_mut().map(|slice| slice.as_mut_ptr()),
        spins: slabs.spins.as_mut().map(|slice| slice.as_mut_ptr()),
    };
    let vel_src = vel.as_deref();
    let force_src = force.as_deref();
    let mag_src = mag.as_deref();
    let disp_src = disp.as_deref();
    let spread_src = spread.as_deref();
    let energy_src = energy.as_deref();
    let charge_src = charge.as_deref();
    let spin_src = spin.as_deref();
    #[cfg(feature = "parallel")]
    {
        crate::parser::on_pool(workers, || {
            use rayon::prelude::*;
            (0..workers).into_par_iter().for_each(|worker| {
                let start = worker * chunk;
                let end = (start + chunk).min(n_frames);
                paint_tile(
                    ptrs, stride3, n_atoms, &pos, vel_src, force_src, mag_src, disp_src,
                    spread_src, energy_src, charge_src, spin_src, start, end, note,
                );
            });
        });
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = (workers, chunk);
        paint_tile(
            ptrs, stride3, n_atoms, &pos, vel_src, force_src, mag_src, disp_src, spread_src,
            energy_src, charge_src, spin_src, 0, n_frames, note,
        );
    }
    let pieces = vec![piece; n_frames];
    Ok(Some(merge_pieces(pieces, n_frames, n_atoms)?))
}

fn fill_threaded(
    bytes: &[u8],
    offsets: &[usize],
    frames_end: usize,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: usize,
    mut slabs: Slabs<'_>,
    note: Option<&std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>>,
) -> Result<Columns, ()> {
    slabs_cover(&slabs, n_frames, n_atoms, sections)?;
    if let Ok(columns) = fill_shared(
        bytes, offsets, frames_end, n_frames, n_atoms, sections, threads, &mut slabs, note,
    ) {
        return Ok(columns);
    }
    let stride3 = n_atoms.saturating_mul(3);
    let need3 = n_frames.saturating_mul(stride3);
    let need1 = n_frames.saturating_mul(n_atoms);
    if slabs.positions.len() < need3 {
        return Err(());
    }
    if slabs
        .velocities
        .as_ref()
        .is_some_and(|slice| slice.len() < need3)
        || slabs
            .forces
            .as_ref()
            .is_some_and(|slice| slice.len() < need3)
        || slabs
            .magmoms
            .as_ref()
            .is_some_and(|slice| slice.len() < need3)
        || slabs
            .displacements
            .as_ref()
            .is_some_and(|slice| slice.len() < need3)
        || slabs
            .spreads
            .as_ref()
            .is_some_and(|slice| slice.len() < need3)
        || slabs
            .energies
            .as_ref()
            .is_some_and(|slice| slice.len() < need1)
        || slabs
            .charges
            .as_ref()
            .is_some_and(|slice| slice.len() < need1)
        || slabs
            .spins
            .as_ref()
            .is_some_and(|slice| slice.len() < need1)
    {
        return Err(());
    }
    if let Ok(columns) = try_fill_fast(
        bytes, offsets, frames_end, n_frames, n_atoms, sections, threads, &mut slabs, note,
    ) {
        return Ok(columns);
    }
    if let Some(columns) = tile_repeated(
        bytes, offsets, frames_end, n_frames, n_atoms, sections, threads, &mut slabs, note,
    )? {
        return Ok(columns);
    }
    let raw = raw_slabs(&mut slabs);
    let pieces = fill_pieces(
        bytes, offsets, frames_end, n_frames, n_atoms, sections, threads, &raw, note,
    )?;
    merge_pieces(pieces, n_frames, n_atoms)
}

#[cfg(feature = "parallel")]
fn fill_pieces(
    bytes: &[u8],
    offsets: &[usize],
    frames_end: usize,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    threads: usize,
    raw: &RawSlabs,
    note: Option<&std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>>,
) -> Result<Vec<Piece>, ()> {
    let workers = threads.min(n_frames).max(2);
    let chunk = n_frames.div_ceil(workers);
    crate::parser::on_pool(workers, || {
        use rayon::prelude::*;
        let groups: Result<Vec<Vec<Piece>>, ()> = (0..workers)
            .into_par_iter()
            .map(|worker| {
                note_worker(note);
                let start = worker * chunk;
                let end = (start + chunk).min(n_frames);
                fill_worker_range(
                    bytes, offsets, frames_end, start, end, n_atoms, sections, raw,
                )
            })
            .collect();
        groups.map(|groups| groups.into_iter().flatten().collect())
    })
}

fn fill_worker_range(
    bytes: &[u8],
    offsets: &[usize],
    frames_end: usize,
    start: usize,
    end: usize,
    n_atoms: usize,
    sections: SectionFlags,
    raw: &RawSlabs,
) -> Result<Vec<Piece>, ()> {
    if start >= end {
        return Ok(Vec::new());
    }
    let range_start = *offsets.get(start).ok_or(())?;
    let range_end = if end == offsets.len() {
        frames_end
    } else {
        *offsets.get(end).ok_or(())?
    };
    if range_start > range_end || range_end > bytes.len() {
        return Err(());
    }
    let mut it = ConFrameIterator::from_bytes(&bytes[range_start..range_end]);
    let mut pieces = Vec::with_capacity(end - start);
    for frame in start..end {
        let parsed = match it.next() {
            Some(Ok(frame)) => frame,
            _ => return Err(()),
        };
        let mut dest = unsafe { frame_slabs(raw, frame, n_atoms) };
        pieces.push(piece_from_frame(&parsed, n_atoms, sections, &mut dest)?);
    }
    Ok(pieces)
}

#[cfg(not(feature = "parallel"))]
fn fill_pieces(
    bytes: &[u8],
    offsets: &[usize],
    frames_end: usize,
    n_frames: usize,
    n_atoms: usize,
    sections: SectionFlags,
    _threads: usize,
    raw: &RawSlabs,
    note: Option<&std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>>,
) -> Result<Vec<Piece>, ()> {
    note_worker(note);
    fill_worker_range(
        bytes, offsets, frames_end, 0, n_frames, n_atoms, sections, raw,
    )
}

fn hash_touch_frame(
    index: u64,
    boxl: [f64; 3],
    symbols: impl Iterator<Item = impl AsRef<str>>,
    coords: &[f64],
) -> u64 {
    fn mix(hash: u64, value: u64) -> u64 {
        hash.wrapping_mul(0x9E3779B185EBCA87) ^ value
    }
    let mut hash = index;
    for value in boxl {
        hash = mix(hash, value.to_bits());
    }
    for symbol in symbols {
        let symbol = symbol.as_ref();
        hash = mix(hash, symbol.len() as u64);
        for byte in symbol.as_bytes() {
            hash = mix(hash, u64::from(*byte));
        }
    }
    for value in coords {
        hash = mix(hash, value.to_bits());
    }
    hash
}

impl Columns {
    fn slot(&self, frame: usize, atom: usize) -> usize {
        if self.identity_shared {
            atom
        } else {
            frame * self.n_atoms + atom
        }
    }

    pub fn symbol_at(&self, frame: usize, atom: usize) -> &str {
        let index = self.sym_index[self.slot(frame, atom)] as usize;
        self.symbols[index].as_ref()
    }

    pub fn flag_at(&self, frame: usize, atom: usize) -> [bool; 3] {
        let mask = self.flags[self.slot(frame, atom)];
        [mask & 1 != 0, mask & 2 != 0, mask & 4 != 0]
    }

    pub fn id_at(&self, frame: usize, atom: usize) -> u64 {
        self.ids[self.slot(frame, atom)]
    }

    /// XOR of each frame's index, box lengths, symbols, and coordinates.
    pub fn touch_checksum(&self, positions: &[f64]) -> u64 {
        let stride = self.n_atoms.saturating_mul(3);
        let mut acc = 0u64;
        for frame in 0..self.n_frames {
            let start = frame * stride;
            let coords = &positions[start..start + stride];
            let symbols = (0..self.n_atoms).map(|atom| self.symbol_at(frame, atom));
            let header = &self.headers[self.header_index[frame] as usize];
            acc ^= hash_touch_frame(frame as u64, header.boxl, symbols, coords);
        }
        acc
    }
}

#[cfg(test)]
fn distinct_copies(src: &[u8], n: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len().saturating_mul(n));
    for index in 0..n {
        if index == 0 {
            out.extend_from_slice(src);
        } else {
            out.extend(perturb_copy(src, index));
        }
    }
    out
}

#[cfg(test)]
fn perturb_copy(src: &[u8], index: usize) -> Vec<u8> {
    let text = std::str::from_utf8(src).expect("fixture");
    let marker = "Coordinates of Component";
    let at = text.find(marker).expect("coordinates");
    let line_start = text[at..].find('\n').expect("line") + at + 1;
    let line_end = text[line_start..]
        .find('\n')
        .unwrap_or(text.len() - line_start)
        + line_start;
    let line = &text[line_start..line_end];
    let mut parts: Vec<String> = line.split_whitespace().map(str::to_string).collect();
    let value: f64 = parts[0].parse().expect("x");
    parts[0] = format!("{}", value + index as f64 * 1e-6);
    let mut frame = String::new();
    frame.push_str(&text[..line_start]);
    frame.push_str(&parts.join(" "));
    frame.push_str(&text[line_end..]);
    frame.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iterators::read_all_frames;
    use std::path::Path;

    fn empty_slabs(positions: &mut [f64]) -> Slabs<'_> {
        Slabs {
            positions,
            velocities: None,
            forces: None,
            energies: None,
            charges: None,
            spins: None,
            magmoms: None,
            displacements: None,
            spreads: None,
        }
    }

    #[test]
    fn line_buffer_keeps_one_chunk() {
        let text = "0.123456 0.500000 -0.250000 0 17\n".repeat(4 * READ_CHUNK / 33);
        let mut lines = LineIn::new(text.as_bytes(), Some(text.len() as u64));
        let mut line = Vec::new();
        let mut count = 0usize;
        while lines.next_line(&mut line).expect("line").is_some() {
            assert_eq!(line, &text.as_bytes()[..32]);
            assert_eq!(lines.buf.capacity(), READ_CHUNK);
            count += 1;
        }
        assert_eq!(count, 4 * READ_CHUNK / 33);
    }

    #[test]
    fn plain_con_columns_match_the_frame_reader() {
        let path = Path::new("resources/test/tiny_multi_cuh2.con");
        let layout = layout_path(path).expect("layout");
        assert_eq!(layout.n_frames, 2);
        assert_eq!(layout.n_atoms, 4);
        assert!(!layout.sections.velocities);
        let mut positions = vec![0.0; layout.n_frames * layout.n_atoms * 3];
        let columns = fill_path(
            path,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            empty_slabs(&mut positions),
        )
        .unwrap();
        assert!(columns.identity_shared);
        assert_eq!(columns.ids.len(), layout.n_atoms);
        let frames = read_all_frames(path).unwrap();
        assert_eq!(frames.len(), columns.n_frames);
        for (index, frame) in frames.iter().enumerate() {
            let header = &columns.headers[columns.header_index[index] as usize];
            assert_eq!(frame.header.boxl, header.boxl);
            for (atom_index, atom) in frame.atom_data.iter().enumerate() {
                assert_eq!(atom.symbol.as_ref(), columns.symbol_at(index, atom_index));
                assert_eq!(atom.fixed(), columns.flag_at(index, atom_index));
                assert_eq!(atom.atom_id, columns.id_at(index, atom_index));
                let at = (index * columns.n_atoms + atom_index) * 3;
                let xyz = frame.xyz_at(atom_index);
                assert_eq!(positions[at], xyz[0]);
                assert_eq!(positions[at + 1], xyz[1]);
                assert_eq!(positions[at + 2], xyz[2]);
            }
        }
    }

    #[test]
    fn the_first_frame_is_emitted_before_the_rest_of_the_file() {
        let one = std::fs::read("resources/test/tiny_cuh2.con").unwrap();
        let mut bytes = Vec::new();
        for _ in 0..50 {
            bytes.extend_from_slice(&one);
        }
        let seen = std::rc::Rc::new(std::cell::Cell::new(0usize));
        struct Track<'a> {
            bytes: &'a [u8],
            pos: usize,
            seen: std::rc::Rc<std::cell::Cell<usize>>,
        }
        impl Read for Track<'_> {
            fn read(&mut self, dest: &mut [u8]) -> std::io::Result<usize> {
                let n = (self.bytes.len() - self.pos).min(dest.len());
                dest[..n].copy_from_slice(&self.bytes[self.pos..self.pos + n]);
                self.pos += n;
                if self.pos > self.seen.get() {
                    self.seen.set(self.pos);
                }
                Ok(n)
            }
        }
        let mut first_at = None;
        for_each_frame(
            Track {
                bytes: &bytes,
                pos: 0,
                seen: std::rc::Rc::clone(&seen),
            },
            |_| {
                if first_at.is_none() {
                    first_at = Some(seen.get());
                }
                Ok(())
            },
        )
        .unwrap();
        let at = first_at.expect("frame");
        assert!(
            at <= READ_CHUNK * 2,
            "first frame after reading {at} of {} bytes",
            bytes.len()
        );
    }

    #[test]
    fn repeated_tiny_frames_fill() {
        let src = std::fs::read("resources/test/tiny_cuh2.con").unwrap();
        let bytes = super::distinct_copies(&src, 50);
        let layout = layout_bytes(&bytes).expect("layout");
        assert_eq!(layout.n_frames, 50, "frames");
        assert_eq!(layout.n_atoms, 4);
        let mut positions = vec![0.0; layout.n_frames * layout.n_atoms * 3];
        let columns = fill_bytes(
            &bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            empty_slabs(&mut positions),
        )
        .unwrap();
        assert_eq!(columns.headers.len(), 1, "distinct headers");
        assert!(columns.identity_shared);
        assert_eq!(columns.flags.len(), 4);
    }

    #[test]
    fn a_velocity_file_fills_the_velocity_slab() {
        let path = Path::new("resources/test/tiny_multi_cuh2.convel");
        let layout = layout_path(path).expect("layout");
        assert!(layout.sections.velocities);
        assert!(!layout.sections.forces);
        let n = layout.n_frames * layout.n_atoms * 3;
        let mut positions = vec![0.0; n];
        let mut velocities = vec![0.0; n];
        let mut slabs = empty_slabs(&mut positions);
        slabs.velocities = Some(&mut velocities);
        let columns = fill_path(
            path,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            slabs,
        )
        .unwrap();
        let frames = read_all_frames(path).unwrap();
        for (index, frame) in frames.iter().enumerate() {
            for (atom_index, atom) in frame.atom_data.iter().enumerate() {
                let at = (index * columns.n_atoms + atom_index) * 3;
                let vel = atom.velocity().expect("velocity");
                assert_eq!(velocities[at], vel[0]);
                assert_eq!(velocities[at + 1], vel[1]);
                assert_eq!(velocities[at + 2], vel[2]);
            }
        }
    }

    #[test]
    fn a_force_file_fills_the_force_slab() {
        let path = Path::new("resources/test/tiny_cuh2_forces.con");
        let layout = layout_path(path).expect("layout");
        assert!(layout.sections.forces);
        assert!(!layout.sections.velocities);
        let n = layout.n_frames * layout.n_atoms * 3;
        let mut positions = vec![0.0; n];
        let mut forces = vec![0.0; n];
        let mut slabs = empty_slabs(&mut positions);
        slabs.forces = Some(&mut forces);
        fill_path(
            path,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            slabs,
        )
        .unwrap();
        let frames = read_all_frames(path).unwrap();
        let atom = &frames[0].atom_data[0];
        let force = atom.force().expect("force");
        assert_eq!(forces[0], force[0]);
        assert_eq!(forces[1], force[1]);
        assert_eq!(forces[2], force[2]);
    }

    fn two_copies_with_second_patched(patch: u8, from_end: usize) -> Vec<u8> {
        let src = std::fs::read("resources/test/tiny_cuh2.con").unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&src);
        bytes.extend_from_slice(&src);
        let marker = b"6.97529999999999539 7    0";
        let mut hits = Vec::new();
        let mut start = 0usize;
        while let Some(pos) = bytes[start..]
            .windows(marker.len())
            .position(|window| window == marker)
        {
            hits.push(start + pos);
            start += pos + marker.len();
        }
        assert!(hits.len() >= 2, "marker hits {}", hits.len());
        let at = hits[1] + marker.len() - from_end;
        bytes[at] = patch;
        bytes
    }

    fn fill_copies(bytes: &[u8]) -> Columns {
        let layout = layout_bytes(bytes).expect("layout");
        let mut positions = vec![0.0; layout.n_frames * layout.n_atoms * 3];
        fill_bytes(
            bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            empty_slabs(&mut positions),
        )
        .expect("fill")
    }

    #[test]
    fn a_later_frame_with_a_new_id_expands_identity() {
        // The id is the last byte of `7    0`.
        let bytes = two_copies_with_second_patched(b'9', 1);
        let columns = fill_copies(&bytes);
        assert!(!columns.identity_shared);
        assert_eq!(columns.ids.len(), columns.n_frames * columns.n_atoms);
        assert_eq!(columns.flags.len(), columns.ids.len());
        assert_eq!(columns.ids[0], 0);
        assert_eq!(columns.ids[columns.n_atoms], 9);
    }

    #[test]
    fn a_later_frame_with_a_new_flag_expands_identity() {
        // The fixed mask is the `7` six bytes before the end of `7    0`.
        let bytes = two_copies_with_second_patched(b'0', 6);
        let columns = fill_copies(&bytes);
        assert!(!columns.identity_shared);
        assert_eq!(columns.flags.len(), columns.n_frames * columns.n_atoms);
        assert_eq!(columns.flags[0], 7);
        assert_eq!(columns.flags[columns.n_atoms], 0);
    }

    #[test]
    fn a_changed_atom_count_refuses_the_column_fill() {
        let text = "\
Frame
one
8.0 8.0 4.0
90.0 90.0 90.0
0 0
0 0
1
2
63.546
Cu
Coordinates of Component 1
0.0 0.0 0.0 0 0
1.0 0.0 0.0 0 1
Frame
two
8.0 8.0 4.0
90.0 90.0 90.0
0 0
0 0
1
1
63.546
Cu
Coordinates of Component 1
2.0 0.0 0.0 0 0
";
        let bytes = text.as_bytes();
        let layout = layout_bytes(bytes).expect("first frame still sets the shape");
        assert_eq!(layout.n_frames, 2);
        assert_eq!(layout.n_atoms, 2);
        let mut positions = vec![42.0; layout.n_frames * layout.n_atoms * 3];
        let filled = fill_bytes(
            bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            empty_slabs(&mut positions),
        );
        assert!(filled.is_err());
        assert!(positions.iter().all(|value| *value == 42.0));
    }

    fn fill_both(bytes: &[u8]) -> (Columns, Vec<f64>, Columns, Vec<f64>, Vec<f64>, Vec<f64>) {
        let layout = layout_bytes(bytes).expect("layout");
        assert_eq!(layout.frame_offsets.len(), layout.n_frames);
        if layout.n_frames > 0 {
            assert!(layout.frame_offsets[0] <= layout.frames_end);
            assert!(layout.frames_end <= bytes.len());
        }
        let n3 = layout.n_frames * layout.n_atoms * 3;
        let mut serial_pos = vec![0.0; n3];
        let mut serial_extra = vec![0.0; n3];
        let mut serial_slabs = empty_slabs(&mut serial_pos);
        if layout.sections.velocities {
            serial_slabs.velocities = Some(serial_extra.as_mut_slice());
        } else if layout.sections.forces {
            serial_slabs.forces = Some(serial_extra.as_mut_slice());
        }
        let serial = fill_bytes(
            bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            serial_slabs,
        )
        .expect("serial");
        let mut thread_pos = vec![0.0; n3];
        let mut thread_extra = vec![0.0; n3];
        let mut thread_slabs = empty_slabs(&mut thread_pos);
        if layout.sections.velocities {
            thread_slabs.velocities = Some(thread_extra.as_mut_slice());
        } else if layout.sections.forces {
            thread_slabs.forces = Some(thread_extra.as_mut_slice());
        }
        let threaded = fill_bytes_threaded(
            bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            8,
            &layout.frame_offsets,
            layout.frames_end,
            thread_slabs,
        )
        .expect("threaded");
        (
            serial,
            serial_extra,
            threaded,
            thread_pos,
            thread_extra,
            serial_pos,
        )
    }

    fn assert_same_columns(bytes: &[u8]) {
        let (serial, serial_extra, threaded, thread_pos, thread_extra, serial_pos) =
            fill_both(bytes);
        assert_eq!(serial.n_frames, threaded.n_frames);
        assert_eq!(serial.n_atoms, threaded.n_atoms);
        assert_eq!(serial.identity_shared, threaded.identity_shared);
        assert_eq!(serial.flags, threaded.flags);
        assert_eq!(serial.ids, threaded.ids);
        assert_eq!(serial_pos, thread_pos);
        assert_eq!(serial_extra, thread_extra);
        for frame in 0..serial.n_frames {
            assert_eq!(
                serial.headers[serial.header_index[frame] as usize].boxl,
                threaded.headers[threaded.header_index[frame] as usize].boxl
            );
            for atom in 0..serial.n_atoms {
                assert_eq!(
                    serial.symbol_at(frame, atom),
                    threaded.symbol_at(frame, atom)
                );
            }
        }
        assert_eq!(
            serial.touch_checksum(&serial_pos),
            threaded.touch_checksum(&thread_pos)
        );
    }

    #[test]
    fn threaded_fill_matches_the_serial_fill() {
        for name in [
            "resources/test/tiny_cuh2.con",
            "resources/test/tiny_multi_cuh2.con",
            "resources/test/tiny_multi_cuh2.convel",
            "resources/test/tiny_cuh2_forces.con",
        ] {
            let src = std::fs::read(name).unwrap();
            assert_same_columns(&super::distinct_copies(&src, 6));
        }
        let patched = two_copies_with_second_patched(b'9', 1);
        assert_same_columns(&patched);
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn threaded_fill_runs_on_several_workers() {
        let src = std::fs::read("resources/test/cuh2.con").unwrap();
        let bytes = super::distinct_copies(&src, 400);
        let layout = layout_bytes(&bytes).expect("layout");
        let indexed = layout_indexed(&bytes, 8).expect("indexed");
        assert_eq!(indexed.n_frames, 400);
        assert_eq!(indexed.frame_offsets, layout.frame_offsets);
        assert_eq!(indexed.n_atoms, layout.n_atoms);
        assert_eq!(indexed.sections, layout.sections);
        let n3 = indexed.n_frames * indexed.n_atoms * 3;
        let note = std::sync::Mutex::new(std::collections::HashSet::new());
        let mut once = vec![0.0; n3];
        fill_threaded(
            &bytes,
            &layout.frame_offsets,
            layout.frames_end,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            8,
            empty_slabs(&mut once),
            Some(&note),
        )
        .expect("noted fill");
        let workers = note.lock().expect("workers").len();
        assert!(
            workers >= 2,
            "8 workers were asked and {workers} distinct threads ran the real fill"
        );
        let layout = layout_bytes(&bytes).expect("layout");
        let mut positions = vec![0.0; layout.n_frames * layout.n_atoms * 3];
        fill_bytes_threaded(
            &bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            8,
            &layout.frame_offsets,
            layout.frames_end,
            empty_slabs(&mut positions),
        )
        .expect("fill");
        let stride = layout.n_atoms * 3;
        assert_ne!(
            positions[..3],
            positions[stride..stride + 3],
            "distinct frames were copied from the first frame"
        );
    }

    #[test]
    fn a_plain_path_reads_each_distinct_frame() {
        let src = std::fs::read("resources/test/cuh2.con").unwrap();
        let bytes = super::distinct_copies(&src, 4);
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "readcon-distinct-{}-{}.con",
            std::process::id(),
            bytes.len()
        ));
        std::fs::write(&path, &bytes).unwrap();
        let layout = layout_path(&path).expect("layout");
        let n3 = layout.n_frames * layout.n_atoms * 3;
        let mut from_path = vec![0.0; n3];
        fill_path_threaded(
            &path,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            2,
            &layout.frame_offsets,
            layout.frames_end,
            empty_slabs(&mut from_path),
        )
        .expect("path");
        let mut from_bytes = vec![0.0; n3];
        fill_bytes(
            &bytes,
            layout.n_frames,
            layout.n_atoms,
            layout.sections,
            empty_slabs(&mut from_bytes),
        )
        .expect("bytes");
        assert_eq!(from_path, from_bytes);
        let stride = layout.n_atoms * 3;
        assert_ne!(from_path[..3], from_path[stride..stride + 3]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn stream_matches_every_thread_count() {
        for name in ["cuh2.con", "tiny_cuh2.convel", "tiny_cuh2_forces.con"] {
            let src = std::fs::read(format!("resources/test/{name}")).unwrap();
            let bytes = super::distinct_copies(&src, 8);
            let path = std::env::temp_dir().join(format!(
                "readcon-threads-{}-{}",
                std::process::id(),
                name.replace('.', "-")
            ));
            std::fs::write(&path, &bytes).unwrap();
            let layout = layout_path(&path).expect(name);
            let n3 = layout.n_frames * layout.n_atoms * 3;
            let mut base_pos = vec![0.0; n3];
            let mut base_vel = vec![0.0; n3];
            let mut base_frc = vec![0.0; n3];
            let base = fill_path(
                &path,
                layout.n_frames,
                layout.n_atoms,
                layout.sections,
                Slabs {
                    positions: &mut base_pos,
                    velocities: layout
                        .sections
                        .velocities
                        .then_some(base_vel.as_mut_slice()),
                    forces: layout.sections.forces.then_some(base_frc.as_mut_slice()),
                    energies: None,
                    charges: None,
                    spins: None,
                    magmoms: None,
                    displacements: None,
                    spreads: None,
                },
            )
            .expect(name);
            for threads in [2usize, 4, 8] {
                let mut pos = vec![0.0; n3];
                let mut vel = vec![0.0; n3];
                let mut frc = vec![0.0; n3];
                let got = fill_bytes_threaded(
                    &bytes,
                    layout.n_frames,
                    layout.n_atoms,
                    layout.sections,
                    threads,
                    &layout.frame_offsets,
                    layout.frames_end,
                    Slabs {
                        positions: &mut pos,
                        velocities: layout.sections.velocities.then_some(vel.as_mut_slice()),
                        forces: layout.sections.forces.then_some(frc.as_mut_slice()),
                        energies: None,
                        charges: None,
                        spins: None,
                        magmoms: None,
                        displacements: None,
                        spreads: None,
                    },
                )
                .unwrap_or_else(|_| panic!("{name} at {threads}"));
                assert_eq!(pos, base_pos, "{name} positions at {threads}");
                assert_eq!(vel, base_vel, "{name} velocities at {threads}");
                assert_eq!(frc, base_frc, "{name} forces at {threads}");
                assert_eq!(got.ids, base.ids, "{name} ids at {threads}");
                assert_eq!(got.flags, base.flags, "{name} flags at {threads}");
            }
            let _ = std::fs::remove_file(&path);
        }
    }

    #[test]
    fn section_slabs_match_the_frame_reader() {
        for name in [
            "resources/test/tiny_cuh2.con",
            "resources/test/tiny_multi_cuh2.con",
            "resources/test/tiny_cuh2.convel",
            "resources/test/tiny_multi_cuh2.convel",
            "resources/test/tiny_cuh2_forces.con",
        ] {
            let bytes = std::fs::read(name).unwrap_or_else(|_| panic!("{name}"));
            assert_matches_frames(&bytes, name);
            let copies = super::distinct_copies(&bytes, 4);
            assert_matches_frames(&copies, name);
        }
    }

    fn assert_matches_frames(bytes: &[u8], name: &str) {
        let layout = layout_bytes(bytes).unwrap_or_else(|_| panic!("{name} layout"));
        let (serial_pos, serial_vel, serial_frc, columns) = fill_sections(bytes, &layout, 1);
        let frames = crate::iterators::ConFrameIterator::from_bytes(bytes)
            .collect::<Result<Vec<_>, _>>()
            .unwrap_or_else(|_| panic!("{name} frames"));
        assert_eq!(frames.len(), columns.n_frames, "{name} frames");
        compare_frames(
            name,
            &columns,
            &frames,
            &serial_pos,
            &serial_vel,
            &serial_frc,
            &layout.sections,
        );
        if layout.n_frames >= 2 {
            let (thread_pos, thread_vel, thread_frc, threaded) = fill_sections(bytes, &layout, 4);
            assert_eq!(threaded.ids, columns.ids, "{name} ids");
            assert_eq!(threaded.flags, columns.flags, "{name} flags");
            assert_eq!(thread_pos, serial_pos, "{name} positions");
            assert_eq!(thread_vel, serial_vel, "{name} velocities");
            assert_eq!(thread_frc, serial_frc, "{name} forces");
            compare_frames(
                name,
                &threaded,
                &frames,
                &thread_pos,
                &thread_vel,
                &thread_frc,
                &layout.sections,
            );
        }
    }

    fn fill_sections(
        bytes: &[u8],
        layout: &Layout,
        threads: usize,
    ) -> (Vec<f64>, Vec<f64>, Vec<f64>, Columns) {
        let n3 = layout.n_frames * layout.n_atoms * 3;
        let mut positions = vec![0.0; n3];
        let mut velocities = vec![0.0; n3];
        let mut forces = vec![0.0; n3];
        let slabs = Slabs {
            positions: &mut positions,
            velocities: layout
                .sections
                .velocities
                .then_some(velocities.as_mut_slice()),
            forces: layout.sections.forces.then_some(forces.as_mut_slice()),
            energies: None,
            charges: None,
            spins: None,
            magmoms: None,
            displacements: None,
            spreads: None,
        };
        let columns = if threads < 2 {
            fill_bytes(
                bytes,
                layout.n_frames,
                layout.n_atoms,
                layout.sections,
                slabs,
            )
        } else {
            fill_bytes_threaded(
                bytes,
                layout.n_frames,
                layout.n_atoms,
                layout.sections,
                threads,
                &layout.frame_offsets,
                layout.frames_end,
                slabs,
            )
        }
        .expect("fill");
        (positions, velocities, forces, columns)
    }

    fn compare_frames(
        name: &str,
        columns: &Columns,
        frames: &[crate::types::ConFrame],
        positions: &[f64],
        velocities: &[f64],
        forces: &[f64],
        sections: &SectionFlags,
    ) {
        for (index, frame) in frames.iter().enumerate() {
            let header = &columns.headers[columns.header_index[index] as usize];
            assert_eq!(frame.header.boxl, header.boxl, "{name} box");
            assert_eq!(frame.header.angles, header.angles, "{name} angles");
            assert_eq!(
                frame.header.masses_per_type, header.masses_per_type,
                "{name} masses"
            );
            for atom in 0..columns.n_atoms {
                let at = (index * columns.n_atoms + atom) * 3;
                let xyz = frame.xyz_at(atom);
                assert_eq!(
                    &positions[at..at + 3],
                    &xyz,
                    "{name} position {index}:{atom}"
                );
                let item = &frame.atom_data[atom];
                assert_eq!(item.symbol.as_ref(), columns.symbol_at(index, atom));
                assert_eq!(item.fixed(), columns.flag_at(index, atom));
                assert_eq!(item.atom_id, columns.id_at(index, atom));
                if sections.velocities {
                    let vel = item.velocity().expect("velocity");
                    assert_eq!(&velocities[at..at + 3], &vel, "{name} velocity");
                }
                if sections.forces {
                    let force = item.force().expect("force");
                    assert_eq!(&forces[at..at + 3], &force, "{name} force");
                }
            }
        }
    }
}
