use crate::error::ParseError;
use crate::helpers::symbol_to_atomic_number;
use crate::types::{
    AtomDatum, ConFrame, FrameHeader, PreboxHeader, SECTION_CHARGES, SECTION_DISPLACEMENTS,
    SECTION_ENERGIES, SECTION_FORCES, SECTION_MAGMOMS, SECTION_SPINS, SECTION_SPREADS,
    SECTION_VELOCITIES, meta,
};
use serde::de::Error as _;
use serde_json::Value;
use std::collections::HashSet;
use std::iter::Peekable;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Line source with peek for section detection (blank-line separators).
///
/// Implemented by the memchr cursor on the hot iterator path and by
/// `Peekable<I>` for tests / ad-hoc callers.
/// Rows of one coordinate block, in file order.
///
/// `atoms` is empty unless the caller asked for per-atom shells. The
/// numeric columns are the bytes a serial `next_coord_row` loop would
/// have stored.
#[doc(hidden)]
pub struct CoordRows {
    pub xyz: Vec<f64>,
    pub ids: Vec<u64>,
    pub flags: Vec<[bool; 3]>,
    pub atoms: Vec<crate::types::AtomDatum>,
    pub consumed: usize,
}

/// Worker count for a coordinate block that is too wide to hand to one task.
///
/// One means the calling thread parses the block. The frame iterator sets
/// this only for a single wide frame, then puts it back.
#[cfg(feature = "parallel")]
pub(crate) fn wide_workers() -> usize {
    WIDE_WORKERS.with(|slot| slot.get())
}

#[cfg(feature = "parallel")]
pub(crate) fn set_wide_workers(n: usize) {
    WIDE_WORKERS.with(|slot| slot.set(n.max(1)));
}

#[cfg(feature = "parallel")]
std::thread_local! {
    static WIDE_WORKERS: std::cell::Cell<usize> = const { std::cell::Cell::new(1) };
}

/// Output columns for a parallel coordinate fill.
#[derive(Clone, Copy)]
#[cfg(feature = "parallel")]
pub(crate) struct CoordPtrs {
    pub xyz: *mut f64,
    pub ids: *mut u64,
    pub flags: *mut u8,
}

/// Output columns for one indexed member, including the atom records.
#[derive(Clone, Copy)]
#[cfg(feature = "parallel")]
pub(crate) struct CoordRunOut {
    pub xyz: *mut f64,
    pub ids: *mut u64,
    pub flags: *mut [bool; 3],
    pub atoms: *mut std::mem::MaybeUninit<crate::types::AtomDatum>,
}

/// Fill `n` coordinate rows.
///
/// `breaks[i]` is the absolute index of that row's `\n`. Row 0 begins at
/// `row0`. `xyz` receives `n * 3` values. `ids` and `flags` may be null
/// when the caller does not want them. `flags` is the packed column-4 mask.
#[cfg(feature = "parallel")]
pub(crate) fn fill_rows_from_breaks(
    bytes: &[u8],
    breaks: &[usize],
    row0: usize,
    spec_version: u32,
    start_id: u64,
    workers: usize,
    ptrs: CoordPtrs,
) -> Result<(), ParseError> {
    let CoordPtrs { xyz, ids, flags } = ptrs;
    let n = breaks.len();
    if n == 0 {
        return Ok(());
    }
    let chunk = n.div_ceil(workers.max(1)).max(1);
    let groups = n.div_ceil(chunk);
    let xyz_ptr = xyz as usize;
    let ids_ptr = ids as usize;
    let flags_ptr = flags as usize;
    let fill = || {
        use rayon::prelude::*;
        (0..groups).into_par_iter().try_for_each(|group| {
            let first = group * chunk;
            let last = (first + chunk).min(n);
            for row_index in first..last {
                let start = if row_index == 0 {
                    row0
                } else {
                    breaks[row_index - 1] + 1
                };
                let end = breaks[row_index] + 1;
                if end > bytes.len() || start > end {
                    return Err(ParseError::IncompleteFrame);
                }
                let default_id = start_id + row_index as u64;
                let ((row, fixed, atom_id), _next) =
                    parse_coord_row_at(&bytes[start..end], 0, spec_version, default_id)?;
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        row.as_ptr(),
                        (xyz_ptr as *mut f64).add(row_index * 3),
                        3,
                    );
                    if ids_ptr != 0 {
                        *((ids_ptr as *mut u64).add(row_index)) = atom_id;
                    }
                    if flags_ptr != 0 {
                        let mask = u8::from(fixed[0])
                            | (u8::from(fixed[1]) << 1)
                            | (u8::from(fixed[2]) << 2);
                        *((flags_ptr as *mut u8).add(row_index)) = mask;
                    }
                }
            }
            Ok(())
        })
    };
    on_pool(workers, fill)
}

/// A value built once per process, and built again in a forked child.
///
/// A child of `fork` keeps the parent's memory but only the thread that
/// called `fork`. A pool the parent built has no workers in the child, so
/// a job queued on it never runs. A lock that another parent thread held
/// at the fork also stays held. The child therefore never uses or drops
/// the parent's value. It stays reachable from the child's own value.
pub(crate) struct PerProcess<T: 'static> {
    current: std::sync::atomic::AtomicPtr<ProcessSlot<T>>,
}

struct ProcessSlot<T: 'static> {
    pid: u32,
    value: T,
    _parent: Option<&'static ProcessSlot<T>>,
}

impl<T: Send + Sync + 'static> PerProcess<T> {
    pub(crate) const fn new() -> Self {
        Self {
            current: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
        }
    }

    /// The value of the calling process, built with `init` on first use.
    pub(crate) fn get_or_init(&'static self, init: impl Fn() -> T) -> &'static T {
        use std::sync::atomic::Ordering;
        let pid = std::process::id();
        loop {
            // Acquire pairs with the publishing exchange, so a slot's
            // fields are visible before its pointer is.
            let current = self.current.load(Ordering::Acquire);
            let parent = unsafe { current.as_ref() };
            if let Some(slot) = parent
                && slot.pid == pid
            {
                return &slot.value;
            }
            let fresh = Box::into_raw(Box::new(ProcessSlot {
                pid,
                value: init(),
                _parent: parent,
            }));
            match self
                .current
                .compare_exchange(current, fresh, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => return unsafe { &(*fresh).value },
                // Another thread published first. Failure does not publish
                // `fresh`, and this iteration never dereferences the returned
                // pointer. The next loop's Acquire load performs the required
                // synchronization, so the failure ordering can be Relaxed.
                Err(_) => drop(unsafe { Box::from_raw(fresh) }),
            }
        }
    }
}

/// Run `body` on a pool of `workers` threads.
///
/// The pool for a given size is kept for the process. Building one per
/// call was a serial pause on the wide-frame read and the row formatter.
/// A forked child builds its own; see [`PerProcess`].
#[cfg(feature = "parallel")]
pub(crate) fn on_pool<T: Send>(workers: usize, body: impl FnOnce() -> T + Send) -> T {
    if workers < 2 {
        return body();
    }
    // The cached pool is leaked for the process. Miri rejects a thread
    // that is still running when the test binary exits, so it builds a
    // pool, runs `body`, and joins.
    #[cfg(miri)]
    {
        return match rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
            Ok(pool) => pool.install(body),
            Err(_) => body(),
        };
    }
    #[cfg(not(miri))]
    {
        let pool = {
            use std::sync::Mutex;
            static POOLS: PerProcess<Mutex<Vec<(usize, &'static rayon::ThreadPool)>>> =
                PerProcess::new();
            let pools = POOLS.get_or_init(|| Mutex::new(Vec::new()));
            let mut guard = pools.lock().unwrap_or_else(|err| err.into_inner());
            if let Some((_, pool)) = guard.iter().find(|(size, _)| *size == workers) {
                *pool
            } else {
                let next_core = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let built = match rayon::ThreadPoolBuilder::new()
                    .num_threads(workers)
                    .spawn_handler(move |thread| {
                        // One worker per physical core. Leaving the placement to
                        // the kernel put two of these on one core and left
                        // another idle, which is the whole 8-thread gap.
                        let core = next_core.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        std::thread::Builder::new().spawn(move || {
                            pin_worker(core);
                            thread.run();
                        })?;
                        Ok(())
                    })
                    .build()
                {
                    Ok(pool) => pool,
                    Err(_) => return body(),
                };
                let pool: &'static rayon::ThreadPool = Box::leak(Box::new(built));
                guard.push((workers, pool));
                pool
            }
        };
        pool.install(body)
    }
}

pub(crate) fn pin_worker(core: usize) {
    // `sched_setaffinity` is Linux. Pinning is a performance hint.
    #[cfg(all(not(miri), target_os = "linux"))]
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        libc::CPU_SET(core, &mut set);
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
    }
    #[cfg(any(miri, not(target_os = "linux")))]
    {
        let _ = core;
    }
}

/// Coordinate rows in `bytes`, which begins at the first row.
///
/// `n` rows are required. The returned `consumed` count is the number of
/// bytes those rows occupy, including their newlines. `symbol` builds the
/// per-atom shells; `None` leaves `atoms` empty. A structural miss returns
/// `Err` and the caller keeps the serial loop.
#[cfg(feature = "parallel")]
pub(crate) fn parallel_coord_rows(
    bytes: &[u8],
    n: usize,
    spec_version: u32,
    start_id: u64,
    workers: usize,
    symbol: Option<&std::sync::Arc<str>>,
) -> Result<CoordRows, ParseError> {
    if n == 0 {
        return Ok(CoordRows {
            xyz: Vec::new(),
            ids: Vec::new(),
            flags: Vec::new(),
            atoms: Vec::new(),
            consumed: 0,
        });
    }
    // Same chunking as the column reader: count newlines, then each worker
    // walks its own run. An offset per line was a serial pass the plain
    // read does not pay.
    let (chunks, consumed) = plan_coord_chunks(bytes, 0, n, workers.max(1))?;
    let mut xyz = Vec::<f64>::with_capacity(n.saturating_mul(3));
    let mut ids = Vec::<u64>::with_capacity(n);
    let mut flags = Vec::<[bool; 3]>::with_capacity(n);
    let mut atoms_raw: Vec<std::mem::MaybeUninit<crate::types::AtomDatum>> = Vec::new();
    if symbol.is_some() {
        atoms_raw = Vec::with_capacity(n);
        unsafe { atoms_raw.set_len(n) };
    }
    let xyz_ptr = xyz.as_mut_ptr() as usize;
    let ids_ptr = ids.as_mut_ptr() as usize;
    let flags_ptr = flags.as_mut_ptr() as usize;
    let atoms_ptr = atoms_raw.as_mut_ptr() as usize;
    let mut row0 = Vec::with_capacity(chunks.len());
    let mut acc = 0usize;
    for (_, nrows) in &chunks {
        row0.push(acc);
        acc += *nrows;
    }
    let fill_chunk = |index: usize| -> Result<(), ParseError> {
        let (start, nrows) = chunks[index];
        let mut row = row0[index];
        let mut pos = start;
        let mut shares = symbol.map(|symbol| symbol_shares(symbol, nrows));
        for _ in 0..nrows {
            let ((xyz, fixed, atom_id), next) =
                parse_coord_row_at(bytes, pos, spec_version, start_id + row as u64)?;
            unsafe {
                std::ptr::copy_nonoverlapping(xyz.as_ptr(), (xyz_ptr as *mut f64).add(row * 3), 3);
                *((ids_ptr as *mut u64).add(row)) = atom_id;
                *((flags_ptr as *mut [bool; 3]).add(row)) = fixed;
                if let Some(shares) = shares.as_mut() {
                    let atom = crate::types::AtomDatum::coords(
                        shares.take(),
                        xyz[0],
                        xyz[1],
                        xyz[2],
                        fixed,
                        atom_id,
                    );
                    (*(atoms_ptr as *mut std::mem::MaybeUninit<crate::types::AtomDatum>).add(row))
                        .write(atom);
                }
            }
            pos = next;
            row += 1;
        }
        Ok(())
    };
    let built = if workers < 2 || chunks.len() < 2 {
        (0..chunks.len()).try_for_each(fill_chunk)
    } else {
        on_pool(workers, || {
            use rayon::prelude::*;
            (0..chunks.len()).into_par_iter().try_for_each(fill_chunk)
        })
    };
    if let Err(err) = built {
        std::mem::forget(atoms_raw);
        return Err(err);
    }
    // SAFETY: every row was written before `built` returned Ok. The
    // length stays 0 on the error path above.
    unsafe {
        xyz.set_len(n * 3);
        ids.set_len(n);
        flags.set_len(n);
    }
    let atoms = if symbol.is_some() {
        let mut raw = std::mem::ManuallyDrop::new(atoms_raw);
        unsafe {
            Vec::from_raw_parts(
                raw.as_mut_ptr() as *mut crate::types::AtomDatum,
                n,
                raw.capacity(),
            )
        }
    } else {
        Vec::new()
    };
    Ok(CoordRows {
        xyz,
        ids,
        flags,
        atoms,
        consumed,
    })
}

/// Walk `nrows` coordinate lines starting at byte `start`.
///
/// `row_base` is the first row's index in `xyz` / `ids` / `flags` / `atoms`.
/// This is the per-member kernel of [`fill_rows_from_chunks`], so a worker
/// can parse a slice as soon as that slice has been inflated.
#[cfg(feature = "parallel")]
pub(crate) fn parse_coord_run(
    bytes: &[u8],
    start: usize,
    nrows: usize,
    spec_version: u32,
    row_base: usize,
    symbol: Option<&std::sync::Arc<str>>,
    ptrs: CoordRunOut,
) -> Result<usize, ParseError> {
    let CoordRunOut {
        xyz,
        ids,
        flags,
        atoms,
    } = ptrs;
    let mut pos = start;
    let mut shares = symbol.map(|symbol| symbol_shares(symbol, nrows));
    for step in 0..nrows {
        let row = row_base + step;
        let ((xyz_row, fixed, atom_id), next) =
            parse_coord_row_at(bytes, pos, spec_version, row as u64)?;
        unsafe {
            let dest = xyz.add(row * 3);
            std::ptr::copy_nonoverlapping(xyz_row.as_ptr(), dest, 3);
            *ids.add(row) = atom_id;
            *flags.add(row) = fixed;
            if let Some(shares) = shares.as_mut() {
                let atom = crate::types::AtomDatum::coords(
                    shares.take(),
                    xyz_row[0],
                    xyz_row[1],
                    xyz_row[2],
                    fixed,
                    atom_id,
                );
                (*atoms.add(row)).write(atom);
            }
        }
        pos = next;
    }
    Ok(pos)
}

#[cfg(feature = "parallel")]
#[allow(dead_code)]
fn coord_line_ranges(
    bytes: &[u8],
    n: usize,
    workers: usize,
) -> Result<Vec<(usize, usize)>, ParseError> {
    let newlines = newline_index(bytes, workers);
    let mut ranges = Vec::with_capacity(n);
    let mut start = 0usize;
    for index in 0..n {
        if start > bytes.len() {
            return Err(ParseError::IncompleteFrame);
        }
        let end = if index < newlines.len() {
            newlines[index] + 1
        } else if index == newlines.len() && start < bytes.len() {
            bytes.len()
        } else {
            return Err(ParseError::IncompleteFrame);
        };
        if end < start {
            return Err(ParseError::IncompleteFrame);
        }
        ranges.push((start, end));
        start = end;
    }
    Ok(ranges)
}

/// Newline positions in `bytes`.
///
/// Chunks are cut on byte boundaries, then each interior cut that lands
/// inside a line is moved to the next newline so a row is not split.
/// Workers count those newlines, a prefix sum places each run, and the
/// same workers write the offsets. The offset array is not zeroed, so
/// the writer is the first touch. `workers < 2` scans on the calling thread.
#[cfg(feature = "parallel")]
pub(crate) fn newline_index(bytes: &[u8], workers: usize) -> Vec<usize> {
    newline_index_at(bytes, 0, workers)
}

/// [`newline_index`] with `base` added to every stored offset.
#[cfg(feature = "parallel")]
pub(crate) fn newline_index_at(bytes: &[u8], base: usize, workers: usize) -> Vec<usize> {
    if bytes.is_empty() || workers < 2 || bytes.len() < (1 << 20) {
        return memchr::memchr_iter(b'\n', bytes)
            .map(|index| base + index)
            .collect();
    }
    let cuts = newline_cuts(bytes, workers);
    newline_index_exact(&cuts, bytes, base)
}

/// One cache line, so adjacent chunk counters do not share a line.
#[cfg(feature = "parallel")]
#[derive(Clone)]
#[repr(C, align(64))]
struct ChunkTally {
    n: usize,
}

#[cfg(feature = "parallel")]
pub(crate) fn newline_cuts(bytes: &[u8], workers: usize) -> Vec<usize> {
    let workers = workers.min(bytes.len()).max(1);
    let mut cuts = Vec::with_capacity(workers + 1);
    cuts.push(0usize);
    for index in 1..workers {
        let mut at = index * bytes.len() / workers;
        // A cut in the middle of a row belongs to the chunk that holds
        // the newline. Move it to the first byte after that newline.
        if at > 0 && at < bytes.len() && bytes[at - 1] != b'\n' {
            if let Some(rel) = memchr::memchr(b'\n', &bytes[at..]) {
                at += rel + 1;
            } else {
                at = bytes.len();
            }
        }
        if cuts.last().copied() != Some(at) {
            cuts.push(at);
        }
    }
    if cuts.last().copied() != Some(bytes.len()) {
        cuts.push(bytes.len());
    }
    cuts
}

/// Count newlines in each `cuts` window. One store per chunk, so the
/// counters do not bounce a cache line during the scan.
#[cfg(feature = "parallel")]
fn count_newline_chunks(bytes: &[u8], cuts: &[usize]) -> Vec<usize> {
    let nchunks = cuts.len().saturating_sub(1);
    let mut tallies = vec![ChunkTally { n: 0 }; nchunks];
    if nchunks == 0 {
        return Vec::new();
    }
    let ptr = tallies.as_mut_ptr() as usize;
    let count = || {
        use rayon::prelude::*;
        (0..nchunks).into_par_iter().for_each(|index| {
            let n = memchr::memchr_iter(b'\n', &bytes[cuts[index]..cuts[index + 1]]).count();
            unsafe {
                (*(ptr as *mut ChunkTally).add(index)).n = n;
            }
        });
    };
    if nchunks < 2 {
        count();
    } else {
        on_pool(nchunks, count);
    }
    tallies.into_iter().map(|tally| tally.n).collect()
}

/// Byte start and row count for each worker that parses `n_rows`
/// coordinate lines beginning at `start`.
///
/// The newline *count* places the rows. Workers then parse their own
/// slice in order, so the read does not materialise an offset per line.
/// The returned end is the first byte after the `n_rows`-th newline.
#[cfg(feature = "parallel")]
pub(crate) fn plan_coord_chunks(
    bytes: &[u8],
    start: usize,
    n_rows: usize,
    workers: usize,
) -> Result<(Vec<(usize, usize)>, usize), ParseError> {
    if n_rows == 0 {
        return Ok((Vec::new(), start));
    }
    if start >= bytes.len() {
        return Err(ParseError::IncompleteFrame);
    }
    let mut window = n_rows.saturating_mul(96).max(1);
    loop {
        let end = start.saturating_add(window).min(bytes.len());
        let region = &bytes[start..end];
        let cuts = newline_cuts(region, workers);
        let counts = count_newline_chunks(region, &cuts);
        let total: usize = counts.iter().sum();
        if total >= n_rows || end == bytes.len() {
            if total < n_rows {
                return Err(ParseError::IncompleteFrame);
            }
            return chunks_from_counts(bytes, start, &cuts, &counts, n_rows);
        }
        window = window.saturating_mul(2);
    }
}

#[cfg(feature = "parallel")]
fn chunks_from_counts(
    bytes: &[u8],
    start: usize,
    cuts: &[usize],
    counts: &[usize],
    n_rows: usize,
) -> Result<(Vec<(usize, usize)>, usize), ParseError> {
    let mut need = n_rows;
    let mut chunks = Vec::new();
    let mut end_abs = start;
    for index in 0..counts.len() {
        if need == 0 {
            break;
        }
        let have = counts[index];
        if have == 0 {
            continue;
        }
        let from = start + cuts[index];
        let to = start + cuts[index + 1];
        let take = have.min(need);
        let chunk_end = if take == have && to > from && bytes[to - 1] == b'\n' {
            to
        } else {
            let mut seen = 0usize;
            let mut found = None;
            for rel in memchr::memchr_iter(b'\n', &bytes[from..to]) {
                seen += 1;
                if seen == take {
                    found = Some(from + rel + 1);
                    break;
                }
            }
            found.ok_or(ParseError::IncompleteFrame)?
        };
        chunks.push((from, take));
        end_abs = chunk_end;
        need -= take;
    }
    if need != 0 {
        return Err(ParseError::IncompleteFrame);
    }
    Ok((chunks, end_abs))
}

/// Parse coordinate rows described by [`plan_coord_chunks`].
///
/// Each chunk is a contiguous run of lines. The worker walks that run
/// and writes `nrows` coordinates at the prefix-summed row.
#[cfg(feature = "parallel")]
pub(crate) fn fill_rows_from_chunks(
    bytes: &[u8],
    chunks: &[(usize, usize)],
    spec_version: u32,
    start_id: u64,
    workers: usize,
    ptrs: CoordPtrs,
) -> Result<(), ParseError> {
    let CoordPtrs { xyz, ids, flags } = ptrs;
    if chunks.is_empty() {
        return Ok(());
    }
    let mut row0 = Vec::with_capacity(chunks.len());
    let mut acc = 0usize;
    for (_, nrows) in chunks {
        row0.push(acc);
        acc += *nrows;
    }
    let xyz_ptr = xyz as usize;
    let ids_ptr = ids as usize;
    let flags_ptr = flags as usize;
    let fill = || {
        use rayon::prelude::*;
        chunks
            .par_iter()
            .zip(row0.par_iter().copied())
            .try_for_each(|(&(start, nrows), mut row)| {
                let mut pos = start;
                for _ in 0..nrows {
                    let ((xyz, fixed, atom_id), next) =
                        parse_coord_row_at(bytes, pos, spec_version, start_id + row as u64)?;
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            xyz.as_ptr(),
                            (xyz_ptr as *mut f64).add(row * 3),
                            3,
                        );
                        if ids_ptr != 0 {
                            *((ids_ptr as *mut u64).add(row)) = atom_id;
                        }
                        if flags_ptr != 0 {
                            let mask = u8::from(fixed[0])
                                | (u8::from(fixed[1]) << 1)
                                | (u8::from(fixed[2]) << 2);
                            *((flags_ptr as *mut u8).add(row)) = mask;
                        }
                    }
                    pos = next;
                    row += 1;
                }
                Ok(())
            })
    };
    if workers < 2 {
        let mut row_at = 0usize;
        for &(start, nrows) in chunks {
            let mut pos = start;
            for _ in 0..nrows {
                let ((row_xyz, fixed, atom_id), next) =
                    parse_coord_row_at(bytes, pos, spec_version, start_id + row_at as u64)?;
                unsafe {
                    std::ptr::copy_nonoverlapping(row_xyz.as_ptr(), xyz.add(row_at * 3), 3);
                    if ids_ptr != 0 {
                        *((ids_ptr as *mut u64).add(row_at)) = atom_id;
                    }
                    if flags_ptr != 0 {
                        let mask = u8::from(fixed[0])
                            | (u8::from(fixed[1]) << 1)
                            | (u8::from(fixed[2]) << 2);
                        *((flags_ptr as *mut u8).add(row_at)) = mask;
                    }
                }
                pos = next;
                row_at += 1;
            }
        }
        Ok(())
    } else if chunks.len() < 2 {
        fill()
    } else {
        on_pool(workers, fill)
    }
}

/// Exact index: count, prefix sum, then store into an unzeroed buffer.
#[cfg(feature = "parallel")]
fn newline_index_exact(cuts: &[usize], bytes: &[u8], base: usize) -> Vec<usize> {
    let nchunks = cuts.len() - 1;
    let counts = count_newline_chunks(bytes, cuts);
    let mut slots = vec![0usize; nchunks];
    let mut total = 0usize;
    for index in 0..nchunks {
        slots[index] = total;
        total += counts[index];
    }
    let mut out = Vec::<usize>::with_capacity(total);
    let ptr = out.as_mut_ptr() as usize;
    let store = || {
        use rayon::prelude::*;
        (0..nchunks).into_par_iter().for_each(|index| {
            let from = cuts[index];
            let mut at = slots[index];
            for rel in memchr::memchr_iter(b'\n', &bytes[from..cuts[index + 1]]) {
                unsafe {
                    *((ptr as *mut usize).add(at)) = base + from + rel;
                }
                at += 1;
            }
        });
    };
    if nchunks < 2 {
        store();
    } else {
        on_pool(nchunks.max(1), store);
    }
    // SAFETY: the store wrote every index in `0..total`.
    unsafe { out.set_len(total) };
    out
}

pub trait LineStream<'a> {
    fn next_line(&mut self) -> Option<&'a str>;
    fn peek_line(&mut self) -> Option<&'a str>;
    /// Take `n` coordinate rows starting at the cursor, or `None` to keep
    /// the one-row loop. The cursor moves only when this returns `Some`.
    fn try_take_coord_block(
        &mut self,
        _n: usize,
        _spec_version: u32,
        _start_id: u64,
        _symbol: &std::sync::Arc<str>,
        _workers: usize,
    ) -> Option<CoordRows> {
        None
    }
    /// True when every remaining line, including the current peek, is
    /// empty or whitespace. Default is false so a one-line peek cannot
    /// hide a following section.
    fn remainder_is_whitespace(&mut self) -> bool {
        false
    }
    /// Called while a blank line is peeked. True when that blank begins a
    /// section: the next line is a symbol and the line after it is a
    /// component label. A blank that does not is line 1 of the next frame.
    fn blank_line_opens_section(&mut self) -> bool {
        false
    }

    /// With a blank line peeked, true when [`Self::blank_line_opens_section`]
    /// is true. A stream that cannot look ahead keeps the legacy rule and
    /// returns true.
    fn blank_opens_velocity_block(&mut self) -> bool {
        true
    }

    /// True when the peeked blank begins a complete legacy velocity block.
    ///
    /// `counts` is the atoms in each component. The block has a symbol line,
    /// which may be blank (CON-section.21, CON-section.23), the label
    /// `Velocities of Component N`, and five fields on every row. Anything
    /// else leaves the blank as line 1 of the next frame. A stream that
    /// cannot look ahead keeps [`Self::blank_opens_velocity_block`].
    fn legacy_velocity_complete(&mut self, counts: &[usize]) -> bool {
        let _ = counts;
        self.blank_opens_velocity_block()
    }

    /// One coordinate row, fused with the line scan when the stream can do it.
    ///
    /// The default pulls a `&str` line. [`crate::iterators::MemchrLines`]
    /// parses the row directly from the byte cursor so tokenize and numeric
    /// parse are one pass.
    fn next_coord_row(
        &mut self,
        spec_version: u32,
        default_id: u64,
    ) -> Result<([f64; 3], [bool; 3], u64), ParseError> {
        let line = self.next_line().ok_or(ParseError::IncompleteFrame)?;
        parse_coord_row(line, spec_version, default_id)
    }

    /// One vector-section row (xyz, flag, required id), fused with the line
    /// scan when the stream can do it. End of input is [`ParseError::IncompleteFrame`];
    /// callers that are inside a named section map that to `IncompleteSection`.
    fn next_vector_row(
        &mut self,
        spec_version: u32,
    ) -> Result<([f64; 3], [bool; 3], u64), ParseError> {
        let line = self.next_line().ok_or(ParseError::IncompleteFrame)?;
        parse_vector_section_row(line, spec_version)
    }
}

#[inline]
fn take_vector_row<'a>(
    lines: &mut impl LineStream<'a>,
    spec_version: u32,
    section: &str,
) -> Result<([f64; 3], [bool; 3], u64), ParseError> {
    match lines.next_vector_row(spec_version) {
        Ok(row) => Ok(row),
        Err(ParseError::IncompleteFrame) => Err(ParseError::IncompleteSection(section.to_string())),
        Err(err) => Err(err),
    }
}

impl<'a, I> LineStream<'a> for Peekable<I>
where
    I: Iterator<Item = &'a str> + Clone,
{
    #[inline]
    fn next_line(&mut self) -> Option<&'a str> {
        Iterator::next(self)
    }
    #[inline]
    fn peek_line(&mut self) -> Option<&'a str> {
        Peekable::peek(self).copied()
    }
    fn blank_line_opens_section(&mut self) -> bool {
        let mut probe = self.clone();
        let Some(blank) = probe.next_line() else {
            return false;
        };
        if !blank.trim().is_empty() {
            return false;
        }
        section_follows(&mut probe)
    }

    fn blank_opens_velocity_block(&mut self) -> bool {
        match self.peek_line() {
            Some(line) if line.trim().is_empty() => self.blank_line_opens_section(),
            _ => true,
        }
    }

    fn legacy_velocity_complete(&mut self, counts: &[usize]) -> bool {
        match self.peek_line() {
            Some(line) if line.trim().is_empty() => {
                let mut probe = self.clone();
                let _ = probe.next_line();
                legacy_velocity_lines(&mut probe, counts)
            }
            _ => true,
        }
    }
}

/// True when `line` has the words `of` and `Component` in that order.
pub(crate) fn line_has_component_label(line: &str) -> bool {
    let mut words = line.split_ascii_whitespace();
    while let Some(word) = words.next() {
        if word.eq_ignore_ascii_case("of")
            && words
                .next()
                .is_some_and(|next| next.eq_ignore_ascii_case("component"))
        {
            return true;
        }
    }
    false
}

fn section_follows<'a>(lines: &mut impl LineStream<'a>) -> bool {
    let Some(symbol) = lines.next_line() else {
        return false;
    };
    if symbol.trim().is_empty() || symbol.trim_start().starts_with('{') {
        return false;
    }
    let Some(label) = lines.next_line() else {
        return false;
    };
    line_has_component_label(label)
}

/// A complete legacy velocity block on lines after the opening blank.
///
/// The symbol line may be blank. The label is `Velocities of Component N`.
/// Every data row has five fields. `counts` is atoms per component.
pub(crate) fn legacy_velocity_lines<'a>(lines: &mut impl LineStream<'a>, counts: &[usize]) -> bool {
    if counts.is_empty() {
        return false;
    }
    for (index, &nrows) in counts.iter().enumerate() {
        let Some(symbol) = lines.next_line() else {
            return false;
        };
        if symbol.trim_start().starts_with('{') {
            return false;
        }
        let Some(label) = lines.next_line() else {
            return false;
        };
        if !labels_equal(label, &format!("Velocities of Component {}", index + 1)) {
            return false;
        }
        for _ in 0..nrows {
            let Some(row) = lines.next_line() else {
                return false;
            };
            if token_count(row) != 5 {
                return false;
            }
        }
    }
    true
}

/// Same rule as [`legacy_velocity_lines`], on the bytes after the blank.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LegacyVelocity {
    Opens,
    /// A line was seen, and it is not a velocity block.
    /// An undecodable line is closed.
    Closed,
    /// The slice ended while every line so far still matched.
    /// A complete input treats that as [`Self::Closed`]. A prefix may grow.
    Truncated,
}

