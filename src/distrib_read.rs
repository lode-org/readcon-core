//! Distributed read: each rank of a caller-supplied communicator parses
//! only its block of frames (see [`crate::distrib::block_range`]).
//!
//! Two modes:
//!
//! - [`ReadMode::Shared`]: every rank opens the same file (shared file
//!   system). When the frames share one byte length, every rank reads
//!   only its own span and rank 0 does not scan the rest of the file.
//!   Otherwise rank 0 loads or builds the checked `.rcidx` index, and
//!   every rank, including rank 0, then reads only its own span. No
//!   frame bytes move between ranks.
//! - [`ReadMode::Scatter`]: rank 0 reads (and decompresses) the file,
//!   scans offsets, and sends each rank its byte range with
//!   `MPI_Scatterv`. Use it for gzip/zstd input or when the file is not
//!   visible on every rank.
//!
//! [`ReadMode::Auto`] picks `Scatter` for compressed input and for a small
//! file on a filesystem that other nodes share, where one rank then does
//! every metadata operation. It picks `Shared` otherwise. Every failure is
//! collective: all ranks return an error.
//!
//! Frame ownership depends only on `(n_frames, n_ranks, rank)`, so the
//! frames of ranks `0..P` concatenated in rank order equal the serial
//! read for every `P`.

use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;

use ::mpi::datatype::Partition;
use ::mpi::traits::*;

use crate::compression::{self, Compression, FileContents};
use crate::distrib::{Comm, block_range};
use crate::frame_index::{self, FrameIndex};
use crate::fsclass::{FsClass, is_stale};
use crate::iterators::parse_frames_at_offsets;
use crate::types::ConFrame;

type BoxErr = Box<dyn std::error::Error>;

/// A frame of the collective read failed to parse on another rank.
///
/// The rank that met the failure returns a [`crate::error::LocatedParseError`]
/// for it; every other rank returns this, so callers on all ranks can tell
/// a parse failure from an I/O failure.
#[derive(Debug)]
pub struct PeerParseError;

impl std::fmt::Display for PeerParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("frame parse failed on another rank")
    }
}

impl std::error::Error for PeerParseError {}

/// How frame bytes reach each rank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ReadMode {
    Auto = 0,
    Shared = 1,
    Scatter = 2,
}

impl ReadMode {
    pub fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::Auto),
            1 => Some(Self::Shared),
            2 => Some(Self::Scatter),
            _ => None,
        }
    }
}

/// This rank's share of a distributed read.
#[derive(Debug)]
pub struct RankFrames {
    /// Global index of `frames[0]`.
    pub first: usize,
    /// Total frame count across all ranks.
    pub n_total: usize,
    pub frames: Vec<ConFrame>,
}

fn bytes_of(fc: &FileContents) -> &[u8] {
    match fc {
        FileContents::Owned(s) => s.as_bytes(),
        FileContents::Mapped(m) => m,
    }
}

/// True on every rank iff `ok` is true on every rank.
pub(crate) fn agree(comm: &Comm, ok: bool) -> bool {
    let mut all = 0i32;
    comm.raw().all_reduce_into(
        &i32::from(ok),
        &mut all,
        ::mpi::collective::SystemOperation::min(),
    );
    all == 1
}

/// `r` when it is `Ok` on every rank. Otherwise every rank returns the
/// error of the lowest rank that failed.
pub(crate) fn collective<T, E: std::fmt::Display>(
    comm: &Comm,
    r: Result<T, E>,
    what: &str,
) -> Result<T, BoxErr> {
    let mine = if r.is_ok() { comm.size() } else { comm.rank() } as u64;
    let mut failed = 0u64;
    comm.raw().all_reduce_into(
        &mine,
        &mut failed,
        ::mpi::collective::SystemOperation::min(),
    );
    let text = match r {
        Ok(value) if failed == comm.size() as u64 => return Ok(value),
        Ok(_) => String::new(),
        Err(err) => err.to_string(),
    };
    let text = comm.bcast_bytes(failed as usize, text.as_bytes());
    let text = String::from_utf8_lossy(&text);
    Err(format!("rank {failed}: {what}: {text}").into())
}

/// Largest per-rank share that is not worth a file handle on every rank.
const SMALL_SHARE: u64 = 1024 * 1024;

/// True when rank 0 alone should move a file of `total` bytes that sits on
/// a filesystem shared between nodes: each rank's share is below
/// [`SMALL_SHARE`], and the whole is below 64 of them.
pub(crate) fn one_rank_moves(total: u64, ranks: usize) -> bool {
    total < SMALL_SHARE * ranks.min(64) as u64
}

fn encode_u64s(v: &[u64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn decode_u64s(b: &[u8]) -> Vec<u64> {
    b.as_chunks::<8>()
        .0
        .iter()
        .map(|c| u64::from_le_bytes(*c))
        .collect()
}

/// Broadcast `Ok(payload)` or an error message from rank 0.
pub(crate) fn bcast_result(comm: &Comm, r: Result<Vec<u8>, String>) -> Result<Vec<u8>, BoxErr> {
    let msg = match &r {
        Ok(p) => [&[1u8][..], p].concat(),
        Err(e) => [&[0u8][..], e.as_bytes()].concat(),
    };
    let payload = if comm.rank() == 0 { &msg[..] } else { &[][..] };
    let got = comm.bcast_bytes(0, payload);
    match got.split_first() {
        Some((1, rest)) => Ok(rest.to_vec()),
        Some((_, rest)) => Err(String::from_utf8_lossy(rest).into_owned().into()),
        None => Err("empty broadcast".into()),
    }
}

/// Newlines in `bytes[..at]`.
fn newlines_before(bytes: &[u8], at: usize) -> u32 {
    let end = at.min(bytes.len());
    bytes[..end].iter().filter(|&&b| b == b'\n').count() as u32
}

/// Newlines before byte `at` of `file`.
///
/// Shared-mode ranks hold only their own span, so the file line of that
/// span is the newline count of the prefix. Every rank takes the same
/// branch: a failed prefix read is collective, like the span read.
///
/// The count reads at most [`PREFIX_COUNT_CHUNK`] bytes at a time. A
/// `Vec` of length `at` would sit beside the span the rank already
/// parsed, and the last rank's prefix is almost the whole file.
fn line_offset_before(comm: &Comm, file: &File, at: usize) -> Result<u32, BoxErr> {
    #[cfg(test)]
    note_prefix_call();
    collective(comm, count_newlines_before(file, at), "read")
}

/// Newlines in `[0, at)` of `file`, without storing that prefix.
fn count_newlines_before(file: &File, at: usize) -> std::io::Result<u32> {
    let mut buf = vec![0u8; PREFIX_COUNT_CHUNK.min(at)];
    #[cfg(test)]
    note_prefix_alloc(buf.len());
    let mut count = 0u32;
    let mut done = 0;
    while done < at {
        let n = buf.len().min(at - done);
        file.read_exact_at(&mut buf[..n], done as u64)?;
        count = count.saturating_add(newlines_before(&buf, n));
        done += n;
    }
    Ok(count)
}

/// 1-based file line of a cursor inside a frame whose first line is `frame_line`.
///
/// The iterator counts from 1 inside the frame slice. A cursor that never
/// moved still names the frame's first line, which is what a metadata
/// helper would otherwise pin to line 2 of the file.
fn cursor_file_line(chunk: &str, frame_line: u32) -> u32 {
    let mut iter = crate::iterators::ConFrameIterator::new(chunk);
    let local = match iter.next() {
        Some(Err(_)) => iter.lines.line_no(),
        _ => 0,
    };
    if local == 0 {
        frame_line
    } else {
        frame_line.saturating_add(local - 1)
    }
}

/// Newline count before the block owned by `rank`.
fn block_line_offset(text: &[u8], idx: &FrameIndex, n_ranks: usize, rank: usize) -> u32 {
    let range = block_range(idx.len(), n_ranks, rank);
    if range.is_empty() {
        return 0;
    }
    newlines_before(text, idx.offsets[range.start] as usize)
}

/// Broadcast each rank's block line offset from rank 0, which holds `text`.
fn bcast_line_offsets(comm: &Comm, text: Option<&[u8]>, idx: &FrameIndex) -> Result<u32, BoxErr> {
    let n = comm.size();
    let packed = if comm.rank() == 0 {
        let text = text.ok_or("rank 0 missing file text")?;
        let offsets: Vec<u64> = (0..n)
            .map(|rank| u64::from(block_line_offset(text, idx, n, rank)))
            .collect();
        Ok(encode_u64s(&offsets))
    } else {
        Ok(Vec::new())
    };
    let got = decode_u64s(&bcast_result(comm, packed)?);
    Ok(got.get(comm.rank()).copied().unwrap_or(0) as u32)
}

/// Parse `bytes` (frames starting at `local_offsets`, relative to the
/// slice; the first is global frame `first`) and agree collectively on
/// success. A parse failure keeps its type, global frame index, and
/// 1-based file line. `line_offset` is the number of newlines before
/// `bytes` in the original file.
fn parse_local(
    comm: &Comm,
    bytes: &[u8],
    local_offsets: &[usize],
    line_offset: u32,
    first: usize,
    threads: Option<usize>,
) -> Result<Vec<ConFrame>, BoxErr> {
    let parsed: Result<Vec<ConFrame>, BoxErr> = std::str::from_utf8(bytes)
        .map_err(|e| BoxErr::from(format!("rank {}: {e}", comm.rank())))
        .and_then(|text| {
            parse_frames_at_offsets(text, local_offsets, threads)
                .into_iter()
                .enumerate()
                .map(|(i, r)| {
                    r.map_err(|e| {
                        let start = local_offsets[i];
                        let end = local_offsets.get(i + 1).copied().unwrap_or(text.len());
                        let frame_line = line_offset
                            .saturating_add(1)
                            .saturating_add(newlines_before(text.as_bytes(), start));
                        BoxErr::from(crate::error::LocatedParseError::new(
                            e,
                            cursor_file_line(&text[start..end], frame_line),
                            (first + i) as u64,
                        ))
                    })
                })
                .collect()
        });
    let ok = agree(comm, parsed.is_ok());
    match (parsed, ok) {
        (Ok(f), true) => Ok(f),
        (Err(e), _) => Err(e),
        (Ok(_), false) => Err(Box::new(PeerParseError)),
    }
}

/// Read this rank's block of frames from `path`.
///
/// `threads` sets the rayon pool size within each rank (`None` uses the
/// global pool). In shared mode, equal-length frames skip the full-file
/// index walk. Other files still let rank 0 refresh `path.rcidx` when
/// it is missing or stale, and then every rank reads only its span.
pub fn read_block(
    comm: &Comm,
    path: &Path,
    mode: ReadMode,
    threads: Option<usize>,
) -> Result<RankFrames, BoxErr> {
    // Rank 0 decides so that every rank takes the same branch.
    let decided = if comm.rank() == 0 {
        match mode {
            ReadMode::Auto => choose_mode(path, comm.size()).map_err(|e| e.to_string()),
            mode => Ok((mode, false)),
        }
        .map(|(mode, small)| vec![mode as u8, u8::from(small)])
    } else {
        Ok(Vec::new())
    };
    match bcast_result(comm, decided)?[..] {
        [1, _] => read_shared(comm, path, threads),
        [_, small] => read_scatter(comm, path, threads, small != 0),
        _ => Err("rank 0 sent no read mode".into()),
    }
}

/// The mode [`ReadMode::Auto`] stands for, and whether rank 0 alone opens
/// the file.
fn choose_mode(path: &Path, ranks: usize) -> std::io::Result<(ReadMode, bool)> {
    let (file, probe) = compression::open_probed(path)?;
    let plain = compression::detect_compression(probe.bytes()) == Compression::None;
    let shared = !FsClass::of_file(&file).maps();
    Ok(auto_mode(plain, shared, file.metadata()?.len(), ranks))
}

fn auto_mode(plain: bool, shared_fs: bool, len: u64, ranks: usize) -> (ReadMode, bool) {
    let small = shared_fs && one_rank_moves(len, ranks);
    let mode = if plain && !small {
        ReadMode::Shared
    } else {
        ReadMode::Scatter
    };
    (mode, small)
}

/// What rank 0 does with the `.rcidx` file beside the data.
#[derive(Clone, Copy, PartialEq)]
enum Sidecar {
    Skip,
    Read,
    Refresh,
}

/// Rank 0: read the file and scan or load its index.
fn root_index(path: &Path, sidecar: Sidecar) -> Result<(FileContents, FrameIndex), String> {
    let fc = compression::read_file_contents(path).map_err(|e| e.to_string())?;
    let mapped = matches!(fc, FileContents::Mapped(_));
    let text = fc.as_str_sliced().map_err(|e| e.to_string())?;
    // A checked scan refuses to store an index that stops at a bad frame.
    // The read still has to parse that frame: its start is in the unchecked
    // scan, and the span parser reports the file line.
    let index = match sidecar {
        Sidecar::Skip => FrameIndex::scan(text),
        _ => frame_index::load_or_build(path, text, sidecar == Sidecar::Refresh && mapped),
    };
    let idx = match index {
        Ok(idx) => idx,
        Err(crate::error::ParseError::Io(msg)) => return Err(msg),
        Err(_) => {
            let offsets = crate::iterators::frame_start_offsets(text);
            if offsets.is_empty() {
                return Err("no frames found in file".into());
            }
            FrameIndex {
                offsets: offsets.into_iter().map(|offset| offset as u64).collect(),
                data_len: text.len() as u64,
            }
        }
    };
    Ok((fc, idx))
}

fn pack_index(idx: &FrameIndex) -> Vec<u8> {
    let mut v = vec![idx.data_len];
    v.extend_from_slice(&idx.offsets);
    encode_u64s(&v)
}

fn unpack_index(b: &[u8]) -> FrameIndex {
    let v = decode_u64s(b);
    FrameIndex {
        data_len: v[0],
        offsets: v[1..].to_vec(),
    }
}

/// Byte range of frames `r` and their offsets relative to its start.
fn block_bytes(idx: &FrameIndex, r: &std::ops::Range<usize>) -> (usize, usize, Vec<usize>) {
    if r.is_empty() {
        return (0, 0, Vec::new());
    }
    let lo = idx.offsets[r.start] as usize;
    let hi = idx
        .range(r.end - 1)
        .map_or(idx.data_len as usize, |range| range.end);
    let offs = idx.offsets[r.clone()]
        .iter()
        .map(|&o| o as usize - lo)
        .collect();
    (lo, hi, offs)
}

/// Read only `[lo, hi)` so a rank does not pull bytes another rank parses.
fn read_span(file: &File, lo: usize, hi: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; hi - lo];
    #[cfg(test)]
    if lo == 0 {
        note_prefix_alloc(buf.len());
    }
    #[cfg(test)]
    crate::fsclass::read_fault()?;
    file.read_exact_at(&mut buf, lo as u64)?;
    Ok(buf)
}

/// Largest buffer a shared-mode newline count may allocate.
///
/// The count used to `read_span` `[0, lo)` into one `Vec`. A later rank
/// then held its frame span and almost the whole file.
const PREFIX_COUNT_CHUNK: usize = 64 * 1024;

#[cfg(test)]
thread_local! {
    static PREFIX_ALLOCS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn note_prefix_alloc(n: usize) {
    if n > 0 {
        PREFIX_ALLOCS.with(|slot| slot.borrow_mut().push(n));
    }
}

#[cfg(test)]
fn take_prefix_allocs() -> Vec<usize> {
    PREFIX_ALLOCS.with(|slot| std::mem::take(&mut *slot.borrow_mut()))
}

#[cfg(test)]
thread_local! {
    static PREFIX_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_prefix_call() {
    PREFIX_CALLS.with(|slot| slot.set(slot.get() + 1));
}

#[cfg(test)]
fn take_prefix_calls() -> usize {
    PREFIX_CALLS.with(|slot| slot.replace(0))
}

/// Span and frame count when the first two frames share one length and
/// that length tiles the file. Later frames are checked by the parse of
/// each rank's own span, not by a walk of the whole file on rank 0.
fn tiled_span(file: &File, len: usize) -> Option<(usize, usize)> {
    if FsClass::of_file(file).maps() {
        // SAFETY: the file is not truncated while the map is alive.
        let map = unsafe { memmap2::Mmap::map(file).ok()? };
        return tiled_by(file, len, &map, frame_len(&map)?);
    }
    tiled_span_unmapped(file, len)
}

/// [`tiled_span`] from the head and the tail of the file. The head grows
/// until it holds two frames of the first frame's length.
fn tiled_span_unmapped(file: &File, len: usize) -> Option<(usize, usize)> {
    let mut head = Vec::new();
    loop {
        let at = head.len();
        head.resize((2 * at).max(SMALL_SHARE as usize).min(len), 0);
        file.read_exact_at(&mut head[at..], at as u64).ok()?;
        let span = frame_len(&head);
        if head.len() == len || span.is_some_and(|span| 2 * span <= head.len()) {
            return tiled_by(file, len, &head, span?);
        }
    }
}

/// Byte length of the first frame of `text`.
fn frame_len(text: &[u8]) -> Option<usize> {
    let mut iter = crate::iterators::ConFrameIterator::from_bytes(text);
    matches!(iter.forward_fast(), Some(Ok(())))
        .then(|| iter.byte_pos())
        .filter(|&span| span >= 2)
}

/// Check that the second frame of `head` is `span` bytes too, and that
/// only whitespace follows the last whole span of the file.
fn tiled_by(file: &File, len: usize, head: &[u8], span: usize) -> Option<(usize, usize)> {
    let n = len / span;
    if n >= 2 && frame_len(&head[span..2 * span]) != Some(span) {
        return None;
    }
    // A trailing newline is not another frame.
    let tail = read_span(file, n * span, len).ok()?;
    tail.iter()
        .all(u8::is_ascii_whitespace)
        .then_some((span, n))
}

/// Parse the span. The prefix newline count runs only when a frame fails,
/// because a successful read does not report a file line.
fn parse_ranked(
    comm: &Comm,
    file: &File,
    bytes: &[u8],
    offs: &[usize],
    first: usize,
    threads: Option<usize>,
    lo: usize,
) -> Result<Vec<ConFrame>, BoxErr> {
    let attempt = parse_local(comm, bytes, offs, 0, first, threads);
    if attempt.is_ok() {
        return attempt;
    }
    let line_offset = line_offset_before(comm, file, lo)?;
    parse_local(comm, bytes, offs, line_offset, first, threads)
}

/// Rank 0: `[len, span, n, ino]` for `n` frames of `span` bytes,
/// `[len, 0, offsets.., ino]` for any other file, and nothing when `path` no
/// longer names `file`.
fn shared_layout(path: &Path, file: &File, len: u64) -> Result<Vec<u64>, String> {
    let size = usize::try_from(len).map_err(|_| "the file is too large for this system")?;
    let mut layout = match tiled_span(file, size) {
        Some((span, n)) => vec![len, span as u64, n as u64],
        None => {
            // The index is of the file that `path` names now.
            let (_text, idx) = root_index(path, Sidecar::Refresh)?;
            [&[idx.data_len, 0], &idx.offsets[..]].concat()
        }
    };
    let id = |meta: std::fs::Metadata| (meta.dev(), meta.ino());
    match (file.metadata().map(id), std::fs::metadata(path).map(id)) {
        (Ok(opened), Ok(named)) if opened == named => layout.push(opened.1),
        _ => layout.clear(),
    }
    Ok(layout)
}

/// Every rank opens the file and reads its range again when the file was
/// replaced under one of them, so that no rank keeps a range of the old file.
///
/// A client can name the old file for longer than that, and the clients of
/// some filesystems number the files each in its own way. Rank 0 then reads
/// for all ranks.
fn read_shared(comm: &Comm, path: &Path, threads: Option<usize>) -> Result<RankFrames, BoxErr> {
    let stale = |err: &BoxErr| err.downcast_ref().is_some_and(is_stale);
    let mut seen = None;
    let once = || read_shared_once(comm, path, threads, &mut seen);
    match crate::fsclass::retry_stale(stale, once) {
        Err(err) if stale(&err) => read_scatter(comm, path, threads, false),
        read => read,
    }
}

/// Whether the inode numbers of `file` here and on rank 0 are those of one
/// file. `seen` keeps the numbers of the last attempt.
///
/// On a disk of this node the next open finds the new file, so numbers that
/// differ twice in the same way are of two copies, one on each node.
fn same_file(file: &File, numbers: (u64, u64), seen: &mut Option<(u64, u64)>) -> bool {
    numbers.0 == numbers.1
        || seen.replace(numbers) == Some(numbers) && FsClass::of_file(file).maps()
}

/// Every rank, including rank 0, opens the file once and reads only its
/// own byte range. ESTALE is an error of all ranks or of none.
fn read_shared_once(
    comm: &Comm,
    path: &Path,
    threads: Option<usize>,
    seen: &mut Option<(u64, u64)>,
) -> Result<RankFrames, BoxErr> {
    let replaced = || std::io::Error::from(std::io::ErrorKind::StaleNetworkFileHandle);
    let opened = File::open(path).and_then(|file| file.metadata().map(|meta| (file, meta)));
    let layout = match &opened {
        _ if comm.rank() != 0 => Ok(Vec::new()),
        Ok((file, meta)) => shared_layout(path, file, meta.len()).map(|words| encode_u64s(&words)),
        Err(e) if is_stale(e) => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    };
    let mut words = decode_u64s(&bcast_result(comm, layout)?);
    let Some(root_ino) = words.pop() else {
        return Err(replaced().into());
    };
    let (data_len, span) = (words[0], words[1] as usize);
    let n_total = if span > 0 {
        words[2] as usize
    } else {
        words.len() - 2
    };
    let r = comm.my_frames(n_total);
    let (lo, hi, offs) = if span > 0 {
        let offs = (0..r.len()).map(|i| i * span).collect();
        (r.start * span, r.end * span, offs)
    } else {
        let offsets = words.split_off(2);
        block_bytes(&FrameIndex { offsets, data_len }, &r)
    };
    let held = opened.and_then(|(file, meta)| {
        if !same_file(&file, (meta.ino(), root_ino), seen) {
            return Err(replaced());
        }
        if meta.len() != data_len {
            let text = "file differs from rank 0's copy; use ReadMode::Scatter";
            return Err(std::io::Error::other(text));
        }
        let bytes = read_span(&file, lo, hi)?;
        Ok((file, bytes))
    });
    let fresh = !held.as_ref().is_err_and(is_stale);
    let (file, bytes) = match collective(comm, held, "read") {
        Err(_) if !agree(comm, fresh) => return Err(replaced().into()),
        read => read?,
    };
    let frames = parse_ranked(comm, &file, &bytes, &offs, r.start, threads, lo)?;
    Ok(RankFrames {
        first: r.start,
        n_total,
        frames,
    })
}

/// Run `scan` on rank 0 while the other ranks sleep.
///
/// A blocking broadcast spins on every other rank, and on a full node that
/// takes the cores the scan needs.
/// A file lock would not do: a 9p client asks for a held lock again only
/// after 30 s, NFS can wait as long, and another program can hold the lock.
fn wait_until_root_scanned(comm: &Comm, scan: impl FnOnce()) {
    if comm.rank() == 0 {
        scan();
    }
    let start = std::time::Instant::now();
    let mut scanned = comm.raw().immediate_barrier();
    while let Err(pending) = scanned.test() {
        scanned = pending;
        std::thread::sleep((start.elapsed() / 8).min(std::time::Duration::from_millis(1)));
    }
}

/// In a `small` file rank 0 finds the frames sooner than it could open the
/// sidecar. The other ranks sleep during a longer scan.
fn read_scatter(
    comm: &Comm,
    path: &Path,
    threads: Option<usize>,
    small: bool,
) -> Result<RankFrames, BoxErr> {
    let sidecar = if small { Sidecar::Skip } else { Sidecar::Read };
    let p = comm.size();
    let mut root_data = None;
    let mut packed_slot = None;
    let mut scan = || {
        packed_slot = Some(root_index(path, sidecar).and_then(|(fc, idx)| {
            // Scatterv counts are C ints.
            let too_big = (0..p).any(|k| {
                let (lo, hi, _) = block_bytes(&idx, &block_range(idx.len(), p, k));
                hi - lo > i32::MAX as usize
            });
            if too_big {
                return Err("a rank's block exceeds 2 GiB; use more ranks".into());
            }
            let b = pack_index(&idx);
            root_data = Some((fc, idx));
            Ok(b)
        }));
    };
    if !small {
        wait_until_root_scanned(comm, scan);
    } else if comm.rank() == 0 {
        scan();
    }
    let packed = packed_slot.unwrap_or(Ok(Vec::new()));
    let idx = unpack_index(&bcast_result(comm, packed)?);
    let r = comm.my_frames(idx.len());
    let (lo, hi, offs) = block_bytes(&idx, &r);
    let line_offset =
        bcast_line_offsets(comm, root_data.as_ref().map(|(fc, _)| bytes_of(fc)), &idx)?;
    // Keep a real allocation even for an empty block: Open MPI rejects
    // the dangling pointer of an empty Vec as a receive buffer.
    let mut store = vec![0u8; (hi - lo).max(1)];
    let buf = &mut store[..hi - lo];

    let root = comm.raw().process_at_rank(0);
    if let Some((fc, _)) = &root_data {
        let mut counts = Vec::with_capacity(p);
        let mut displs = Vec::with_capacity(p);
        for k in 0..p {
            let (l, h, _) = block_bytes(&idx, &block_range(idx.len(), p, k));
            counts.push((h - l) as i32);
            displs.push(l.min(i32::MAX as usize) as i32);
        }
        // Displacements are C ints too, so files over 2 GiB use
        // point-to-point sends instead (same decision on every rank).
        let all = bytes_of(fc);
        if idx.data_len <= i32::MAX as u64 {
            let part = Partition::new(all, &counts[..], &displs[..]);
            root.scatter_varcount_into_root(&part, buf);
        } else {
            for k in 1..p {
                let (l, h, _) = block_bytes(&idx, &block_range(idx.len(), p, k));
                comm.raw().process_at_rank(k as i32).send(&all[l..h]);
            }
            buf.copy_from_slice(&all[lo..hi]);
        }
    } else {
        let big = idx.data_len > i32::MAX as u64;
        if big {
            comm.raw().process_at_rank(0).receive_into(buf);
        } else {
            root.scatter_varcount_into(buf);
        }
    }
    drop(root_data);
    let frames = parse_local(comm, buf, &offs, line_offset, r.start, threads)?;
    Ok(RankFrames {
        first: r.start,
        n_total: idx.len(),
        frames,
    })
}

/// C ABI: read this rank's block of frames on a Fortran communicator.
///
/// `mode` is 0 (auto), 1 (shared file system) or 2 (scatter from rank
/// 0). `n_threads == 0` uses the global rayon pool. On success returns
/// the frame array (free with `free_rkr_frame_array`) and writes the
/// local count, the global index of the first local frame and the total
/// frame count. Returns NULL on every rank if any rank fails.
///
/// # Safety
/// MPI must be initialized; `comm_f` must be a live intra-communicator;
/// `path_c` must be a NUL-terminated string; the out pointers must be
/// valid for writes. Every rank of the communicator must call this.
#[cfg(feature = "capi")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rkr_mpi_read_block_f(
    comm_f: ::mpi::ffi::RSMPI_Fint,
    path_c: *const std::ffi::c_char,
    mode: i32,
    n_threads: usize,
    num_frames: *mut usize,
    first_frame: *mut u64,
    total_frames: *mut u64,
) -> *mut *mut crate::ffi::RKRConFrame {
    let comm = match unsafe { Comm::dup_fint(comm_f) } {
        Ok(c) => c,
        Err(e) => {
            crate::ffi::record_status_message(
                crate::ffi::RKRStatus::RKR_STATUS_IO_ERROR,
                &format!("MPI_Comm_dup failed with MPI error {e}"),
            );
            return std::ptr::null_mut();
        }
    };
    // Argument checks are agreed collectively so no rank is left waiting.
    let args = (!path_c.is_null()
        && !num_frames.is_null()
        && !first_frame.is_null()
        && !total_frames.is_null())
    .then(|| unsafe { std::ffi::CStr::from_ptr(path_c) }.to_str().ok())
    .flatten()
    .zip(ReadMode::from_i32(mode));
    if !agree(&comm, args.is_some()) {
        crate::ffi::record_status_message(
            crate::ffi::RKRStatus::RKR_STATUS_NULL_POINTER,
            "null argument",
        );
        return std::ptr::null_mut();
    }
    let Some((path, mode)) = args else {
        return std::ptr::null_mut();
    };
    let threads = (n_threads > 0).then_some(n_threads);
    match read_block(&comm, Path::new(path), mode, threads) {
        Ok(rf) => unsafe {
            *first_frame = rf.first as u64;
            *total_frames = rf.n_total as u64;
            crate::ffi::pack_frame_handles(rf.frames, num_frames)
        },
        Err(err) => {
            crate::ffi::record_mpi_failure(err.as_ref());
            std::ptr::null_mut()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn two_frames() -> String {
        let good = "seed\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n0 0\n0 0 0\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n";
        let bad = "seed\n{not-json\n10 10 10\n90 90 90\n0 0\n0 0 0\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n";
        format!("{good}{bad}")
    }

    fn second_frame_at(text: &str) -> usize {
        text[1..].find("seed\n").expect("second frame") + 1
    }

    /// The second frame starts after 12 lines. Its metadata line is file line 14.
    #[test]
    fn later_frame_line_offset_is_past_the_first_frame() {
        let text = two_frames();
        let second = second_frame_at(&text);
        let idx = FrameIndex {
            offsets: vec![0, second as u64],
            data_len: text.len() as u64,
        };
        assert_eq!(block_line_offset(text.as_bytes(), &idx, 1, 0), 0);
        assert_eq!(block_line_offset(text.as_bytes(), &idx, 2, 1), 12);
        assert_eq!(cursor_file_line(&text[second..], 13), 14);
    }

    /// A prefix newline count must not allocate a `Vec` of length `lo`.
    ///
    /// Shared mode asks every rank for the newlines before its span.
    /// `read_span(0, lo)` is that allocation. The chunk cap is the
    /// largest buffer the count may hold.
    #[test]
    fn shared_prefix_count_does_not_allocate_a_vec_of_size_lo() {
        let _scratch = tempfile::tempdir().unwrap();
        with_comm(|comm| {
            let at = PREFIX_COUNT_CHUNK * 2 + 7;
            let path = _scratch.path().join(format!(
                "readcon-mpi-prefix-count-{}.con",
                std::process::id()
            ));
            std::fs::write(&path, vec![b'\n'; at]).unwrap();
            let _ = take_prefix_allocs();
            let n = line_offset_before(comm, &File::open(&path).unwrap(), at).unwrap();
            let sizes = take_prefix_allocs();
            let _ = std::fs::remove_file(&path);
            assert_eq!(n, at as u32);
            assert!(!sizes.is_empty(), "prefix count did not record its buffer");
            assert!(
                sizes.iter().all(|&n| n <= PREFIX_COUNT_CHUNK && n < at),
                "shared-mode prefix count allocated a Vec of size lo={at}: {sizes:?}"
            );
        });
    }

    /// Every rank ends with the frames of the new file, also when only the
    /// last rank saw the old one go.
    #[test]
    fn all_ranks_read_again_when_the_file_is_replaced() {
        use crate::fsclass::{faulty, replaced};
        use std::io::ErrorKind::{StaleNetworkFileHandle, TimedOut};
        let scratch = tempfile::tempdir().unwrap();
        let frame = |x: u32, pad: usize| {
            format!(
                "grid{}\n{{\"con_spec_version\":2}}\n1 1 1\n90 90 90\n0 0\n0 0\n1\n1\n1.0\nH\nCoordinates of Component 1\n{x} 0 0 0 0\n",
                "x".repeat(pad)
            )
        };
        let text = |x: u32, uneven: usize| (0..8).map(|i| frame(x, i % 2 * uneven)).collect();
        with_comm(|comm| {
            let own = scratch.path().join("frames.con");
            let path = comm.bcast_bytes(0, own.as_os_str().as_encoded_bytes());
            let path = PathBuf::from(String::from_utf8(path).unwrap());
            // Equal frames are found without an index, others with one.
            for uneven in [0, 1] {
                let (old, new): (String, String) = (text(1, uneven), text(2, uneven));
                let run = |kind| {
                    if comm.rank() == 0 {
                        std::fs::write(&path, &old).unwrap();
                    }
                    comm.raw().barrier();
                    // Rank 0 reads once more, for the layout.
                    let reads = match comm.rank() {
                        rank if rank + 1 < comm.size() => usize::MAX / 2,
                        rank => usize::from(rank == 0),
                    };
                    let fault = replaced(&path, new.as_bytes(), reads, kind);
                    faulty(fault, || read_block(comm, &path, ReadMode::Shared, None))
                };
                let read = run(StaleNetworkFileHandle).unwrap();
                assert_eq!(read.n_total, 8);
                assert_eq!(read.frames.len(), comm.my_frames(8).len());
                for frame in &read.frames {
                    assert_eq!(frame.xyz_at(0)[0], 2.0);
                }
                let err = run(TimedOut).err().unwrap().to_string();
                assert!(err.contains("timed out"), "{err}");
            }
        });
    }

    /// Rank 0 has the new file, and the clients of the other ranks still name
    /// the old one, of the same length.
    #[test]
    fn no_rank_keeps_the_file_that_rank_0_does_not_have() {
        use crate::fsclass::{FsClass, forced};
        let scratch = tempfile::tempdir().unwrap();
        let frame = "grid\n{\"con_spec_version\":2}\n1 1 1\n90 90 90\n0 0\n0 0\n1\n1\n1.0\nH\nCoordinates of Component 1\n";
        with_comm(|comm| {
            let path = scratch.path().join("frames.con");
            let text = format!("{frame}{} 0 0 0 0\n", comm.rank().min(1));
            std::fs::write(&path, text.repeat(8)).unwrap();
            let read = |class| {
                let read = || read_block(comm, &path, ReadMode::Shared, None);
                let read = forced(class, None, read).unwrap();
                assert_eq!(
                    (read.n_total, read.frames.len()),
                    (8, comm.my_frames(8).len())
                );
                read.frames[0].xyz_at(0)[0]
            };
            assert_eq!(read(FsClass::Network), 0.0);
            // On local disks they are copies that the user placed there.
            assert_eq!(read(FsClass::Local), comm.rank().min(1) as f64);
        });
    }

    #[test]
    fn a_file_with_another_number_is_another_file() {
        use crate::fsclass::{FsClass, forced};
        let file = File::open("Cargo.toml").unwrap();
        let mut seen = None;
        let mut same =
            |class, mine, root| forced(class, None, || same_file(&file, (mine, root), &mut seen));
        assert!(same(FsClass::Network, 7, 7));
        assert!(!same(FsClass::Network, 7, 8));
        assert!(!same(FsClass::Network, 7, 8));
        assert!(!same(FsClass::Local, 6, 8));
        assert!(!same(FsClass::Local, 7, 8));
        assert!(same(FsClass::Local, 7, 8));
    }

    /// MPI can be initialized once per process. Later tests reuse that
    /// universe; dropping it would finalize MPI and the next init fails.
    fn with_comm(body: impl FnOnce(&crate::distrib::Comm)) {
        let _hold = mpi_test_lock();
        let world = shared_universe().world();
        let comm = crate::distrib::Comm::dup_of(&world);
        body(&comm);
    }

    fn shared_universe() -> &'static ::mpi::environment::Universe {
        use std::sync::OnceLock;
        static SLOT: OnceLock<usize> = OnceLock::new();
        let ptr = *SLOT.get_or_init(|| {
            let universe = ::mpi::initialize().expect("MPI_Init");
            Box::into_raw(Box::new(universe)) as usize
        });
        unsafe { &*(ptr as *const ::mpi::environment::Universe) }
    }

    fn mpi_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// A successful shared read does not count newlines before the span.
    ///
    /// That count is the file line of a later error. The success path
    /// used to read it on every rank, including a rank whose span starts
    /// at byte 0.
    #[test]
    fn successful_shared_read_does_not_count_the_prefix() {
        let _scratch = tempfile::tempdir().unwrap();
        with_comm(|comm| {
            let frame = "seed\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n0 0\n0 0 0\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n";
            let path = _scratch.path().join(format!(
                "readcon-mpi-prefix-success-{}.con",
                std::process::id()
            ));
            std::fs::write(&path, frame.repeat(4)).unwrap();
            let _ = take_prefix_calls();
            let got = read_block(comm, &path, ReadMode::Shared, Some(1)).expect("read");
            let calls = take_prefix_calls();
            let _ = std::fs::remove_file(&path);
            assert_eq!(got.n_total, 4);
            assert_eq!(
                calls, 0,
                "a successful read counted newlines before the span"
            );
        });
    }

    /// How often `body` opens `path`, one handle at a time.
    fn opens_during(path: &Path, body: impl FnOnce()) -> usize {
        use std::io::Read;
        use std::os::fd::FromRawFd;
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(fd >= 0);
        let mut events = unsafe { File::from_raw_fd(fd) };
        // Equal neighbours merge into one event. A close keeps opens apart.
        let mask = libc::IN_OPEN | libc::IN_CLOSE;
        assert!(unsafe { libc::inotify_add_watch(fd, name.as_ptr(), mask) } >= 0);
        body();
        // An event on a watched file is four words, the second is the mask.
        let mut buf = [0u8; 16 * 64];
        let n = events.read(&mut buf).unwrap_or(0);
        buf[..n]
            .as_chunks::<16>()
            .0
            .iter()
            .filter(|event| event[4..8] == libc::IN_OPEN.to_ne_bytes())
            .count()
    }

    #[test]
    fn a_shared_read_opens_the_file_once() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("equal.con");
        let text = two_frames().replace("{not-json", "{\"con_spec_version\":2}");
        std::fs::write(&path, text).unwrap();
        with_comm(|comm| {
            let opens = opens_during(&path, || {
                let got = read_block(comm, &path, ReadMode::Shared, Some(1)).expect("read");
                assert_eq!(got.n_total, 2);
            });
            assert_eq!(opens, 1, "shared read");
        });
    }

    #[test]
    fn a_small_remote_read_does_not_open_the_sidecar() {
        use crate::fsclass::{FsClass, forced};
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("small.con");
        let text = two_frames().replace("{not-json", "{\"con_spec_version\":2}");
        std::fs::write(&path, text).unwrap();
        let sidecar = crate::frame_index::sidecar_path(&path);
        std::fs::write(&sidecar, b"stale").unwrap();
        with_comm(|comm| {
            let opens = |class, mode| {
                opens_during(&sidecar, || {
                    let read = || read_block(comm, &path, mode, Some(1));
                    assert_eq!(forced(class, None, read).expect("read").n_total, 2);
                })
            };
            assert_eq!(opens(FsClass::Network, ReadMode::Auto), 0);
            assert_eq!(opens(FsClass::Local, ReadMode::Scatter), 1);
        });
    }

    /// Another program can hold a lock on the file for as long as it likes.
    #[test]
    fn a_scatter_read_does_not_wait_for_a_file_lock() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("locked.con");
        let text = two_frames().replace("{not-json", "{\"con_spec_version\":2}");
        std::fs::write(&path, text).unwrap();
        let locked = File::open(&path).unwrap();
        locked.lock().unwrap();
        let (done, wait) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let in_time = wait.recv_timeout(std::time::Duration::from_secs(10));
            drop(locked);
            in_time.is_ok()
        });
        with_comm(|comm| {
            let got = read_block(comm, &path, ReadMode::Scatter, Some(1)).expect("read");
            assert_eq!(got.n_total, 2);
        });
        let _ = done.send(());
        assert!(holder.join().unwrap(), "the read waited for the lock");
    }

    #[test]
    fn auto_sends_a_small_shared_file_through_one_rank() {
        const MIB: u64 = 1 << 20;
        use ReadMode::{Scatter, Shared};
        for (plain, shared_fs, len, ranks, expect) in [
            (true, true, 8 * MIB - 1, 8, (Scatter, true)),
            (true, true, 8 * MIB, 8, (Shared, false)),
            (true, true, 64 * MIB - 1, 4096, (Scatter, true)),
            (true, true, 64 * MIB, 4096, (Shared, false)),
            (true, false, 1, 8, (Shared, false)),
            (false, true, 1, 8, (Scatter, true)),
            (false, true, 8 * MIB, 8, (Scatter, false)),
            (false, false, 1, 8, (Scatter, false)),
        ] {
            assert_eq!(
                auto_mode(plain, shared_fs, len, ranks),
                expect,
                "plain {plain}, shared {shared_fs}, {len} bytes, {ranks} ranks"
            );
        }
    }

    /// Collective read of the same file. The owning rank reports line 14.
    /// The serial reader covers this text when the MPI feature is off.
    #[test]
    fn distrib_later_frame_metadata_reports_its_file_line() {
        let _scratch = tempfile::tempdir().unwrap();
        with_comm(|comm| {
            let owned = if comm.rank() == 0 {
                let path = _scratch
                    .path()
                    .join(format!("readcon-mpi-later-line-{}.con", std::process::id()));
                std::fs::write(&path, two_frames()).unwrap();
                path.to_string_lossy().into_owned().into_bytes()
            } else {
                Vec::new()
            };
            let path =
                PathBuf::from(String::from_utf8(bcast_result(comm, Ok(owned)).unwrap()).unwrap());
            for mode in [ReadMode::Shared, ReadMode::Scatter] {
                let err = read_block(comm, &path, mode, Some(1)).expect_err("malformed frame");
                match err.downcast::<crate::error::LocatedParseError>() {
                    Ok(located) => {
                        assert_eq!(located.error.class_name(), "InvalidMetadataJson");
                        assert_eq!(located.frame_index, 1, "{mode:?} {located}");
                        assert_eq!(located.line, 14, "{mode:?} {located}");
                    }
                    Err(err) if err.is::<PeerParseError>() => {}
                    Err(err) => panic!("mode {mode:?}: {err}"),
                }
            }
            if comm.rank() == 0 {
                let _ = std::fs::remove_file(&path);
            }
        });
    }
}