pub(crate) fn legacy_velocity_block(after_blank: &[u8], counts: &[usize]) -> LegacyVelocity {
    if counts.is_empty() {
        return LegacyVelocity::Closed;
    }
    let mut rest = after_blank;
    for (index, &nrows) in counts.iter().enumerate() {
        let Some((raw, next)) = split_con_line(rest) else {
            return LegacyVelocity::Truncated;
        };
        let Ok(symbol) = std::str::from_utf8(strip_line_cr(raw)) else {
            return LegacyVelocity::Closed;
        };
        if symbol.trim_start().starts_with('{') {
            return LegacyVelocity::Closed;
        }
        rest = next;
        let Some((raw, next)) = split_con_line(rest) else {
            return LegacyVelocity::Truncated;
        };
        let Ok(label) = std::str::from_utf8(strip_line_cr(raw)) else {
            return LegacyVelocity::Closed;
        };
        if !labels_equal(label, &format!("Velocities of Component {}", index + 1)) {
            return LegacyVelocity::Closed;
        }
        rest = next;
        for _ in 0..nrows {
            let Some((raw, next)) = split_con_line(rest) else {
                return LegacyVelocity::Truncated;
            };
            if !has_five_utf8_tokens(raw) {
                return LegacyVelocity::Closed;
            }
            rest = next;
        }
    }
    LegacyVelocity::Opens
}

#[inline]
fn split_con_line(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    if bytes.is_empty() {
        return None;
    }
    match memchr::memchr(b'\n', bytes) {
        Some(i) => Some((&bytes[..i], &bytes[i + 1..])),
        None => Some((bytes, &[])),
    }
}

#[inline]
fn strip_line_cr(line: &[u8]) -> &[u8] {
    if line.last() == Some(&b'\r') {
        &line[..line.len() - 1]
    } else {
        line
    }
}

#[inline]
fn has_five_utf8_tokens(raw: &[u8]) -> bool {
    if raw.is_empty() {
        return false;
    }
    let mut out_of_printable = 0u8;
    for &b in raw {
        out_of_printable |= u8::from(b < b' ') | (b & 0x80);
    }
    if out_of_printable != 0 {
        return has_five_utf8_tokens_slow(raw);
    }
    let mut tokens = usize::from(raw[0] != b' ');
    for i in 0..raw.len() - 1 {
        tokens += usize::from((raw[i] == b' ') & (raw[i + 1] != b' '));
    }
    tokens == 5
}

#[cold]
#[inline(never)]
fn has_five_utf8_tokens_slow(raw: &[u8]) -> bool {
    std::str::from_utf8(strip_line_cr(raw)).is_ok_and(|row| token_count(row) == 5)
}

/// Length of the stack buffer of [`parse_line_of_range_f64_stack`]: the most
/// columns an atom line has, which are x, y, z, the flag and the optional id
/// (spec "Coordinates").
pub const NUMERIC_STACK_WIDTH: usize = COORD_ROW_MIN_COLUMNS + 1;

/// Hot-path: parse up to [`NUMERIC_STACK_WIDTH`] whitespace-separated f64s
/// into a stack buffer.
/// Returns count of tokens actually present (before padding).
/// Pads `out[found..max]` from `defaults` when `found < max` and `found >= min`.
///
/// Single-pass over the line bytes: skip ASCII whitespace, then
/// [`fast_float2::parse_partial`] (Eisel–Lemire / SIMD-class decimal kernel)
/// with a token-boundary check. No `SplitWhitespace`, no per-token `&str`,
/// no heap `Vec`. Prefer this over allocating [`parse_line_of_n_f64`] on atom lines.
#[inline]
pub fn parse_line_of_range_f64_stack(
    line: &str,
    min: usize,
    max: usize,
    defaults: &[f64],
    out: &mut [f64; NUMERIC_STACK_WIDTH],
) -> Result<usize, ParseError> {
    debug_assert!(max <= NUMERIC_STACK_WIDTH && min <= max && defaults.len() >= max);
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut found = 0usize;
    while found < max {
        while i < n && is_field_ws(bytes[i]) {
            i += 1;
        }
        if i >= n {
            break;
        }
        let end = bytes[i..]
            .iter()
            .position(|b| is_field_ws(*b))
            .map(|k| i + k)
            .unwrap_or(n);
        let token = std::str::from_utf8(&bytes[i..end]).unwrap_or("");
        if is_nonfinite_spelling(token) {
            return Err(ParseError::NonFiniteValue(token.to_string()));
        }
        let (val, consumed) = fast_float2::parse_partial::<f64, _>(&bytes[i..])
            .map_err(|_| ParseError::InvalidNumberFormat(format!("invalid float: {token}")))?;
        let next = i + consumed;
        // Reject partial tokens like "1.2abc" (must end at space/tab or EOS).
        if next != end {
            return Err(ParseError::InvalidNumberFormat(format!(
                "invalid float: {token}"
            )));
        }
        if !val.is_finite() {
            return Err(ParseError::NonFiniteValue(token.to_string()));
        }
        out[found] = val;
        found += 1;
        i = next;
    }
    while i < n && is_field_ws(bytes[i]) {
        i += 1;
    }
    // Reject trailing extra tokens (same contract as the old split loop).
    if i < n {
        return Err(ParseError::InvalidVectorLength {
            expected: max,
            found: found + 1,
        });
    }
    if found < min || found > max {
        return Err(ParseError::InvalidVectorLength {
            expected: max,
            found,
        });
    }
    while found < max {
        out[found] = defaults[found];
        found += 1;
    }
    Ok(found)
}

/// Parses a line of whitespace-separated f64 values using fast-float2.
///
/// This is the hot-path parser for coordinate and velocity lines. It uses
/// `fast_float2::parse` instead of `str::parse::<f64>()` for better throughput
/// on the numeric-heavy atom data lines. Fixed-width atom lines use
/// [`parse_line_of_range_f64_stack`] to avoid a heap `Vec` per line.
///
/// # Arguments
///
/// * `line` - A string slice representing a single line of data.
/// * `n` - The exact number of f64 values expected on the line.
pub fn parse_line_of_n_f64(line: &str, n: usize) -> Result<Vec<f64>, ParseError> {
    if n <= NUMERIC_STACK_WIDTH {
        let defaults = [0.0f64; NUMERIC_STACK_WIDTH];
        let mut buf = [0.0f64; NUMERIC_STACK_WIDTH];
        parse_line_of_range_f64_stack(line, n, n, &defaults, &mut buf)?;
        return Ok(buf[..n].to_vec());
    }
    let mut values = Vec::with_capacity(n.min(max_tokens_on_line(line)));
    for token in split_field_ws(line) {
        values.push(parse_finite_float_token(token)?);
    }
    if values.len() == n {
        Ok(values)
    } else {
        Err(ParseError::InvalidVectorLength {
            expected: n,
            found: values.len(),
        })
    }
}

/// Parses the three numbers of a cell line (box lengths, or box angles).
///
/// The values are those of [`parse_line_of_n_f64`]. A NaN, an infinity, or a
/// number too large for binary64 is [`ParseError::NonFiniteValue`] naming the
/// field `name[i]` and the token, where plain [`parse_line_of_n_f64`] names
/// only the token. The check costs nothing on a finite line: it runs on the
/// failing path only, and the frame is named by whoever knows its index.
pub(crate) fn parse_cell_line(line: &str, name: &str) -> Result<Vec<f64>, ParseError> {
    parse_line_of_n_f64(line, 3).map_err(|error| match error {
        ParseError::NonFiniteValue(token) => match split_field_ws(line).position(|t| t == token) {
            Some(index) => ParseError::non_finite_cell(&format!("{name}[{index}]"), token),
            None => ParseError::NonFiniteValue(token),
        },
        other => other,
    })
}

/// Parses a line of whitespace-separated f64 values, accepting between `min`
/// and `max` values (inclusive). Returns a vector of exactly `max` elements,
/// padding with values from `defaults` when fewer than `max` are present.
///
/// Used for atom lines where column 5 (atom_index) is optional.
/// Prefer [`parse_line_of_range_f64_stack`] on the atom hot path
/// (`max <= NUMERIC_STACK_WIDTH`).
pub fn parse_line_of_range_f64(
    line: &str,
    min: usize,
    max: usize,
    defaults: &[f64],
) -> Result<Vec<f64>, ParseError> {
    if max <= NUMERIC_STACK_WIDTH {
        let mut buf = [0.0f64; NUMERIC_STACK_WIDTH];
        parse_line_of_range_f64_stack(line, min, max, defaults, &mut buf)?;
        return Ok(buf[..max].to_vec());
    }
    let mut values = Vec::with_capacity(max);
    for token in split_field_ws(line) {
        values.push(parse_finite_float_token(token)?);
    }
    if values.len() < min || values.len() > max {
        return Err(ParseError::InvalidVectorLength {
            expected: max,
            found: values.len(),
        });
    }
    while values.len() < max {
        let idx = values.len();
        values.push(defaults[idx]);
    }
    Ok(values)
}

/// CON-num.1 spellings. A leading sign is optional. Case is ignored.
/// Digit and dot tokens return before any letter compare so the atom
/// hot path does not allocate.
fn is_nonfinite_spelling(token: &str) -> bool {
    let rest = token
        .strip_prefix('+')
        .or_else(|| token.strip_prefix('-'))
        .unwrap_or(token);
    match rest.as_bytes().first() {
        Some(b) if b.is_ascii_digit() || *b == b'.' => return false,
        None => return false,
        _ => {}
    }
    rest.eq_ignore_ascii_case("nan")
        || rest.eq_ignore_ascii_case("inf")
        || rest.eq_ignore_ascii_case("infinity")
}

fn parse_finite_float_token(token: &str) -> Result<f64, ParseError> {
    if is_nonfinite_spelling(token) {
        return Err(ParseError::NonFiniteValue(token.to_string()));
    }
    let (val, consumed) = fast_float2::parse_partial::<f64, _>(token.as_bytes())
        .map_err(|_| ParseError::InvalidNumberFormat(format!("invalid float: {token}")))?;
    if consumed != token.len() {
        return Err(ParseError::InvalidNumberFormat(format!(
            "invalid float: {token}"
        )));
    }
    if !val.is_finite() {
        return Err(ParseError::NonFiniteValue(token.to_string()));
    }
    Ok(val)
}

fn skip_ascii_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && is_field_ws(bytes[i]) {
        i += 1;
    }
    i
}

fn take_token(line: &str, i: usize) -> Option<(&str, usize)> {
    let bytes = line.as_bytes();
    if i >= bytes.len() {
        return None;
    }
    let mut j = i;
    while j < bytes.len() && !is_field_ws(bytes[j]) && !at_row_end(bytes, j) {
        j += 1;
    }
    Some((&line[i..j], j))
}

/// Column 4. A sign, a decimal point, or a value outside the spec's set
/// is `InvalidFixedFlag` in every mode (CON-mask.1, CON-mask.5, D8).
fn parse_fixed_flag(token: &str, spec_version: u32) -> Result<[bool; 3], ParseError> {
    let bad = || {
        ParseError::InvalidFixedFlag(format!(
            "column 4 flag {token:?} is not a legal integer for spec {spec_version}"
        ))
    };
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let val: u64 = token.parse::<u64>().map_err(|_| bad())?;
    if spec_version < 2 {
        return match val {
            0 => Ok([false, false, false]),
            1 => Ok([true, true, true]),
            _ => Err(bad()),
        };
    }
    if val > 7 {
        return Err(bad());
    }
    let v = val as u8;
    Ok([v & 1 != 0, v & 2 != 0, v & 4 != 0])
}

/// Column 5. Digits only, parsed as `u64`, never through `f64` (CON-id.1, D9).
/// A sign or a decimal point is `InvalidNumberFormat` at the token level.
fn parse_atom_id_token(token: &str) -> Result<u64, ParseError> {
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParseError::InvalidNumberFormat(format!(
            "invalid integer: {token}"
        )));
    }
    token.parse::<u64>().map_err(|_| {
        ParseError::InvalidNumberFormat(format!("integer out of range 0..=2^64-1: {token}"))
    })
}

/// Coordinate row: three finite floats, an integer flag, and an optional id.
/// Four columns take `default_id`, the 0-based position in the frame
/// (CON-id.9). Any other width is `InvalidVectorLength` (CON-num.9).
fn parse_coord_row(
    line: &str,
    spec_version: u32,
    default_id: u64,
) -> Result<([f64; 3], [bool; 3], u64), ParseError> {
    parse_vector_row(line, spec_version, Some(default_id))
}

/// Vector section row. The flag and id columns are required (exact width 5).
fn parse_vector_section_row(
    line: &str,
    spec_version: u32,
) -> Result<([f64; 3], [bool; 3], u64), ParseError> {
    parse_vector_row(line, spec_version, None)
}

fn parse_vector_row(
    line: &str,
    spec_version: u32,
    default_id: Option<u64>,
) -> Result<([f64; 3], [bool; 3], u64), ParseError> {
    let (row, end) = parse_coord_fields(line.as_bytes(), 0, spec_version, default_id)?;
    if end != line.len() {
        let found = 5 + count_tokens_on_line(line.as_bytes(), end);
        return Err(ParseError::InvalidVectorLength { expected: 5, found });
    }
    Ok(row)
}

/// Field separator inside a row. CON-token.3 allows spaces and tabs only.
/// A carriage return ends a line (CON-file.3); it is not a separator.
#[inline(always)]
fn is_field_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t')
}

fn split_field_ws(line: &str) -> impl Iterator<Item = &str> {
    line.split([' ', '\t']).filter(|token| !token.is_empty())
}

/// True at the end of a row: end of input, LF, or a CR that ends the line.
#[inline(always)]
fn at_row_end(bytes: &[u8], i: usize) -> bool {
    if i >= bytes.len() || bytes[i] == b'\n' {
        return true;
    }
    bytes[i] == b'\r' && (i + 1 >= bytes.len() || bytes[i + 1] == b'\n')
}

/// A space, a tab, or the end of the row. A form feed or a CR between
/// fields is not one of these, so that byte stays in the token.
#[inline(always)]
fn ends_field(bytes: &[u8], i: usize) -> bool {
    i >= bytes.len() || is_field_ws(bytes[i]) || at_row_end(bytes, i)
}

/// Index just past the row ending at `i`, when [`at_row_end`] is true.
#[inline(always)]
fn consume_row_end(bytes: &[u8], i: usize) -> usize {
    if i >= bytes.len() {
        return i;
    }
    if bytes[i] == b'\r' {
        let next = i + 1;
        if next < bytes.len() && bytes[next] == b'\n' {
            return next + 1;
        }
        return next;
    }
    if bytes[i] == b'\n' {
        return i + 1;
    }
    i
}

#[inline(always)]
fn skip_field_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && is_field_ws(bytes[i]) {
        i += 1;
    }
    i
}

fn token_on_line(bytes: &[u8], i: usize) -> String {
    let mut j = i;
    while j < bytes.len() && !is_field_ws(bytes[j]) && !at_row_end(bytes, j) {
        j += 1;
    }
    String::from_utf8_lossy(&bytes[i..j]).into_owned()
}

fn count_tokens_on_line(bytes: &[u8], mut i: usize) -> usize {
    let mut n = 0usize;
    loop {
        i = skip_field_ws(bytes, i);
        if at_row_end(bytes, i) {
            break;
        }
        n += 1;
        while i < bytes.len() && !is_field_ws(bytes[i]) && !at_row_end(bytes, i) {
            i += 1;
        }
    }
    n
}

/// Invalid UTF-8 in a numeric row, otherwise a normal number-format error.
fn utf8_or_number(bytes: &[u8], line_start: usize, i: usize) -> ParseError {
    let end = bytes[line_start..]
        .iter()
        .position(|b| *b == b'\n')
        .map(|p| line_start + p)
        .unwrap_or(bytes.len());
    if std::str::from_utf8(&bytes[line_start..end]).is_err() {
        return ParseError::ValidationError("invalid UTF-8".into());
    }
    ParseError::InvalidNumberFormat(format!("invalid float: {}", token_on_line(bytes, i)))
}

#[inline(always)]
fn parse_f64_at(bytes: &[u8], i: usize, line_start: usize) -> Result<(f64, usize), ParseError> {
    if at_row_end(bytes, i) {
        return Err(ParseError::InvalidVectorLength {
            expected: 5,
            found: 0,
        });
    }
    if bytes[i] >= 0x80 {
        return Err(utf8_or_number(bytes, line_start, i));
    }
    if looks_like_nonfinite(bytes, i) {
        let token = token_on_line(bytes, i);
        if is_nonfinite_spelling(&token) {
            return Err(ParseError::NonFiniteValue(token));
        }
    }
    let (val, consumed) = fast_float2::parse_partial::<f64, _>(&bytes[i..]).map_err(|_| {
        ParseError::InvalidNumberFormat(format!("invalid float: {}", token_on_line(bytes, i)))
    })?;
    let next = i + consumed;
    let boundary = ends_field(bytes, next);
    if !boundary {
        return Err(ParseError::InvalidNumberFormat(format!(
            "invalid float: {}",
            token_on_line(bytes, i)
        )));
    }
    if !val.is_finite() {
        return Err(ParseError::NonFiniteValue(token_on_line(bytes, i)));
    }
    Ok((val, next))
}

#[inline(always)]
fn parse_flag_at(
    bytes: &[u8],
    i: usize,
    spec_version: u32,
) -> Result<([bool; 3], usize), ParseError> {
    if at_row_end(bytes, i) {
        return Err(ParseError::InvalidVectorLength {
            expected: 5,
            found: 3,
        });
    }
    let bad = || {
        ParseError::InvalidFixedFlag(format!(
            "column 4 flag {:?} is not a legal integer for spec {spec_version}",
            token_on_line(bytes, i)
        ))
    };
    if !bytes[i].is_ascii_digit() {
        return Err(bad());
    }
    let mut j = i;
    let mut val: u64 = 0;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        let d = u64::from(bytes[j] - b'0');
        val = val
            .checked_mul(10)
            .and_then(|v| v.checked_add(d))
            .ok_or_else(bad)?;
        j += 1;
    }
    if !ends_field(bytes, j) {
        return Err(bad());
    }
    let fixed = if spec_version < 2 {
        match val {
            0 => [false, false, false],
            1 => [true, true, true],
            _ => return Err(bad()),
        }
    } else if val <= 7 {
        let v = val as u8;
        [v & 1 != 0, v & 2 != 0, v & 4 != 0]
    } else {
        return Err(bad());
    };
    Ok((fixed, j))
}

#[inline(always)]
fn parse_id_at(bytes: &[u8], i: usize) -> Result<(u64, usize), ParseError> {
    if at_row_end(bytes, i) || !bytes[i].is_ascii_digit() {
        return Err(ParseError::InvalidNumberFormat(format!(
            "invalid integer: {}",
            token_on_line(bytes, i)
        )));
    }
    let mut j = i;
    let mut val: u64 = 0;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        let d = u64::from(bytes[j] - b'0');
        val = val
            .checked_mul(10)
            .and_then(|v| v.checked_add(d))
            .ok_or_else(|| {
                ParseError::InvalidNumberFormat(format!(
                    "integer out of range 0..=2^64-1: {}",
                    token_on_line(bytes, i)
                ))
            })?;
        j += 1;
    }
    if !ends_field(bytes, j) {
        return Err(ParseError::InvalidNumberFormat(format!(
            "invalid integer: {}",
            token_on_line(bytes, i)
        )));
    }
    Ok((val, j))
}

/// One parsed coordinate row: xyz, fixed flags, and the atom id.
type ParsedCoord = ([f64; 3], [bool; 3], u64);

/// One coordinate or vector row starting at `i`.
///
/// Stops at newline or end of `bytes` and returns the index just past the
/// row (after the newline, when one was present). Floats, the flag, and the
/// id are parsed in that single scan. The success path does not build error
/// strings; those stay on the cold fallback.
#[inline(always)]
fn parse_coord_fields(
    bytes: &[u8],
    i: usize,
    spec_version: u32,
    default_id: Option<u64>,
) -> Result<(ParsedCoord, usize), ParseError> {
    if let Some(parsed) = parse_coord_fields_fast(bytes, i, spec_version, default_id) {
        return Ok(parsed);
    }
    parse_coord_fields_detailed(bytes, i, spec_version, default_id)
}

/// Common coordinate row: three finite decimals, a small flag, an optional id.
#[inline(always)]
fn parse_coord_fields_fast(
    bytes: &[u8],
    i: usize,
    spec_version: u32,
    default_id: Option<u64>,
) -> Option<(ParsedCoord, usize)> {
    let mut i = skip_field_ws(bytes, i);
    let mut xyz = [0.0f64; 3];
    for dest in &mut xyz {
        if at_row_end(bytes, i) || bytes[i] >= 0x80 {
            return None;
        }
        let (val, next) = crate::fast_dec::parse_f64_hot(bytes, i)?;
        if !ends_field(bytes, next) {
            return None;
        }
        *dest = val;
        i = skip_field_ws(bytes, next);
    }
    let (fixed, next) = parse_flag_fast(bytes, i, spec_version)?;
    i = skip_field_ws(bytes, next);
    let (atom_id, next) = if at_row_end(bytes, i) {
        (default_id?, i)
    } else {
        parse_u64_fast(bytes, i)?
    };
    i = skip_field_ws(bytes, next);
    if !at_row_end(bytes, i) {
        return None;
    }
    i = consume_row_end(bytes, i);
    Some(((xyz, fixed, atom_id), i))
}

#[inline(always)]
fn parse_u64_fast(bytes: &[u8], i: usize) -> Option<(u64, usize)> {
    if i >= bytes.len() || !bytes[i].is_ascii_digit() {
        return None;
    }
    let mut j = i;
    let mut val: u64 = 0;
    let mut digits = 0u32;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        digits += 1;
        // 19 digits can overflow u64; the detailed parser reports that.
        if digits > 18 {
            return None;
        }
        val = val * 10 + u64::from(bytes[j] - b'0');
        j += 1;
    }
    if !ends_field(bytes, j) {
        return None;
    }
    Some((val, j))
}

#[inline(always)]
fn parse_flag_fast(bytes: &[u8], i: usize, spec_version: u32) -> Option<([bool; 3], usize)> {
    let (val, j) = parse_u64_fast(bytes, i)?;
    let fixed = if spec_version < 2 {
        match val {
            0 => [false, false, false],
            1 => [true, true, true],
            _ => return None,
        }
    } else if val <= 7 {
        let v = val as u8;
        [v & 1 != 0, v & 2 != 0, v & 4 != 0]
    } else {
        return None;
    };
    Some((fixed, j))
}

#[cold]
#[inline(never)]
fn parse_coord_fields_detailed(
    bytes: &[u8],
    i: usize,
    spec_version: u32,
    default_id: Option<u64>,
) -> Result<(ParsedCoord, usize), ParseError> {
    let line_start = i;
    let mut i = skip_field_ws(bytes, i);
    if at_row_end(bytes, i) {
        return Err(ParseError::InvalidVectorLength {
            expected: 5,
            found: 0,
        });
    }
    let mut xyz = [0.0f64; 3];
    for (slot, dest) in xyz.iter_mut().enumerate() {
        if at_row_end(bytes, i) {
            return Err(ParseError::InvalidVectorLength {
                expected: 5,
                found: slot,
            });
        }
        if bytes[i] >= 0x80 {
            return Err(utf8_or_number(bytes, line_start, i));
        }
        let (val, next) = parse_f64_at(bytes, i, line_start)?;
        *dest = val;
        i = skip_field_ws(bytes, next);
    }
    let (fixed, next) = parse_flag_at(bytes, i, spec_version)?;
    i = skip_field_ws(bytes, next);
    let (atom_id, next) = if at_row_end(bytes, i) {
        (
            default_id.ok_or(ParseError::InvalidVectorLength {
                expected: 5,
                found: 4,
            })?,
            i,
        )
    } else {
        parse_id_at(bytes, i)?
    };
    i = skip_field_ws(bytes, next);
    if !at_row_end(bytes, i) {
        let found = 5 + count_tokens_on_line(bytes, i);
        return Err(ParseError::InvalidVectorLength { expected: 5, found });
    }
    i = consume_row_end(bytes, i);
    Ok(((xyz, fixed, atom_id), i))
}

/// Coordinate row at byte offset `i` in a multi-line buffer.
///
/// The returned index is the start of the next line. ASCII rows are valid
/// UTF-8 without a separate scan; a non-ASCII byte is checked only then.
#[inline]
pub(crate) fn parse_coord_row_at(
    bytes: &[u8],
    i: usize,
    spec_version: u32,
    default_id: u64,
) -> Result<(ParsedCoord, usize), ParseError> {
    if i >= bytes.len() {
        return Err(ParseError::IncompleteFrame);
    }
    parse_coord_fields(bytes, i, spec_version, Some(default_id))
}

/// Vector-section row at `i`. The id column is required.
#[inline]
pub(crate) fn parse_vector_row_at(
    bytes: &[u8],
    i: usize,
    spec_version: u32,
) -> Result<(ParsedCoord, usize), ParseError> {
    if i >= bytes.len() {
        return Err(ParseError::IncompleteFrame);
    }
    parse_coord_fields(bytes, i, spec_version, None)
}

/// Scalar section row: one finite float, a flag, and an id. Exact width 3.
fn parse_scalar_section_row(
    line: &str,
    spec_version: u32,
) -> Result<(f64, [bool; 3], u64), ParseError> {
    let bytes = line.as_bytes();
    let i = skip_ascii_ws(bytes, 0);
    let (value, i) = parse_finite_at(line, i)?;
    let i = skip_ascii_ws(bytes, i);
    let (flag_tok, i) = take_token(line, i).ok_or(ParseError::InvalidVectorLength {
        expected: 3,
        found: 1,
    })?;
    let fixed = parse_fixed_flag(flag_tok, spec_version)?;
    let i = skip_ascii_ws(bytes, i);
    let (id_tok, i) = take_token(line, i).ok_or(ParseError::InvalidVectorLength {
        expected: 3,
        found: 2,
    })?;
    let atom_id = parse_atom_id_token(id_tok)?;
    let i = skip_ascii_ws(bytes, i);
    if i < bytes.len() {
        let found = 3 + split_field_ws(&line[i..]).count();
        return Err(ParseError::InvalidVectorLength { expected: 3, found });
    }
    Ok((value, fixed, atom_id))
}

fn parse_finite_at(line: &str, i: usize) -> Result<(f64, usize), ParseError> {
    let bytes = line.as_bytes();
    if i >= bytes.len() {
        return Err(ParseError::InvalidVectorLength {
            expected: 3,
            found: 0,
        });
    }
    // "infinity" parses as the prefix "inf" in fast_float2. Name that
    // spelling before the numeric kernel so the leftover is not a format error.
    if looks_like_nonfinite(bytes, i) {
        let token = take_token(line, i).map(|(tok, _)| tok).unwrap_or("");
        if is_nonfinite_spelling(token) {
            return Err(ParseError::NonFiniteValue(token.to_string()));
        }
    }
    let (val, consumed) = fast_float2::parse_partial::<f64, _>(&bytes[i..]).map_err(|_| {
        let token = take_token(line, i).map(|(tok, _)| tok).unwrap_or("");
        ParseError::InvalidNumberFormat(format!("invalid float: {token}"))
    })?;
    let next = i + consumed;
    let boundary = ends_field(bytes, next);
    if !boundary {
        let token = take_token(line, i).map(|(tok, _)| tok).unwrap_or("");
        return Err(ParseError::InvalidNumberFormat(format!(
            "invalid float: {token}"
        )));
    }
    if !val.is_finite() {
        let token = take_token(line, i).map(|(tok, _)| tok).unwrap_or("");
        return Err(ParseError::NonFiniteValue(token.to_string()));
    }
    Ok((val, next))
}

/// True when the token may be a non-finite spelling. Digit and dot
/// tokens, the common atom-line case, are false after one byte.
fn looks_like_nonfinite(bytes: &[u8], i: usize) -> bool {
    let mut j = i;
    if bytes[j] == b'+' || bytes[j] == b'-' {
        j += 1;
        if j >= bytes.len() {
            return false;
        }
    }
    let b = bytes[j];
    !b.is_ascii_digit() && b != b'.'
}

/// Case-insensitive, after collapsing each run of spaces (CON-file.5, D17).
pub(crate) fn labels_equal(found: &str, expected: &str) -> bool {
    let mut found_words = found.split_ascii_whitespace();
    let mut expected_words = expected.split_ascii_whitespace();
    loop {
        match (found_words.next(), expected_words.next()) {
            (Some(a), Some(b)) => {
                if !a.eq_ignore_ascii_case(b) {
                    return false;
                }
            }
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// Label prefix of a reserved section, in the form the section parser checks.
pub(crate) fn reserved_section_label_prefix(name: &str) -> Option<&'static str> {
    match name {
        crate::types::SECTION_VELOCITIES => Some("Velocities of Component"),
        crate::types::SECTION_FORCES => Some("Forces of Component"),
        crate::types::SECTION_ENERGIES => Some("Energies of Component"),
        crate::types::SECTION_CHARGES => Some("Charges of Component"),
        crate::types::SECTION_SPINS => Some("Spins of Component"),
        crate::types::SECTION_MAGMOMS => Some("Magmoms of Component"),
        crate::types::SECTION_DISPLACEMENTS => Some("Displacements of Component"),
        crate::types::SECTION_SPREADS => Some("Spreads of Component"),
        _ => None,
    }
}

/// True when `line`, after the same folding, starts with every word of `prefix`.
pub(crate) fn label_has_prefix(line: &str, prefix: &str) -> bool {
    let mut found_words = line.split_ascii_whitespace();
    for word in prefix.split_ascii_whitespace() {
        match found_words.next() {
            Some(got) if got.eq_ignore_ascii_case(word) => {}
            _ => return false,
        }
    }
    true
}

fn token_count(line: &str) -> usize {
    line.split_ascii_whitespace().count()
}

/// Most whitespace-separated tokens `line` can hold.
///
/// `k` tokens take at least one byte each and one separator between each
/// pair, `2k - 1` bytes in all.
fn max_tokens_on_line(line: &str) -> usize {
    line.len().div_ceil(2)
}

/// Matches the JSON integer grammar `0|[1-9][0-9]*` (rejects `-0`, `+`,
/// leading zeros, fractions, and exponents).
pub(crate) fn is_nonneg_decimal_int(token: &str) -> bool {
    match token.as_bytes() {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

/// Shared text for a repeated top-level `con_spec_minor` (CON-line2.14).
pub(crate) const DUPLICATE_CON_SPEC_MINOR: &str = "duplicate con_spec_minor key";

/// True only for oversized `0|[1-9][0-9]*` tokens that do not fit in `u64`
/// yet `serde_json` accepts as a finite JSON number. That includes integers
/// above `f64::MAX` that round to it, through `floor(f64::MAX) + 2^970 - 1`.
/// Tokens that `serde_json` itself rejects (`number out of range`) are left
/// untouched so the original error and column surface unchanged.
pub(crate) fn is_substitutable_huge_minor(token: &str) -> bool {
    is_nonneg_decimal_int(token)
        && token.parse::<u64>().is_err()
        && serde_json::from_str::<serde_json::Number>(token).is_ok()
}

/// `con_spec_version`, `con_spec_minor`, and `con_spec_patch`, by exact name.
///
/// CON-line2.22 rejects an integer literal above `u64` on these keys.
/// A `*_version` suffix is not this set. Any other key is left alone.
pub(crate) fn is_reserved_integer_version_field(key: &str) -> bool {
    matches!(
        key,
        meta::CON_SPEC_VERSION | meta::CON_SPEC_MINOR | meta::CON_SPEC_PATCH
    )
}

/// `true` when `token` is the integer grammar `0|[1-9][0-9]*` and does
/// not fit in `u64`. A negative, a fraction, and an exponent are not.
pub(crate) fn decimal_integer_above_u64(token: &str) -> bool {
    is_nonneg_decimal_int(token) && token.parse::<u64>().is_err()
}

/// CON-line2.22. One check for the reader, the builder, and Python.
pub(crate) fn reserved_version_integer_above_u64(key: &str, token: &str) -> bool {
    is_reserved_integer_version_field(key) && decimal_integer_above_u64(token)
}

/// First top-level reserved version field whose integer literal does not
/// fit in `u64` (CON-line2.22).
///
/// The key is `con_spec_version`, `con_spec_minor`, or `con_spec_patch`.
/// A nested key is not that field. The token is the JSON integer grammar
/// `0|[1-9][0-9]*`. A fraction, an exponent, a negative, and every
/// unreserved key stay with the checks those tokens already had.
pub(crate) fn oversized_integer_version_field(json: &str) -> Option<String> {
    let bytes = json.as_bytes();
    let mut start = 0usize;
    skip_json_ws(bytes, &mut start);
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    let mut found = None;
    scan_json_object_fields(json, start, skip_json_ws, |key, _key_end, span| {
        if found.is_some() {
            return;
        }
        let token = json[span].trim();
        if reserved_version_integer_above_u64(key, token) {
            found = Some(key.to_string());
        }
    });
    found
}

/// Top-level `con_spec_patch` whose token is not a non-negative decimal
/// integer.
///
/// [`oversized_integer_version_field`] owns `0|[1-9][0-9]*` and rejects a
/// value that does not fit in `u64`. A leading minus never enters that
/// scan. CON-line2.15 still requires the patch to be an integer >= 0, and
/// the reader and the builder already reject it. RPC uses this so the
/// three paths agree. `schema_version: -1` is not this field.
pub(crate) fn patch_token_outside_u64_grammar(json: &str) -> bool {
    let bytes = json.as_bytes();
    let mut start = 0usize;
    skip_json_ws(bytes, &mut start);
    if bytes.get(start) != Some(&b'{') {
        return false;
    }
    let mut outside = false;
    scan_json_object_fields(json, start, skip_json_ws, |key, _key_end, span| {
        if outside || key != meta::CON_SPEC_PATCH {
            return;
        }
        let token = json[span].trim();
        if !is_nonneg_decimal_int(token) {
            outside = true;
        }
    });
    outside
}

pub(crate) fn integer_version_u64_sentence(field: &str) -> String {
    format!("{field} must be a JSON integer >= 0 that fits in an unsigned 64-bit integer")
}

pub(crate) fn integer_version_field_limit(field: &str) -> ParseError {
    metadata_json_error(integer_version_u64_sentence(field))
}

/// Decimal forms of `floor(f64::MAX) + 1`, `floor(f64::MAX) + 2^970 - 1`,
/// and `floor(f64::MAX) + 2^970`.
///
/// `floor(f64::MAX)` is `(2^53 - 1) * 2^971`. Integers through one less than
/// the half-ULP step `2^970` round to `f64::MAX`. The next integer does not.
#[cfg(test)]
pub(crate) fn f64_max_minor_edge_digits() -> (String, String, String) {
    let fmax = mul_pow2_decimal((1u128 << 53) - 1, 971);
    let half_step = mul_pow2_decimal((1u128 << 54) - 1, 970);
    let plus_one = add_small_decimal(&fmax, 1);
    let last_finite = sub_one_decimal(&half_step);
    (plus_one, last_finite, half_step)
}

#[cfg(test)]
fn mul_pow2_decimal(mut mantissa: u128, shift: u32) -> String {
    let mut digits = Vec::new();
    if mantissa == 0 {
        digits.push(0);
    }
    while mantissa > 0 {
        digits.push((mantissa % 10) as u8);
        mantissa /= 10;
    }
    for _ in 0..shift {
        let mut carry = 0u16;
        for digit in &mut digits {
            let value = u16::from(*digit) * 2 + carry;
            *digit = (value % 10) as u8;
            carry = value / 10;
        }
        if carry > 0 {
            digits.push(carry as u8);
        }
    }
    digits
        .iter()
        .rev()
        .map(|digit| char::from(b'0' + digit))
        .collect()
}

#[cfg(test)]
fn add_small_decimal(digits: &str, mut add: u64) -> String {
    let mut out = Vec::new();
    for byte in digits.bytes().rev() {
        let value = u64::from(byte - b'0') + add;
        out.push(char::from(b'0' + (value % 10) as u8));
        add = value / 10;
    }
    while add > 0 {
        out.push(char::from(b'0' + (add % 10) as u8));
        add /= 10;
    }
    out.iter().rev().collect()
}

#[cfg(test)]
fn sub_one_decimal(digits: &str) -> String {
    let mut bytes = digits.as_bytes().to_vec();
    let mut index = bytes.len() - 1;
    loop {
        if bytes[index] > b'0' {
            bytes[index] -= 1;
            break;
        }
        bytes[index] = b'9';
        index -= 1;
    }
    let start = usize::from(bytes[0] == b'0');
    String::from_utf8(bytes[start..].to_vec()).unwrap()
}

fn skip_json_ws(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t' | b'\r' | b'\n') {
        *i += 1;
    }
}

/// ASCII whitespace between line-2 JSON tokens, including form feed: the
/// set `simple_metadata_version` skips. Row fields use [`is_field_ws`].
fn skip_ascii_ws_mut(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn scan_json_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn scan_json_value_end(bytes: &[u8], start: usize) -> Option<usize> {
    let first = *bytes.get(start)?;
    if first == b'"' {
        return scan_json_string_end(bytes, start);
    }
    if first == b'{' || first == b'[' {
        let mut depth = 0usize;
        let mut i = start;
        while i < bytes.len() {
            match bytes[i] {
                b'"' => {
                    i = scan_json_string_end(bytes, i)?;
                    continue;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                _ => {}
            }
            i += 1;
        }
        return None;
    }
    let mut i = start;
    while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']')
    {
        i += 1;
    }
    (i > start).then_some(i)
}

fn decode_json_key(raw_quoted: &str) -> Option<std::borrow::Cow<'_, str>> {
    if !raw_quoted.contains('\\') {
        Some(std::borrow::Cow::Borrowed(
            &raw_quoted[1..raw_quoted.len() - 1],
        ))
    } else {
        serde_json::from_str::<String>(raw_quoted)
            .ok()
            .map(std::borrow::Cow::Owned)
    }
}

fn scan_json_object_fields(
    json: &str,
    start: usize,
    skip_ws: fn(&[u8], &mut usize),
    mut on_field: impl FnMut(&str, usize, std::ops::Range<usize>),
) {
    let bytes = json.as_bytes();
    if bytes.get(start) != Some(&b'{') {
        return;
    }
    let mut i = start + 1;
    loop {
        skip_ws(bytes, &mut i);
        if i >= bytes.len() || bytes[i] == b'}' {
            break;
        }
        if bytes[i] == b',' {
            i += 1;
            skip_ws(bytes, &mut i);
        }
        if bytes.get(i) != Some(&b'"') {
            break;
        }
        let Some(k_end) = scan_json_string_end(bytes, i) else {
            break;
        };
        let raw_key = &json[i..k_end];
        i = k_end;
        skip_ws(bytes, &mut i);
        if bytes.get(i) != Some(&b':') {
            break;
        }
        i += 1;
        skip_ws(bytes, &mut i);
        let v_start = i;
        let Some(v_end) = scan_json_value_end(bytes, v_start) else {
            break;
        };
        i = v_end;
        if let Some(key) = decode_json_key(raw_key) {
            on_field(key.as_ref(), k_end, v_start..v_end);
        }
    }
}

/// Scan top-level `con_spec_minor` raw value spans from a JSON object string.
pub(crate) fn top_level_minor_spans(json: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let bytes = json.as_bytes();
    let mut start = 0usize;
    skip_json_ws(bytes, &mut start);
    if bytes.get(start) != Some(&b'{') {
        return out;
    }
    scan_json_object_fields(json, start, skip_json_ws, |key, _key_end, span| {
        if key == meta::CON_SPEC_MINOR {
            out.push(span);
        }
    });
    out
}

/// Byte index just after the first top-level `con_spec_minor` key.
///
/// CON-line2.10 says a missing minor is 0. A nested object, an array
/// element, or a dotted name is not that field. Tokens may be separated
/// by ASCII whitespace, the set the fast path skips, including form feed.
pub(crate) fn top_level_first_minor_key_end(json: &str) -> Option<usize> {
    let bytes = json.as_bytes();
    let mut start = 0usize;
    skip_ascii_ws_mut(bytes, &mut start);
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    let mut found = None;
    scan_json_object_fields(json, start, skip_ascii_ws_mut, |key, key_end, _span| {
        if found.is_none() && key == meta::CON_SPEC_MINOR {
            found = Some(key_end);
        }
    });
    found
}

/// Returns the last raw value token for top-level `target` in `json`.
pub(crate) fn top_level_last_raw_token<'a>(json: &'a str, target: &str) -> Option<&'a str> {
    let bytes = json.as_bytes();
    let mut start = 0usize;
    skip_json_ws(bytes, &mut start);
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    let mut last: Option<std::ops::Range<usize>> = None;
    scan_json_object_fields(json, start, skip_json_ws, |key, _key_end, span| {
        if key == target {
            last = Some(span);
        }
    });
    last.map(|span| &json[span])
}

/// Replace any serde-accepted `con_spec_minor` integer token exceeding `u64::MAX`
/// with a valid JSON number (`0.00...0`) of the exact same byte length so
/// `serde_json` preserves every original column and offset across the line.
/// Returns the exact digits only when the last (effective) `con_spec_minor`
/// token is substituted.
pub(crate) fn sanitize_huge_con_spec_minor<'a>(
    json: &'a str,
    minor_spans: &[std::ops::Range<usize>],
) -> (std::borrow::Cow<'a, str>, Option<String>) {
    let huge_minor = minor_spans.last().and_then(|span| {
        let tok = &json[span.clone()];
        is_substitutable_huge_minor(tok).then(|| tok.to_owned())
    });
    let mut huge_spans: Vec<std::ops::Range<usize>> = minor_spans
        .iter()
        .filter(|span| is_substitutable_huge_minor(&json[(*span).clone()]))
        .cloned()
        .collect();
    if huge_spans.is_empty() {
        return (std::borrow::Cow::Borrowed(json), None);
    }
    huge_spans.sort_by_key(|s| (s.start, s.end));
    huge_spans.dedup();
    let mut out = String::with_capacity(json.len());
    let mut cursor = 0usize;
    for span in huge_spans {
        if span.start < cursor {
            continue;
        }
        out.push_str(&json[cursor..span.start]);
        let width = span.end - span.start;
        out.push_str("0.");
        for _ in 2..width {
            out.push('0');
        }
        cursor = span.end;
    }
    out.push_str(&json[cursor..]);
    (std::borrow::Cow::Owned(out), huge_minor)
}

pub(crate) fn parse_metadata_json_object_with_raw(
    metadata_json: &str,
) -> Result<(serde_json::Map<String, Value>, Option<String>), serde_json::Error> {
    let spans = top_level_minor_spans(metadata_json);
    if spans.len() > 1 {
        return Err(serde_json::Error::custom(DUPLICATE_CON_SPEC_MINOR));
    }
    let (sanitized, minor_raw) = sanitize_huge_con_spec_minor(metadata_json, &spans);
    let mut object: serde_json::Map<String, Value> = serde_json::from_str(sanitized.as_ref())?;
    if let Some(field) = oversized_integer_version_field(metadata_json) {
        return Err(serde_json::Error::custom(format!(
            "{field} must be a JSON integer >= 0 that fits in an unsigned 64-bit integer"
        )));
    }
    if minor_raw.is_some() {
        object.insert(
            meta::CON_SPEC_MINOR.into(),
            Value::from(crate::types::SATURATED_SPEC_MINOR),
        );
    }
    Ok((object, minor_raw))
}

pub(crate) fn parse_metadata_object_with_raw(
    metadata_json: &str,
) -> Result<(serde_json::Map<String, Value>, Option<String>), ParseError> {
    let (object, minor_raw) = parse_metadata_json_object_with_raw(metadata_json)?;
    validate_builder_metadata_schema(&object)?;
    Ok((object, minor_raw))
}

/// Validates metadata handed to a frame builder.
///
/// Builders drop `sections` and the writer derives it from the atoms,
/// emitting it whenever `validate` is true. A missing `sections` array is
/// therefore not an error here, so metadata read from a strict file can be
/// handed back unchanged. Every other check matches
/// [`validate_metadata_schema`].
pub fn validate_builder_metadata_schema(
    json_obj: &serde_json::Map<String, Value>,
) -> Result<(), ParseError> {
    if json_obj.contains_key(meta::SECTIONS)
        || json_obj.get(meta::VALIDATE) != Some(&Value::Bool(true))
    {
        return validate_metadata_schema(json_obj);
    }
    let mut with_sections = json_obj.clone();
    with_sections.insert(meta::SECTIONS.into(), Value::Array(Vec::new()));
    validate_metadata_schema(&with_sections)
}

/// Map and exact huge-minor digits for an RPC `metadataJson` string.
///
/// `con_spec_minor` must be a JSON integer >= 0 (CON-line2.13), as on
/// read, so a frame received over RPC cannot be written with a minor no
/// reader accepts.
#[cfg_attr(not(feature = "rpc"), allow(dead_code))]
pub(crate) fn parse_metadata_map_with_minor_raw(
    metadata_json: &str,
) -> Result<(std::collections::BTreeMap<String, Value>, Option<String>), serde_json::Error> {
    let spans = top_level_minor_spans(metadata_json);
    if spans.len() > 1 {
        return Err(serde_json::Error::custom(DUPLICATE_CON_SPEC_MINOR));
    }
    let (sanitized, minor_raw) = sanitize_huge_con_spec_minor(metadata_json, &spans);
    let mut map: std::collections::BTreeMap<String, Value> =
        serde_json::from_str(sanitized.as_ref())?;
    if let Some(field) = oversized_integer_version_field(metadata_json) {
        return Err(serde_json::Error::custom(format!(
            "{field} must be a JSON integer >= 0 that fits in an unsigned 64-bit integer"
        )));
    }
    if patch_token_outside_u64_grammar(metadata_json) {
        return Err(serde_json::Error::custom(
            "con_spec_patch must be a JSON integer >= 0 that fits in an unsigned 64-bit integer",
        ));
    }
    if minor_raw.is_some() {
        map.insert(
            meta::CON_SPEC_MINOR.into(),
            Value::from(crate::types::SATURATED_SPEC_MINOR),
        );
    }
    if map
        .get(meta::CON_SPEC_MINOR)
        .is_some_and(|value| json_u64(value).is_none())
    {
        return Err(serde_json::Error::custom(
            "con_spec_minor must be a JSON integer >= 0 that fits in an unsigned 64-bit integer",
        ));
    }
    for (key, value) in &map {
        if key == meta::CON_SPEC_VERSION {
            match json_major_token(value) {
                MajorToken::NotInteger => {
                    return Err(serde_json::Error::custom(
                        "con_spec_version must be a JSON integer, the major version",
                    ));
                }
                // RPC reports the same class string the reader uses.
                // The builder does not come through this function. It
                // returns `ParseError::UnsupportedVersion` from the schema.
                MajorToken::Negative => {
                    return Err(serde_json::Error::custom(
                        negative_major_error().to_string(),
                    ));
                }
                MajorToken::Number(ver) => {
                    if let Some(reported) = rejected_spec_major(ver) {
                        return Err(serde_json::Error::custom(
                            ParseError::UnsupportedVersion(reported).to_string(),
                        ));
                    }
                }
            }
        }
    }
    Ok((map, minor_raw))
}

fn json_u64(value: &Value) -> Option<u64> {
    value.as_u64()
}

/// A major the reader rejects, as the value `UnsupportedVersion` carries.
///
/// A value above `u32::MAX` is reported as `u32::MAX`. `0`, `1`, and any
/// major this library does not read are reported as themselves.
/// `4294967295.0` is `u32::MAX` and is not a known major, so the bound
/// stays `<=`. A strict `<` would call that float "not a major integer".
fn rejected_spec_major(ver: u64) -> Option<u32> {
    if ver > u64::from(u32::MAX) {
        return Some(u32::MAX);
    }
    let narrow = ver as u32;
    if narrow == 0 || narrow == 1 || narrow > crate::CON_SPEC_VERSION {
        Some(narrow)
    } else {
        None
    }
}

enum MajorToken {
    Number(u64),
    /// A JSON integer below 0. That is an unknown major (CON-line2.6),
    /// not the non-integer case of CON-line2.4.
    Negative,
    NotInteger,
}

/// CON-line2.4: the major is a JSON number, not a string. `3.0` and `3e0`
/// are that number. A non-integer such as `3.5` is not a major.
/// A negative integer is [`MajorToken::Negative`].
fn json_major_token(value: &Value) -> MajorToken {
    if let Some(n) = value.as_u64() {
        return MajorToken::Number(n);
    }
    if value.as_i64().is_some_and(|n| n < 0) {
        return MajorToken::Negative;
    }
    let Some(n) = value.as_f64() else {
        return MajorToken::NotInteger;
    };
    if !n.is_finite() || n.fract() != 0.0 {
        return MajorToken::NotInteger;
    }
    if n < 0.0 {
        return MajorToken::Negative;
    }
    // A major fits in u32. A float above that, including 2^64, is not one.
    if n <= u32::MAX as f64 {
        MajorToken::Number(n as u64)
    } else {
        MajorToken::NotInteger
    }
}

/// The error stores an unsigned major. A negative integer does not fit in
/// that field, so the stand-in is the same `u32::MAX` used for a major
/// above `u32::MAX`. The class is `UnsupportedVersion` (CON-line2.6).
fn negative_major_error() -> ParseError {
    ParseError::UnsupportedVersion(u32::MAX)
}

fn validate_section_arity_value(value: &Value) -> Result<(), ParseError> {
    let obj = value.as_object().ok_or_else(|| {
        metadata_json_error("section_arity must be an object mapping section names to integers")
    })?;
    for (name, entry) in obj {
        let n = json_u64(entry).ok_or_else(|| {
            metadata_json_error(format!("section_arity.{name} must be an integer >= 1"))
        })?;
        if n < 1 {
            return Err(ParseError::InvalidCount(format!(
                "section_arity.{name} must be >= 1"
            )));
        }
        // Reserved names have a fixed value-field count (CON-section.13).
        if let Some(expect) = crate::types::reserved_section_value_arity(name)
            && n != expect
        {
            return Err(ParseError::InvalidVectorLength {
                expected: usize::try_from(expect).unwrap_or(usize::MAX),
                found: usize::try_from(n).unwrap_or(usize::MAX),
            });
        }
    }
    Ok(())
}

/// Integer counts. A sign, a decimal point, or any other non-digit token
/// is `InvalidCount` (CON-error.3). Zero is a legal token here. The caller
/// rejects a per-type count of 0 when the type count is 1 or more (D4).
pub(crate) fn parse_count_line(line: &str, n: usize) -> Result<Vec<usize>, ParseError> {
    let mut values = Vec::with_capacity(n.min(max_tokens_on_line(line)));
    for token in split_field_ws(line) {
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ParseError::InvalidCount(format!(
                "count field is not an unsigned integer: {token}"
            )));
        }
        let val: u64 = token.parse::<u64>().map_err(|_| {
            ParseError::InvalidCount(format!("count field is out of range: {token}"))
        })?;
        let val = usize::try_from(val).map_err(|_| {
            ParseError::InvalidCount(format!("count field is out of range: {token}"))
        })?;
        values.push(val);
    }
    if values.len() == n {
        Ok(values)
    } else {
        Err(ParseError::InvalidVectorLength {
            expected: n,
            found: values.len(),
        })
    }
}

/// True when `line` has no tokens. Spaces and tabs count as empty.
pub(crate) fn line_is_whitespace(line: &str) -> bool {
    line.split_ascii_whitespace().next().is_none()
}

/// Lines 8 and 9 of a type count of 0.
///
/// A token on either line is `InvalidCount`. At end of file, a missing
/// line is empty (CON-count.4), and that frame is not `IncompleteHeader`
/// (CON-frame.3). Mid-file, both lines are required.
pub(crate) fn read_zero_atom_tail<'a>(
    mut next_line: impl FnMut() -> Option<&'a str>,
) -> Result<(), ParseError> {
    let bad = || {
        ParseError::InvalidCount("a zero-atom frame requires whitespace-only lines 8 and 9".into())
    };
    match next_line() {
        None => Ok(()),
        Some(line) if line_is_whitespace(line) => match next_line() {
            None => Ok(()),
            Some(line) if line_is_whitespace(line) => Ok(()),
            Some(_) => Err(bad()),
        },
        Some(_) => Err(bad()),
    }
}

fn metadata_json_error(message: impl Into<String>) -> ParseError {
    ParseError::InvalidMetadataJson(message.into())
}

fn validate_metadata_number(key: &str, value: &Value) -> Result<(), ParseError> {
    if value.as_f64().is_some() {
        Ok(())
    } else {
        Err(metadata_json_error(format!(
            "{key} must be a finite number"
        )))
    }
}

fn validate_metadata_integer(key: &str, value: &Value) -> Result<(), ParseError> {
    if value.as_u64().is_some() {
        Ok(())
    } else {
        Err(metadata_json_error(format!(
            "{key} must be a non-negative integer"
        )))
    }
}