/// Byte span of the coordinate lines in one CON frame.
///
/// The span starts after `Coordinates of Component 1` and stops at the
/// blank line that ends the block, or at the end of the file.
pub fn frame_coord_span(bytes: &[u8]) -> Option<(usize, usize)> {
    let marker = b"Coordinates of Component 1\n";
    let at = memchr::memmem::find(bytes, marker)?;
    let start = at + marker.len();
    let mut end = start;
    while end < bytes.len() {
        if bytes[end] == b'\n' && end + 1 < bytes.len() && bytes[end + 1] == b'\n' {
            return Some((start, end + 1));
        }
        end += 1;
    }
    Some((start, bytes.len()))
}

/// Newline-aligned slice of `[start, end)` for `rank` of `size`.
///
/// Rank 0 starts at `start` and the last rank ends at `end`. A cut that
/// lands mid-line moves forward to the next newline so every line belongs
/// to one rank.
pub fn rank_line_range(
    bytes: &[u8],
    start: usize,
    end: usize,
    rank: usize,
    size: usize,
) -> std::ops::Range<usize> {
    if size == 0 || rank >= size || start >= end {
        return start..start;
    }
    let mut cuts = Vec::with_capacity(size + 1);
    cuts.push(start);
    let span = end - start;
    for index in 1..size {
        let mut at = start + span * index / size;
        if at > start && at < end && bytes[at - 1] != b'\n' {
            while at < end && bytes[at] != b'\n' {
                at += 1;
            }
            if at < end {
                at += 1;
            }
        }
        if at < *cuts.last().unwrap_or(&start) {
            at = *cuts.last().unwrap_or(&start);
        }
        cuts.push(at.min(end));
    }
    cuts.push(end);
    cuts[rank]..cuts[rank + 1]
}