/// Check the types of reserved metadata keys that apply in every mode (CON-line2.13).
///
/// `bonds` stays gated by `validate = true` (CON-bonds.2, CON-bonds.3), and
/// `units` / `sections` / `con_spec_version` / `con_spec_minor` / `section_arity` /
/// `validate` are validated by the caller or `validate_metadata_schema`.
fn validate_reserved_key_types(
    json_obj: &serde_json::Map<String, Value>,
) -> Result<(), ParseError> {
    for (key, value) in json_obj {
        match key.as_str() {
            meta::ENERGY
            | meta::TIME
            | meta::TIMESTEP
            | meta::CONVERGENCE_FMAX
            | meta::CONVERGENCE_ENERGY
            | meta::FMAX => {
                validate_metadata_number(key, value)?;
                if value.as_f64().is_some_and(|n| !n.is_finite()) {
                    return Err(metadata_json_error(format!(
                        "{key} must be a finite number"
                    )));
                }
            }
            meta::FRAME_INDEX | meta::NEB_BEAD | meta::NEB_BAND => {
                validate_metadata_integer(key, value)?;
            }
            meta::GENERATOR if !value.is_string() => {
                return Err(metadata_json_error("generator must be a string"));
            }
            meta::POTENTIAL if !value.is_object() => {
                return Err(metadata_json_error("potential must be an object"));
            }
            meta::POTENTIAL => {
                if let Some(potential_type) = value.get("type")
                    && !potential_type.is_string()
                {
                    return Err(metadata_json_error("potential.type must be a string"));
                }
            }
            meta::PBC => validate_pbc_metadata(value)?,
            meta::LATTICE_VECTORS => validate_lattice_vectors_metadata(value)?,
            meta::CONVERGED if !value.is_boolean() => {
                return Err(metadata_json_error("converged must be a boolean"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Validates a parsed metadata JSON object against the spec v2 schema.
///
/// Type-checks the `validate` and `sections` keys, then runs per-key
/// schema checks for the recommended metadata keys. Used by the
/// builder/Python `set_metadata_json` paths to fail fast on malformed
/// input, and by the parser when the file requested strict validation
/// via `"validate": true`.
pub fn validate_metadata_schema(
    json_obj: &serde_json::Map<String, Value>,
) -> Result<(), ParseError> {
    let strict_requested = match json_obj.get(meta::VALIDATE) {
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(metadata_json_error("validate must be a boolean")),
        None => false,
    };

    match json_obj.get(meta::SECTIONS) {
        Some(Value::Array(values)) => {
            if values.iter().any(|entry| !entry.is_string()) {
                return Err(metadata_json_error("sections must be an array of strings"));
            }
        }
        Some(_) => return Err(metadata_json_error("sections must be an array of strings")),
        None if strict_requested => {
            return Err(metadata_json_error(
                "validate=true requires a sections array, even when empty",
            ));
        }
        None => {}
    }

    for (key, value) in json_obj {
        match key.as_str() {
            meta::CON_SPEC_VERSION => match json_major_token(value) {
                MajorToken::NotInteger => {
                    return Err(metadata_json_error(
                        "con_spec_version must be a JSON integer, the major version",
                    ));
                }
                MajorToken::Negative => return Err(negative_major_error()),
                MajorToken::Number(ver) => {
                    if let Some(reported) = rejected_spec_major(ver) {
                        return Err(ParseError::UnsupportedVersion(reported));
                    }
                }
            },
            meta::SECTIONS | meta::VALIDATE => {}
            meta::CON_SPEC_MINOR | meta::CON_SPEC_PATCH => {
                if json_u64(value).is_none() {
                    return Err(integer_version_field_limit(key));
                }
            }
            meta::IDS_PERSISTENT if !value.is_boolean() => {
                return Err(metadata_json_error("ids_persistent must be a boolean"));
            }
            meta::IDS_PERSISTENT => {}
            meta::SECTION_ARITY => validate_section_arity_value(value)?,
            meta::ENERGY
            | meta::TIME
            | meta::TIMESTEP
            | meta::CONVERGENCE_FMAX
            | meta::CONVERGENCE_ENERGY
            | meta::FMAX => validate_metadata_number(key, value)?,
            meta::FRAME_INDEX | meta::NEB_BEAD | meta::NEB_BAND => {
                validate_metadata_integer(key, value)?
            }
            meta::GENERATOR if !value.is_string() => {
                return Err(metadata_json_error("generator must be a string"));
            }
            meta::GENERATOR => {}
            meta::UNITS | meta::POTENTIAL if !value.is_object() => {
                return Err(metadata_json_error(format!("{key} must be an object")));
            }
            meta::POTENTIAL => {
                if let Some(potential_type) = value.get("type")
                    && !potential_type.is_string()
                {
                    return Err(metadata_json_error("potential.type must be a string"));
                }
            }
            meta::UNITS => {
                // Full v3 checks (required keys) run when con_spec_version >= 3.
            }
            meta::PBC => validate_pbc_metadata(value)?,
            meta::BONDS => validate_bonds_metadata(value)?,
            meta::LATTICE_VECTORS => validate_lattice_vectors_metadata(value)?,
            meta::CONVERGED if !value.is_boolean() => {
                return Err(metadata_json_error("converged must be a boolean"));
            }
            meta::CONVERGED => {}
            _ => {}
        }
    }

    Ok(())
}

fn validate_pbc_metadata(value: &Value) -> Result<(), ParseError> {
    let Some(values) = value.as_array() else {
        return Err(metadata_json_error("pbc must be a length-3 boolean array"));
    };
    if values.len() != 3 || values.iter().any(|entry| !entry.is_boolean()) {
        return Err(metadata_json_error("pbc must be a length-3 boolean array"));
    }
    Ok(())
}

/// Validate optional `bonds` frame topology metadata.
///
/// Each element is either a length-2 non-negative integer pair `[i, j]` or an
/// object `{"i": i, "j": j, "order"?: integer}`. Indices are 0-based into
/// `atom_data` order (parser does not yet know atom count at metadata time;
/// bounds are enforced when projecting to chemfiles / selection).
fn validate_bonds_metadata(value: &Value) -> Result<(), ParseError> {
    let Some(items) = value.as_array() else {
        return Err(metadata_json_error("bonds must be an array"));
    };
    for (idx, item) in items.iter().enumerate() {
        if let Some(pair) = item.as_array() {
            if pair.len() != 2 {
                return Err(metadata_json_error(format!(
                    "bonds[{idx}] pair must have exactly two indices"
                )));
            }
            for (k, entry) in pair.iter().enumerate() {
                let Some(n) = entry.as_u64() else {
                    return Err(metadata_json_error(format!(
                        "bonds[{idx}][{k}] must be a non-negative integer"
                    )));
                };
                if n > u32::MAX as u64 {
                    return Err(metadata_json_error(format!(
                        "bonds[{idx}][{k}] index exceeds u32"
                    )));
                }
            }
            continue;
        }
        if let Some(obj) = item.as_object() {
            for key in ["i", "j"] {
                let Some(entry) = obj.get(key) else {
                    return Err(metadata_json_error(format!(
                        "bonds[{idx}] object must include \"{key}\""
                    )));
                };
                let Some(n) = entry.as_u64() else {
                    return Err(metadata_json_error(format!(
                        "bonds[{idx}].{key} must be a non-negative integer"
                    )));
                };
                if n > u32::MAX as u64 {
                    return Err(metadata_json_error(format!(
                        "bonds[{idx}].{key} index exceeds u32"
                    )));
                }
            }
            if let Some(order) = obj.get("order")
                && order.as_i64().is_none()
            {
                return Err(metadata_json_error(format!(
                    "bonds[{idx}].order must be an integer when present"
                )));
            }
            continue;
        }
        return Err(metadata_json_error(format!(
            "bonds[{idx}] must be [i, j] or {{\"i\": i, \"j\": j, \"order\"?: ...}}"
        )));
    }
    Ok(())
}

fn validate_lattice_vectors_metadata(value: &Value) -> Result<(), ParseError> {
    let Some(rows) = value.as_array() else {
        return Err(metadata_json_error(
            "lattice_vectors must be a 3x3 numeric array",
        ));
    };
    if rows.len() != 3 {
        return Err(metadata_json_error(
            "lattice_vectors must be a 3x3 numeric array",
        ));
    }
    for row in rows {
        let Some(entries) = row.as_array() else {
            return Err(metadata_json_error(
                "lattice_vectors must be a 3x3 numeric array",
            ));
        };
        if entries.len() != 3
            || entries
                .iter()
                .any(|entry| !entry.as_f64().is_some_and(|n| n.is_finite()))
        {
            return Err(metadata_json_error(
                "lattice_vectors must be a 3x3 numeric array",
            ));
        }
    }
    Ok(())
}

std::thread_local! {
    static DECLARED_VELOCITIES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn note_declared_velocities(yes: bool) {
    DECLARED_VELOCITIES.with(|flag| flag.set(yes));
}

/// True when this thread's current frame declared a velocities section.
pub(crate) fn declared_velocities() -> bool {
    DECLARED_VELOCITIES.with(|flag| flag.get())
}

/// Spaces and tabs only. CON-file.4 does not ignore a form feed.
fn trim_space_tab(line: &str) -> &str {
    line.trim_matches(|c: char| c == ' ' || c == '\t')
}

/// CON-cell.7. The columnar reader and the frame reader share this check.
/// `lattice_vectors` wins over lines 3-4 (CON-cell.1). Lengths and angles
/// outside (0, 180) are validate-mode checks (CON-validate.4).
pub(crate) fn reject_impossible_cell(
    angles: [f64; 3],
    has_lattice: bool,
) -> Result<(), ParseError> {
    if !has_lattice
        && angles
            .iter()
            .all(|angle| angle.is_finite() && *angle > 0.0 && *angle < 180.0)
    {
        crate::types::require_real_cell(angles)?;
    }
    Ok(())
}

/// True when line 2 is a JSON object that carries `lattice_vectors`.
pub(crate) fn line_declares_lattice(line: &str) -> bool {
    let trimmed = trim_space_tab(line);
    if !trimmed.starts_with('{') || !trimmed.contains("lattice_vectors") {
        return false;
    }
    match parse_metadata_value(trimmed) {
        Ok(value) => value.get(crate::types::meta::LATTICE_VECTORS).is_some(),
        Err(_) => false,
    }
}

/// CON-line2.23. A repeated name in any object on line 2 is
/// InvalidMetadataJson. A document this scan does not understand is left to
/// the JSON parser, including a nesting depth past 127 (CON-line2.18).
fn reject_duplicate_names(line: &str) -> Result<(), ParseError> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    skip_json_ws(bytes, &mut i);
    if i >= bytes.len() || bytes[i] != b'{' {
        return Ok(());
    }
    match scan_json_value(bytes, &mut i, 0) {
        JsonScan::Duplicate => Err(metadata_json_error("a JSON object repeats a name")),
        JsonScan::Done | JsonScan::Defer => Ok(()),
    }
}

enum JsonScan {
    Done,
    Duplicate,
    Defer,
}

fn scan_json_value(bytes: &[u8], i: &mut usize, depth: usize) -> JsonScan {
    if depth > 127 {
        return JsonScan::Defer;
    }
    skip_json_ws(bytes, i);
    if *i >= bytes.len() {
        return JsonScan::Defer;
    }
    match bytes[*i] {
        b'{' => scan_json_object(bytes, i, depth),
        b'[' => scan_json_array(bytes, i, depth),
        b'"' => match scan_json_string(bytes, i) {
            Some(_) => JsonScan::Done,
            None => JsonScan::Defer,
        },
        b't' => scan_json_lit(bytes, i, b"true"),
        b'f' => scan_json_lit(bytes, i, b"false"),
        b'n' => scan_json_lit(bytes, i, b"null"),
        b'-' | b'0'..=b'9' => {
            skip_json_number(bytes, i);
            JsonScan::Done
        }
        _ => JsonScan::Defer,
    }
}

fn scan_json_object(bytes: &[u8], i: &mut usize, depth: usize) -> JsonScan {
    *i += 1;
    let mut keys: HashSet<String> = HashSet::new();
    loop {
        skip_json_ws(bytes, i);
        if *i >= bytes.len() {
            return JsonScan::Defer;
        }
        if bytes[*i] == b'}' {
            *i += 1;
            return JsonScan::Done;
        }
        if !keys.is_empty() {
            if bytes[*i] != b',' {
                return JsonScan::Defer;
            }
            *i += 1;
            skip_json_ws(bytes, i);
        }
        if *i >= bytes.len() || bytes[*i] != b'"' {
            return JsonScan::Defer;
        }
        let Some(key) = scan_json_string(bytes, i) else {
            return JsonScan::Defer;
        };
        if !keys.insert(key) {
            return JsonScan::Duplicate;
        }
        skip_json_ws(bytes, i);
        if *i >= bytes.len() || bytes[*i] != b':' {
            return JsonScan::Defer;
        }
        *i += 1;
        match scan_json_value(bytes, i, depth + 1) {
            JsonScan::Done => {}
            other => return other,
        }
    }
}

fn scan_json_array(bytes: &[u8], i: &mut usize, depth: usize) -> JsonScan {
    *i += 1;
    let mut any = false;
    loop {
        skip_json_ws(bytes, i);
        if *i >= bytes.len() {
            return JsonScan::Defer;
        }
        if bytes[*i] == b']' {
            *i += 1;
            return JsonScan::Done;
        }
        if any {
            if bytes[*i] != b',' {
                return JsonScan::Defer;
            }
            *i += 1;
        }
        any = true;
        match scan_json_value(bytes, i, depth + 1) {
            JsonScan::Done => {}
            other => return other,
        }
    }
}

fn scan_json_lit(bytes: &[u8], i: &mut usize, lit: &[u8]) -> JsonScan {
    if bytes[*i..].starts_with(lit) {
        *i += lit.len();
        JsonScan::Done
    } else {
        JsonScan::Defer
    }
}

fn skip_json_number(bytes: &[u8], i: &mut usize) {
    if bytes.get(*i) == Some(&b'-') {
        *i += 1;
    }
    while matches!(bytes.get(*i), Some(b'0'..=b'9')) {
        *i += 1;
    }
    if bytes.get(*i) == Some(&b'.') {
        *i += 1;
        while matches!(bytes.get(*i), Some(b'0'..=b'9')) {
            *i += 1;
        }
    }
    if matches!(bytes.get(*i), Some(b'e' | b'E')) {
        *i += 1;
        if matches!(bytes.get(*i), Some(b'+' | b'-')) {
            *i += 1;
        }
        while matches!(bytes.get(*i), Some(b'0'..=b'9')) {
            *i += 1;
        }
    }
}

fn scan_json_string(bytes: &[u8], i: &mut usize) -> Option<String> {
    if bytes.get(*i) != Some(&b'"') {
        return None;
    }
    *i += 1;
    let mut out = String::new();
    while *i < bytes.len() {
        let b = bytes[*i];
        *i += 1;
        match b {
            b'"' => return Some(out),
            b'\\' => {
                let escaped = *bytes.get(*i)?;
                *i += 1;
                match escaped {
                    b'"' | b'\\' | b'/' => out.push(escaped as char),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => out.push(decode_json_u(bytes, i)?),
                    _ => return None,
                }
            }
            c if c < 0x20 => return None,
            c if c < 0x80 => out.push(c as char),
            _ => {
                *i -= 1;
                let (ch, width) = utf8_char_at(bytes, *i)?;
                out.push(ch);
                *i += width;
            }
        }
    }
    None
}

/// One UTF-8 scalar at `i`. Validating the remainder of the line would
/// rescan every later byte for each character.
fn utf8_char_at(bytes: &[u8], i: usize) -> Option<(char, usize)> {
    let width = match *bytes.get(i)? {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return None,
    };
    let end = i.checked_add(width)?;
    let text = std::str::from_utf8(bytes.get(i..end)?).ok()?;
    let ch = text.chars().next()?;
    if ch.len_utf8() != width {
        return None;
    }
    Some((ch, width))
}

fn decode_json_u(bytes: &[u8], i: &mut usize) -> Option<char> {
    let unit = json_hex4(bytes, i)?;
    if (0xD800..=0xDBFF).contains(&unit) {
        if bytes.get(*i) != Some(&b'\\') || bytes.get(*i + 1) != Some(&b'u') {
            return None;
        }
        *i += 2;
        let low = json_hex4(bytes, i)?;
        if !(0xDC00..=0xDFFF).contains(&low) {
            return None;
        }
        let cp = 0x10000 + (((unit - 0xD800) << 10) | (low - 0xDC00));
        return char::from_u32(cp);
    }
    if (0xDC00..=0xDFFF).contains(&unit) {
        return None;
    }
    char::from_u32(unit)
}

fn json_hex4(bytes: &[u8], i: &mut usize) -> Option<u32> {
    if *i + 4 > bytes.len() {
        return None;
    }
    let text = std::str::from_utf8(&bytes[*i..*i + 4]).ok()?;
    let value = u32::from_str_radix(text, 16).ok()?;
    *i += 4;
    Some(value)
}

/// Parse line 2. An unreserved number that is not a finite binary64 does not
/// reject the frame (CON-line2.21). The metadata line keeps that token. The
/// value used for the schema walk is a string of the same spelling, because
/// it is not a binary64. A reserved key still rejects (CON-line2.19).
pub(crate) fn parse_metadata_value(line: &str) -> Result<serde_json::Value, ParseError> {
    reject_duplicate_names(line)?;
    match serde_json::from_str(line) {
        Ok(value) => Ok(value),
        Err(err) => match relax_unreserved_overflow(line) {
            Some(relaxed) => serde_json::from_str(&relaxed)
                .map_err(|err| ParseError::InvalidMetadataJson(err.to_string())),
            None => Err(ParseError::InvalidMetadataJson(err.to_string())),
        },
    }
}

/// Replace an out-of-range number under a key this document does not reserve
/// with a JSON string of that token. `None` when nothing was replaced, or
/// when a reserved key holds the bad number.
pub(crate) fn relax_unreserved_overflow(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len() + 2);
    let mut i = 0usize;
    let mut pending_key: Option<String> = None;
    let mut stack: Vec<Option<String>> = Vec::new();
    let mut replaced = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            let start = i;
            i += 1;
            let mut has_escape = false;
            while i < bytes.len() {
                let c = bytes[i];
                if c == b'\\' && i + 1 < bytes.len() {
                    has_escape = true;
                    i += 2;
                    continue;
                }
                if c == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let raw = &line[start..i];
            out.push_str(raw);
            let mut j = i;
            while j < bytes.len() && is_field_ws(bytes[j]) {
                j += 1;
            }
            if bytes.get(j) == Some(&b':') {
                let decoded = if has_escape {
                    serde_json::from_str::<String>(raw).ok()?
                } else {
                    raw.get(1..raw.len().saturating_sub(1))?.to_string()
                };
                pending_key = Some(decoded);
            }
            continue;
        }
        if b == b'{' || b == b'[' {
            stack.push(pending_key.take());
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'}' || b == b']' {
            stack.pop();
            pending_key = None;
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b',' {
            pending_key = None;
            out.push(',');
            i += 1;
            continue;
        }
        if b == b'-' || b.is_ascii_digit() {
            let start = i;
            if bytes[i] == b'-' {
                i += 1;
            }
            while i < bytes.len()
                && (bytes[i].is_ascii_digit()
                    || matches!(bytes[i], b'.' | b'e' | b'E' | b'+' | b'-'))
            {
                i += 1;
            }
            let token = &line[start..i];
            // A token outside the JSON number grammar is malformed JSON
            // (CON-line2.2), not a number a reader cannot store.
            if !is_json_number(token) {
                return None;
            }
            let finite = token.parse::<f64>().ok().filter(|value| value.is_finite());
            if finite.is_none() {
                let top_key = if stack.len() == 1 {
                    pending_key.as_deref()
                } else {
                    stack.get(1).and_then(Option::as_deref)
                };
                if top_key.is_some_and(reserved_number_key) {
                    return None;
                }
                out.push('"');
                out.push_str(token);
                out.push('"');
                replaced = true;
                pending_key = None;
                continue;
            }
            out.push_str(token);
            pending_key = None;
            continue;
        }
        if !b.is_ascii() {
            return None;
        }
        out.push(b as char);
        i += 1;
    }
    replaced.then_some(out)
}

/// `-? (0 | [1-9][0-9]*) (. [0-9]+)? ([eE] [+-]? [0-9]+)?`, the number of RFC 8259.
fn is_json_number(token: &str) -> bool {
    let bytes = token.as_bytes();
    let mut i = usize::from(bytes.first() == Some(&b'-'));
    let digits = |i: &mut usize| {
        let start = *i;
        while bytes.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        *i - start
    };
    match bytes.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => {
            digits(&mut i);
        }
        _ => return false,
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        if digits(&mut i) == 0 {
            return false;
        }
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == bytes.len()
}

/// Top-level keys for which a non-finite JSON number is rejected.
///
/// The rejection is `InvalidMetadataJson`. The keys that must hold a
/// finite number are the version fields, the scalar frame numbers,
/// `lattice_vectors`, `section_arity`, and `bonds`. `bonds` carries
/// integer indices and an optional integer `order`. `potential` is an
/// object. A number inside it is not required to be finite, so that
/// key is not in this set. `pbc` is three booleans. A number under
/// `pbc` is the wrong type, and it is rejected with this same class,
/// so `pbc` is in the set.
fn reserved_number_key(key: &str) -> bool {
    matches!(
        key,
        meta::CON_SPEC_VERSION
            | meta::CON_SPEC_MINOR
            | meta::CON_SPEC_PATCH
            | meta::ENERGY
            | meta::TIME
            | meta::TIMESTEP
            | meta::CONVERGENCE_FMAX
            | meta::CONVERGENCE_ENERGY
            | meta::FMAX
            | meta::FRAME_INDEX
            | meta::NEB_BEAD
            | meta::NEB_BAND
            | meta::LATTICE_VECTORS
            | meta::PBC
            | meta::SECTION_ARITY
            | meta::BONDS
    )
}

/// Parses a line of whitespace-separated values into a vector of a specific type.
///
/// This generic helper function takes a string slice, splits it by whitespace,
/// and attempts to parse each substring into the target type `T`. The type `T`
/// must implement `std::str::FromStr`.
///
/// # Arguments
///
/// * `line` - A string slice representing a single line of data.
/// * `n` - The exact number of values expected on the line.
///
/// # Errors
///
/// * `ParseError::InvalidVectorLength` if the number of parsed values is not equal to `n`.
/// * Propagates any error from the `parse()` method of the target type `T`.
///
/// # Example
///
/// ```
/// use readcon_core::parser::parse_line_of_n;
/// let line = "10.5 20.0 30.5";
/// let values: Vec<f64> = parse_line_of_n(line, 3).unwrap();
/// assert_eq!(values, vec![10.5, 20.0, 30.5]);
///
/// let result = parse_line_of_n::<i32>(line, 2);
/// assert!(result.is_err());
/// ```
pub fn parse_line_of_n<T: std::str::FromStr>(line: &str, n: usize) -> Result<Vec<T>, ParseError>
where
    ParseError: From<<T as std::str::FromStr>::Err>,
{
    let values: Vec<T> = line
        .split_whitespace()
        .map(|s| s.parse::<T>())
        .collect::<Result<_, _>>()?;

    if values.len() == n {
        Ok(values)
    } else {
        Err(ParseError::InvalidVectorLength {
            expected: n,
            found: values.len(),
        })
    }
}

/// Parses the 9-line header of a `.con` file frame from an iterator.
///
/// This function consumes the next 9 lines from the given line iterator to
/// construct a `FrameHeader`. The iterator is advanced by 9 lines on success.
///
/// # Arguments
///
/// * `lines` - A mutable reference to an iterator that yields string slices.
///
/// # Errors
///
/// * `ParseError::IncompleteHeader` if the iterator has fewer than 9 lines remaining.
/// * Propagates any errors from `parse_line_of_n` if the numeric data within
///   the header is malformed.
///
/// # Panics
///
/// This function will panic if the intermediate vectors for box dimensions or angles,
/// after being successfully parsed, cannot be converted into fixed-size arrays.
/// This should not happen if `parse_line_of_n` is used correctly with `n=3`.
pub fn parse_frame_header<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
) -> Result<FrameHeader, ParseError> {
    parse_frame_header_inner(lines)
}

pub(crate) fn parse_frame_header_inner<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
) -> Result<FrameHeader, ParseError> {
    let prebox1 = lines
        .next()
        .ok_or(ParseError::IncompleteHeader)?
        .to_string();
    // CON-file.2: no frame may begin with U+FEFF.
    if prebox1.starts_with('\u{feff}') {
        return Err(ParseError::ValidationError(
            "frame begins with a byte-order mark".into(),
        ));
    }
    note_declared_velocities(false);
    let prebox2_raw = lines.next().ok_or(ParseError::IncompleteHeader)?;

    // Line 2: if it starts with '{', parse as JSON metadata (spec v2+).
    // Otherwise treat as a legacy (pre-v2) file with spec_version = 1.
    // One JSON object and nothing else (CON-line2.1). Only spaces and tabs
    // are ignored around the object (CON-file.4).
    let trimmed = trim_space_tab(prebox2_raw);
    let (spec_version, sections, validate, sections_declared, has_lattice) =
        if trimmed == "{\"con_spec_version\":2}" {
            // The line written by every stock trajectory. Same object the
            // JSON parser would build: major 2, no extra keys.
            (2, Vec::new(), false, false, false)
        } else if let Some(ver) = simple_metadata_version(trimmed) {
            // A header whose only keys are the spec version, an optional
            // minor, and a units object. Every byte is still read. Any
            // other key falls through to the general parser.
            (ver, Vec::new(), false, false, false)
        } else if trimmed.starts_with('{') {
            let minor_spans = top_level_minor_spans(trimmed);
            if minor_spans.len() > 1 {
                return Err(metadata_json_error(DUPLICATE_CON_SPEC_MINOR));
            }
            // A repeated minor is CON-line2.14. A reserved version field
            // whose integer literal does not fit in u64 is CON-line2.22.
            // Malformed JSON still surfaces first.
            let mut json_val = parse_metadata_value(trimmed)?;
            if let Some(field) = oversized_integer_version_field(trimmed) {
                return Err(integer_version_field_limit(&field));
            }
            let json_obj = json_val.as_object_mut().ok_or_else(|| {
                ParseError::InvalidMetadataJson("expected a JSON object".to_string())
            })?;
            let ver_value = json_obj
                .get(meta::CON_SPEC_VERSION)
                .ok_or(ParseError::MissingSpecVersion)?;
            let ver = match json_major_token(ver_value) {
                MajorToken::Number(ver) => ver,
                MajorToken::Negative => return Err(negative_major_error()),
                MajorToken::NotInteger => {
                    return Err(ParseError::InvalidMetadataJson(
                        "con_spec_version must be a JSON integer, the major version".into(),
                    ));
                }
            };
            if let Some(reported) = rejected_spec_major(ver) {
                return Err(ParseError::UnsupportedVersion(reported));
            }
            let ver = ver as u32;
            // JSON majors 0 and 1 are UnsupportedVersion (CON-line2.5).
            // An unknown major is UnsupportedVersion (CON-line2.6).
            // Unknown minors of a known major are accepted (CON-line2.7, CON-status.1).
            if ver == 0 || ver == 1 || ver > crate::CON_SPEC_VERSION {
                return Err(ParseError::UnsupportedVersion(ver));
            }
            if ver >= 3 {
                match json_obj.get(meta::UNITS) {
                    Some(u) => {
                        crate::units::validate_units_metadata_for_version(ver, u)
                            .map_err(|e| ParseError::InvalidUnits(format!("v3 units: {e}")))?;
                    }
                    None => {
                        return Err(ParseError::InvalidUnits(
                        "con_spec_version >= 3 requires metadata \"units\" with length and energy"
                            .into(),
                    ));
                    }
                }
            }
            if ver >= 2
                && let Some(units) = json_obj.get(meta::UNITS)
            {
                crate::units::enforce_velocity_precedence(ver, units)
                    .map_err(|e| ParseError::InvalidUnits(format!("units: {e}")))?;
            }

            // Single pass over the JSON object: collect sections, capture the
            // validate flag, copy the rest into metadata. Folds the previous
            // pre-extract get(validate) + re-iterate pattern into one walk.
            let mut sections: Vec<String> = Vec::new();
            let mut sections_declared = false;
            let mut validate = false;
            let mut has_lattice = false;
            for (k, v) in json_obj.iter() {
                match k.as_str() {
                    meta::CON_SPEC_VERSION => {}
                    meta::CON_SPEC_MINOR | meta::CON_SPEC_PATCH => {
                        if json_u64(v).is_none() {
                            return Err(integer_version_field_limit(k));
                        }
                    }
                    meta::IDS_PERSISTENT => {
                        if !v.is_boolean() {
                            return Err(metadata_json_error("ids_persistent must be a boolean"));
                        }
                    }
                    meta::LATTICE_VECTORS => {
                        validate_lattice_vectors_metadata(v)?;
                        has_lattice = true;
                    }
                    meta::PBC => validate_pbc_metadata(v)?,
                    meta::ENERGY => validate_metadata_number(k, v)?,
                    meta::SECTION_ARITY => {
                        validate_section_arity_value(v)?;
                    }
                    meta::SECTIONS => {
                        sections_declared = true;
                        let arr = v.as_array().ok_or_else(|| {
                            metadata_json_error("sections must be an array of strings")
                        })?;
                        sections.reserve(arr.len());
                        let mut seen = HashSet::with_capacity(arr.len());
                        for entry in arr {
                            let s = entry.as_str().ok_or_else(|| {
                                metadata_json_error("sections must be an array of strings")
                            })?;
                            if !seen.insert(s) {
                                return Err(metadata_json_error(format!(
                                    "duplicate section name '{s}'"
                                )));
                            }
                            sections.push(s.to_string());
                        }
                    }
                    meta::VALIDATE => {
                        validate = match v {
                            Value::Bool(b) => *b,
                            _ => return Err(metadata_json_error("validate must be a boolean")),
                        };
                    }
                    _ => {}
                }
            }

            // Strict-mode schema check fires only when the file requested
            // it. Hot-path parses (validate=false) skip the per-key match.
            if validate {
                validate_metadata_schema(json_obj)?;
            }

            // Reserved-key types apply in every mode (CON-line2.13).
            validate_reserved_key_types(json_obj)?;

            if ver < 3
                && let Some(units) = json_obj.get(meta::UNITS)
            {
                crate::units::validate_present_unit_dimensions(units)?;
            }
            // Unknown names are line 2 (CON-section.7, CON-section.9, CON-error.4).
            let minor =
                crate::types::FrameMeta::from_shared(std::sync::Arc::from(trimmed)).spec_minor();
            reject_unknown_sections(json_obj, &sections, ver, minor)?;
            let has_declared_velocities =
                sections_declared && sections.iter().any(|name| name == SECTION_VELOCITIES);
            note_declared_velocities(has_declared_velocities);
            debug_assert_eq!(declared_velocities(), has_declared_velocities);

            (ver, sections, validate, sections_declared, has_lattice)
        } else {
            // Legacy file: no JSON metadata line.
            (1_u32, Vec::new(), false, false, false)
        };
    let prebox2 = prebox2_raw.to_string();

    let boxl_vec = parse_cell_line(lines.next().ok_or(ParseError::IncompleteHeader)?, "boxl")?;
    // CON-validate.4 on line 3, before the count lines (CON-error.4).
    if validate {
        reject_validate_lengths(&boxl_vec)?;
    }
    let angles_vec = parse_cell_line(lines.next().ok_or(ParseError::IncompleteHeader)?, "angles")?;
    let angles: [f64; 3] = angles_vec.as_slice().try_into().unwrap();
    reject_impossible_cell(angles, has_lattice)?;
    // CON-validate.4 on the angles line, before a later count error.
    if validate {
        reject_validate_angles(&angles_vec)?;
    }
    let postbox1 = lines
        .next()
        .ok_or(ParseError::IncompleteHeader)?
        .to_string();
    let postbox2 = lines
        .next()
        .ok_or(ParseError::IncompleteHeader)?
        .to_string();
    let natm_types_line = lines.next().ok_or(ParseError::IncompleteHeader)?;
    let natm_types = parse_count_line(natm_types_line, 1)?[0];
    // A type count of 0 is a zero-atom frame (CON-count.1, CON-count.4).
    // A per-type count of 0 is InvalidCount only when the type count is >= 1.
    let (natms_per_type, masses_per_type) = if natm_types == 0 {
        read_zero_atom_tail(|| lines.next())?;
        (Vec::new(), Vec::new())
    } else {
        let natms_per_type = parse_count_line(
            lines.next().ok_or(ParseError::IncompleteHeader)?,
            natm_types,
        )?;
        if natms_per_type.contains(&0) {
            return Err(ParseError::InvalidCount(
                "each per-type count must be >= 1".into(),
            ));
        }
        let masses_per_type = parse_line_of_n_f64(
            lines.next().ok_or(ParseError::IncompleteHeader)?,
            natm_types,
        )?;
        (natms_per_type, masses_per_type)
    };
    if validate {
        validate_masses(&masses_per_type)?;
    }
    let shared_line = intern_repeated_line(&prebox2);
    let metadata = crate::types::FrameMeta::from_shared(std::sync::Arc::clone(&shared_line));
    Ok(FrameHeader {
        prebox_header: PreboxHeader {
            user: prebox1,
            metadata_line: shared_line,
        },
        boxl: boxl_vec.try_into().unwrap(),
        angles: angles_vec.try_into().unwrap(),
        postbox_header: [postbox1, postbox2],
        natm_types,
        natms_per_type,
        masses_per_type,
        spec_version,
        metadata,
        sections,
        strict_validation: validate,
        sections_declared,
        ids_from_file: true,
    })
}

// A trajectory stamps the same metadata line on every frame. A fresh
// `Arc` per frame showed up in the all-frames read.
thread_local! {
    static SEQUENTIAL_PLAIN: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

pub(crate) fn reset_sequential_plain() {
    SEQUENTIAL_PLAIN.with(|flag| flag.set(true));
}

pub(crate) fn note_not_sequential_plain() {
    SEQUENTIAL_PLAIN.with(|flag| flag.set(false));
}

pub(crate) fn take_sequential_plain() -> bool {
    SEQUENTIAL_PLAIN.with(|flag| flag.get())
}

fn intern_repeated_line(line: &str) -> std::sync::Arc<str> {
    thread_local! {
        static RECENT: std::cell::RefCell<Vec<std::sync::Arc<str>>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    RECENT.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(found) = slot.iter().find(|item| item.as_ref() == line) {
            return std::sync::Arc::clone(found);
        }
        let fresh: std::sync::Arc<str> = std::sync::Arc::from(line);
        if slot.len() == 8 {
            slot.remove(0);
        }
        slot.push(std::sync::Arc::clone(&fresh));
        fresh
    })
}

/// Spec line limited to `con_spec_version`, optional `con_spec_minor`, and `units`.
///
/// Returns the major version when the object is exactly that shape and a
/// present `length` or `energy` has the matching dimension. Version 3 or
/// newer also requires both. Anything else is `None` so the general JSON
/// parser can accept or reject it.
fn simple_metadata_version(line: &str) -> Option<u32> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let skip = |i: &mut usize| {
        while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    let eat = |i: &mut usize, byte: u8| -> bool {
        skip(i);
        if *i < bytes.len() && bytes[*i] == byte {
            *i += 1;
            true
        } else {
            false
        }
    };
    let quoted = |i: &mut usize| -> Option<&str> {
        skip(i);
        if *i >= bytes.len() || bytes[*i] != b'"' {
            return None;
        }
        *i += 1;
        let start = *i;
        while *i < bytes.len() && bytes[*i] != b'"' {
            if bytes[*i] == b'\\' {
                return None;
            }
            *i += 1;
        }
        if *i >= bytes.len() {
            return None;
        }
        let text = std::str::from_utf8(&bytes[start..*i]).ok()?;
        *i += 1;
        Some(text)
    };
    let nonneg_int_token = |i: &mut usize| -> Option<&str> {
        skip(i);
        let start = *i;
        if *i < bytes.len() && bytes[*i] == b'-' {
            return None;
        }
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        if start == *i || (bytes[start] == b'0' && *i > start + 1) {
            return None;
        }
        std::str::from_utf8(&bytes[start..*i]).ok()
    };
    let integer = |i: &mut usize| -> Option<u64> { nonneg_int_token(i)?.parse().ok() };
    if !eat(&mut i, b'{') {
        return None;
    }
    let mut version = None;
    let mut saw_minor = false;
    let mut saw_units = false;
    let mut length = None;
    let mut energy = None;
    let mut saw_mass = false;
    let mut saw_time = false;
    let mut saw_force = false;
    loop {
        skip(&mut i);
        if i < bytes.len() && bytes[i] == b'}' {
            i += 1;
            break;
        }
        if (version.is_some() || saw_minor || saw_units) && !eat(&mut i, b',') {
            return None;
        }
        let key = quoted(&mut i)?;
        if !eat(&mut i, b':') {
            return None;
        }
        match key {
            "con_spec_version" if version.is_none() => version = Some(integer(&mut i)?),
            "con_spec_minor" if !saw_minor => {
                let tok = nonneg_int_token(&mut i)?;
                // CON-line2.22. A minor that does not fit in u64 is the
                // general parser's InvalidMetadataJson, shared with patch.
                if tok.parse::<u64>().is_err() {
                    return None;
                }
                saw_minor = true;
            }
            "units" if !saw_units => {
                saw_units = true;
                if !eat(&mut i, b'{') {
                    return None;
                }
                loop {
                    skip(&mut i);
                    if i < bytes.len() && bytes[i] == b'}' {
                        i += 1;
                        break;
                    }
                    if (length.is_some() || energy.is_some() || saw_mass || saw_time || saw_force)
                        && !eat(&mut i, b',')
                    {
                        return None;
                    }
                    let ukey = quoted(&mut i)?;
                    if !eat(&mut i, b':') {
                        return None;
                    }
                    let value = quoted(&mut i)?;
                    match ukey {
                        "length" if length.is_none() => length = Some(value),
                        "energy" if energy.is_none() => energy = Some(value),
                        "mass" if !saw_mass => {
                            if crate::units::validate_unit_for_quantity(ukey, value).is_err() {
                                return None;
                            }
                            saw_mass = true;
                        }
                        "time" if !saw_time => {
                            if crate::units::validate_unit_for_quantity(ukey, value).is_err() {
                                return None;
                            }
                            saw_time = true;
                        }
                        "force" if !saw_force => {
                            if crate::units::validate_unit_for_quantity(ukey, value).is_err() {
                                return None;
                            }
                            saw_force = true;
                        }
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
    }
    skip(&mut i);
    if i != bytes.len() {
        return None;
    }
    let ver = u32::try_from(version?).ok()?;
    if ver == 0 || ver == 1 || ver > crate::CON_SPEC_VERSION {
        return None;
    }
    if ver >= 3 {
        let length = length?;
        let energy = energy?;
        if length.trim().is_empty() || energy.trim().is_empty() {
            return None;
        }
        crate::units::validate_unit_for_quantity("length", length).ok()?;
        crate::units::validate_unit_for_quantity("energy", energy).ok()?;
    }
    // Version 2 may carry units. A present length or energy that has the
    // wrong dimension falls through, so the verdict is the general parser's
    // InvalidUnits on line 2, including when a minor is present.
    if ver < 3 {
        if let Some(value) = length
            && crate::units::validate_unit_for_quantity("length", value).is_err()
        {
            return None;
        }
        if let Some(value) = energy
            && crate::units::validate_unit_for_quantity("energy", value).is_err()
        {
            return None;
        }
    }
    Some(ver)
}

/// Parses a complete frame from a `.con` file, including its header and atomic data.
///
/// This function first parses the complete frame header and then uses the information within it
/// (specifically the number of atom types and atoms per type) to parse the subsequent
/// atom coordinate blocks.
///
/// Each atom takes one line, so the atom vectors reserve no more rows than the
/// upper bound of `lines.size_hint()`. With no upper bound, as for `str::lines`,
/// they grow as the rows arrive.
///
/// # Arguments
///
/// * `lines` - A mutable reference to an iterator that yields string slices for the frame.
///
/// # Errors
///
/// * `ParseError::IncompleteFrame` if the iterator ends before all expected
///   atomic data has been read.
/// * Propagates any errors from the underlying calls to `parse_frame_header` and
///   `parse_line_of_n`.
///
/// # Example
///
/// ```
/// use readcon_core::parser::parse_single_frame;
///
/// let frame_text = r#"
///Generated by test
///{"con_spec_version":2}
///10.0 10.0 10.0
///90.0 90.0 90.0
///POSTBOX LINE 1
///POSTBOX LINE 2
///2
///1 1
///12.011 1.008
///C
///Coordinates of Component 1
///1.0 1.0 1.0 0 1
///H
///Coordinates of Component 2
///2.0 2.0 2.0 0 2
/// "#;
///
/// let mut lines = frame_text.trim().lines();
/// let con_frame = parse_single_frame(&mut lines).unwrap();
///
/// assert_eq!(con_frame.header.natm_types, 2);
/// assert_eq!(con_frame.atom_data.len(), 2);
/// assert_eq!(&*con_frame.atom_data[0].symbol, "C");
/// assert_eq!(con_frame.atom_data[1].atom_id, 2);
/// ```
pub fn parse_single_frame<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
) -> Result<ConFrame, ParseError> {
    // The caller owns the iterator and may not be able to clone it. Section
    // detection, which needs a lookahead clone, runs later on a `LineStream`
    // that can probe (`MemchrLines`, or a `Peekable` whose source is `Clone`).
    let max_rows = lines.size_hint().1;
    parse_single_frame_ls(&mut IterStream(lines), max_rows)
}

/// Iterator adapter so [`parse_single_frame`] can satisfy [`LineStream`]
/// without requiring [`Clone`].
struct IterStream<I>(I);

impl<'a, I> Iterator for IterStream<I>
where
    I: Iterator<Item = &'a str>,
{
    type Item = &'a str;
    fn next(&mut self) -> Option<&'a str> {
        self.0.next()
    }
}

impl<'a, I> LineStream<'a> for IterStream<I>
where
    I: Iterator<Item = &'a str>,
{
    fn next_line(&mut self) -> Option<&'a str> {
        Iterator::next(self)
    }
    fn peek_line(&mut self) -> Option<&'a str> {
        None
    }
}

struct CoordShell {
    atoms: Vec<crate::types::AtomDatum>,
    coords: Vec<f64>,
    ids: Vec<u64>,
}

thread_local! {
    static COORD_SHELLS: std::cell::RefCell<Vec<CoordShell>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Allocate `n_frames` coordinate shells on this thread before the parse.
///
/// One tight reservation, then each frame takes a shell. Doing the
/// reservations inside the parse mixed the allocator with the float
/// parse and made eight threads slower than the bytes they write.
#[cfg(feature = "parallel")]
pub(crate) fn prestash_coord_shells(n_frames: usize, n_atoms: usize) {
    // Small frames (the 32-atom strong-scaling files) are cheaper to
    // allocate inside the parse. A burst of shells ahead of those frames
    // made eight threads slower. Wide atoms, as in the weak-scaling
    // fixture, are the case the burst is for.
    if n_frames == 0 || n_atoms < 128 {
        return;
    }
    COORD_SHELLS.with(|pool| {
        let mut pool = pool.borrow_mut();
        pool.reserve(n_frames);
        for _ in 0..n_frames {
            pool.push(CoordShell {
                atoms: Vec::with_capacity(n_atoms),
                coords: Vec::with_capacity(n_atoms.saturating_mul(3)),
                ids: Vec::with_capacity(n_atoms),
            });
        }
    });
}

#[cfg(feature = "parallel")]
pub(crate) fn clear_coord_shells() {
    COORD_SHELLS.with(|pool| pool.borrow_mut().clear());
}

fn take_coord_shell(n_atoms: usize) -> Option<CoordShell> {
    COORD_SHELLS.with(|pool| {
        let shell = pool.borrow_mut().pop()?;
        if shell.atoms.capacity() >= n_atoms
            && shell.coords.capacity() >= n_atoms.saturating_mul(3)
            && shell.ids.capacity() >= n_atoms
        {
            Some(shell)
        } else {
            None
        }
    })
}

/// Columns every atom line has: x, y, z and the flag (spec "Coordinates",
/// CON-num.9). The id column is optional (CON-id.9).
const COORD_ROW_MIN_COLUMNS: usize = 4;

/// Fewest bytes an atom line takes, as in `0 0 0 0`: one byte for each of
/// the [`COORD_ROW_MIN_COLUMNS`] columns and one separator between each
/// pair. Newlines and the symbol and label lines only add bytes, so `n`
/// unread bytes hold at most `n / MIN_COORD_ROW_BYTES` atom lines.
pub(crate) const MIN_COORD_ROW_BYTES: usize = 2 * COORD_ROW_MIN_COLUMNS - 1;

/// Frame parse over a [`LineStream`].
///
/// Coordinate rows go through [`LineStream::next_coord_row`] so the memchr
/// cursor can fuse the newline scan with numeric parse. Positions, ids, and
/// flags land in flat buffers; [`AtomDatum`] values are built from those
/// buffers afterwards (one `Vec` allocation, no per-atom heap traffic).
///
/// `max_rows` bounds the atom lines the rest of the input can hold, and is
/// `None` when that is unknown. The buffers reserve no more atoms than it
/// allows, so a header that declares more atoms than the input holds
/// cannot force a large allocation. The declared counts still decide how
/// many rows are read, and so which error is reported.
pub(crate) fn parse_single_frame_ls<'a, L>(
    lines: &mut L,
    max_rows: Option<usize>,
) -> Result<ConFrame, ParseError>
where
    L: LineStream<'a> + Iterator<Item = &'a str>,
{
    reset_sequential_plain();
    let header = parse_frame_header_inner(lines)?;
    // A count the unread input can hold stays in this function, on the same
    // reservation and `Arc` bump as before the bound existed. A count that
    // cannot fit is a separate cold function so it does not shape this loop.
    let Some(total_atoms) = fitting_atom_count(&header.natms_per_type, max_rows) else {
        return parse_oversized_frame(lines, header, max_rows);
    };
    let validate = header.strict_validation;
    use crate::storage_dtype::{ElementKind, FloatArray2};
    let dt = header.metadata.dtypes();
    let f64_positions = dt.positions == ElementKind::Float64;
    if !f64_positions {
        note_not_sequential_plain();
    }
    let shell = take_coord_shell(total_atoms);
    let (mut pos_flat, mut ids, mut atom_data) = match shell {
        Some(shell) => (shell.coords, shell.ids, shell.atoms),
        None => (
            Vec::with_capacity(total_atoms.saturating_mul(3)),
            Vec::with_capacity(total_atoms),
            Vec::with_capacity(total_atoms),
        ),
    };
    let mut positions_other = if f64_positions {
        None
    } else {
        Some(FloatArray2::zeros(dt.positions, total_atoms, 3))
    };
    let mut global_atom_idx: u64 = 0;
    for (type_idx, num_atoms) in header.natms_per_type.iter().enumerate() {
        let symbol_line = lines.next().ok_or(ParseError::IncompleteFrame)?;
        let symbol: Arc<str> = Arc::from(symbol_line.trim());
        let coord_label = lines.next().ok_or(ParseError::IncompleteFrame)?;
        // CON-coord.1. The label is checked in every mode. The symbol check
        // stays inside validate (CON-validate.4).
        let expected_label = format!("Coordinates of Component {}", type_idx + 1);
        if !labels_equal(coord_label, &expected_label) {
            return Err(ParseError::ValidationError(format!(
                "expected coordinate label {expected_label:?}, found {coord_label:?}"
            )));
        }
        if validate {
            validate_coordinate_component(type_idx, symbol.as_ref(), coord_label)?;
        }
        global_atom_idx = ingest_coord_rows(
            lines,
            *num_atoms,
            header.spec_version,
            global_atom_idx,
            &symbol,
            CoordSink {
                pos_flat: &mut pos_flat,
                ids: &mut ids,
                positions_other: &mut positions_other,
                atom_data: &mut atom_data,
            },
        )?;
    }
    let positions = if f64_positions {
        FloatArray2::from_f64_row_major(total_atoms, 3, pos_flat)
    } else {
        positions_other.expect("non-f64 positions allocated")
    };
    Ok(crate::types::con_frame_coords_only_with_ids(
        header, atom_data, positions, ids,
    ))
}

/// Atom total when it can use [`Vec::with_capacity`] safely.
///
/// `None` means the counts wrap, exceed `isize::MAX / 4`, or exceed the
/// unread atom lines. A `u32::MAX` count with no size hint is `None`: that
/// reservation is tens of GiB.
#[inline]
fn fitting_atom_count(counts: &[usize], max_rows: Option<usize>) -> Option<usize> {
    let mut total = 0usize;
    for &count in counts {
        total = total.checked_add(count)?;
    }
    if total > (isize::MAX as usize) / 4 {
        return None;
    }
    match max_rows {
        Some(rows) if total > rows => None,
        None if total > (1 << 20) => None,
        _ => Some(total),
    }
}

/// A header declared more atoms than the rest of the input can hold.
///
/// Reservations stay within `max_rows`. Rows are still read up to the
/// declared count, so a short file is `IncompleteFrame`.
#[cold]
#[inline(never)]
fn parse_oversized_frame<'a, L>(
    lines: &mut L,
    header: FrameHeader,
    max_rows: Option<usize>,
) -> Result<ConFrame, ParseError>
where
    L: LineStream<'a> + Iterator<Item = &'a str>,
{
    let validate = header.strict_validation;
    let total_atoms = header
        .natms_per_type
        .iter()
        .fold(0usize, |sum, &n| sum.saturating_add(n));
    let reserve_atoms = max_rows.map_or(0, |rows| total_atoms.min(rows));
    use crate::storage_dtype::FloatArray2;
    let dt = header.metadata.dtypes();
    let mut pos_flat = Vec::new();
    let _ = pos_flat.try_reserve_exact(reserve_atoms.saturating_mul(3));
    let mut ids = Vec::new();
    let _ = ids.try_reserve_exact(reserve_atoms);
    let mut atom_data: Vec<AtomDatum> = Vec::new();
    let _ = atom_data.try_reserve_exact(reserve_atoms);

    let mut global_atom_idx: u64 = 0;
    for (type_idx, num_atoms) in header.natms_per_type.iter().enumerate() {
        let symbol_line = lines.next().ok_or(ParseError::IncompleteFrame)?;
        let symbol: Arc<str> = Arc::from(symbol_line.trim());
        let coord_label = lines.next().ok_or(ParseError::IncompleteFrame)?;
        let expected_label = format!("Coordinates of Component {}", type_idx + 1);
        if !labels_equal(coord_label, &expected_label) {
            return Err(ParseError::ValidationError(format!(
                "expected coordinate label {expected_label:?}, found {coord_label:?}"
            )));
        }
        if validate {
            validate_coordinate_component(type_idx, symbol.as_ref(), coord_label)?;
        }
        global_atom_idx = ingest_coord_rows_cloned(
            lines,
            *num_atoms,
            header.spec_version,
            global_atom_idx,
            &symbol,
            ClonedRows {
                pos: &mut pos_flat,
                ids: &mut ids,
                atoms: &mut atom_data,
            },
        )?;
    }
    let mut positions = FloatArray2::from_f64_row_major(total_atoms, 3, pos_flat);
    positions.project_to(dt.positions);
    Ok(crate::types::con_frame_coords_only_with_ids(
        header, atom_data, positions, ids,
    ))
}

struct CoordSink<'a> {
    pos_flat: &'a mut Vec<f64>,
    ids: &'a mut Vec<u64>,
    positions_other: &'a mut Option<crate::storage_dtype::FloatArray2>,
    atom_data: &'a mut Vec<AtomDatum>,
}

/// Parse `n` coordinate rows into flat SoA buffers.
fn ingest_coord_rows<'a, L>(
    lines: &mut L,
    n: usize,
    spec_version: u32,
    global_atom_idx: u64,
    symbol: &Arc<str>,
    sink: CoordSink<'_>,
) -> Result<u64, ParseError>
where
    L: LineStream<'a>,
{
    let CoordSink {
        pos_flat,
        ids,
        positions_other,
        atom_data,
    } = sink;
    if positions_other.is_none() {
        return ingest_coord_rows_f64(
            lines,
            n,
            spec_version,
            global_atom_idx,
            symbol,
            pos_flat,
            ids,
            atom_data,
        );
    }
    let mut global_atom_idx = global_atom_idx;
    for _ in 0..n {
        let (xyz, fixed, atom_id) = lines.next_coord_row(spec_version, global_atom_idx)?;
        if let Some(pos) = positions_other.as_mut() {
            pos.set_f64_row(ids.len(), xyz);
        }
        ids.push(atom_id);
        // The frame keeps `positions_other`, not `pos_flat`, so an atom
        // cannot address `pos_flat` and owns its coordinates instead.
        atom_data.push(AtomDatum::coords(
            Arc::clone(symbol),
            xyz[0],
            xyz[1],
            xyz[2],
            fixed,
            atom_id,
        ));
        global_atom_idx += 1;
    }
    Ok(global_atom_idx)
}

/// Coordinate rows for the f64 storage path.
///
/// The symbol `Arc` is bumped once for the whole block. Cloning it per atom
/// was a visible share of the coordinate parse.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn ingest_coord_rows_f64<'a, L>(
    lines: &mut L,
    n: usize,
    spec_version: u32,
    mut global_atom_idx: u64,
    symbol: &Arc<str>,
    pos_flat: &mut Vec<f64>,
    ids: &mut Vec<u64>,
    atom_data: &mut Vec<AtomDatum>,
) -> Result<u64, ParseError>
where
    L: LineStream<'a>,
{
    #[cfg(feature = "parallel")]
    if n >= 4096 {
        let workers = wide_workers();
        if workers >= 2
            && try_ingest_coord_rows_parallel(
                lines,
                n,
                spec_version,
                global_atom_idx,
                symbol,
                workers,
                pos_flat,
                ids,
                atom_data,
            )
        {
            return Ok(global_atom_idx + n as u64);
        }
    }
    let mut shares = symbol_shares(symbol, n);
    for _ in 0..n {
        let (xyz, fixed, atom_id) = lines.next_coord_row(spec_version, global_atom_idx)?;
        if fixed != [false, false, false] || atom_id != global_atom_idx {
            note_not_sequential_plain();
        }
        let sym = shares.take();
        pos_flat.extend_from_slice(&xyz);
        ids.push(atom_id);
        atom_data.push(AtomDatum::coords(
            sym, xyz[0], xyz[1], xyz[2], fixed, atom_id,
        ));
        global_atom_idx += 1;
    }
    Ok(global_atom_idx)
}

#[cfg(feature = "parallel")]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn try_ingest_coord_rows_parallel<'a, L>(
    lines: &mut L,
    n: usize,
    spec_version: u32,
    global_atom_idx: u64,
    symbol: &Arc<str>,
    workers: usize,
    pos_flat: &mut Vec<f64>,
    ids: &mut Vec<u64>,
    atom_data: &mut Vec<AtomDatum>,
) -> bool
where
    L: LineStream<'a>,
{
    let Some(block) = lines.try_take_coord_block(n, spec_version, global_atom_idx, symbol, workers)
    else {
        return false;
    };
    // Keep a reservation that covers the whole frame so the next
    // species group does not allocate a second positions buffer.
    if pos_flat.is_empty() && block.xyz.capacity() >= pos_flat.capacity() {
        *pos_flat = block.xyz;
    } else {
        pos_flat.extend_from_slice(&block.xyz);
    }
    if ids.is_empty() {
        *ids = block.ids;
    } else {
        ids.extend_from_slice(&block.ids);
    }
    if atom_data.is_empty() {
        *atom_data = block.atoms;
    } else {
        atom_data.extend(block.atoms);
    }
    true
}

struct ClonedRows<'a> {
    pos: &'a mut Vec<f64>,
    ids: &'a mut Vec<u64>,
    atoms: &'a mut Vec<AtomDatum>,
}

/// Coordinate rows when the declared count must not bump an `Arc` by `n`.
fn ingest_coord_rows_cloned<'a, L>(
    lines: &mut L,
    n: usize,
    spec_version: u32,
    mut global_atom_idx: u64,
    symbol: &Arc<str>,
    rows: ClonedRows<'_>,
) -> Result<u64, ParseError>
where
    L: LineStream<'a>,
{
    let ClonedRows {
        pos: pos_flat,
        ids,
        atoms: atom_data,
    } = rows;
    for _ in 0..n {
        let (xyz, fixed, atom_id) = lines.next_coord_row(spec_version, global_atom_idx)?;
        pos_flat.extend_from_slice(&xyz);
        ids.push(atom_id);
        atom_data.push(AtomDatum::coords(
            Arc::clone(symbol),
            xyz[0],
            xyz[1],
            xyz[2],
            fixed,
            atom_id,
        ));
        global_atom_idx += 1;
    }
    Ok(global_atom_idx)
}

/// `n` extra strong references to `symbol`, taken one at a time.
///
/// `Arc<str>` stores the header (strong count, weak count) immediately
/// before the bytes. One `fetch_add` covers the block; each [`SymbolShares::take`]
/// turns one of those counts into an `Arc`. Leftovers drop with the guard.
struct SymbolShares {
    data: *const u8,
    len: usize,
    left: usize,
}

impl SymbolShares {
    fn raw(&self) -> *const str {
        std::ptr::slice_from_raw_parts(self.data, self.len) as *const str
    }

    fn take(&mut self) -> Arc<str> {
        debug_assert!(self.left > 0);
        self.left -= 1;
        unsafe { Arc::from_raw(self.raw()) }
    }
}

impl Drop for SymbolShares {
    fn drop(&mut self) {
        for _ in 0..self.left {
            drop(unsafe { Arc::from_raw(self.raw()) });
        }
        self.left = 0;
    }
}

fn symbol_shares(symbol: &Arc<str>, n: usize) -> SymbolShares {
    if n == 0 {
        return SymbolShares {
            data: std::ptr::null(),
            len: 0,
            left: 0,
        };
    }
    let data = Arc::as_ptr(symbol);
    let offset = arc_str_header(symbol.as_ref());
    // SAFETY: `Arc::as_ptr` points at the `str` inside the allocation, and
    // the two atomic counts sit in front of it. This is the same subtraction
    // `Arc::increment_strong_count` performs, done once for `n` clones.
    let bytes = data as *const u8;
    let strong = unsafe { bytes.sub(offset) as *const AtomicUsize };
    unsafe { (*strong).fetch_add(n, Ordering::Relaxed) };
    SymbolShares {
        data: bytes,
        len: symbol.len(),
        left: n,
    }
}

fn arc_str_header(text: &str) -> usize {
    let header = 2 * std::mem::size_of::<usize>();
    let align = std::mem::align_of_val(text);
    let rem = header % align;
    if rem == 0 {
        header
    } else {
        header + (align - rem)
    }
}

#[cfg(test)]
mod symbol_share_tests {
    use super::symbol_shares;
    use std::sync::Arc;

    #[test]
    fn one_bump_matches_n_clones() {
        for text in ["", "Cu", "Gold", "a-much-longer-component-symbol"] {
            let symbol: Arc<str> = Arc::from(text);
            let mut shares = symbol_shares(&symbol, 3);
            assert_eq!(Arc::strong_count(&symbol), 4);
            let owned = [shares.take(), shares.take(), shares.take()];
            assert!(owned.iter().all(|arc| arc.as_ref() == text));
            drop(owned);
            assert_eq!(Arc::strong_count(&symbol), 1);
            let mut partial = symbol_shares(&symbol, 2);
            let one = partial.take();
            drop(partial);
            drop(one);
            assert_eq!(Arc::strong_count(&symbol), 1);
        }
    }
}

/// CON-section.7 rejects an unknown name. CON-section.8 skips it only
/// when the frame minor is newer than the minor this reader implements
/// for that major, and `section_arity` gives the field count.
/// The error is line 2 (CON-error.4).
fn reject_unknown_sections(
    obj: &serde_json::Map<String, Value>,
    sections: &[String],
    spec_version: u32,
    minor: u64,
) -> Result<(), ParseError> {
    let newer = minor > implemented_minor(spec_version);
    for name in sections {
        if reserved_section_label_prefix(name).is_some() {
            continue;
        }
        let skippable = newer && section_arity_known(obj, name);
        if !skippable {
            return Err(ParseError::UnknownSection(name.clone()));
        }
    }
    Ok(())
}

fn section_arity_known(obj: &serde_json::Map<String, Value>, name: &str) -> bool {
    obj.get(meta::SECTION_ARITY)
        .and_then(|value| value.as_object())
        .and_then(|map| map.get(name))
        .and_then(|entry| entry.as_u64())
        .is_some_and(|n| n >= 1)
}

fn cell_geometry_error() -> ParseError {
    ParseError::ValidationError(
        "cell geometry must have positive lengths and angles between 0 and 180 degrees".to_string(),
    )
}

fn reject_validate_lengths(boxl: &[f64]) -> Result<(), ParseError> {
    if boxl
        .iter()
        .any(|length| !length.is_finite() || *length <= 0.0)
    {
        return Err(cell_geometry_error());
    }
    Ok(())
}

fn reject_validate_angles(angles: &[f64]) -> Result<(), ParseError> {
    if angles
        .iter()
        .any(|angle| !angle.is_finite() || *angle <= 0.0 || *angle >= 180.0)
    {
        return Err(cell_geometry_error());
    }
    Ok(())
}

fn validate_masses(masses_per_type: &[f64]) -> Result<(), ParseError> {
    if masses_per_type
        .iter()
        .any(|mass| !mass.is_finite() || *mass <= 0.0)
    {
        return Err(ParseError::ValidationError(
            "component masses must be positive".to_string(),
        ));
    }
    Ok(())
}

fn section_label_mismatch(
    validate: bool,
    section: &str,
    expected: &str,
    found: &str,
) -> ParseError {
    if validate {
        ParseError::ValidationError(format!(
            "expected section label {expected:?}, found {found:?}"
        ))
    } else {
        ParseError::IncompleteSection(section.into())
    }
}

fn validate_coordinate_component(
    type_idx: usize,
    symbol: &str,
    label: &str,
) -> Result<(), ParseError> {
    let expected_label = format!("Coordinates of Component {}", type_idx + 1);
    if !labels_equal(label, &expected_label) {
        return Err(ParseError::ValidationError(format!(
            "expected coordinate label {expected_label:?}, found {label:?}"
        )));
    }
    if symbol != "X" && symbol_to_atomic_number(symbol) == 0 {
        return Err(ParseError::ValidationError(format!(
            "unknown component symbol {symbol}"
        )));
    }
    Ok(())
}

fn validate_section_component(
    section: &str,
    type_idx: usize,
    atom_idx: usize,
    symbol: &str,
    label: &str,
    header: &FrameHeader,
    atom_data: &[AtomDatum],
) -> Result<(), ParseError> {
    let expected_label = format!("{section} of Component {}", type_idx + 1);
    if !labels_equal(label, &expected_label) {
        return Err(ParseError::ValidationError(format!(
            "expected section label {expected_label:?}, found {label:?}"
        )));
    }

    if header.natms_per_type[type_idx] == 0 {
        return Ok(());
    }

    let expected_symbol = atom_data
        .get(atom_idx)
        .map(|atom| atom.symbol.as_ref())
        .ok_or_else(|| {
            ParseError::ValidationError(format!(
                "{section} component {} has no coordinate atom to validate against",
                type_idx + 1
            ))
        })?;
    if symbol != expected_symbol {
        return Err(ParseError::ValidationError(format!(
            "{section} component {} symbol mismatch: expected {expected_symbol}, found {symbol}",
            type_idx + 1
        )));
    }

    Ok(())
}

/// The symbol check of [`validate_section_component`], before the label is read.
///
/// The failing line is the symbol line (CON-error.4). Reading the label first
/// would report that later line.
fn reject_wrong_section_symbol(
    section: &str,
    type_idx: usize,
    atom_idx: usize,
    symbol: &str,
    header: &FrameHeader,
    atom_data: &[AtomDatum],
) -> Result<(), ParseError> {
    if header.natms_per_type.get(type_idx).copied().unwrap_or(0) == 0 {
        return Ok(());
    }
    let expected_symbol = atom_data
        .get(atom_idx)
        .map(|atom| atom.symbol.as_ref())
        .ok_or_else(|| {
            ParseError::ValidationError(format!(
                "{section} component {} has no coordinate atom to validate against",
                type_idx + 1
            ))
        })?;
    if symbol != expected_symbol {
        return Err(ParseError::ValidationError(format!(
            "{section} component {} symbol mismatch: expected {expected_symbol}, found {symbol}",
            type_idx + 1
        )));
    }
    Ok(())
}

fn validate_section_atom_identity(
    section: &str,
    atom_idx: usize,
    fixed: [bool; 3],
    atom_id: u64,
    atom_data: &[AtomDatum],
) -> Result<(), ParseError> {
    let atom = atom_data.get(atom_idx).ok_or_else(|| {
        ParseError::ValidationError(format!(
            "{section} row {atom_idx} has no coordinate atom to validate against"
        ))
    })?;

    if atom.fixed() != fixed {
        return Err(ParseError::ValidationError(format!(
            "{section} row {atom_idx} fixed mask mismatch for atom_id {}",
            atom.atom_id
        )));
    }
    if atom.atom_id != atom_id {
        return Err(ParseError::ValidationError(format!(
            "{section} row {atom_idx} atom_id mismatch: expected {}, found {atom_id}",
            atom.atom_id
        )));
    }

    Ok(())
}

/// Consume the single blank line that opens a section.
///
/// A blank line followed only by whitespace to EOF does not open a section
/// (CON-frame.5). The lines stay in the stream.
pub(crate) fn frame_minor(header: &FrameHeader) -> u64 {
    header.metadata.spec_minor()
}

/// Minor this reader implements for `spec_version` (CON-section.8).
///
/// Major 4 reserves the section table at minor 0. Major 3 reserved it at
/// minor 1, and a minor of major 3 does not become "newer" just because
/// this reader now implements minor 0 of major 4.
pub(crate) fn implemented_minor(spec_version: u32) -> u64 {
    if spec_version >= 4 {
        u64::from(crate::CON_SPEC_MINOR)
    } else if spec_version == 3 {
        1
    } else {
        0
    }
}

pub(crate) fn section_row_arity(header: &FrameHeader, name: &str) -> Option<usize> {
    let obj = header.metadata.get(meta::SECTION_ARITY)?.as_object()?;
    let n = obj.get(name)?.as_u64()?;
    if n >= 1 { Some(n as usize) } else { None }
}

/// Skip one unknown section of a newer minor.
///
/// `arity` is the value-field count (CON-section.12). Each data row holds
/// that many values, then the flag, and an optional id, so the row has
/// `arity + 1` or `arity + 2` tokens (CON-section.14). The label is the
/// section name under CON-file.5, then `of Component N` (CON-section.15).
fn skip_unknown_section<'a>(
    lines: &mut impl LineStream<'a>,
    header: &FrameHeader,
    name: &str,
    arity: usize,
) -> Result<(), ParseError> {
    if !open_section(lines)? {
        return Err(ParseError::IncompleteSection(name.to_string()));
    }
    let with_flag = arity.saturating_add(1);
    let with_id = arity.saturating_add(2);
    for (type_idx, &num_atoms) in header.natms_per_type.iter().enumerate() {
        if lines.next_line().is_none() {
            return Err(ParseError::IncompleteSection(name.to_string()));
        }
        let label = lines
            .next_line()
            .ok_or_else(|| ParseError::IncompleteSection(name.to_string()))?;
        let expected = format!("{name} of Component {}", type_idx + 1);
        if !labels_equal(label, &expected) {
            return Err(ParseError::IncompleteSection(name.to_string()));
        }
        for _ in 0..num_atoms {
            let row = lines
                .next_line()
                .ok_or_else(|| ParseError::IncompleteSection(name.to_string()))?;
            let found = token_count(row);
            if found != with_flag && found != with_id {
                let expected = if found < with_flag {
                    with_flag
                } else {
                    with_id
                };
                return Err(ParseError::InvalidVectorLength { expected, found });
            }
        }
    }
    Ok(())
}