/// [`rank_line_range`] with rank 0 taking `rank0_num/rank0_den` of the span.
///
/// The cut snaps to a newline. The other ranks split what remains, in order,
/// so concatenating the slices is still `[start, end)`. `num >= den` is
/// the equal split. `num == 0` gives rank 0 no lines. Used by the ranked
/// write harness; the default call is [`rank_line_range`].
pub fn rank_line_range_share(
    bytes: &[u8],
    start: usize,
    end: usize,
    rank: usize,
    size: usize,
    rank0_num: usize,
    rank0_den: usize,
) -> std::ops::Range<usize> {
    if size <= 1 || rank0_den == 0 || rank0_num >= rank0_den {
        return rank_line_range(bytes, start, end, rank, size);
    }
    let mut cut = start + (end - start) * rank0_num / rank0_den;
    if cut > start && cut < end && bytes[cut - 1] != b'\n' {
        while cut < end && bytes[cut] != b'\n' {
            cut += 1;
        }
        if cut < end {
            cut += 1;
        }
    }
    let cut = cut.min(end);
    if rank == 0 {
        return start..cut;
    }
    rank_line_range(bytes, cut, end, rank - 1, size - 1)
}

/// Parse `x y z` from each non-empty line. The returned buffer is three
/// floats per line, in file order.
///
/// Each atom owns a copy of its coordinates. Moving, reallocating, or
/// dropping `coords` does not change the atoms.
pub fn slab_atoms(
    slice: &[u8],
    symbol: &std::sync::Arc<str>,
) -> Result<(Vec<f64>, Vec<crate::types::AtomDatum>), String> {
    let coords = parse_coord_lines(slice)?;
    let n = coords.len() / 3;
    let mut atoms = Vec::with_capacity(n);
    let mut cursor = 0usize;
    let mut index = 0usize;
    while cursor < slice.len() && index < n {
        let start = cursor;
        while cursor < slice.len() && slice[cursor] != b'\n' {
            cursor += 1;
        }
        let line = &slice[start..cursor];
        if cursor < slice.len() {
            cursor += 1;
        }
        if line.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }
        let mut at = 0usize;
        for _ in 0..3 {
            while at < line.len() && line[at].is_ascii_whitespace() {
                at += 1;
            }
            let Some((_, next)) = crate::fast_dec::parse_f64_hot(line, at) else {
                return Err("float".into());
            };
            at = next;
        }
        while at < line.len() && line[at].is_ascii_whitespace() {
            at += 1;
        }
        let (fixed, id) = if at < line.len() {
            let (value, used) = take_u64(line, at);
            let bits = value as u8;
            at += used;
            while at < line.len() && line[at].is_ascii_whitespace() {
                at += 1;
            }
            let id = if at < line.len() {
                take_u64(line, at).0
            } else {
                index as u64
            };
            ([bits & 1 != 0, bits & 2 != 0, bits & 4 != 0], id)
        } else {
            ([false, false, false], index as u64)
        };
        let offset = index * 3;
        atoms.push(crate::types::AtomDatum::coords(
            std::sync::Arc::clone(symbol),
            coords[offset],
            coords[offset + 1],
            coords[offset + 2],
            fixed,
            id,
        ));
        index += 1;
    }
    Ok((coords, atoms))
}

fn take_u64(bytes: &[u8], mut at: usize) -> (u64, usize) {
    let start = at;
    let mut value = 0u64;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        value = value * 10 + u64::from(bytes[at] - b'0');
        at += 1;
    }
    (value, at - start)
}

pub fn parse_coord_lines(slice: &[u8]) -> Result<Vec<f64>, String> {
    let lines = memchr::memchr_iter(b'\n', slice).count();
    let mut out = Vec::with_capacity(lines.saturating_mul(3));
    let mut cursor = 0usize;
    while cursor < slice.len() {
        let start = cursor;
        while cursor < slice.len() && slice[cursor] != b'\n' {
            cursor += 1;
        }
        let mut line = &slice[start..cursor];
        if cursor < slice.len() {
            cursor += 1;
        }
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        if line.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }
        let mut index = 0usize;
        for _ in 0..3 {
            while index < line.len() && line[index].is_ascii_whitespace() {
                index += 1;
            }
            let (value, next) =
                crate::fast_dec::parse_f64_hot(line, index).ok_or_else(|| "float".to_string())?;
            out.push(value);
            index = next;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod atom_range_tests {
    use super::{frame_coord_span, parse_coord_lines, rank_line_range, slab_atoms};

    #[test]
    fn the_layout_of_a_replaced_file_is_empty() {
        use std::os::unix::fs::MetadataExt;
        let scratch = tempfile::tempdir().unwrap();
        let (path, next) = (scratch.path().join("a.con"), scratch.path().join("b.con"));
        let frame = "grid\n{\"con_spec_version\":2}\n1 1 1\n90 90 90\n0 0\n0 0\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n";
        std::fs::write(&path, frame.repeat(3)).unwrap();
        std::fs::write(&next, frame.repeat(3)).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let meta = file.metadata().unwrap();
        let layout = || super::shared_layout(&path, &file, meta.len()).unwrap();
        assert_eq!(layout(), [meta.len(), frame.len() as u64, 3, meta.ino()]);
        std::fs::rename(&next, &path).unwrap();
        assert!(layout().is_empty());
    }

    #[test]
    fn one_frame_splits_across_ranks_without_dropping_a_line() {
        let mut text = String::from(
            "grid\n{\"con_spec_version\":2}\n1 1 1\n90 90 90\n0 0\n0 0\n1\n5\n1.0\nH\nCoordinates of Component 1\n",
        );
        for index in 0..5 {
            text.push_str(&format!("{index}.5 0 1 0 {index}\n"));
        }
        let bytes = text.as_bytes();
        let (start, end) = frame_coord_span(bytes).unwrap();
        let mut coords = Vec::new();
        let mut cursor = start;
        for rank in 0..4 {
            let range = rank_line_range(bytes, start, end, rank, 4);
            assert_eq!(range.start, cursor, "rank {rank} left a gap or an overlap");
            cursor = range.end;
            coords.extend(parse_coord_lines(&bytes[range]).unwrap());
        }
        assert_eq!(cursor, end);
        assert_eq!(coords.len(), 15);
        assert_eq!(coords[0], 0.5);
        assert_eq!(coords[12], 4.5);
    }

    #[test]
    fn a_smaller_rank0_share_still_covers_every_line() {
        let mut text = String::from(
            "grid\n{\"con_spec_version\":2}\n1 1 1\n90 90 90\n0 0\n0 0\n1\n8\n1.0\nH\nCoordinates of Component 1\n",
        );
        for index in 0..8 {
            text.push_str(&format!("{index}.5 0 1 0 {index}\n"));
        }
        let bytes = text.as_bytes();
        let (start, end) = frame_coord_span(bytes).unwrap();
        for (num, den) in [(0, 4), (1, 4), (1, 1)] {
            let mut cursor = start;
            for rank in 0..4 {
                let range = super::rank_line_range_share(bytes, start, end, rank, 4, num, den);
                assert_eq!(range.start, cursor, "share {num}/{den} rank {rank}");
                cursor = range.end;
            }
            assert_eq!(cursor, end, "share {num}/{den}");
        }
    }

    #[test]
    fn a_trailing_newline_still_tiles_equal_frames() {
        let _scratch = tempfile::tempdir().unwrap();
        let frame = "grid\n{\"con_spec_version\":2}\n1 1 1\n90 90 90\n0 0\n0 0\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n";
        let mut bytes = frame.repeat(3);
        bytes.push('\n');
        let path = _scratch
            .path()
            .join(format!("readcon-tail-{}.con", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let tiled = super::tiled_span(&file, file.metadata().unwrap().len() as usize);
        let _ = std::fs::remove_file(&path);
        let (span, n) = tiled.expect("a trailing newline is not another frame");
        assert_eq!(n, 3);
        assert_eq!(span, frame.len());
    }

    /// Bytes this thread has passed through `read` calls.
    fn bytes_read() -> usize {
        let io = std::fs::read_to_string("/proc/thread-self/io").unwrap();
        let count = io.lines().find_map(|line| line.strip_prefix("rchar: "));
        count.unwrap().parse().unwrap()
    }

    #[test]
    fn an_unmapped_tiled_span_reads_the_head_and_the_tail() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("long.con");
        let frame = |atoms: usize| {
            format!(
                "grid\n{{\"con_spec_version\":2}}\n1 1 1\n90 90 90\n0 0\n0 0\n1\n{atoms}\n1.0\nH\nCoordinates of Component 1\n{}",
                "0 0 0 0 0\n".repeat(atoms)
            )
        };
        let (small, wide) = (frame(1), frame(150_000));
        let count = (8 << 20) / small.len();
        for (text, limit) in [
            (small.repeat(count) + "\n", 3 << 20),
            (small.repeat(count) + "x", 3 << 20),
            (small.clone() + &frame(2).repeat(count), 3 << 20),
            (wide.repeat(6), 5 << 20),
            (wide.clone(), 3 << 20),
            (small.clone(), 3 << 20),
        ] {
            std::fs::write(&path, &text).unwrap();
            let file = std::fs::File::open(&path).unwrap();
            let before = bytes_read();
            let got = super::tiled_span_unmapped(&file, text.len());
            let read = bytes_read() - before;
            assert_eq!(got, super::tiled_span(&file, text.len()));
            assert!(read < limit, "read {read} of {} bytes", text.len());
        }
    }

    /// Rank writes keep the parsed coordinates on the atoms.
    #[test]
    fn slab_atoms_keep_the_parsed_coordinates() {
        let text = b"0.125 0.25 0.5 0 7\n1.5 2.5 3.5 1 8\n";
        let symbol: std::sync::Arc<str> = std::sync::Arc::from("Cu");
        let (coords, atoms) = slab_atoms(text, &symbol).unwrap();
        assert_eq!(coords, vec![0.125, 0.25, 0.5, 1.5, 2.5, 3.5]);
        assert_eq!(atoms[0].atom_id, 7);
        assert_eq!(atoms[0].fixed(), [false, false, false]);
        assert_eq!(atoms[1].atom_id, 8);
        assert_eq!(atoms[1].fixed(), [true, false, false]);
        drop(coords);
        assert_eq!(atoms[0].atom_id, 7);
        assert_eq!(atoms[1].atom_id, 8);
    }
}