fn open_section<'a>(lines: &mut impl LineStream<'a>) -> Result<bool, ParseError> {
    match lines.peek_line() {
        Some(line) if line.trim().is_empty() => {
            if lines.remainder_is_whitespace() {
                return Ok(false);
            }
            lines.next_line();
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// CON-validate.4. The symbol line is the line this error names.
fn reject_symbol_mismatch(
    section: &str,
    type_idx: usize,
    atom_idx: usize,
    symbol: &str,
    header: &FrameHeader,
    atom_data: &[AtomDatum],
    validate: bool,
) -> Result<(), ParseError> {
    if !validate || header.natms_per_type.get(type_idx).copied().unwrap_or(0) == 0 {
        return Ok(());
    }
    let expected_symbol = atom_data
        .get(atom_idx)
        .map(|atom| atom.symbol.as_ref())
        .ok_or_else(|| {
            ParseError::ValidationError(format!(
                "{section} component {} has no coordinate atom to validate against",
                type_idx + 1
            ))
        })?;
    if symbol != expected_symbol {
        return Err(ParseError::ValidationError(format!(
            "{section} component {} symbol mismatch: expected {expected_symbol}, found {symbol}",
            type_idx + 1
        )));
    }
    Ok(())
}

/// Attempts to parse an optional velocity section following coordinate blocks.
///
/// In `.convel` files, after all coordinate blocks there is a blank separator line
/// followed by per-component velocity blocks with the same structure as coordinate
/// blocks (symbol line, "Velocities of Component N" line, then atom lines with
/// `vx vy vz fixed atomID`).
///
/// This function peeks at the next line. If it is blank (or contains only whitespace),
/// it consumes the blank line and writes each velocity into `column` (row-major
/// `n * 3` `f64`s, one allocation). If the next line is not blank (or is absent),
/// no velocities are parsed and `column` is left untouched.
///
/// Returns `Ok(true)` if velocities were found and parsed, `Ok(false)` otherwise.
pub fn parse_velocity_section<'a>(
    lines: &mut impl LineStream<'a>,
    header: &FrameHeader,
    atom_data: &mut [AtomDatum],
    column: &mut Vec<f64>,
) -> Result<bool, ParseError> {
    let validate = header.strict_validation;
    // CON-section.23. A declared velocities block opens on the blank line.
    // A second blank is the symbol line, and the line after it is the label.
    // The legacy caller asks legacy_velocity_complete first, so a blank
    // that is line 1 of the next frame is not consumed here.
    if !open_section(lines)? {
        return Ok(false);
    }
    // The blank that opened the section is the current line. A declared
    // velocities section reports the metadata line instead.
    reject_velocities_without_time(header)?;

    let n = atom_data.len();
    let target_len = n.saturating_mul(3);
    column.clear();
    column.reserve_exact(target_len);
    let mut atom_idx: usize = 0;
    for (type_idx, &num_atoms) in header.natms_per_type.iter().enumerate() {
        // Symbol line. A symbol mismatch is this line (CON-validate.4).
        let symbol = lines
            .next_line()
            .ok_or(ParseError::IncompleteSection(SECTION_VELOCITIES.into()))?
            .trim();
        if validate {
            reject_wrong_section_symbol(
                "Velocities",
                type_idx,
                atom_idx,
                symbol,
                header,
                atom_data,
            )?;
        }

        // CON-section.15: the label is exactly "Velocities of Component N".
        let comp_line = lines
            .next_line()
            .ok_or(ParseError::IncompleteSection(SECTION_VELOCITIES.into()))?;
        let expected = format!("Velocities of Component {}", type_idx + 1);
        if !labels_equal(comp_line, &expected) {
            return Err(section_label_mismatch(
                validate,
                SECTION_VELOCITIES,
                &expected,
                comp_line,
            ));
        }
        if validate {
            validate_section_component(
                "Velocities",
                type_idx,
                atom_idx,
                symbol,
                comp_line,
                header,
                atom_data,
            )?;
        }

        let out = column.as_mut_ptr();
        for _ in 0..num_atoms {
            let (vals, fixed, atom_id) =
                take_vector_row(lines, header.spec_version, SECTION_VELOCITIES)?;
            if validate {
                validate_section_atom_identity("velocities", atom_idx, fixed, atom_id, atom_data)?;
            }
            if atom_idx < n {
                unsafe { out.add(atom_idx * 3).cast::<[f64; 3]>().write(vals) };
            }
            atom_idx += 1;
        }
    }
    unsafe { column.set_len(atom_idx.min(n) * 3) };
    if column.len() < target_len {
        column.resize(target_len, 0.0);
    }

    Ok(true)
}

/// Attempts to parse a force section following coordinate (and optional velocity) blocks.
///
/// Force sections mirror velocity sections: a blank separator line followed by per-component
/// force blocks (symbol line, "Forces of Component N" line, then atom lines with
/// `fx fy fz fixed_flag atom_id`).
///
/// Returns `Ok(true)` if forces were found and parsed, `Ok(false)` otherwise.
pub fn parse_force_section<'a>(
    lines: &mut impl LineStream<'a>,
    header: &FrameHeader,
    atom_data: &mut [AtomDatum],
    column: &mut Vec<f64>,
) -> Result<bool, ParseError> {
    let validate = header.strict_validation;
    if !open_section(lines)? {
        return Ok(false);
    }

    let n = atom_data.len();
    let target_len = n.saturating_mul(3);
    column.clear();
    column.reserve_exact(target_len);
    let mut atom_idx: usize = 0;
    for (type_idx, &num_atoms) in header.natms_per_type.iter().enumerate() {
        let symbol = lines
            .next_line()
            .ok_or(ParseError::IncompleteSection(SECTION_FORCES.into()))?
            .trim();
        reject_symbol_mismatch(
            "Forces", type_idx, atom_idx, symbol, header, atom_data, validate,
        )?;

        let comp_line = lines
            .next_line()
            .ok_or(ParseError::IncompleteSection(SECTION_FORCES.into()))?;
        let expected = format!("Forces of Component {}", type_idx + 1);
        if !labels_equal(comp_line, &expected) {
            return Err(section_label_mismatch(
                validate,
                SECTION_FORCES,
                &expected,
                comp_line,
            ));
        }
        if validate {
            validate_section_component(
                "Forces", type_idx, atom_idx, symbol, comp_line, header, atom_data,
            )?;
        }

        let out = column.as_mut_ptr();
        for _ in 0..num_atoms {
            let (vals, fixed, atom_id) =
                take_vector_row(lines, header.spec_version, SECTION_FORCES)?;
            if validate {
                validate_section_atom_identity("forces", atom_idx, fixed, atom_id, atom_data)?;
            }
            if atom_idx < n {
                unsafe { out.add(atom_idx * 3).cast::<[f64; 3]>().write(vals) };
            }
            atom_idx += 1;
        }
    }
    unsafe { column.set_len(atom_idx.min(n) * 3) };
    if column.len() < target_len {
        column.resize(target_len, 0.0);
    }

    Ok(true)
}

/// Attempts to parse an energies section following coordinate (and optional
/// velocity / force) blocks.
///
/// Energy sections mirror force sections but with one scalar per atom:
/// blank separator, then per-component blocks of (symbol, "Energies of
/// Component N", and atom lines `e fixed_flag atom_id`). The two
/// trailing identity columns are optional and used only for strict
/// validation; in non-strict mode any whitespace after the energy is
/// ignored.
///
/// Returns `Ok(true)` if energies were found and parsed, `Ok(false)`
/// otherwise.
pub fn parse_energy_section<'a>(
    lines: &mut impl LineStream<'a>,
    header: &FrameHeader,
    atom_data: &mut [AtomDatum],
) -> Result<bool, ParseError> {
    let validate = header.strict_validation;
    if !open_section(lines)? {
        return Ok(false);
    }

    let mut atom_idx: usize = 0;
    for (type_idx, &num_atoms) in header.natms_per_type.iter().enumerate() {
        let symbol = lines
            .next_line()
            .ok_or(ParseError::IncompleteSection(SECTION_ENERGIES.into()))?
            .trim();
        reject_symbol_mismatch(
            "Energies", type_idx, atom_idx, symbol, header, atom_data, validate,
        )?;

        let comp_line = lines
            .next_line()
            .ok_or(ParseError::IncompleteSection(SECTION_ENERGIES.into()))?;
        let expected = format!("Energies of Component {}", type_idx + 1);
        if !labels_equal(comp_line, &expected) {
            return Err(section_label_mismatch(
                validate,
                SECTION_ENERGIES,
                &expected,
                comp_line,
            ));
        }
        if validate {
            validate_section_component(
                "Energies", type_idx, atom_idx, symbol, comp_line, header, atom_data,
            )?;
        }

        for _ in 0..num_atoms {
            let energy_line = lines
                .next_line()
                .ok_or(ParseError::IncompleteSection(SECTION_ENERGIES.into()))?;
            let (value, fixed, atom_id) =
                parse_scalar_section_row(energy_line, header.spec_version)?;
            if validate {
                validate_section_atom_identity("energies", atom_idx, fixed, atom_id, atom_data)?;
            }
            if atom_idx < atom_data.len() {
                atom_data[atom_idx].set_energy(Some(value));
            }
            atom_idx += 1;
        }
    }

    Ok(true)
}

/// Parses declared sections from a frame's header metadata.
///
/// If `header.sections` is non-empty (v2 file with `"sections"` key in JSON),
/// parses each declared section in order. Otherwise falls back to legacy
/// blank-separator velocity detection.
pub fn parse_declared_sections<'a>(
    lines: &mut impl LineStream<'a>,
    frame: &mut ConFrame,
) -> Result<usize, ParseError> {
    let mut applied = 0usize;
    // A zero-atom frame has no coordinate block and no section block.
    // The legacy velocity fallback must not run (CON-count.1).
    if frame.header.natm_types == 0 {
        if !frame.header.sections.is_empty() {
            return Err(ParseError::InvalidCount(
                "a zero-atom frame cannot declare sections".into(),
            ));
        }
        return Ok(0);
    }
    if !frame.header.sections_declared && frame.header.sections.is_empty() {
        // Legacy: try velocity detection via blank separator. A blank
        // line can also be the empty line 1 of the next frame, so look for
        // the velocity label before committing (CON-frame.5).
        let mut column = Vec::new();
        let found = lines.legacy_velocity_complete(&frame.header.natms_per_type)
            && parse_velocity_section(lines, &frame.header, &mut frame.atom_data, &mut column)?;
        if found {
            frame.adopt_velocity_column(column);
            frame.header.sections.push(SECTION_VELOCITIES.into());
            applied = 1;
        }
    } else {
        let sections = std::mem::take(&mut frame.header.sections);
        for section in &sections {
            match section.as_str() {
                SECTION_VELOCITIES => {
                    let mut column = Vec::new();
                    let found = parse_velocity_section(
                        lines,
                        &frame.header,
                        &mut frame.atom_data,
                        &mut column,
                    )?;
                    if !found {
                        return Err(ParseError::IncompleteSection(SECTION_VELOCITIES.into()));
                    }
                    frame.adopt_velocity_column(column);
                    applied += 1;
                }
                SECTION_FORCES => {
                    let mut column = Vec::new();
                    let found = parse_force_section(
                        lines,
                        &frame.header,
                        &mut frame.atom_data,
                        &mut column,
                    )?;
                    if !found {
                        return Err(ParseError::IncompleteSection(SECTION_FORCES.into()));
                    }
                    frame.adopt_force_column(column);
                    applied += 1;
                }
                SECTION_ENERGIES => {
                    let found = parse_energy_section(lines, &frame.header, &mut frame.atom_data)?;
                    if !found {
                        return Err(ParseError::IncompleteSection(SECTION_ENERGIES.into()));
                    }
                    applied += 1;
                }
                SECTION_CHARGES => {
                    let found = parse_charge_section(lines, &frame.header, &mut frame.atom_data)?;
                    if !found {
                        return Err(ParseError::IncompleteSection(SECTION_CHARGES.into()));
                    }
                    applied += 1;
                }
                SECTION_SPINS => {
                    let found = parse_spin_section(lines, &frame.header, &mut frame.atom_data)?;
                    if !found {
                        return Err(ParseError::IncompleteSection(SECTION_SPINS.into()));
                    }
                    applied += 1;
                }
                SECTION_MAGMOMS => {
                    let found = parse_magmom_section(lines, &frame.header, &mut frame.atom_data)?;
                    if !found {
                        return Err(ParseError::IncompleteSection(SECTION_MAGMOMS.into()));
                    }
                    applied += 1;
                }
                SECTION_DISPLACEMENTS => {
                    let found =
                        parse_displacement_section(lines, &frame.header, &mut frame.atom_data)?;
                    if !found {
                        return Err(ParseError::IncompleteSection(SECTION_DISPLACEMENTS.into()));
                    }
                    applied += 1;
                }
                SECTION_SPREADS => {
                    let found = parse_spread_section(lines, &frame.header, &mut frame.atom_data)?;
                    if !found {
                        return Err(ParseError::IncompleteSection(SECTION_SPREADS.into()));
                    }
                    applied += 1;
                }
                other => {
                    if frame_minor(&frame.header) > implemented_minor(frame.header.spec_version)
                        && let Some(arity) = section_row_arity(&frame.header, other)
                    {
                        skip_unknown_section(lines, &frame.header, other, arity)?;
                        continue;
                    }
                    return Err(ParseError::UnknownSection(other.to_string()));
                }
            }
        }
        frame.header.sections = sections;
    }
    Ok(applied)
}

/// CON-units.11. Versions 1, 2, and every minor of major 3 do not require
/// `units.time` (CON-units.8, CON-units.9). Major 4 and later require the
/// key when a velocities section is present.
fn reject_velocities_without_time(header: &FrameHeader) -> Result<(), ParseError> {
    if header.spec_version < 4 {
        return Ok(());
    }
    // This runs as the velocities block is opened. `header.sections` is
    // filled after the block, so the call itself is the evidence that the
    // section is present.
    let time_ok = header
        .metadata
        .get(meta::UNITS)
        .and_then(|units| units.get("time"))
        .and_then(|value| value.as_str())
        .is_some_and(|unit| !unit.trim().is_empty());
    if time_ok {
        Ok(())
    } else {
        Err(ParseError::InvalidUnits(
            "major >= 4 requires units.time when a velocities section is present".into(),
        ))
    }
}

/// Scalar per-atom section: blank separator + per-type blocks
/// (`symbol`, `"X of Component N"`, lines `value fixed atom_id`).
fn parse_scalar_atom_section<'a>(
    lines: &mut impl LineStream<'a>,
    header: &FrameHeader,
    atom_data: &mut [AtomDatum],
    section_name: &str,
    component_label: &str,
    mut set_value: impl FnMut(&mut AtomDatum, f64),
) -> Result<bool, ParseError> {
    let validate = header.strict_validation;
    if !open_section(lines)? {
        return Ok(false);
    }

    let mut atom_idx: usize = 0;
    for (type_idx, &num_atoms) in header.natms_per_type.iter().enumerate() {
        let symbol = lines
            .next_line()
            .ok_or_else(|| ParseError::IncompleteSection(section_name.into()))?
            .trim();
        reject_symbol_mismatch(
            component_label.trim_end_matches(" of Component").trim(),
            type_idx,
            atom_idx,
            symbol,
            header,
            atom_data,
            validate,
        )?;

        let comp_line = lines
            .next_line()
            .ok_or_else(|| ParseError::IncompleteSection(section_name.into()))?;
        let expected = format!("{} {}", component_label.trim_end(), type_idx + 1);
        if !labels_equal(comp_line, &expected) {
            return Err(section_label_mismatch(
                validate,
                section_name,
                &expected,
                comp_line,
            ));
        }
        if validate {
            validate_section_component(
                component_label.trim_end_matches(" of Component").trim(),
                type_idx,
                atom_idx,
                symbol,
                comp_line,
                header,
                atom_data,
            )?;
        }

        for _ in 0..num_atoms {
            let data_line = lines
                .next_line()
                .ok_or_else(|| ParseError::IncompleteSection(section_name.into()))?;
            let (value, fixed, atom_id) = parse_scalar_section_row(data_line, header.spec_version)?;
            if validate {
                validate_section_atom_identity(section_name, atom_idx, fixed, atom_id, atom_data)?;
            }
            if atom_idx < atom_data.len() {
                set_value(&mut atom_data[atom_idx], value);
            }
            atom_idx += 1;
        }
    }
    Ok(true)
}

pub fn parse_charge_section<'a>(
    lines: &mut impl LineStream<'a>,
    header: &FrameHeader,
    atom_data: &mut [AtomDatum],
) -> Result<bool, ParseError> {
    parse_scalar_atom_section(
        lines,
        header,
        atom_data,
        SECTION_CHARGES,
        "Charges of Component",
        |a, v| a.set_charge(Some(v)),
    )
}

pub fn parse_spin_section<'a>(
    lines: &mut impl LineStream<'a>,
    header: &FrameHeader,
    atom_data: &mut [AtomDatum],
) -> Result<bool, ParseError> {
    parse_scalar_atom_section(
        lines,
        header,
        atom_data,
        SECTION_SPINS,
        "Spins of Component",
        |a, v| a.set_spin(Some(v)),
    )
}

fn parse_vector_named_section<'a>(
    lines: &mut impl LineStream<'a>,
    header: &FrameHeader,
    atom_data: &mut [AtomDatum],
    names: (&str, &str, &str),
    mut set_value: impl FnMut(&mut AtomDatum, [f64; 3]),
    mut check_row: impl FnMut(usize, [f64; 3]) -> Result<(), ParseError>,
) -> Result<bool, ParseError> {
    let (section_name, component_label, label_kind) = names;
    let validate = header.strict_validation;
    if !open_section(lines)? {
        return Ok(false);
    }
    let mut atom_idx: usize = 0;
    for (type_idx, &num_atoms) in header.natms_per_type.iter().enumerate() {
        let symbol = lines
            .next_line()
            .ok_or_else(|| ParseError::IncompleteSection(section_name.into()))?
            .trim();
        reject_symbol_mismatch(
            label_kind, type_idx, atom_idx, symbol, header, atom_data, validate,
        )?;
        let comp_line = lines
            .next_line()
            .ok_or_else(|| ParseError::IncompleteSection(section_name.into()))?;
        let expected = format!("{} {}", component_label.trim_end(), type_idx + 1);
        if !labels_equal(comp_line, &expected) {
            return Err(section_label_mismatch(
                validate,
                section_name,
                &expected,
                comp_line,
            ));
        }
        if validate {
            validate_section_component(
                label_kind, type_idx, atom_idx, symbol, comp_line, header, atom_data,
            )?;
        }
        for _ in 0..num_atoms {
            let (vals, fixed, atom_id) = take_vector_row(lines, header.spec_version, section_name)?;
            check_row(atom_idx, vals)?;
            if validate {
                validate_section_atom_identity(section_name, atom_idx, fixed, atom_id, atom_data)?;
            }
            if atom_idx < atom_data.len() {
                set_value(&mut atom_data[atom_idx], vals);
            }
            atom_idx += 1;
        }
    }
    Ok(true)
}

/// Magmoms: 3-vector per atom, same layout as velocities/forces.
pub fn parse_magmom_section<'a>(
    lines: &mut impl LineStream<'a>,
    header: &FrameHeader,
    atom_data: &mut [AtomDatum],
) -> Result<bool, ParseError> {
    parse_vector_named_section(
        lines,
        header,
        atom_data,
        (SECTION_MAGMOMS, "Magmoms of Component", "Magmoms"),
        |a, v| a.set_magmom(Some(v)),
        |_, _| Ok(()),
    )
}

/// Displacements: 3-vector per atom (Angstrom), same layout as velocities/forces.
pub fn parse_displacement_section<'a>(
    lines: &mut impl LineStream<'a>,
    header: &FrameHeader,
    atom_data: &mut [AtomDatum],
) -> Result<bool, ParseError> {
    parse_vector_named_section(
        lines,
        header,
        atom_data,
        (
            SECTION_DISPLACEMENTS,
            "Displacements of Component",
            "Displacements",
        ),
        |a, v| a.set_displacement(Some(v)),
        |_, _| Ok(()),
    )
}

/// Spreads: per-atom root-mean-square spread `[sx, sy, sz]` (Angstrom, each
/// non-negative), same layout as velocities/forces.
pub fn parse_spread_section<'a>(
    lines: &mut impl LineStream<'a>,
    header: &FrameHeader,
    atom_data: &mut [AtomDatum],
) -> Result<bool, ParseError> {
    parse_vector_named_section(
        lines,
        header,
        atom_data,
        (SECTION_SPREADS, "Spreads of Component", "Spreads"),
        |a, v| a.set_spread(Some(v)),
        |atom_idx, vals| {
            if !vals.iter().all(|v| v.is_finite()) {
                return Err(ParseError::NonFiniteValue(format!(
                    "spreads atom {atom_idx}"
                )));
            }
            if vals.iter().any(|v| *v < 0.0) {
                return Err(crate::types::invalid_spread(atom_idx));
            }
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iterators::ConFrameIterator;

    #[cfg(all(unix, not(miri)))]
    #[test]
    fn per_process_replaces_a_mutex_held_across_fork() {
        static CACHE: PerProcess<std::sync::Mutex<()>> = PerProcess::new();
        let mutex = CACHE.get_or_init(|| std::sync::Mutex::new(()));
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _guard = mutex.lock().expect("parent cache lock");
            held_tx.send(()).expect("announce held lock");
            release_rx.recv().expect("release parent lock");
        });
        held_rx.recv().expect("wait for held lock");

        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            unsafe { libc::alarm(5) };
            let child_mutex = CACHE.get_or_init(|| std::sync::Mutex::new(()));
            let ok = child_mutex.lock().is_ok();
            unsafe { libc::_exit(if ok { 0 } else { 1 }) };
        }

        release_tx.send(()).expect("release holder");
        holder.join().expect("holder thread");
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "forked child reused the held parent mutex, status {status:#x}"
        );
    }

    #[test]
    fn test_parse_line_of_n_success() {
        let line = "1.0 2.5 -3.0";
        let values = parse_line_of_n::<f64>(line, 3).unwrap();
        assert_eq!(values, vec![1.0, 2.5, -3.0]);
    }

    #[test]
    fn test_parse_line_of_n_too_short() {
        let line = "1.0 2.5";
        let result = parse_line_of_n::<f64>(line, 3);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseError::InvalidVectorLength {
                expected: 3,
                found: 2
            }
        ));
    }

    #[test]
    fn test_parse_line_of_n_too_long() {
        let line = "1.0 2.5 -3.0 4.0";
        let result = parse_line_of_n::<f64>(line, 3);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseError::InvalidVectorLength {
                expected: 3,
                found: 4
            }
        ));
    }

    #[test]
    fn test_parse_line_of_n_invalid_float() {
        let line = "1.0 abc -3.0";
        let result = parse_line_of_n::<f64>(line, 3);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseError::InvalidNumberFormat(_)
        ));
    }

    #[test]
    fn test_parse_frame_header_success() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "1 1",
            "12.011 1.008",
        ];
        let mut line_it = lines.iter().copied();
        match parse_frame_header(&mut line_it) {
            Ok(header) => {
                assert_eq!(header.prebox_header.user, "PREBOX1");
                assert_eq!(header.spec_version, 2);
                assert_eq!(header.boxl, [10.0, 20.0, 30.0]);
                assert_eq!(header.angles, [90.0, 90.0, 90.0]);
                assert_eq!(header.postbox_header, ["POSTBOX1", "POSTBOX2"]);
                assert_eq!(header.natm_types, 2);
                assert_eq!(header.natms_per_type, vec![1, 1]);
                assert_eq!(header.masses_per_type, vec![12.011, 1.008]);
            }
            Err(e) => {
                panic!("Parsing failed when it should have succeeded. Error: {e:?}");
            }
        }
    }

    #[test]
    fn test_parse_frame_header_missing_line() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "1 1",
            // Missing masses_per_type
        ];
        let mut line_it = lines.iter().copied();
        let result = parse_frame_header(&mut line_it);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), ParseError::IncompleteHeader));
    }

    #[test]
    fn test_parse_frame_header_missing_spec_version() {
        let lines = [
            "PREBOX1",
            "{}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "1 1",
            "12.011 1.008",
        ];
        let mut line_it = lines.iter().copied();
        let result = parse_frame_header(&mut line_it);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseError::MissingSpecVersion
        ));
    }

    #[test]
    fn test_parse_frame_header_legacy_no_json() {
        // A non-JSON line 2 is treated as a legacy (v1) file.
        let lines = [
            "PREBOX1",
            "0.0000 TIME",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "1 1",
            "12.011 1.008",
        ];
        let mut line_it = lines.iter().copied();
        let header = parse_frame_header(&mut line_it).unwrap();
        assert_eq!(header.spec_version, 1);
        assert!(header.metadata.is_empty());
    }

    #[test]
    fn test_parse_frame_header_malformed_json() {
        // Line 2 starts with '{' but is not valid JSON -- this IS an error.
        let lines = [
            "PREBOX1",
            "{broken json",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "1 1",
            "12.011 1.008",
        ];
        let mut line_it = lines.iter().copied();
        let result = parse_frame_header(&mut line_it);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseError::InvalidMetadataJson(_)
        ));
    }

    #[test]
    fn test_parse_frame_header_unsupported_version() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":999}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "1 1",
            "12.011 1.008",
        ];
        let mut line_it = lines.iter().copied();
        let result = parse_frame_header(&mut line_it);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseError::UnsupportedVersion(999)
        ));
    }

    #[test]
    fn test_v3_missing_units_rejected() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":3}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "1.0",
        ];
        let mut line_it = lines.iter().copied();
        let err = parse_frame_header(&mut line_it).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("units") || msg.contains("v3"),
            "expected units error, got {msg}"
        );
    }

    #[test]
    fn test_v3_invalid_units_rejected() {
        let lines = [
            "PREBOX1",
            r#"{"con_spec_version":3,"units":{"length":"eV","energy":"angstrom"}}"#,
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "1.0",
        ];
        let mut line_it = lines.iter().copied();
        assert!(parse_frame_header(&mut line_it).is_err());
    }

    #[test]
    fn test_v3_valid_units_exposes_length_energy() {
        let lines = [
            "PREBOX1",
            r#"{"con_spec_version":3,"units":{"length":"angstrom","energy":"eV","mass":"amu","time":"fs"}}"#,
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "1.0",
        ];
        let mut line_it = lines.iter().copied();
        let header = parse_frame_header(&mut line_it).unwrap();
        assert_eq!(header.spec_version, 3);
        assert_eq!(header.length_unit(), Some("angstrom"));
        assert_eq!(header.energy_unit(), Some("eV"));
        let f = header.conversion_factor_to("length", "nm").unwrap();
        assert!((f - 0.1).abs() < 1e-12);
    }

    #[test]
    fn test_parse_frame_header_extra_metadata_preserved() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2,\"generator\":\"test\"}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "1 1",
            "12.011 1.008",
        ];
        let mut line_it = lines.iter().copied();
        let header = parse_frame_header(&mut line_it).unwrap();
        assert_eq!(header.spec_version, 2);
        assert_eq!(
            header.metadata.get("generator"),
            Some(&serde_json::Value::String("test".to_string()))
        );
    }

    #[test]
    fn test_parse_frame_header_invalid_natms_per_type() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "1 1 1", // 3 values, but natm_types is 2
            "12.011 1.008",
        ];
        let mut line_it = lines.iter().copied();
        let result = parse_frame_header(&mut line_it);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseError::InvalidVectorLength {
                expected: 2,
                found: 3
            }
        ));
    }

    #[test]
    fn test_parse_single_frame_success() {
        let lines = vec![
            "PREBOX1",
            "{\"con_spec_version\":2}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "3 3",
            "12.011 1.008",
            "1",
            "Coordinates of Component 1",
            "0.0 0.0 0.0 0 1",
            "1.0940 0.0 0.0 0 2",
            "-0.5470 0.9499 0.0 0 3",
            "2",
            "Coordinates of Component 2",
            "5.0 5.0 5.0 0 4",
            "6.0940 5.0 5.0 0 5",
            "5.5470 5.9499 5.0 0 6",
        ];
        let mut line_it = lines.iter().copied();
        let frame = parse_single_frame(&mut line_it).unwrap();

        assert_eq!(frame.header.natm_types, 2);
        assert_eq!(frame.header.natms_per_type, vec![3, 3]);
        assert_eq!(frame.header.masses_per_type, vec![12.011, 1.008]);
        assert_eq!(frame.atom_data.len(), 6);
        assert_eq!(&*frame.atom_data[0].symbol, "1");
        assert_eq!(frame.atom_data[0].atom_id, 1);
        assert_eq!(&*frame.atom_data[5].symbol, "2");
        assert_eq!(frame.atom_data[5].atom_id, 6);
    }

    #[test]
    fn test_column_4_value_1_is_x_only_on_spec_2() {
        let lines = [
            "Generated by probe",
            "{\"con_spec_version\":2}",
            "20.0 20.0 20.0",
            "90.0 90.0 90.0",
            "",
            "",
            "1",
            "1",
            "63.5",
            "Cu",
            "Coordinates of component   1",
            "1.0 2.0 3.0 1 1",
        ];
        let mut line_it = lines.iter().copied();
        let frame = parse_single_frame(&mut line_it).unwrap();
        assert_eq!(frame.header.spec_version, 2);
        assert_eq!(frame.atom_data[0].fixed(), [true, false, false]);
    }

    #[test]
    fn test_column_4_value_1_is_all_fixed_on_spec_1() {
        let lines = [
            "Generated by probe",
            "0.0000 TIME",
            "20.0 20.0 20.0",
            "90.0 90.0 90.0",
            "",
            "",
            "1",
            "1",
            "63.5",
            "Cu",
            "Coordinates of component   1",
            "1.0 2.0 3.0 1 1",
        ];
        let mut line_it = lines.iter().copied();
        let frame = parse_single_frame(&mut line_it).unwrap();
        assert_eq!(frame.header.spec_version, 1);
        assert_eq!(frame.atom_data[0].fixed(), [true, true, true]);
    }

    #[test]
    fn test_parse_single_frame_missing_line() {
        // With a valid header but truncated atom data, we get IncompleteFrame.
        let lines = vec![
            "PREBOX1",
            "{\"con_spec_version\":2}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "3 3",
            "12.011 1.008",
            "1",
            "Coordinates of Component 1",
            "0.0 0.0 0.0 0 1",
            "1.0940 0.0 0.0 0 2",
            "-0.5470 0.9499 0.0 0 3",
            // Missing Component 2 entirely
        ];
        let mut line_it = lines.iter().copied();
        let result = parse_single_frame(&mut line_it);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), ParseError::IncompleteFrame));
    }

    #[test]
    fn test_parse_single_frame_missing_atom_index_defaults_sequential() {
        // Column 5 (atom_index) is optional; when absent, defaults to sequential.
        let lines = vec![
            "PREBOX1",
            "{\"con_spec_version\":2}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "3 3",
            "12.011 1.008",
            "1",
            "Coordinates of Component 1",
            "0.0 0.0 0.0 0 1",
            "1.0940 0.0 0.0 0 2",
            "-0.5470 0.9499 0.0 0 3",
            "2",
            "Coordinates of Component 2",
            "5.0 5.0 5.0 0",       // No atom_index: defaults to 3
            "6.0940 5.0 5.0 0 10", // Explicit atom_index: 10
            "5.5470 5.9499 5.0 0", // No atom_index: defaults to 5
        ];
        let mut line_it = lines.iter().copied();
        let frame = parse_single_frame(&mut line_it).unwrap();
        assert_eq!(frame.atom_data.len(), 6);
        // First type: explicit atom_index values
        assert_eq!(frame.atom_data[0].atom_id, 1);
        assert_eq!(frame.atom_data[1].atom_id, 2);
        assert_eq!(frame.atom_data[2].atom_id, 3);
        // Second type: mixed explicit and defaulted
        assert_eq!(frame.atom_data[3].atom_id, 3); // defaulted (global idx 3)
        assert_eq!(frame.atom_data[4].atom_id, 10); // explicit
        assert_eq!(frame.atom_data[5].atom_id, 5); // defaulted (global idx 5)
    }

    #[test]
    fn test_parse_single_frame_too_few_columns_fails() {
        // Only 3 columns (missing fixed_flag too) should still fail.
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "12.011",
            "C",
            "Coordinates of Component 1",
            "0.0 0.0 0.0", // Only 3 values
        ];
        let mut line_it = lines.iter().copied();
        let result = parse_single_frame(&mut line_it);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseError::InvalidVectorLength {
                expected: 5,
                found: 3
            }
        ));
    }

    #[test]
    fn test_parse_velocity_section_present() {
        let lines = vec![
            "PREBOX1",
            "{\"con_spec_version\":2}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "2",
            "1 1",
            "63.546 1.008",
            "Cu",
            "Coordinates of Component 1",
            "0.0 0.0 0.0 1 0",
            "H",
            "Coordinates of Component 2",
            "1.0 2.0 3.0 0 1",
            "",
            "Cu",
            "Velocities of Component 1",
            "0.1 0.2 0.3 1 0",
            "H",
            "Velocities of Component 2",
            "0.4 0.5 0.6 0 1",
        ];
        let mut line_it = lines.iter().copied().peekable();
        // Parse the frame first (consuming 15 lines)
        let mut frame =
            parse_single_frame(&mut line_it).expect("coordinate parsing should succeed");
        assert!(!frame.has_velocities());

        // Now parse the velocity section
        let mut column = Vec::new();
        let has_vel = parse_velocity_section(
            &mut line_it,
            &frame.header,
            &mut frame.atom_data,
            &mut column,
        )
        .expect("velocity parsing should succeed");
        assert!(has_vel);
        frame.adopt_velocity_column(column);
        assert_eq!(frame.atom_data[0].velocity(), Some([0.1, 0.2, 0.3]));
        assert_eq!(frame.atom_data[1].velocity(), Some([0.4, 0.5, 0.6]));
    }

    #[test]
    fn test_validate_true_accepts_matching_section_identity() {
        let text = r#"
PREBOX1
{"con_spec_version":2,"sections":["velocities"],"validate":true}
10.0 20.0 30.0
90.0 90.0 90.0
POSTBOX1
POSTBOX2
2
1 1
63.546 1.008
Cu
Coordinates of Component 1
0.0 0.0 0.0 5 0
H
Coordinates of Component 2
1.0 2.0 3.0 0 1

Cu
Velocities of Component 1
0.1 0.2 0.3 5 0
H
Velocities of Component 2
0.4 0.5 0.6 0 1
"#;
        let mut iter = ConFrameIterator::new(text.trim());
        let frame = iter.next().unwrap().unwrap();

        assert!(frame.has_velocities());
        assert_eq!(
            frame
                .header
                .metadata
                .get("validate")
                .and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn test_validate_true_rejects_section_atom_id_mismatch() {
        let text = r#"
PREBOX1
{"con_spec_version":2,"sections":["velocities"],"validate":true}
10.0 20.0 30.0
90.0 90.0 90.0
POSTBOX1
POSTBOX2
1
1
63.546
Cu
Coordinates of Component 1
0.0 0.0 0.0 5 0

Cu
Velocities of Component 1
0.1 0.2 0.3 5 99
"#;
        let mut iter = ConFrameIterator::new(text.trim());
        let err = iter.next().unwrap().unwrap_err();

        assert!(matches!(err, ParseError::ValidationError(_)));
        assert!(err.to_string().contains("atom_id mismatch"));
    }

    #[test]
    fn test_validate_true_rejects_section_symbol_mismatch() {
        let text = r#"
PREBOX1
{"con_spec_version":2,"sections":["forces"],"validate":true}
10.0 20.0 30.0
90.0 90.0 90.0
POSTBOX1
POSTBOX2
1
1
63.546
Cu
Coordinates of Component 1
0.0 0.0 0.0 5 0

H
Forces of Component 1
0.1 0.2 0.3 5 0
"#;
        let mut iter = ConFrameIterator::new(text.trim());
        let err = iter.next().unwrap().unwrap_err();

        assert!(matches!(err, ParseError::ValidationError(_)));
        assert!(err.to_string().contains("symbol mismatch"));
    }

    #[test]
    fn test_validate_absent_allows_legacy_duplicate_identity_mismatch() {
        let text = r#"
PREBOX1
{"con_spec_version":2,"sections":["velocities"]}
10.0 20.0 30.0
90.0 90.0 90.0
POSTBOX1
POSTBOX2
1
1
63.546
Cu
Coordinates of Component 1
0.0 0.0 0.0 5 0

Cu
Velocities of Component 1
0.1 0.2 0.3 0 99
"#;
        let mut iter = ConFrameIterator::new(text.trim());
        let frame = iter.next().unwrap().unwrap();

        assert!(frame.has_velocities());
        assert_eq!(frame.atom_data[0].atom_id, 0);
        assert_eq!(frame.atom_data[0].fixed(), [true, false, true]);
    }

    #[test]
    fn test_validate_must_be_boolean_when_present() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2,\"validate\":\"yes\",\"sections\":[]}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "12.011",
        ];
        let mut line_it = lines.iter().copied();
        let err = parse_frame_header(&mut line_it).unwrap_err();

        assert!(matches!(err, ParseError::InvalidMetadataJson(_)));
        assert!(err.to_string().contains("validate"));
    }

    #[test]
    fn test_validate_true_requires_sections_key() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2,\"validate\":true}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "12.011",
        ];
        let mut line_it = lines.iter().copied();
        let err = parse_frame_header(&mut line_it).unwrap_err();

        assert!(matches!(err, ParseError::InvalidMetadataJson(_)));
        assert!(err.to_string().contains("sections"));
    }

    #[test]
    fn test_sections_must_be_string_array_when_present() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2,\"sections\":[\"velocities\",7]}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "12.011",
        ];
        let mut line_it = lines.iter().copied();
        let err = parse_frame_header(&mut line_it).unwrap_err();

        assert!(matches!(err, ParseError::InvalidMetadataJson(_)));
        assert!(err.to_string().contains("sections"));
    }

    #[test]
    fn test_validate_true_rejects_non_integer_coordinate_identity_columns() {
        let text = r#"
PREBOX1
{"con_spec_version":2,"sections":[],"validate":true}
10.0 20.0 30.0
90.0 90.0 90.0
POSTBOX1
POSTBOX2
1
1
63.546
Cu
Coordinates of Component 1
0.0 0.0 0.0 5.0 0
"#;
        let mut iter = ConFrameIterator::new(text.trim());
        let err = iter.next().unwrap().unwrap_err();

        assert!(matches!(err, ParseError::InvalidFixedFlag(_)));
        assert!(err.to_string().contains("5.0"));
    }

    #[test]
    fn test_validate_true_rejects_non_exact_coordinate_label() {
        let text = r#"
PREBOX1
{"con_spec_version":2,"sections":[],"validate":true}
10.0 20.0 30.0
90.0 90.0 90.0
POSTBOX1
POSTBOX2
1
1
63.546
Cu
Coordinates Component 1
0.0 0.0 0.0 5 0
"#;
        let mut iter = ConFrameIterator::new(text.trim());
        let err = iter.next().unwrap().unwrap_err();

        assert!(matches!(err, ParseError::ValidationError(_)));
        assert!(err.to_string().contains("Coordinates of Component 1"));
    }

    #[test]
    fn test_validate_true_rejects_unknown_component_symbol() {
        let text = r#"
PREBOX1
{"con_spec_version":2,"sections":[],"validate":true}
10.0 20.0 30.0
90.0 90.0 90.0
POSTBOX1
POSTBOX2
1
1
63.546
Qq
Coordinates of Component 1
0.0 0.0 0.0 0 0
"#;
        let mut iter = ConFrameIterator::new(text.trim());
        let err = iter.next().unwrap().unwrap_err();

        assert!(matches!(err, ParseError::ValidationError(_)));
        assert!(err.to_string().contains("symbol"));
    }

    #[test]
    fn test_declared_section_must_be_present() {
        let text = r#"
PREBOX1
{"con_spec_version":2,"sections":["velocities"]}
10.0 20.0 30.0
90.0 90.0 90.0
POSTBOX1
POSTBOX2
1
1
63.546
Cu
Coordinates of Component 1
0.0 0.0 0.0 0 0
"#;
        let mut iter = ConFrameIterator::new(text.trim());
        let err = iter.next().unwrap().unwrap_err();

        assert!(matches!(
            err,
            ParseError::IncompleteSection(ref name) if name == "velocities"
        ));
    }

    #[test]
    fn test_non_finite_cell_geometry_rejected_in_strict_mode() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2,\"sections\":[],\"validate\":true}",
            "10.0 NaN 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "12.011",
        ];
        let mut line_it = lines.iter().copied();
        let err = parse_frame_header(&mut line_it).unwrap_err();

        assert!(matches!(err, ParseError::NonFiniteValue(_)));
        assert!(err.to_string().contains("NaN"));
    }

    #[test]
    fn test_validate_true_rejects_non_physical_cell_geometry() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2,\"sections\":[],\"validate\":true}",
            "0.0 20.0 30.0",
            "90.0 180.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "12.011",
        ];
        let mut line_it = lines.iter().copied();
        let err = parse_frame_header(&mut line_it).unwrap_err();

        assert!(matches!(err, ParseError::ValidationError(_)));
        assert!(err.to_string().contains("cell"));
    }

    #[test]
    fn test_validate_true_rejects_reserved_metadata_type_mismatch() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2,\"sections\":[],\"validate\":true,\"energy\":\"low\"}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "12.011",
        ];
        let mut line_it = lines.iter().copied();
        let err = parse_frame_header(&mut line_it).unwrap_err();

        assert!(matches!(err, ParseError::InvalidMetadataJson(_)));
        assert!(err.to_string().contains("energy"));
    }

    #[test]
    fn test_validate_true_rejects_malformed_bonds() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2,\"sections\":[],\"validate\":true,\"bonds\":[[0]]}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "12.011",
        ];
        let mut line_it = lines.iter().copied();
        let err = parse_frame_header(&mut line_it).unwrap_err();
        assert!(matches!(err, ParseError::InvalidMetadataJson(_)));
        assert!(err.to_string().contains("bonds"));
    }

    #[test]
    fn test_bonds_metadata_round_trip_in_header() {
        use crate::types::{Bond, meta};
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2,\"bonds\":[[0,1],{\"i\":0,\"j\":2,\"order\":1}]}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "12.011",
        ];
        let mut line_it = lines.iter().copied();
        let header = parse_frame_header(&mut line_it).expect("header");
        let bonds = header.bonds();
        assert_eq!(bonds.len(), 2);
        assert_eq!(bonds[0], Bond::new(0, 1));
        assert_eq!(bonds[1].i, 0);
        assert_eq!(bonds[1].j, 2);
        assert_eq!(bonds[1].order, Some(1));
        assert!(header.metadata.contains_key(meta::BONDS));
    }

    #[test]
    fn test_parse_velocity_section_absent() {
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2}",
            "10.0 20.0 30.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "1",
            "12.011",
            "C",
            "Coordinates of Component 1",
            "0.0 0.0 0.0 0 1",
        ];
        let mut line_it = lines.iter().copied().peekable();
        let mut frame = parse_single_frame(&mut line_it).expect("parse should succeed");
        let mut column = Vec::new();
        let has_vel = parse_velocity_section(
            &mut line_it,
            &frame.header,
            &mut frame.atom_data,
            &mut column,
        )
        .expect("should succeed with no velocities");
        assert!(!has_vel);
        assert!(column.is_empty());
        assert_eq!(frame.atom_data[0].velocity(), None);
    }

    /// The velocity column is the storage `atom.velocity` reads. Writing the
    /// atom updates that buffer in place, and the bytes match the file.
    #[test]
    fn velocity_column_aliases_soa_bytes() {
        let text = "\
bulk
{\"con_spec_version\":2}
4.0 5.0 6.0
90.0 90.0 90.0
0 0
0 0
1
2
63.546
Cu
Coordinates of Component 1
0.0 0.0 0.0 7 0
1.0 0.0 0.0 0 1

Cu
Velocities of Component 1
0.125 -0.25 0.5 7 0
-0.125 0.25 -0.5 0 1
";
        let mut frame = ConFrameIterator::new(text)
            .next()
            .expect("frame")
            .expect("parse");
        {
            let soa = frame.velocities.f64_slice().expect("f64 column");
            let mut packed = Vec::with_capacity(soa.len());
            for atom in &frame.atom_data {
                packed.extend_from_slice(&atom.velocity().expect("velocity"));
            }
            assert_eq!(soa, packed.as_slice());
            assert_eq!(soa, &[0.125, -0.25, 0.5, -0.125, 0.25, -0.5][..]);
            assert_eq!(frame.atom_data[0].velocity_slot(), soa.as_ptr());
        }
        frame.atom_data[0].set_velocity(Some([9.0, 8.0, 7.0]));
        assert_eq!(frame.velocities.as_f64_row(0), [9.0, 8.0, 7.0]);
        assert_eq!(frame.velocities.as_f64_row(1), [-0.125, 0.25, -0.5]);
    }

    #[test]
    fn force_column_aliases_soa_bytes() {
        let text = "\
bulk
{\"con_spec_version\":2,\"sections\":[\"forces\"]}
4.0 5.0 6.0
90.0 90.0 90.0
0 0
0 0
1
2
63.546
Cu
Coordinates of Component 1
0.0 0.0 0.0 0 0
1.0 1.0 1.0 7 1

Cu
Forces of Component 1
0.1 0.2 0.3 0 0
-0.4 0.5 -0.6 7 1
";
        let mut frame = ConFrameIterator::new(text)
            .next()
            .expect("frame")
            .expect("parse");
        {
            let soa = frame.forces.f64_slice().expect("f64 column");
            let mut packed = Vec::with_capacity(soa.len());
            for atom in &frame.atom_data {
                packed.extend_from_slice(&atom.force().expect("force"));
            }
            assert_eq!(soa, packed.as_slice());
            assert_eq!(soa, &[0.1, 0.2, 0.3, -0.4, 0.5, -0.6][..]);
            assert_eq!(frame.atom_data[0].force_slot(), soa.as_ptr());
        }
        frame.atom_data[1].set_force(Some([1.0, 2.0, 3.0]));
        assert_eq!(frame.forces.as_f64_row(1), [1.0, 2.0, 3.0]);
    }

    #[test]
    fn convel_column_parse_shares_the_velocity_slab() {
        let n = 8usize;
        let mut text = String::new();
        text.push_str("bench\n{\"con_spec_version\":2}\n4 5 6\n90 90 90\n0 0\n0 0\n1\n");
        text.push_str(&format!("{n}\n63.546\nCu\nCoordinates of Component 1\n"));
        for i in 0..n {
            text.push_str(&format!("0 0 0 0 {i}\n"));
        }
        text.push_str("\nCu\nVelocities of Component 1\n");
        for i in 0..n {
            let v = (i % 1000) as f64 * 0.001;
            text.push_str(&format!("{v} 0 0 0 {i}\n"));
        }
        let frame = ConFrameIterator::new(&text)
            .next()
            .expect("frame")
            .expect("parse");
        let soa = frame.velocities.f64_slice().expect("f64");
        assert_eq!(frame.atom_data[0].velocity_slot(), soa.as_ptr());
        assert_eq!(frame.atom_data[n - 1].velocity().unwrap()[0], 0.007);
        assert_eq!(soa[(n - 1) * 3], 0.007);
        let bytes = text.into_bytes();
        let again = ConFrameIterator::from_bytes(&bytes)
            .next()
            .expect("frame")
            .expect("parse");
        let again_soa = again.velocities.f64_slice().expect("f64");
        assert_eq!(again.atom_data[0].velocity_slot(), again_soa.as_ptr());
        assert_eq!(
            again.atom_data[0].velocity().unwrap(),
            again.velocities.as_f64_row(0)
        );
    }

    #[test]
    fn test_parse_line_of_range_f64_exact() {
        let vals = parse_line_of_range_f64("1.0 2.0 3.0 0.0 42", 4, 5, &[0.0; 5]).unwrap();
        assert_eq!(vals, vec![1.0, 2.0, 3.0, 0.0, 42.0]);
    }

    #[test]
    fn test_byte_scan_stack_parses_realistic_coord_line() {
        // Typical CON atom line: x y z fixed_mask [atom_id]
        let line = "   0.63939999999999997    0.90449999999999997   -0.00009999999999977 1    0";
        let defaults = [0.0, 0.0, 0.0, 0.0, 99.0];
        let mut buf = [0.0f64; NUMERIC_STACK_WIDTH];
        let n = parse_line_of_range_f64_stack(line, 4, 5, &defaults, &mut buf).unwrap();
        assert_eq!(n, 5);
        assert!((buf[0] - 0.6394).abs() < 1e-4);
        assert!((buf[1] - 0.9045).abs() < 1e-4);
        assert_eq!(buf[3] as u8, 1);
        assert_eq!(buf[4] as u64, 0);
        // trailing junk must error
        let bad = "1.0 2.0 3.0 1 0 EXTRA";
        assert!(parse_line_of_range_f64_stack(bad, 4, 5, &defaults, &mut buf).is_err());
        // partial non-boundary token must error
        let glued = "1.0 2.0 3.0abc 1 0";
        assert!(parse_line_of_range_f64_stack(glued, 4, 5, &defaults, &mut buf).is_err());
    }

    #[test]
    fn test_parse_line_of_range_f64_stack_matches_vec_api() {
        let defaults = [0.0, 0.0, 0.0, 0.0, 7.0];
        let line = "1.0 2.0 3.0 0.0";
        let mut buf = [0.0f64; NUMERIC_STACK_WIDTH];
        parse_line_of_range_f64_stack(line, 4, 5, &defaults, &mut buf).unwrap();
        let via_vec = parse_line_of_range_f64(line, 4, 5, &defaults).unwrap();
        assert_eq!(&buf[..5], via_vec.as_slice());
        assert_eq!(buf[4], 7.0);
    }

    #[test]
    fn test_parse_line_of_range_f64_padded() {
        let defaults = [0.0, 0.0, 0.0, 0.0, 99.0];
        let vals = parse_line_of_range_f64("1.0 2.0 3.0 0.0", 4, 5, &defaults).unwrap();
        assert_eq!(vals, vec![1.0, 2.0, 3.0, 0.0, 99.0]);
    }

    #[test]
    fn test_parse_line_of_range_f64_too_few() {
        let result = parse_line_of_range_f64("1.0 2.0 3.0", 4, 5, &[0.0; 5]);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_line_of_range_f64_too_many() {
        let result = parse_line_of_range_f64("1.0 2.0 3.0 0.0 5.0 6.0", 4, 5, &[0.0; 5]);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_all_four_column_lines() {
        // All atom lines have only 4 columns; atom_index defaults to sequential.
        let lines = [
            "PREBOX1",
            "{\"con_spec_version\":2}",
            "10.0 10.0 10.0",
            "90.0 90.0 90.0",
            "POSTBOX1",
            "POSTBOX2",
            "1",
            "3",
            "12.011",
            "C",
            "Coordinates of Component 1",
            "0.0 0.0 0.0 0",
            "1.0 0.0 0.0 0",
            "2.0 0.0 0.0 1",
        ];
        let mut line_it = lines.iter().copied();
        let frame = parse_single_frame(&mut line_it).unwrap();
        assert_eq!(frame.atom_data[0].atom_id, 0);
        assert_eq!(frame.atom_data[1].atom_id, 1);
        assert_eq!(frame.atom_data[2].atom_id, 2);
        assert!(frame.atom_data[2].is_fixed());
    }

    #[test]
    fn test_positions_take_the_storage_dtype_of_the_metadata() {
        use crate::storage_dtype::{ElementKind, FloatArray2};
        let rows = [[0.5, -1.25, 3.0], [1.0e-3, 2.5e4, -7.75]];
        let atom_lines: Vec<String> = rows
            .iter()
            .enumerate()
            .map(|(id, [x, y, z])| format!("{x} {y} {z} 0 {id}"))
            .collect();
        for &kind in ElementKind::all_hosted() {
            let metadata = format!(
                "{{\"con_spec_version\":3,\"units\":{{\"length\":\"angstrom\",\"energy\":\"eV\"}},\
                 \"storage_dtypes\":{{\"positions\":\"{}\"}}}}",
                kind.as_str()
            );
            let mut lines = vec![
                "PREBOX1",
                metadata.as_str(),
                "10.0 10.0 10.0",
                "90.0 90.0 90.0",
                "POSTBOX1",
                "POSTBOX2",
                "1",
                "2",
                "1.008",
                "H",
                "Coordinates of Component 1",
            ];
            lines.extend(atom_lines.iter().map(String::as_str));
            let frame = parse_single_frame(&mut lines.iter().copied()).unwrap();
            assert_eq!(frame.positions.kind(), kind);
            assert_eq!(frame.positions.nrows(), rows.len());
            for (i, &xyz) in rows.iter().enumerate() {
                let mut expected = FloatArray2::zeros(kind, 1, 3);
                expected.set_f64_row(0, xyz);
                assert_eq!(
                    frame.positions.as_f64_row(i),
                    expected.as_f64_row(0),
                    "{kind:?} row {i}"
                );
            }
        }
    }

    #[test]
    fn accessors_read_the_positions_column_when_it_is_not_f64() {
        use crate::storage_dtype::ElementKind;
        let rows = [[0.5, -1.25, 3.0], [1.0e-3, 2.5e4, -7.75]];
        for &kind in ElementKind::all_hosted() {
            if kind == ElementKind::Float64 {
                continue;
            }
            let mut text = format!(
                "PREBOX1\n{{\"con_spec_version\":3,\"units\":{{\"length\":\"angstrom\",\
                 \"energy\":\"eV\"}},\"storage_dtypes\":{{\"positions\":\"{}\"}}}}\n\
                 10.0 10.0 10.0\n90.0 90.0 90.0\nPOSTBOX1\nPOSTBOX2\n1\n2\n1.008\nH\n\
                 Coordinates of Component 1\n",
                kind.as_str()
            );
            for (id, [x, y, z]) in rows.iter().enumerate() {
                text.push_str(&format!("{x} {y} {z} 0 {id}\n"));
            }
            let frame = ConFrameIterator::new(&text)
                .next()
                .expect("frame")
                .expect("parse");
            assert_eq!(frame.positions.kind(), kind);
            for i in 0..frame.atom_data.len() {
                assert_eq!(
                    frame.xyz_at(i),
                    frame.positions.as_f64_row(i),
                    "{kind:?} atom {i}"
                );
            }
        }
    }

    #[test]
    fn test_arbitrary_size_con_spec_minor_accepted_and_preserved() {
        const TWO_POW_64: &str = "18446744073709551616";
        const TWO_POW_64_PLUS_1: &str = "18446744073709551617";
        const FORTY_DIGITS: &str = "1000000000000000000000000000000000000007";
        let three_hundred_digits = format!("1{}7", "0".repeat(298));

        for minor in [
            TWO_POW_64,
            TWO_POW_64_PLUS_1,
            FORTY_DIGITS,
            three_hundred_digits.as_str(),
        ] {
            let meta_general = format!(
                r#"{{"con_spec_version":3,"con_spec_minor":{minor},"units":{{"length":"angstrom","energy":"eV"}},"sections":[],"validate":true,"probe":1}}"#
            );
            let lines_general = [
                "PREBOX1",
                meta_general.as_str(),
                "10.0 10.0 10.0",
                "90.0 90.0 90.0",
                "POSTBOX1",
                "POSTBOX2",
                "1",
                "1",
                "63.546",
                "Cu",
                "Coordinates of Component 1",
                "0.0 0.0 0.0 0 0",
            ];
            let err = parse_single_frame(&mut lines_general.iter().copied()).unwrap_err();
            assert_eq!(err.class_name(), "InvalidMetadataJson", "{minor}: {err}");
            assert_eq!(err.line(), 2, "{minor}");
            assert!(
                err.to_string()
                    .contains("fits in an unsigned 64-bit integer"),
                "{minor}: {err}"
            );

            let meta_fast = format!(
                r#"{{"con_spec_version":3,"con_spec_minor":{minor},"units":{{"length":"angstrom","energy":"eV"}}}}"#
            );
            let lines_fast = [
                "PREBOX1",
                meta_fast.as_str(),
                "10.0 10.0 10.0",
                "90.0 90.0 90.0",
                "POSTBOX1",
                "POSTBOX2",
                "1",
                "1",
                "63.546",
                "Cu",
                "Coordinates of Component 1",
                "0.0 0.0 0.0 0 0",
            ];
            let fast_err = parse_single_frame(&mut lines_fast.iter().copied()).unwrap_err();
            assert_eq!(fast_err.class_name(), "InvalidMetadataJson", "{minor}");
            assert_eq!(fast_err.line(), 2, "{minor}");

            let mut builder = crate::types::ConFrameBuilder::new([10.0; 3], [90.0; 3]);
            let built_err = builder.set_metadata_json(&meta_general).unwrap_err();
            assert_eq!(built_err.class_name(), "InvalidMetadataJson", "{minor}");
            assert!(
                built_err
                    .to_string()
                    .contains("fits in an unsigned 64-bit integer"),
                "{minor}: {built_err}"
            );
        }

        // Integers exceeding f64::MAX (such as 400 digits) are rejected by serde_json at BASE
        // and are left untouched so both general and fast paths surface BASE InvalidMetadataJson.
        let four_hundred_digits = format!("1{}7", "0".repeat(398));
        for meta_line in [
            format!(
                r#"{{"con_spec_version":3,"con_spec_minor":{four_hundred_digits},"units":{{"length":"angstrom","energy":"eV"}}}}"#
            ),
            format!(
                r#"{{"con_spec_version":3,"con_spec_minor":{four_hundred_digits},"units":{{"length":"angstrom","energy":"eV"}},"probe":1}}"#
            ),
        ] {
            let lines = [
                "PREBOX1",
                meta_line.as_str(),
                "10.0 10.0 10.0",
                "90.0 90.0 90.0",
                "POSTBOX1",
                "POSTBOX2",
                "1",
                "1",
                "63.546",
                "Cu",
                "Coordinates of Component 1",
                "0.0 0.0 0.0 0 0",
            ];
            let err = parse_frame_header(&mut lines.iter().copied()).unwrap_err();
            assert_eq!(err.class_name(), "InvalidMetadataJson");
            assert!(
                err.to_string()
                    .contains("number out of range at line 1 column 439"),
                "{err}"
            );
        }
        let mut b400 = crate::types::ConFrameBuilder::new([10.0; 3], [90.0; 3]);
        assert_eq!(
            b400.set_con_spec_minor_str(&four_hundred_digits)
                .unwrap_err()
                .class_name(),
            "InvalidMetadataJson"
        );
    }

    #[test]
    fn test_arbitrary_size_con_spec_minor_keeps_later_minor_semantics() {
        const FORTY_DIGITS: &str = "1000000000000000000000000000000000000007";
        // CON-units.9: every minor of major 3 ignores units.time, and a
        // missing units.time must not reject the frame.
        let no_time = format!(
            "PRE\n{{\"con_spec_version\":3,\"con_spec_minor\":{FORTY_DIGITS},\"units\":{{\"length\":\"angstrom\",\"energy\":\"eV\"}},\"sections\":[\"velocities\"]}}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n\nH\nVelocities of Component 1\n0.1 0 0 0 0\n"
        );
        let err = crate::iterators::ConFrameIterator::new(&no_time)
            .next()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.class_name(), "InvalidMetadataJson");
        assert_eq!(err.line(), 2);

        // A minor that does not fit in u64 is line 2, before section rules.
        let unknown_sec = format!(
            "PRE\n{{\"con_spec_version\":3,\"con_spec_minor\":{FORTY_DIGITS},\"units\":{{\"length\":\"angstrom\",\"energy\":\"eV\"}},\"sections\":[\"widgets\"],\"section_arity\":{{\"widgets\":2}}}}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n\nH\nWidgets of Component 1\n1.0 2.0 0 0\n"
        );
        let err = crate::iterators::ConFrameIterator::new(&unknown_sec)
            .next()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.class_name(), "InvalidMetadataJson");
        assert_eq!(err.line(), 2);

        // A new builder writes major 4 and materialises the natural time
        // unit required by CON-units.12. An integer minor above u64 is
        // rejected by the same check the reader uses, so the write uses
        // a minor that fits.
        let mut rejected = crate::types::ConFrameBuilder::new([10.0; 3], [90.0; 3]);
        let rejected_err = rejected.set_con_spec_minor_str(FORTY_DIGITS).unwrap_err();
        assert!(
            rejected_err
                .to_string()
                .contains("fits in an unsigned 64-bit integer"),
            "{rejected_err}"
        );
        let mut vel_builder = crate::types::ConFrameBuilder::new([10.0; 3], [90.0; 3]);
        vel_builder
            .set_units(serde_json::json!({"length": "angstrom", "energy": "eV"}))
            .unwrap();
        vel_builder
            .add_atom("H", 0.0, 0.0, 0.0, [false; 3], 0, 1.0)
            .with_velocity([0.1, 0.0, 0.0]);
        let vel_frame = vel_builder.build().unwrap();
        let mut out = Vec::new();
        crate::writer::ConFrameWriter::new(&mut out)
            .write_frame(&vel_frame)
            .unwrap();
        let written = String::from_utf8(out).unwrap();
        assert!(written.contains(crate::units::NATURAL_TIME_UNIT));
    }

    #[test]
    fn binary64_half_ulp_minor_matches_serde_json() {
        let (plus_one, last_finite, overflow) = f64_max_minor_edge_digits();
        assert!(
            plus_one.starts_with("179769313486231570814527") && plus_one.ends_with("24858369"),
            "{plus_one}"
        );
        assert!(is_substitutable_huge_minor(&plus_one));
        assert!(is_substitutable_huge_minor(&last_finite));
        assert!(!is_substitutable_huge_minor(&overflow));

        for digits in [&plus_one, &last_finite] {
            let with_time = format!(
                "PRE\n{{\"con_spec_version\":3,\"con_spec_minor\":{digits},\"units\":{{\"length\":\"angstrom\",\"energy\":\"eV\",\"time\":\"fs\"}},\"sections\":[\"velocities\"]}}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n\nH\nVelocities of Component 1\n0.1 0 0 0 0\n"
            );
            let err = ConFrameIterator::new(&with_time)
                .next()
                .unwrap()
                .unwrap_err();
            assert_eq!(err.class_name(), "InvalidMetadataJson", "{digits}: {err}");
            assert_eq!(err.line(), 2, "{digits}");

            let no_time = format!(
                "PRE\n{{\"con_spec_version\":3,\"con_spec_minor\":{digits},\"units\":{{\"length\":\"angstrom\",\"energy\":\"eV\"}},\"sections\":[\"velocities\"]}}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n\nH\nVelocities of Component 1\n0.1 0 0 0 0\n"
            );
            let err = ConFrameIterator::new(&no_time).next().unwrap().unwrap_err();
            assert_eq!(err.class_name(), "InvalidMetadataJson", "{digits}: {err}");
            assert_eq!(err.line(), 2, "{digits}");

            let mut builder = crate::types::ConFrameBuilder::new([10.0; 3], [90.0; 3]);
            let set_err = builder.set_con_spec_minor_str(digits).unwrap_err();
            assert!(
                set_err
                    .to_string()
                    .contains("fits in an unsigned 64-bit integer"),
                "{digits}: {set_err}"
            );
        }

        let over = format!(
            "PRE\n{{\"con_spec_version\":3,\"con_spec_minor\":{overflow},\"units\":{{\"length\":\"angstrom\",\"energy\":\"eV\",\"time\":\"fs\"}}}}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n"
        );
        let err = ConFrameIterator::new(&over).next().unwrap().unwrap_err();
        assert!(err.to_string().contains("number out of range"), "{err}");
        let mut builder = crate::types::ConFrameBuilder::new([10.0; 3], [90.0; 3]);
        let set_err = builder.set_con_spec_minor_str(&overflow).unwrap_err();
        assert!(
            set_err.to_string().contains("number out of range"),
            "{set_err}"
        );
    }

    #[test]
    /// CON-line2.14 rejects a repeated top-level `con_spec_minor` key.
    fn test_invalid_con_spec_minor_and_duplicate_semantics() {
        for bad in [
            "-1",
            "-18446744073709551616",
            "-0",
            "+1",
            "01",
            "1.0",
            "1.5",
            "18446744073709551616.0",
            "1e0",
            "1e2",
            "1E20",
            "\"1\"",
            "\"18446744073709551616\"",
            "true",
            "null",
        ] {
            for extra in ["", r#","probe":1"#] {
                let meta = format!(
                    r#"{{"con_spec_version":3,"con_spec_minor":{bad},"units":{{"length":"angstrom","energy":"eV"}}{extra}}}"#
                );
                let lines = [
                    "PRE",
                    meta.as_str(),
                    "10.0 10.0 10.0",
                    "90.0 90.0 90.0",
                    "",
                    "",
                    "1",
                    "1",
                    "1.0",
                    "H",
                    "Coordinates of Component 1",
                    "0.0 0.0 0.0 0 0",
                ];
                let err = parse_frame_header(&mut lines.iter().copied())
                    .expect_err(&format!("expected error for minor {bad}"));
                assert_eq!(
                    err.class_name(),
                    "InvalidMetadataJson",
                    "minor {bad} gave {err:?}"
                );
            }
        }

        // A repeated top-level con_spec_minor is rejected (CON-line2.14),
        // including an earlier invalid token, a later in-range token, a
        // later huge token, and a key spelled with a JSON escape.
        for dup in [
            r#"{"con_spec_version":3,"con_spec_minor":0,"con_spec_minor":-0,"units":{"length":"angstrom","energy":"eV"}}"#,
            r#"{"con_spec_version":3,"con_spec_minor":18446744073709551616,"con_spec_minor":-0,"units":{"length":"angstrom","energy":"eV"}}"#,
            r#"{"con_spec_version":3,"con_spec_minor":-0,"con_spec_minor":0,"units":{"length":"angstrom","energy":"eV"}}"#,
            r#"{"con_spec_version":3,"con_spec_minor":-0,"con_spec_minor":18446744073709551616,"units":{"length":"angstrom","energy":"eV"}}"#,
            r#"{"con_spec_version":3,"con_spec_minor":18446744073709551616,"con_spec_minor":7,"units":{"length":"angstrom","energy":"eV"}}"#,
            r#"{"con_spec_version":3,"con_spec_minor":7,"con_spec_minor":18446744073709551616,"units":{"length":"angstrom","energy":"eV"}}"#,
            "{\"con_spec_version\":3,\"con_spec_minor\":1,\"\\u0063on_spec_minor\":2,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"}}",
        ] {
            let lines = ["PRE", dup, "10 10 10", "90 90 90", "", "", "0", "", ""];
            let err = parse_frame_header(&mut lines.iter().copied()).unwrap_err();
            assert_eq!(err.class_name(), "InvalidMetadataJson", "{dup}: {err}");
            assert!(
                err.to_string().contains(DUPLICATE_CON_SPEC_MINOR),
                "{dup}: {err}"
            );
        }

        // CON-line2.23 rejects repeated names in every metadata object.
        let dup_major = [
            "PRE",
            r#"{"con_spec_version":-0,"con_spec_version":3,"units":{"length":"angstrom","energy":"eV"}}"#,
            "10 10 10",
            "90 90 90",
            "",
            "",
            "0",
            "",
            "",
        ];
        let err = parse_frame_header(&mut dup_major.iter().copied()).unwrap_err();
        assert_eq!(err.class_name(), "InvalidMetadataJson");
        let dup_arity = [
            "PRE",
            r#"{"con_spec_version":2,"section_arity":{"widgets":-0,"widgets":2}}"#,
            "10 10 10",
            "90 90 90",
            "",
            "",
            "0",
            "",
            "",
        ];
        let err = parse_frame_header(&mut dup_arity.iter().copied()).unwrap_err();
        assert_eq!(err.class_name(), "InvalidMetadataJson");
    }

    #[test]
    fn test_v4_blocker_guarantees_and_base_parity() {
        // section_arity is left untouched (2^64 / 40-digit rejected as InvalidMetadataJson).
        for line2 in [
            r#"{"con_spec_version":2,"section_arity":{"widgets":18446744073709551616}}"#,
            r#"{"con_spec_version":2,"section_arity":{"widgets":1000000000000000000000000000000000000007}}"#,
            r#"{"con_spec_version":3,"units":{"length":"angstrom","energy":"eV"},"section_arity":{"velocities":18446744073709551616}}"#,
        ] {
            let lines = ["PRE", line2, "10 10 10", "90 90 90", "", "", "0", "", ""];
            let err = parse_frame_header(&mut lines.iter().copied()).unwrap_err();
            assert_eq!(err.class_name(), "InvalidMetadataJson", "{line2}: {err}");
        }

        // Length-preserving placeholder preserves exact BASE error column after serde-valid
        // huge con_spec_minor (2^64, 40 digits, 300 digits), while > f64::MAX (400 digits)
        // is left untouched so BASE's own column 418 error surfaces.
        let twenty = format!(
            r#"{{"con_spec_minor":{},"energy":1e999,"con_spec_version":2}}"#,
            "18446744073709551616"
        );
        let twenty_one = format!(
            r#"{{"con_spec_minor":{}1,"energy":1e999,"con_spec_version":2}}"#,
            "18446744073709551616"
        );
        let forty = format!(
            r#"{{"con_spec_minor":{},"energy":1e999,"con_spec_version":2}}"#,
            "1000000000000000000000000000000000000007"
        );
        let forty_syntax = format!(
            r#"{{"con_spec_minor":{},"energy":, "con_spec_version":2}}"#,
            "1000000000000000000000000000000000000007"
        );
        let three_hundred = format!(
            r#"{{"con_spec_minor":1{}7,"energy":1e999,"con_spec_version":2}}"#,
            "0".repeat(298)
        );
        let four_hundred = format!(
            r#"{{"con_spec_minor":1{}7,"energy":1e999,"con_spec_version":2}}"#,
            "0".repeat(398)
        );
        for (line2, expected_substr) in [
            (twenty.as_str(), "number out of range at line 1 column 53"),
            (
                twenty_one.as_str(),
                "number out of range at line 1 column 54",
            ),
            (forty.as_str(), "number out of range at line 1 column 73"),
            (forty_syntax.as_str(), "expected value at line 1 column 69"),
            (
                three_hundred.as_str(),
                "number out of range at line 1 column 333",
            ),
            (
                four_hundred.as_str(),
                "number out of range at line 1 column 418",
            ),
        ] {
            let lines = ["PRE", line2, "10 10 10", "90 90 90", "", "", "0", "", ""];
            let err = parse_frame_header(&mut lines.iter().copied()).unwrap_err();
            assert_eq!(err.class_name(), "InvalidMetadataJson", "{err}");
            assert!(err.to_string().contains(expected_substr), "{err}");
        }

        // con_spec_version overflow keeps BASE error kind and column.
        let major_2pow64 = [
            "PRE",
            r#"{"con_spec_version":18446744073709551616}"#,
            "10 10 10",
            "90 90 90",
            "",
            "",
            "0",
            "",
            "",
        ];
        let err_m64 = parse_frame_header(&mut major_2pow64.iter().copied()).unwrap_err();
        assert_eq!(err_m64.class_name(), "InvalidMetadataJson");
        assert!(
            err_m64
                .to_string()
                .contains("con_spec_version must be a JSON integer"),
            "{err_m64}"
        );

        let major_400_line = format!(r#"{{"con_spec_version":1{}7}}"#, "0".repeat(398));
        let major_400 = [
            "PRE",
            major_400_line.as_str(),
            "10 10 10",
            "90 90 90",
            "",
            "",
            "0",
            "",
            "",
        ];
        let err_m400 = parse_frame_header(&mut major_400.iter().copied()).unwrap_err();
        assert_eq!(err_m400.class_name(), "InvalidMetadataJson");
        assert!(
            err_m400
                .to_string()
                .contains("number out of range at line 1 column 420"),
            "{err_m400}"
        );

        let neg_zero_major = [
            "PRE",
            r#"{"con_spec_version":-0}"#,
            "10 10 10",
            "90 90 90",
            "",
            "",
            "0",
            "",
            "",
        ];
        // -0 is the JSON number 0. Major 0 is UnsupportedVersion (CON-line2.5).
        assert_eq!(
            parse_frame_header(&mut neg_zero_major.iter().copied())
                .unwrap_err()
                .class_name(),
            "UnsupportedVersion"
        );

        // Value equality, -0 float preservation, frame_index:-0, section_arity:-0, 1e400/1e999.
        let v_one_zero: Value = serde_json::from_str("1.0").unwrap();
        let v_one_zero_zero: Value = serde_json::from_str("1.00").unwrap();
        let v_exp: Value = serde_json::from_str("1e2").unwrap();
        let v_hundred: Value = serde_json::from_str("100.0").unwrap();
        assert_eq!(v_one_zero, v_one_zero_zero);
        assert_eq!(v_exp, v_hundred);

        let neg_zero_energy = [
            "PRE",
            r#"{"con_spec_version":2,"energy":-0}"#,
            "10 10 10",
            "90 90 90",
            "",
            "",
            "0",
            "",
            "",
        ];
        let h_neg_zero = parse_frame_header(&mut neg_zero_energy.iter().copied()).unwrap();
        let energy_val = h_neg_zero.metadata.get("energy").unwrap();
        assert!(energy_val.is_f64());
        assert_eq!(energy_val.as_f64().unwrap().to_bits(), (-0.0_f64).to_bits());

        let bad_frame_idx = [
            "PRE",
            r#"{"con_spec_version":2,"sections":[],"validate":true,"frame_index":-0}"#,
            "10 10 10",
            "90 90 90",
            "",
            "",
            "0",
            "",
            "",
        ];
        assert_eq!(
            parse_frame_header(&mut bad_frame_idx.iter().copied())
                .unwrap_err()
                .class_name(),
            "InvalidMetadataJson"
        );

        let arity_neg_zero = [
            "PRE",
            r#"{"con_spec_version":2,"section_arity":{"widgets":-0}}"#,
            "10 10 10",
            "90 90 90",
            "",
            "",
            "0",
            "",
            "",
        ];
        assert_eq!(
            parse_frame_header(&mut arity_neg_zero.iter().copied())
                .unwrap_err()
                .class_name(),
            "InvalidMetadataJson"
        );
        let arity_zero = [
            "PRE",
            r#"{"con_spec_version":2,"section_arity":{"widgets":0}}"#,
            "10 10 10",
            "90 90 90",
            "",
            "",
            "0",
            "",
            "",
        ];
        assert_eq!(
            parse_frame_header(&mut arity_zero.iter().copied())
                .unwrap_err()
                .class_name(),
            "InvalidCount"
        );

        let mut b = crate::types::ConFrameBuilder::new([10.0; 3], [90.0; 3]);
        let b_err = b
            .set_metadata_json(r#"{"con_spec_version":2,"energy":1e400}"#)
            .unwrap_err();
        assert_eq!(b_err.class_name(), "InvalidMetadataJson");
        assert!(
            b_err
                .to_string()
                .contains("number out of range at line 1 column 36"),
            "{b_err}"
        );

        // FrameMeta::insert, remove, and generic serde::Serialize stay consistent.
        let mut fm = crate::types::FrameMeta::from_line(
            r#"{"con_spec_version":2,"con_spec_minor":18446744073709551616}"#,
        );
        assert_eq!(fm.spec_minor(), u64::MAX);
        assert_eq!(fm.spec_minor_str(), "18446744073709551616");
        fm.insert("energy".into(), serde_json::json!(-1.2));
        assert_eq!(fm.spec_minor_str(), "18446744073709551616");
        let ser_json = serde_json::to_string(&fm).unwrap();
        assert!(
            ser_json.contains("\"con_spec_minor\":18446744073709551616"),
            "{ser_json}"
        );
        assert!(
            !ser_json.contains("18446744073709551615"),
            "must not emit saturated u64::MAX: {ser_json}"
        );
        let set_err = fm
            .set_con_spec_minor_str("18446744073709551616")
            .unwrap_err();
        assert!(
            set_err
                .to_string()
                .contains("fits in an unsigned 64-bit integer"),
            "{set_err}"
        );
        // Float minor >= 2^64 via FrameMeta::insert behaves identically to BASE (stays float, clears minor_raw).
        fm.insert(meta::CON_SPEC_MINOR.into(), serde_json::json!(1e20));
        assert_eq!(fm.spec_minor(), 0);
        assert_eq!(fm.spec_minor_str(), "0");
        fm.remove(meta::CON_SPEC_MINOR);
        assert_eq!(fm.spec_minor(), 0);
        assert_eq!(fm.spec_minor_str(), "0");

        // CON-line2.10 says a missing minor is 0. A nested key, or the same
        // text inside a string, does not supply it. The nested value stays.
        let escaped = crate::types::FrameMeta::from_line(
            r#"{"con_spec_version":2,"note":"\"con_spec_minor\":99","nested":{"con_spec_minor":77}}"#,
        );
        assert_eq!(escaped.spec_minor(), 0);
        assert_eq!(escaped.spec_minor_str(), "0");
        assert_eq!(
            escaped
                .get("nested")
                .and_then(|v| v.get("con_spec_minor"))
                .and_then(|v| v.as_u64()),
            Some(77)
        );

        // The unicode escape is still the top-level minor. An integer above
        // u64 is InvalidMetadataJson with the fits sentence.
        let unicode_key = [
            "PRE",
            r#"{"con_spec_version":3,"\u0063on_spec_minor":18446744073709551616,"units":{"length":"angstrom","energy":"eV"}}"#,
            "10 10 10",
            "90 90 90",
            "",
            "",
            "0",
            "",
            "",
        ];
        let h_unicode = parse_frame_header(&mut unicode_key.iter().copied()).unwrap_err();
        assert_eq!(h_unicode.class_name(), "InvalidMetadataJson");
        assert_eq!(h_unicode.line(), 2);
        assert!(
            h_unicode
                .to_string()
                .contains("fits in an unsigned 64-bit integer"),
            "{h_unicode}"
        );

        // -1.20 normalized to -1.2 by writer.
        let neb_line = [
            "PRE",
            r#"{"con_spec_version":2,"energy":-1.20}"#,
            "10 10 10",
            "90 90 90",
            "",
            "",
            "1",
            "1",
            "1.0",
            "H",
            "Coordinates of Component 1",
            "0 0 0 0 0",
        ];
        let neb_frame = parse_single_frame(&mut neb_line.iter().copied()).unwrap();
        let mut neb_out = Vec::new();
        crate::writer::ConFrameWriter::new(&mut neb_out)
            .write_frame(&neb_frame)
            .unwrap();
        let neb_written = String::from_utf8(neb_out).unwrap();
        assert!(neb_written.contains("\"energy\":-1.2}"), "{neb_written}");
        assert!(!neb_written.contains("-1.20"), "{neb_written}");
    }

    /// CON-line2.10 says a missing minor is 0. Read as the top-level field:
    /// a nested key, an array element, or a dotted name does not supply it
    /// and must be kept (CON-line2.8). It must not shadow the top-level
    /// minor, `units.length` (CON-header.3, CON-units.1), or the minor used
    /// by CON-units.11 and CON-section.7. A rewrite must not flip that minor.
    #[test]
    fn nested_and_dotted_metadata_keys_follow_spec() {
        let nested_only = crate::types::FrameMeta::from_line(
            r#"{"con_spec_version":2,"note":"\"con_spec_minor\":99","nested":{"con_spec_minor":77,"a.b":1}}"#,
        );
        assert_eq!(nested_only.spec_minor(), 0);
        assert_eq!(nested_only.spec_minor_str(), "0");
        assert_eq!(
            nested_only
                .get("nested")
                .and_then(|v| v.get("con_spec_minor"))
                .and_then(|v| v.as_u64()),
            Some(77)
        );
        assert_eq!(
            nested_only
                .get("nested")
                .and_then(|v| v.get("a.b"))
                .and_then(|v| v.as_u64()),
            Some(1)
        );

        let shadowed = crate::types::FrameMeta::from_line(
            r#"{"con_spec_version":3,"nest":{"con_spec_minor":9},"con_spec_minor":0}"#,
        );
        assert_eq!(shadowed.spec_minor(), 0);
        assert_eq!(
            shadowed
                .get("nest")
                .and_then(|v| v.get("con_spec_minor"))
                .and_then(|v| v.as_u64()),
            Some(9)
        );

        let dotted = crate::types::FrameMeta::from_line(
            r#"{"con_spec_version":2,"arr":[{"con_spec_minor":4}],"a.con_spec_minor":8}"#,
        );
        assert_eq!(dotted.spec_minor(), 0);
        assert_eq!(
            dotted.get("a.con_spec_minor").and_then(|v| v.as_u64()),
            Some(8)
        );

        let velocities = concat!(
            "PRE\n",
            r#"{"con_spec_version":3,"x":{"con_spec_minor":1},"units":{"length":"angstrom","energy":"eV"},"sections":["velocities"]}"#,
            "\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n",
            "Coordinates of Component 1\n0 0 0 0 0\n\n",
            "H\nVelocities of Component 1\n0.1 0 0 0 0\n",
        );
        let read = crate::iterators::frames_from_text(velocities, None)
            .expect("nested minor is not minor >= 1");
        assert_eq!(read[0].header.con_spec_minor_saturating(), 0);

        let shadowed_vel = concat!(
            "PRE\n",
            r#"{"con_spec_version":3,"x":{"con_spec_minor":1},"con_spec_minor":0,"units":{"length":"angstrom","energy":"eV"},"sections":["velocities"]}"#,
            "\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n",
            "Coordinates of Component 1\n0 0 0 0 0\n\n",
            "H\nVelocities of Component 1\n0.1 0 0 0 0\n",
        );
        let read = crate::iterators::frames_from_text(shadowed_vel, None)
            .expect("top-level minor 0 allows velocities without units.time");
        assert_eq!(read[0].header.con_spec_minor_saturating(), 0);

        let unknown = concat!(
            "PRE\n",
            r#"{"con_spec_version":3,"nest":{"con_spec_minor":99},"units":{"length":"angstrom","energy":"eV"},"sections":["widgets"],"section_arity":{"widgets":2}}"#,
            "\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n",
            "Coordinates of Component 1\n0 0 0 0 0\n\n",
            "H\nWidgets of Component 1\n1.0 2.0 0 0\n",
        );
        let err = crate::iterators::frames_from_text(unknown, None)
            .expect_err("minor 0 must not skip an unknown section");
        assert_eq!(err.class_name(), "UnknownSection", "{err}");

        let round = concat!(
            "PRE\n",
            r#"{"con_spec_version":3,"nest":{"con_spec_minor":9,"a.b":1},"con_spec_minor":0,"units":{"length":"angstrom","energy":"eV"},"units.length":"bohr"}"#,
            "\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n",
            "Coordinates of Component 1\n0 0 0 0 0\n",
        );
        let frames = crate::iterators::frames_from_text(round, None).unwrap();
        let frame = &frames[0];
        assert_eq!(frame.header.con_spec_minor_saturating(), 0);
        assert_eq!(frame.header.length_unit(), Some("angstrom"));
        assert_eq!(
            frame
                .header
                .metadata
                .get("units.length")
                .and_then(|v| v.as_str()),
            Some("bohr")
        );
        assert_eq!(
            frame
                .header
                .metadata
                .get("nest")
                .and_then(|v| v.get("a.b"))
                .and_then(|v| v.as_u64()),
            Some(1)
        );
        let mut out = Vec::new();
        crate::writer::ConFrameWriter::new(&mut out)
            .write_frame(frame)
            .unwrap();
        let written = String::from_utf8(out).unwrap();
        let again = crate::iterators::frames_from_text(&written, None).unwrap();
        assert_eq!(
            again[0].header.con_spec_minor_saturating(),
            frame.header.con_spec_minor_saturating()
        );
        assert_eq!(again[0].header.length_unit(), Some("angstrom"));
        assert_eq!(
            again[0]
                .header
                .metadata
                .get("units.length")
                .and_then(|v| v.as_str()),
            Some("bohr")
        );
        assert_eq!(
            again[0]
                .header
                .metadata
                .get("nest")
                .and_then(|v| v.get("con_spec_minor"))
                .and_then(|v| v.as_u64()),
            Some(9)
        );
        assert_eq!(
            again[0]
                .header
                .metadata
                .get("nest")
                .and_then(|v| v.get("a.b"))
                .and_then(|v| v.as_u64()),
            Some(1)
        );
    }

    /// ASCII whitespace between line-2 tokens includes a form feed, and
    /// the fast path skips it. A decoded top-level escape is that key.
    /// Major 3 keeps a frame that has velocities and no units.time.
    #[test]
    fn form_feed_and_escaped_top_level_minor_match_the_fast_path() {
        let ff = '\u{000c}';
        let minor_lines = [
            format!(r#"{{"con_spec_version":2,{ff}"con_spec_minor":5}}"#),
            format!(r#"{{"con_spec_version":2,"con_spec_minor"{ff}:5}}"#),
            format!(r#"{{{ff}"con_spec_version":2,"con_spec_minor":5}}"#),
            format!(
                r#"{{"con_spec_version":2,"units":{ff}{{"length":"angstrom"}},"con_spec_minor":5}}"#
            ),
        ];
        for line in &minor_lines {
            let meta = crate::types::FrameMeta::from_line(line.as_str());
            assert_eq!(meta.spec_minor(), 5, "{line:?}");
        }
        let escaped =
            crate::types::FrameMeta::from_line(r#"{"con_spec_version":2,"con_spec_\u006dinor":5}"#);
        assert_eq!(escaped.spec_minor(), 5);

        let units = r#"{"length":"angstrom","energy":"eV"}"#;
        let velocity_lines = [
            format!(r#"{{"con_spec_version":3,{ff}"con_spec_minor":1,"units":{units}}}"#),
            format!(r#"{{"con_spec_version":3,"con_spec_minor"{ff}:1,"units":{units}}}"#),
            format!(r#"{{{ff}"con_spec_version":3,"con_spec_minor":1,"units":{units}}}"#),
            format!(r#"{{"con_spec_version":3,"units":{ff}{units},"con_spec_minor":1}}"#),
        ];
        for line2 in &velocity_lines {
            let text = format!(
                "PRE\n{line2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n\nH\nVelocities of Component 1\n0.1 0 0 0 0\n"
            );
            let frames = crate::iterators::frames_from_text(&text, None)
                .unwrap_or_else(|err| panic!("{line2:?}: {err}"));
            assert_eq!(frames[0].header.metadata.spec_minor(), 1, "{line2:?}");
        }
    }
    #[test]
    fn nonfinite_prefix_with_trailing_junk_is_invalid_number_format() {
        let coord = "pre\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n-Inf{inity 0 0 0 0\n";
        let err = crate::iterators::ConFrameIterator::new(coord)
            .next()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.class_name(), "InvalidNumberFormat", "{err}");

        let box_line = "pre\n{\"con_spec_version\":2}\n-Inf{inity 10 10\n90 90 90\n\n\n0\n\n\n";
        let err = crate::iterators::ConFrameIterator::new(box_line)
            .next()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.class_name(), "InvalidNumberFormat", "{err}");
    }

    #[test]
    fn leading_space_or_tab_on_line2_is_trimmed_and_reserved_types_checked() {
        let tabbed_valid = "pre\n\t{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n0\n\n\n";
        let fr = crate::iterators::ConFrameIterator::new(tabbed_valid)
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(fr.header.spec_version, 2);

        let tabbed_bad = "pre\n\t{\"con_spec_version\":2,\"bad\":\n10 10 10\n90 90 90\n\n\n0\n\n\n";
        let err = crate::iterators::ConFrameIterator::new(tabbed_bad)
            .next()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.class_name(), "InvalidMetadataJson", "{err}");

        for bad_meta in [
            r#"{"con_spec_version":2,"time":"fs"}"#,
            r#"{"con_spec_version":2,"timestep":"1.0"}"#,
            r#"{"con_spec_version":2,"frame_index":-1}"#,
            r#"{"con_spec_version":2,"neb_bead":"0"}"#,
            r#"{"con_spec_version":2,"neb_band":1.5}"#,
            r#"{"con_spec_version":2,"generator":123}"#,
            r#"{"con_spec_version":2,"potential":"lj"}"#,
            r#"{"con_spec_version":2,"potential":{"type":7}}"#,
            r#"{"con_spec_version":2,"converged":"yes"}"#,
            r#"{"con_spec_version":2,"fmax":"0.1"}"#,
            r#"{"con_spec_version":2,"convergence_fmax":true}"#,
            r#"{"con_spec_version":2,"convergence_energy":"0"}"#,
        ] {
            let text = format!("pre\n{bad_meta}\n10 10 10\n90 90 90\n\n\n0\n\n\n");
            let err = crate::iterators::ConFrameIterator::new(&text)
                .next()
                .unwrap()
                .unwrap_err();
            assert_eq!(err.class_name(), "InvalidMetadataJson", "{bad_meta}: {err}");
        }

        // CON-bonds.3: unknown `bonds` shapes stay preserved when validate=false.
        let bonds_open =
            "pre\n{\"con_spec_version\":2,\"bonds\":\"legacy\"}\n10 10 10\n90 90 90\n\n\n0\n\n\n";
        assert!(
            crate::iterators::ConFrameIterator::new(bonds_open)
                .next()
                .unwrap()
                .is_ok()
        );
    }

    #[test]
    fn form_feed_on_cell_or_count_line_is_not_separator_or_trailing_ws() {
        let cell_ff = "pre\n{\"con_spec_version\":3,\"con_spec_minor\":1,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"}}\n10 10 10\n90 90 90\x0c\n\n\n0\n\n\n";
        let err = crate::iterators::ConFrameIterator::new(cell_ff)
            .next()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.class_name(), "InvalidNumberFormat", "{err}");

        let count_ff = "pre\n{\"con_spec_version\":3,\"con_spec_minor\":1,\"units\":{\"length\":\"angstrom\",\"energy\":\"eV\"}}\n10 10 10\n90 90 90\n\n\n1\x0c\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0\n";
        let err = crate::iterators::ConFrameIterator::new(count_ff)
            .next()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.class_name(), "InvalidCount", "{err}");
    }

    /// Exponent, float, and negative forms of an integer version field.
    /// The reader, the builder, and the RPC metadata parser agree on
    /// `tests/fixtures/version_field_forms.json`. The independent reader
    /// asserts the same file. CON-line2.22 rejects an integer literal
    /// above `u64` on `con_spec_version`, `con_spec_minor`, and
    /// `con_spec_patch` only, matched by exact name. A negative integer
    /// is rejected for `con_spec_minor` and `con_spec_patch`.
    /// A negative integer `con_spec_version` is an unknown major, so the
    /// class is `UnsupportedVersion` (CON-line2.6). A non-integer stays
    /// `InvalidMetadataJson` (CON-line2.4).
    /// `schema_version` `-1` parses. A decimal and `1e309` on
    /// `schema_version` stay accepted. `4294967295.0` stays an unknown
    /// major, so the u32 bound stays `<=`. Negative zero (`-0`, `-0.0`,
    /// `-0e0`) on `schema_version`, `generator_version`, and `abi_version`
    /// stays accepted. `con_spec_version` `-0` stays `UnsupportedVersion`
    /// `unsupported con_spec_version: 0`.
    #[test]
    fn integer_version_forms_agree_on_reader_builder_and_rpc() {
        let units = r#""units":{"length":"angstrom","energy":"eV","mass":"amu"},"sections":[]"#;
        let cases: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../tests/fixtures/version_field_forms.json"))
                .unwrap();
        for case in cases {
            let field = case["field"].as_str().unwrap();
            let token = case["token"].as_str().unwrap();
            let sentence = case.get("sentence").and_then(|value| value.as_str());
            let class = case.get("class").and_then(|value| value.as_str());
            let meta = if field == "con_spec_version" {
                format!(r#"{{"{field}":{token}}}"#)
            } else {
                format!(r#"{{"con_spec_version":4,{units},"{field}":{token}}}"#)
            };
            let text = format!(
                "t\n{meta}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 1\n"
            );
            let read = crate::iterators::ConFrameIterator::new(&text)
                .next()
                .unwrap();
            let mut builder = crate::types::ConFrameBuilder::new([10.0; 3], [90.0; 3]);
            let built = builder.set_metadata_json(&meta);
            let rpc = parse_metadata_map_with_minor_raw(&meta);
            let label = format!("{field} {token}");
            match (class, sentence) {
                (Some(class_name), Some(sentence)) => {
                    let err = read.expect_err(&label);
                    assert_eq!(err.class_name(), class_name, "{label}: {err}");
                    assert!(err.to_string().contains(sentence), "{label}: {err}");
                    let err = built.expect_err(&label);
                    assert_eq!(err.class_name(), class_name, "{label}: {err}");
                    assert!(err.to_string().contains(sentence), "{label}: {err}");
                    let err = rpc.expect_err(&label);
                    assert!(err.to_string().contains(sentence), "{label} rpc: {err}");
                }
                (None, Some(sentence)) => {
                    let err = read.expect_err(&label);
                    assert_eq!(err.class_name(), "InvalidMetadataJson", "{label}: {err}");
                    assert!(err.to_string().contains(sentence), "{label}: {err}");
                    let err = built.expect_err(&label);
                    assert_eq!(err.class_name(), "InvalidMetadataJson", "{label}: {err}");
                    assert!(err.to_string().contains(sentence), "{label}: {err}");
                    let err = rpc.expect_err(&label);
                    assert!(err.to_string().contains(sentence), "{label} rpc: {err}");
                }
                (None, None) => {
                    let rpc_label = format!("{label} rpc");
                    read.expect(&label);
                    built.expect(&label);
                    rpc.expect(&rpc_label);
                }
                (Some(class_name), None) => {
                    panic!("{label} names class {class_name} without a sentence");
                }
            }
        }
    }

    #[test]
    fn legacy_velocity_block_handles_ascii_control_and_utf8_rows() {
        use super::{LegacyVelocity, legacy_velocity_block};

        assert_eq!(
            legacy_velocity_block(
                b"Cu\nVelocities of Component 1\n0.125 0.25 0.5 0 0\n-1.0 2.0 3.0 0 1\n",
                &[2]
            ),
            LegacyVelocity::Opens
        );
        assert_eq!(
            legacy_velocity_block(
                b"Cu\r\nVelocities of Component 1\r\n0.125\t0.25\t0.5\t0\t0\r\n",
                &[1]
            ),
            LegacyVelocity::Opens
        );
        assert_eq!(
            legacy_velocity_block(
                "Cu\nVelocities of Component 1\n1 2 3 4 µ\n".as_bytes(),
                &[1]
            ),
            LegacyVelocity::Opens
        );
        assert_eq!(
            legacy_velocity_block(b"Cu\nVelocities of Component 1\n1 2 3 4 \xff\n", &[1]),
            LegacyVelocity::Closed
        );
        assert_eq!(
            legacy_velocity_block(b"Cu\nVelocities of Component 1\n1 2 3 4\x0b5\n", &[1]),
            LegacyVelocity::Closed
        );
        assert_eq!(
            legacy_velocity_block(b"Cu\nVelocities of Component 1\n1 2 3 4\n", &[1]),
            LegacyVelocity::Closed
        );
        assert_eq!(
            legacy_velocity_block(b"Cu\nVelocities of Component 1\n1 2 3 4 5 6\n", &[1]),
            LegacyVelocity::Closed
        );
        assert_eq!(
            legacy_velocity_block(b"{\"con_spec_version\":2}\n", &[1]),
            LegacyVelocity::Closed
        );
        assert_eq!(
            legacy_velocity_block(b"Cu\nVelocities of Component 1\n1 2 3 4 5\n", &[2]),
            LegacyVelocity::Truncated
        );
    }
}

#[cfg(all(test, feature = "parallel"))]
mod newline_index_bench {
    use super::newline_index_at;

    #[test]
    fn index_matches_memchr() {
        let mut bytes = vec![b'x'; 80_000];
        for index in (20..bytes.len()).step_by(23) {
            bytes[index] = b'\n';
        }
        let serial: Vec<usize> = memchr::memchr_iter(b'\n', &bytes).collect();
        assert_eq!(newline_index_at(&bytes, 0, 8), serial);
        // Above the 1 MiB serial cutoff, including a buffer of bare newlines.
        let mut long = Vec::new();
        while long.len() < (1 << 20) + 64 {
            long.extend_from_slice(b"01234567 1.25 -2.5 3.5 0 7\n");
        }
        let long_serial: Vec<usize> = memchr::memchr_iter(b'\n', &long).collect();
        assert_eq!(newline_index_at(&long, 40, 8), {
            let mut shifted = long_serial.clone();
            for offset in &mut shifted {
                *offset += 40;
            }
            shifted
        });
        let bare = vec![b'\n'; (1 << 20) + 64];
        let bare_serial: Vec<usize> = memchr::memchr_iter(b'\n', &bare).collect();
        assert_eq!(newline_index_at(&bare, 0, 8), bare_serial);
    }
}
