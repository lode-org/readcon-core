//! Collective write: every rank of a caller-supplied communicator
//! contributes its frames and the file holds them in rank order.
//!
//! Each rank rebuilds its frames through [`ConFrameBuilder`](crate::types::ConFrameBuilder)
//! and then formats them with the serial [`ConFrameWriter`], so the
//! bytes depend only on the frames and match a binding rewrite
//! (`con_spec_minor` included). One `MPI_Allgather` of the local byte
//! lengths gives every rank its file offset and the total, and the
//! output is byte-identical to a serial write of the rank-ordered
//! frames for any rank count (including ranks with no frames).
//!
//! Modes:
//!
//! - [`WriteMode::MpiIo`]: the same publish as
//!   [`crate::writer::publish_ranked_slices`]. The layout pass is the
//!   exclusive scan of each rank's formatted length, plus that rank's
//!   frame starts. Rank 0 allocates a fresh file with
//!   [`crate::writer::begin_shared_store`]. On a local filesystem each
//!   rank then pwrites its own frames into that scratch at those offsets.
//!   A multi-frame group that can be priced is spelled into a mapping of
//!   the scratch instead, which removes the second copy.
//!   [`crate::writer::commit_shared_store`] publishes the file with one
//!   rename. No spare is left behind.
//!   Lustre, GPFS, BeeGFS, PanFS, CephFS, WekaFS, GFS2, and OCFS2 use
//!   `MPI_File_write_at_all` into that scratch. NFS, SMB, 9p, OrangeFS,
//!   DAOS, and FUSE without a block device gather onto rank 0, and so does a
//!   small file on any filesystem that other nodes share. On those
//!   filesystems every rank syncs what it wrote before the rename.
//!   `READCON_RANKED_WRITE`, read on rank 0, names the store:
//!   `sequential` is the ordered gather, `parallel` the pwrite, and
//!   `mpiio` `MPI_File_write_at_all`.
//!   `rewrite` fills `path` + `.rewrite` instead of a fresh file.
//! - [`WriteMode::Gather`]: only rank 0 touches the file system. It is the
//!   ordered gather above.
//!
//! After the data is written rank 0 writes the checked `.rcidx` sidecar
//! from the known frame offsets (best effort). Every failure is
//! collective: all ranks return an error.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use ::mpi::datatype::PartitionMut;
use ::mpi::ffi;
use ::mpi::point_to_point::send_receive_into;
use ::mpi::traits::*;

use crate::distrib::Comm;
use crate::distrib_read::{agree, bcast_result, collective, one_rank_moves};
use crate::frame_index::{self, FrameIndex};
use crate::fsclass::FsClass;
use crate::types::ConFrame;
use crate::writer::{ConFrameWriter, RankedStore, SharedStore};

type BoxErr = Box<dyn std::error::Error>;

/// Largest byte count passed to one MPI call (1 GiB), as an MPI count holds it.
///
/// `READCON_MPI_TEST_CHUNK=<bytes>`, read on rank 0, changes this so tests
/// exercise the multi-round paths on small files.
fn chunk() -> i32 {
    std::env::var("READCON_MPI_TEST_CHUNK")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&c| c > 0)
        .unwrap_or(1 << 30)
}

/// How bytes reach the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum WriteMode {
    /// The filesystem of the destination selects the store.
    Auto = 0,
    /// Same as `Auto`.
    MpiIo = 1,
    /// Rank 0 receives every block and writes the file.
    Gather = 2,
}

impl WriteMode {
    pub fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::Auto),
            1 => Some(Self::MpiIo),
            2 => Some(Self::Gather),
            _ => None,
        }
    }
}

/// How one file is stored. Rank 0 decides and broadcasts it once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RankedPlan {
    store: RankedStore,
    /// The caller or `READCON_RANKED_WRITE` named the store.
    forced: bool,
    /// Other nodes can mount the filesystem.
    shared: bool,
    /// A mapped copy replaces the `pwrite`.
    tmpfs: bool,
    /// Bytes in one MPI call, from [`chunk`].
    piece: i32,
}

impl RankedPlan {
    fn decide(path: &Path, mode: WriteMode) -> Result<Self, String> {
        let forced = match std::env::var("READCON_RANKED_WRITE") {
            _ if mode == WriteMode::Gather => Some(RankedStore::Sequential),
            Ok(value) => Some(crate::writer::ranked_store_override(&value)?),
            Err(_) => None,
        };
        let class = FsClass::of_destination(path);
        Ok(Self {
            store: forced.unwrap_or(class.ranked_store()),
            forced: forced.is_some(),
            shared: !class.maps(),
            tmpfs: class == FsClass::Tmpfs,
            piece: chunk(),
        })
    }

    /// The decision of rank 0, on every rank.
    fn agreed(comm: &Comm, path: &Path, mode: WriteMode) -> Result<Self, BoxErr> {
        let decided = if comm.rank() == 0 {
            Self::decide(path, mode).map(|plan| {
                let flags = [plan.forced, plan.shared, plan.tmpfs].map(u8::from);
                [&[plan.store as u8][..], &flags, &plan.piece.to_le_bytes()].concat()
            })
        } else {
            Ok(Vec::new())
        };
        let code = bcast_result(comm, decided)?;
        let store = [
            RankedStore::Parallel,
            RankedStore::Sequential,
            RankedStore::MpiIo,
        ]
        .into_iter()
        .find(|&store| store as u8 == code[0])
        .ok_or("rank 0 sent no ranked store")?;
        let piece = i32::from_le_bytes(code[4..].try_into()?);
        let mut plan = Self {
            store,
            forced: code[1] != 0,
            shared: code[2] != 0,
            tmpfs: code[3] != 0,
            piece,
        };
        // The disk of the node that exports it is a mount on the others.
        if !plan.shared && !agree(comm, FsClass::of_destination(path).maps()) {
            plan.shared = true;
            plan.tmpfs = false;
            if !plan.forced {
                plan.store = RankedStore::Sequential;
            }
        }
        Ok(plan)
    }

    /// The store for `total` bytes. One open on the metadata server is
    /// cheaper than one per rank when each rank holds only a little.
    fn store_for(self, total: u64, ranks: usize) -> RankedStore {
        if self.shared && !self.forced && one_rank_moves(total, ranks) {
            RankedStore::Sequential
        } else {
            self.store
        }
    }
}

/// Format `frames` exactly as the serial writer would, returning the
/// bytes and each frame's start offset within them.
pub fn format_frames(
    frames: &[&ConFrame],
    precision: Option<usize>,
) -> Result<(Vec<u8>, Vec<u64>), BoxErr> {
    let mut out = Vec::new();
    let mut one = Vec::new();
    let mut starts = Vec::with_capacity(frames.len());
    for frame in frames {
        starts.push(out.len() as u64);
        one.clear();
        // The binding stamp is the header only. Cloning every atom before
        // formatting it read the frame twice.
        {
            let mut writer = match precision {
                Some(p) => ConFrameWriter::with_precision(&mut one, p),
                None => ConFrameWriter::new(&mut one),
            };
            writer.write_frame_bound(frame)?;
            writer.flush()?;
        }
        out.extend_from_slice(&one);
    }
    Ok((out, starts))
}

fn mpi_rc(rc: i32, call: &str) -> Result<(), BoxErr> {
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("{call} returned MPI error {rc}").into())
    }
}

/// Write the frames of every rank, in rank order, to `path`.
///
/// Collective over `comm`. Returns the total file size in bytes.
/// `rewrite == false` publishes a fresh file and leaves no `.rewrite`
/// sibling. `rewrite == true` is the spare described on [`write_ranked_bytes`].
pub fn write_block(
    comm: &Comm,
    path: &Path,
    frames: &[ConFrame],
    mode: WriteMode,
    precision: Option<usize>,
    rewrite: bool,
    keep_spare: bool,
) -> Result<u64, BoxErr> {
    let refs: Vec<&ConFrame> = frames.iter().collect();
    write_block_refs(comm, path, &refs, mode, precision, rewrite, keep_spare)
}

/// [`write_block`] over borrowed frames (used by the C ABI).
/// Write each rank's bytes in rank order. Rank 0's buffer is the start
/// of the file. Used when one frame's atom lines are split across ranks.
/// The default (`rewrite == false`) is a fresh file published by
/// [`crate::writer::commit_shared_store`]. `rewrite == true` fills
/// `path` + `.rewrite` and renames that over `path`. `keep_spare` parks
/// the previous inode there, a second copy of the file.
pub fn write_ranked_bytes(
    comm: &Comm,
    path: &Path,
    bytes: &[u8],
    rewrite: bool,
    keep_spare: bool,
) -> Result<u64, BoxErr> {
    let len = bytes.len() as u64;
    let world = comm.raw();
    let mut offset = 0u64;
    world.exclusive_scan_into(&len, &mut offset, ::mpi::collective::SystemOperation::sum());
    if comm.rank() == 0 {
        offset = 0;
    }
    let mut total = 0u64;
    world.all_reduce_into(&len, &mut total, ::mpi::collective::SystemOperation::sum());
    let plan = RankedPlan::agreed(comm, path, WriteMode::Auto)?;
    write_store(comm, path, bytes, offset, total, plan, rewrite, keep_spare)?;
    world.barrier();
    Ok(total)
}

/// Fill an unpublished file from every rank, then rename it onto `path`.
#[allow(clippy::too_many_arguments)]
fn write_store(
    comm: &Comm,
    path: &Path,
    bytes: &[u8],
    offset: u64,
    total: u64,
    plan: RankedPlan,
    rewrite: bool,
    keep_spare: bool,
) -> Result<(), BoxErr> {
    let (held, tmp) = stage_store(comm, path, total, rewrite)?;
    let wrote = match plan.store_for(total, comm.size()) {
        RankedStore::Parallel => store_slice(&tmp, bytes, offset, plan).map_err(BoxErr::from),
        RankedStore::Sequential => write_ranked_sequential(comm, &tmp, held.as_ref(), bytes, plan),
        RankedStore::MpiIo => write_mpiio(comm, &tmp, bytes, offset, total, plan.piece),
    };
    let wrote = collective(comm, wrote, "write");
    if wrote.is_err() && held.is_none() && comm.rank() == 0 && !keep_spare {
        let _ = std::fs::remove_file(&tmp);
    }
    wrote?;
    let published = match held {
        Some(store) => crate::writer::commit_shared_store(store, path),
        None if comm.rank() == 0 => crate::writer::publish_rewrite(&tmp, path, keep_spare),
        None => Ok(()),
    };
    collective(comm, published, "publish")
}

/// This rank's bytes at `offset`. `fsync` on another node does not cover
/// this node's dirty pages, so a shared filesystem is synced here.
fn store_slice(tmp: &Path, bytes: &[u8], offset: u64, plan: RankedPlan) -> std::io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    let file = open_store(tmp)?;
    if plan.tmpfs {
        return copy_mapped(&file, bytes, offset);
    }
    file.write_all_at(bytes, offset)?;
    if plan.shared {
        file.sync_data()?;
    }
    Ok(())
}

fn open_store(tmp: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().read(true).write(true).open(tmp)
}

/// Rank 0 writes every slice, in rank order.
///
/// A slice travels in pieces of `plan.piece` bytes, and a shorter piece ends
/// it. The other ranks block until rank 0 has received their pieces, so
/// rank 0 receives all of them even after a write has failed.
///
/// Rank 0 writes to the file it `held`, and the commit of that one syncs it.
/// Another handle would be one more open, close, and sync at a server.
fn write_ranked_sequential(
    comm: &Comm,
    tmp: &Path,
    held: Option<&SharedStore>,
    bytes: &[u8],
    plan: RankedPlan,
) -> Result<(), BoxErr> {
    let world = comm.raw();
    let piece = plan.piece as usize;
    if comm.rank() != 0 {
        for at in (0..=bytes.len()).step_by(piece) {
            let end = bytes.len().min(at + piece);
            world.process_at_rank(0).send(&bytes[at..end]);
        }
        return Ok(());
    }
    let mut at = bytes.len() as u64;
    let file = held.map_or_else(|| open_store(tmp), |store| store.file().try_clone());
    let mut stored = file.and_then(|file| {
        file.write_all_at(bytes, 0)?;
        Ok(file)
    });
    for src in 1..comm.size() {
        loop {
            let (part, _) = world.process_at_rank(src as i32).receive_vec::<u8>();
            stored = stored.and_then(|file| {
                file.write_all_at(&part, at)?;
                Ok(file)
            });
            at += part.len() as u64;
            if part.len() < piece {
                break;
            }
        }
    }
    let file = stored?;
    if plan.shared && held.is_none() {
        file.sync_data()?;
    }
    Ok(())
}

fn write_spelled(
    comm: &Comm,
    path: &Path,
    frames: &[&ConFrame],
    frame_lens: &[usize],
) -> Result<u64, BoxErr> {
    let local: usize = frame_lens.iter().sum();
    let share = [local as u64, frames.len() as u64];
    let mut gathered = vec![0u64; comm.size() * 2];
    comm.raw().all_gather_into(&share[..], &mut gathered[..]);
    let mut offset = 0u64;
    for rank in 0..comm.rank() {
        offset += gathered[rank * 2];
    }
    let total: u64 = gathered.iter().step_by(2).copied().sum();
    let lengths: Vec<u64> = gathered.iter().step_by(2).copied().collect();
    let frame_counts: Vec<u64> = gathered.iter().skip(1).step_by(2).copied().collect();
    let mut starts = Vec::with_capacity(frame_lens.len());
    let mut at = 0u64;
    for len in frame_lens {
        starts.push(at);
        at += *len as u64;
    }
    let staging = std::time::Instant::now();
    let (mut held, tmp) = stage_store(comm, path, total, false)?;
    trace(comm, "stage", staging);
    let formatting = std::time::Instant::now();
    let spelled = if local == 0 {
        Ok(Spelled::Text(Vec::new()))
    } else {
        open_store(&tmp)
            .map_err(BoxErr::from)
            .and_then(|file| spell_frames(&file, frames, offset, local))
    };
    trace(comm, "format-into-map", formatting);
    let spelled = match collective(comm, spelled, "spell") {
        Ok(spelled) => spelled,
        Err(err) => {
            drop(held);
            return Err(err);
        }
    };
    let bytes = match &spelled {
        Spelled::Map(map) => &map[..],
        Spelled::Text(text) => &text[..],
    };
    let indexing = std::time::Instant::now();
    let ready = local_ready(offset, bytes, total);
    trace(comm, "hash", indexing);
    let published = if let Some(store) = held.take() {
        crate::writer::commit_shared_store(store, path).map_err(BoxErr::from)
    } else {
        Ok(())
    };
    collective(comm, published, "publish")?;
    let sidecar = std::time::Instant::now();
    publish_index(
        comm,
        path,
        &lengths,
        &frame_counts,
        offset,
        &starts,
        bytes,
        total,
        ready,
    )?;
    trace(comm, "index", sidecar);
    Ok(total)
}

/// The bytes of this rank, in the file or beside it.
enum Spelled {
    Map(memmap2::MmapMut),
    Text(Vec<u8>),
}

/// Store the `len` bytes that `frames` price to at `offset`.
fn spell_frames(
    file: &std::fs::File,
    frames: &[&ConFrame],
    offset: u64,
    len: usize,
) -> Result<Spelled, BoxErr> {
    let spell = |out: &mut [u8]| {
        crate::writer::format_group_into(frames, out, None, false, true)
            .map_err(|err| BoxErr::from(err.to_string()))
    };
    // SAFETY: the span stays inside the file rank 0 allocated, and no other
    // rank writes there.
    if let Ok(mut map) = unsafe { crate::writer::map_span(file, offset, len as u64) } {
        crate::writer::advise_shared_store(file, &map);
        spell(&mut map)?;
        return Ok(Spelled::Map(map));
    }
    let mut text = vec![0; len];
    spell(&mut text)?;
    file.write_all_at(&text, offset)?;
    Ok(Spelled::Text(text))
}

/// Rank 0 makes the unpublished file of `total` bytes, either a fresh one
/// or the `.rewrite` spare. Every rank receives its path.
fn stage_store(
    comm: &Comm,
    path: &Path,
    total: u64,
    rewrite: bool,
) -> Result<(Option<SharedStore>, PathBuf), BoxErr> {
    let mut held = None;
    let staged = match comm.rank() {
        0 if rewrite => open_ranked_spare(path, total),
        0 => crate::writer::begin_shared_store(path, total)
            .map(|store| held.insert(store).path().to_path_buf()),
        _ => Ok(PathBuf::new()),
    };
    let staged = staged
        .map(|tmp| tmp.into_os_string().into_vec())
        .map_err(|err| format!("rank 0: create: {err}"));
    let tmp = OsString::from_vec(bcast_result(comm, staged)?);
    Ok((held, tmp.into()))
}

fn trace(comm: &Comm, phase: &str, started: std::time::Instant) {
    if comm.rank() == 0 && std::env::var_os("READCON_WRITE_TRACE").is_some() {
        eprintln!(
            "readcon-trace {phase} {:.6}",
            started.elapsed().as_secs_f64()
        );
    }
}

fn open_ranked_spare(path: &Path, total: u64) -> std::io::Result<std::path::PathBuf> {
    if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    let (spare, file) = crate::writer::open_rewrite_spare(path)?;
    if file.metadata()?.len() != total {
        file.set_len(total)?;
    }
    Ok(spare)
}

/// Create `path` at `total` bytes, or leave it when it is already that long.
///
/// Truncating a file we are about to fill frees every page and faults
/// them back. Rank 0 did that alone, so eight ranks waited on one
/// free of the whole trajectory. A same-length rewrite keeps the pages.
#[cfg(test)]
fn prepare_ranked_file(path: &Path, total: u64) -> std::io::Result<()> {
    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() == total
    {
        return Ok(());
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.set_len(total)?;
    Ok(())
}

/// Copy `body` into the file at `offset`, through a shared mapping if the
/// system grants one.
fn copy_mapped(file: &std::fs::File, body: &[u8], offset: u64) -> std::io::Result<()> {
    // SAFETY: rank 0 allocated these bytes for this rank alone.
    let map = unsafe { crate::writer::map_span(file, offset, body.len() as u64) };
    let Ok(mut map) = map else {
        return file.write_all_at(body, offset);
    };
    crate::writer::advise_shared_store(file, &map);
    map.copy_from_slice(body);
    Ok(())
}

pub fn write_block_refs(
    comm: &Comm,
    path: &Path,
    frames: &[&ConFrame],
    mode: WriteMode,
    precision: Option<usize>,
    rewrite: bool,
    keep_spare: bool,
) -> Result<u64, BoxErr> {
    let marked = std::time::Instant::now();
    let plan = RankedPlan::agreed(comm, path, mode)?;
    // Two nodes that map one page each write back the whole page, so only
    // a filesystem of this node is spelled through a mapping.
    let can_spell =
        !rewrite && precision.is_none() && !plan.shared && plan.store == RankedStore::Parallel;
    let priced = if can_spell && frames.len() >= 2 {
        crate::writer::cached_packed_lengths(frames, 1, None, false, true)
    } else {
        None
    };
    trace(comm, "layout", marked);
    // Every rank takes the same branch. An empty rank can join a priced
    // group; a rank whose frames do not price falls the whole group back
    // to format-then-store.
    let spell = can_spell && agree(comm, priced.is_some() || frames.is_empty());
    if spell {
        let spelled = std::time::Instant::now();
        let wrote = write_spelled(comm, path, frames, &priced.unwrap_or_default());
        trace(comm, "spell", spelled);
        return wrote;
    }
    // One allgather replaces the exclusive scan, the length reduction,
    // and the format agree. `u64::MAX` is a format error; a real block
    // cannot be that long.
    let formatting = std::time::Instant::now();
    let formatted = format_frames(frames, precision);
    let share = match &formatted {
        Ok((bytes, starts)) => [bytes.len() as u64, starts.len() as u64],
        Err(_) => [u64::MAX, 0],
    };
    let mut gathered = vec![0u64; comm.size() * 2];
    comm.raw().all_gather_into(&share[..], &mut gathered[..]);
    if gathered.iter().step_by(2).any(|&len| len == u64::MAX) {
        return Err(match formatted {
            Err(err) => format!("rank {}: format: {err}", comm.rank()).into(),
            Ok(_) => "format failed on another rank".into(),
        });
    }
    let (bytes, starts) = formatted?;
    trace(comm, "format", formatting);
    let mut offset = 0u64;
    for rank in 0..comm.rank() {
        offset += gathered[rank * 2];
    }
    let total: u64 = gathered.iter().step_by(2).copied().sum();
    let lengths: Vec<u64> = gathered.iter().step_by(2).copied().collect();
    let frame_counts: Vec<u64> = gathered.iter().skip(1).step_by(2).copied().collect();

    // The block hash reads the formatted bytes and does not call MPI, so it
    // runs beside the store. Page faults leave the core idle; the hash uses
    // that time instead of adding a pass after the file is published.
    let storing = std::time::Instant::now();
    let ready = std::thread::scope(|scope| {
        let job = scope.spawn(|| local_ready(offset, &bytes, total));
        let stored = write_store(comm, path, &bytes, offset, total, plan, rewrite, keep_spare);
        trace(comm, "store", storing);
        let ready = job.join().unwrap_or_else(|_| LocalReady {
            hashes: Vec::new(),
            tail: None,
        });
        stored.map(|()| ready)
    })?;
    publish_index(
        comm,
        path,
        &lengths,
        &frame_counts,
        offset,
        &starts,
        &bytes,
        total,
        ready,
    )?;
    Ok(total)
}

#[cfg(test)]
fn pack_slice_parts(parts: &frame_index::SliceParts) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(16 + parts.fragments.iter().map(|(_, b)| b.len()).sum::<usize>());
    out.extend_from_slice(&(parts.hashed.len() as u64).to_le_bytes());
    for &(idx, hash) in &parts.hashed {
        out.extend_from_slice(&idx.to_le_bytes());
        out.extend_from_slice(&hash.to_le_bytes());
    }
    out.extend_from_slice(&(parts.fragments.len() as u64).to_le_bytes());
    for (off, bytes) in &parts.fragments {
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(bytes);
    }
    out
}

#[cfg(test)]
fn unpack_slice_parts(mut buf: &[u8]) -> Result<frame_index::SliceParts, String> {
    fn take<'a>(buf: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
        if buf.len() < n {
            return Err("short slice-part payload".into());
        }
        let (head, rest) = buf.split_at(n);
        *buf = rest;
        Ok(head)
    }
    fn u64_le(buf: &mut &[u8]) -> Result<u64, String> {
        let bytes = take(buf, 8)?;
        Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
    }
    let n_hashed = usize::try_from(u64_le(&mut buf)?).map_err(|err| err.to_string())?;
    let mut hashed = Vec::with_capacity(n_hashed);
    for _ in 0..n_hashed {
        hashed.push((u64_le(&mut buf)?, u64_le(&mut buf)?));
    }
    let n_frags = usize::try_from(u64_le(&mut buf)?).map_err(|err| err.to_string())?;
    let mut fragments = Vec::with_capacity(n_frags);
    for _ in 0..n_frags {
        let off = u64_le(&mut buf)?;
        let len = usize::try_from(u64_le(&mut buf)?).map_err(|err| err.to_string())?;
        fragments.push((off, take(&mut buf, len)?.to_vec()));
    }
    if !buf.is_empty() {
        return Err("trailing slice-part payload".into());
    }
    Ok(frame_index::SliceParts { hashed, fragments })
}

use frame_index::{Lead, LocalReady};

fn local_ready(start: u64, bytes: &[u8], total: u64) -> LocalReady {
    frame_index::local_ready(start, bytes, total)
}

fn finish_lead(start: u64, bytes: &[u8], total: u64, cursor_bytes: [u8; 129]) -> Lead {
    frame_index::finish_lead(start, bytes, total, cursor_bytes)
}

/// Block hashes this rank will own. Every rank can compute this from the
/// byte ranges, so the gather's counts do not need their own collective.
fn planned_hashes(start: u64, end: u64, total: u64) -> usize {
    let block = frame_index::HASH_BLOCK as u64;
    let mut count = 0usize;
    let mut pos = if start.is_multiple_of(block) {
        start
    } else {
        (start / block + 1) * block
    };
    if pos > end {
        pos = end;
    }
    while pos < end {
        let take_end = (pos + block).min(end);
        let full = take_end - pos == block;
        let owned_tail = take_end == total;
        if !(full || owned_tail) {
            break;
        }
        count += 1;
        pos = take_end;
    }
    let has_lead = !start.is_multiple_of(block) && start < end;
    let finishes_lead = has_lead && {
        let block_end = (start / block + 1) * block;
        end >= block_end || end == total
    };
    count + usize::from(finishes_lead)
}

fn rank_has_lead(start: u64, end: u64) -> bool {
    let block = frame_index::HASH_BLOCK as u64;
    !start.is_multiple_of(block) && start < end
}

fn rank_has_tail(start: u64, end: u64, total: u64) -> bool {
    let block = frame_index::HASH_BLOCK as u64;
    let mut pos = if start.is_multiple_of(block) {
        start
    } else {
        (start / block + 1) * block
    };
    if pos > end {
        pos = end;
    }
    while pos < end {
        let take_end = (pos + block).min(end);
        let full = take_end - pos == block;
        let owned_tail = take_end == total;
        if !(full || owned_tail) {
            break;
        }
        pos = take_end;
    }
    pos < end && pos % block == 0 && pos != total
}

fn next_nonempty(lengths: &[u64], rank: usize) -> Option<usize> {
    lengths
        .iter()
        .skip(rank + 1)
        .position(|&len| len > 0)
        .map(|step| rank + 1 + step)
}

fn prev_nonempty(lengths: &[u64], rank: usize) -> Option<usize> {
    lengths.iter().take(rank).rposition(|&len| len > 0)
}

fn rank_offset(lengths: &[u64], rank: usize) -> u64 {
    lengths.iter().take(rank).sum()
}

/// Fold per-rank slices the way the collective exchange does, with no MPI.
#[cfg(test)]
fn fold_ranked_slices(parts: &[&[u8]]) -> u64 {
    frame_index::ranked_content_hash(parts)
}

fn recv_cursor(world: &::mpi::topology::SimpleCommunicator, src: usize) -> [u8; 129] {
    let mut buf = [0u8; 129];
    world.process_at_rank(src as i32).receive_into(&mut buf[..]);
    buf
}

fn sendrecv_cursor(
    world: &::mpi::topology::SimpleCommunicator,
    dest: usize,
    src: usize,
    msg: [u8; 129],
) -> [u8; 129] {
    let mut buf = [0u8; 129];
    send_receive_into(
        &msg[..],
        &world.process_at_rank(dest as i32),
        &mut buf[..],
        &world.process_at_rank(src as i32),
    );
    buf
}

fn absorb_lead(
    offset: u64,
    bytes: &[u8],
    total: u64,
    cursor: [u8; 129],
    outgoing: &mut Option<[u8; 129]>,
) -> Option<(u64, u64)> {
    match finish_lead(offset, bytes, total, cursor) {
        Lead::Hash(pair) => Some(pair),
        Lead::Forward(next) => {
            *outgoing = Some(next);
            None
        }
    }
}

/// Move 129-byte block cursors to the rank that finishes each split block.
/// Large ranks send a tail and receive a lead in one step. A rank that
/// owns less than the rest of a block forwards the cursor afterwards.
fn exchange_cursors(
    comm: &Comm,
    lengths: &[u64],
    offset: u64,
    bytes: &[u8],
    total: u64,
    mut outgoing: Option<[u8; 129]>,
) -> Vec<(u64, u64)> {
    let world = comm.raw();
    let rank = comm.rank();
    let end = offset + bytes.len() as u64;
    let mut extra = Vec::new();
    let mut waiting = rank_has_lead(offset, end) && prev_nonempty(lengths, rank).is_some();
    let pred_ready = prev_nonempty(lengths, rank).is_some_and(|pred| {
        let start = rank_offset(lengths, pred);
        rank_has_tail(start, start + lengths[pred], total)
    });
    for hop in 0..comm.size() {
        if outgoing.is_none() && !waiting {
            break;
        }
        let dest = next_nonempty(lengths, rank);
        let src = prev_nonempty(lengths, rank);
        let can_recv = waiting && src.is_some() && (hop > 0 || pred_ready);
        let can_send = outgoing.is_some() && dest.is_some() && (!waiting || can_recv);
        if !can_recv && !can_send {
            if hop + 1 == comm.size() {
                waiting = false;
                outgoing = None;
            }
            continue;
        }
        match (outgoing.take(), can_recv, dest, src) {
            (Some(msg), true, Some(dest), Some(src)) => {
                let buf = sendrecv_cursor(world, dest, src, msg);
                if let Some(pair) = absorb_lead(offset, bytes, total, buf, &mut outgoing) {
                    extra.push(pair);
                }
                waiting = false;
            }
            (Some(msg), false, Some(dest), _) => {
                world.process_at_rank(dest as i32).send(&msg[..]);
                waiting = false;
            }
            (None, true, _, Some(src)) => {
                let buf = recv_cursor(world, src);
                if let Some(pair) = absorb_lead(offset, bytes, total, buf, &mut outgoing) {
                    extra.push(pair);
                }
                waiting = false;
            }
            _ => {
                waiting = false;
            }
        }
    }
    extra
}

fn pack_index_share(offsets: &[u64], hashes: &[(u64, u64)]) -> Vec<u8> {
    // Eight header bytes keep a rank that owns nothing off the empty
    // gather MPI rejects.
    let mut out = Vec::with_capacity(8 + offsets.len() * 8 + hashes.len() * 16);
    out.extend_from_slice(&(offsets.len() as u32).to_le_bytes());
    out.extend_from_slice(&(hashes.len() as u32).to_le_bytes());
    for offset in offsets {
        out.extend_from_slice(&offset.to_le_bytes());
    }
    for &(index, hash) in hashes {
        out.extend_from_slice(&index.to_le_bytes());
        out.extend_from_slice(&hash.to_le_bytes());
    }
    out
}

fn share_len(n_offsets: u64, n_hashes: usize) -> usize {
    8 + n_offsets as usize * 8 + n_hashes * 16
}

/// The gather counts of all ranks, or `None` when MPI cannot count their sum.
fn share_counts(lengths: &[u64], frame_counts: &[u64], total: u64) -> Option<Vec<i32>> {
    let mut sum = 0i32;
    lengths
        .iter()
        .enumerate()
        .map(|(rank, &len)| {
            let start = rank_offset(lengths, rank);
            let hashes = planned_hashes(start, start + len, total);
            let count = i32::try_from(share_len(frame_counts[rank], hashes)).ok()?;
            sum = sum.checked_add(count)?;
            Some(count)
        })
        .collect()
}

fn unpack_index_shares(buf: &[u8], counts: &[i32]) -> (Vec<u64>, Vec<(u64, u64)>) {
    let mut offsets = Vec::new();
    let mut hashes = Vec::new();
    let mut at = 0usize;
    for &count in counts {
        let n = count as usize;
        if n < 8 || at + n > buf.len() {
            at += n;
            continue;
        }
        let piece = &buf[at..at + n];
        let n_off = u32::from_le_bytes([piece[0], piece[1], piece[2], piece[3]]) as usize;
        let n_hash = u32::from_le_bytes([piece[4], piece[5], piece[6], piece[7]]) as usize;
        let mut cursor = 8usize;
        for _ in 0..n_off {
            let Some(chunk) = piece.get(cursor..cursor + 8) else {
                break;
            };
            if let Ok(arr) = chunk.try_into() {
                offsets.push(u64::from_le_bytes(arr));
            }
            cursor += 8;
        }
        for _ in 0..n_hash {
            let Some(chunk) = piece.get(cursor..cursor + 16) else {
                break;
            };
            if let (Ok(idx_arr), Ok(hash_arr)) = (chunk[0..8].try_into(), chunk[8..16].try_into()) {
                let index = u64::from_le_bytes(idx_arr);
                let hash = u64::from_le_bytes(hash_arr);
                if index != u64::MAX {
                    hashes.push((index, hash));
                }
            }
            cursor += 16;
        }
        at += n;
    }
    (offsets, hashes)
}

/// One gather of the frame offsets each rank already has and the block
/// hashes of its bytes. Rank 0 writes the sidecar. Those bytes match a
/// fresh fingerprint of the file. A reader builds a sidecar that is too long
/// for one gather itself.
#[allow(clippy::too_many_arguments)]
fn publish_index(
    comm: &Comm,
    path: &Path,
    lengths: &[u64],
    frame_counts: &[u64],
    offset: u64,
    starts: &[u64],
    bytes: &[u8],
    total: u64,
    ready: LocalReady,
) -> Result<(), BoxErr> {
    let Some(counts) = share_counts(lengths, frame_counts, total) else {
        if comm.rank() == 0 {
            let _ = std::fs::remove_file(frame_index::sidecar_path(path));
        }
        return Ok(());
    };
    let mut hashes = ready.hashes;
    hashes.extend(exchange_cursors(
        comm, lengths, offset, bytes, total, ready.tail,
    ));
    let planned = planned_hashes(offset, offset + bytes.len() as u64, total);
    if hashes.len() > planned {
        hashes.truncate(planned);
    }
    while hashes.len() < planned {
        // A missing block stays out of the fold. The plan and the bytes
        // agree in the split-hash test; this only keeps the gather sized.
        hashes.push((u64::MAX, 0));
    }
    let global: Vec<u64> = starts.iter().map(|start| start + offset).collect();
    let payload = pack_index_share(&global, &hashes);
    let world = comm.raw();
    let root = world.process_at_rank(0);
    if comm.rank() == 0 {
        let displs: Vec<i32> = counts
            .iter()
            .scan(0i32, |acc, &count| {
                let at = *acc;
                *acc += count;
                Some(at)
            })
            .collect();
        let sum: usize = counts.iter().map(|&count| count as usize).sum();
        let mut store = vec![0u8; sum.max(1)];
        {
            let mut part = PartitionMut::new(&mut store[..sum], &counts[..], &displs[..]);
            root.gather_varcount_into_root(&payload[..], &mut part);
        }
        let (offsets, found) = unpack_index_shares(&store[..sum], &counts);
        if offsets.is_empty() {
            let _ = std::fs::remove_file(frame_index::sidecar_path(path));
        } else {
            let mut blocks = vec![0u64; total.div_ceil(frame_index::HASH_BLOCK as u64) as usize];
            for (index, hash) in found {
                if let Some(slot) = blocks.get_mut(index as usize) {
                    *slot = hash;
                }
            }
            let content = frame_index::fold_block_hashes(total, &blocks);
            let idx = FrameIndex {
                offsets,
                data_len: total,
            };
            let _ = frame_index::write_sidecar_known(path, &idx, content);
        }
    } else {
        root.gather_varcount_into(&payload[..]);
    }
    Ok(())
}

/// `MPI_File_write_at_all` from every rank.
///
/// `MPI_File_sync` succeeds without an `fsync` in the Lustre, XFS and PanFS
/// drivers of MPICH, and OMPIO ignores the result of `close`. Each rank
/// therefore syncs a descriptor of its own, opened first because it
/// reports only the errors that follow its `open`.
fn write_mpiio(
    comm: &Comm,
    path: &Path,
    bytes: &[u8],
    offset: u64,
    total: u64,
    piece: i32,
) -> Result<(), BoxErr> {
    let cpath = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|e| BoxErr::from(e.to_string()));
    let own = cpath.and_then(|cpath| Ok((cpath, open_store(path)?)));
    let (cpath, own) = collective(comm, own, "open")?;
    let mut fh: ffi::MPI_File = unsafe { ffi::RSMPI_FILE_NULL };
    // MPI_MODE_CREATE | MPI_MODE_WRONLY (1 | 4 in MPICH and Open MPI).
    let amode = (ffi::MPI_MODE_CREATE | ffi::MPI_MODE_WRONLY) as i32;
    let rc = unsafe {
        ffi::MPI_File_open(
            comm.raw().as_raw(),
            cpath.as_ptr(),
            amode,
            ffi::RSMPI_INFO_NULL,
            &mut fh,
        )
    };
    collective(comm, mpi_rc(rc, "MPI_File_open"), "open")?;

    let result = (|| -> Result<(), BoxErr> {
        let rc = unsafe { ffi::MPI_File_set_size(fh, total as ffi::MPI_Offset) };
        collective(comm, mpi_rc(rc, "MPI_File_set_size"), "set_size")?;
        // write_at_all is collective, so every rank joins every round.
        let ch = piece as usize;
        let mine = bytes.len().div_ceil(ch) as u64;
        let mut rounds = 0u64;
        comm.raw().all_reduce_into(
            &mine,
            &mut rounds,
            ::mpi::collective::SystemOperation::max(),
        );
        let mut keep = [0u8; 1];
        let mut res = Ok(());
        for k in 0..rounds as usize {
            let lo = (k * ch).min(bytes.len());
            let hi = ((k + 1) * ch).min(bytes.len());
            // Empty rounds still pass a live pointer.
            let ptr = if hi > lo {
                bytes[lo..].as_ptr()
            } else {
                keep.as_mut_ptr() as *const u8
            };
            let rc = unsafe {
                ffi::MPI_File_write_at_all(
                    fh,
                    (offset + lo as u64) as ffi::MPI_Offset,
                    ptr as *const std::ffi::c_void,
                    (hi - lo) as i32,
                    ffi::RSMPI_UINT8_T,
                    ffi::RSMPI_STATUS_IGNORE,
                )
            };
            if res.is_ok() {
                res = mpi_rc(rc, "MPI_File_write_at_all");
            }
        }
        // OMPIO loses an error that Lustre reports at `close`.
        let rc = unsafe { ffi::MPI_File_sync(fh) };
        collective(comm, res.and(mpi_rc(rc, "MPI_File_sync")), "write_at_all")
    })();
    let rc = unsafe { ffi::MPI_File_close(&mut fh) };
    result?;
    collective(comm, mpi_rc(rc, "MPI_File_close"), "close")?;
    collective(comm, own.sync_data(), "sync")
}

/// C ABI: write this rank's frames collectively on a Fortran communicator.
///
/// `mode` is 0 (the filesystem selects the store), 1 (the same) or 2
/// (gather to rank 0).
/// `precision < 0` uses the writer default. Writes the total file size
/// to `*total_bytes`. Returns 0 on every rank, or -1 on every rank if
/// any rank fails. `frames` may be NULL when `num_frames` is 0.
///
/// # Safety
/// MPI must be initialized; `comm_f` must be a live intra-communicator;
/// `path_c` must be a NUL-terminated string; `frames` must hold
/// `num_frames` live frame handles. Every rank must call this.
#[cfg(feature = "capi")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rkr_mpi_write_block_f(
    comm_f: ffi::RSMPI_Fint,
    path_c: *const std::ffi::c_char,
    frames: *const *const crate::ffi::RKRConFrame,
    num_frames: usize,
    mode: i32,
    precision: i32,
    total_bytes: *mut u64,
) -> i32 {
    unsafe {
        mpi_write_block(
            comm_f,
            path_c,
            frames,
            num_frames,
            mode,
            precision,
            total_bytes,
            false,
            false,
        )
    }
}

/// Spare form of [`rkr_mpi_write_block_f`]. `keep_spare != 0` parks the
/// previous inode at `path` + `.rewrite`.
///
/// # Safety
/// Same as [`rkr_mpi_write_block_f`]. Every rank must call this.
#[cfg(feature = "capi")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rkr_mpi_rewrite_block_f(
    comm_f: ffi::RSMPI_Fint,
    path_c: *const std::ffi::c_char,
    frames: *const *const crate::ffi::RKRConFrame,
    num_frames: usize,
    mode: i32,
    precision: i32,
    keep_spare: u8,
    total_bytes: *mut u64,
) -> i32 {
    unsafe {
        mpi_write_block(
            comm_f,
            path_c,
            frames,
            num_frames,
            mode,
            precision,
            total_bytes,
            true,
            keep_spare != 0,
        )
    }
}

#[cfg(feature = "capi")]
#[allow(clippy::too_many_arguments)]
unsafe fn mpi_write_block(
    comm_f: ffi::RSMPI_Fint,
    path_c: *const std::ffi::c_char,
    frames: *const *const crate::ffi::RKRConFrame,
    num_frames: usize,
    mode: i32,
    precision: i32,
    total_bytes: *mut u64,
    rewrite: bool,
    keep_spare: bool,
) -> i32 {
    let comm = match unsafe { Comm::dup_fint(comm_f) } {
        Ok(c) => c,
        Err(_) => return -1,
    };
    let args =
        (!path_c.is_null() && !total_bytes.is_null() && (num_frames == 0 || !frames.is_null()))
            .then(|| unsafe { std::ffi::CStr::from_ptr(path_c) }.to_str().ok())
            .flatten()
            .zip(WriteMode::from_i32(mode));
    if !agree(&comm, args.is_some()) {
        return -1;
    }
    let Some((path, mode)) = args else {
        return -1;
    };
    let refs: Option<Vec<&ConFrame>> = (0..num_frames)
        .map(|i| unsafe { (*frames.add(i) as *const ConFrame).as_ref() })
        .collect();
    if !agree(&comm, refs.is_some()) {
        return -1;
    }
    let Some(refs) = refs else {
        return -1;
    };
    let prec = (precision >= 0).then_some(precision as usize);
    match write_block_refs(
        &comm,
        Path::new(path),
        &refs,
        mode,
        prec,
        rewrite,
        keep_spare,
    ) {
        Ok(t) => {
            unsafe { *total_bytes = t };
            0
        }
        Err(_) => -1,
    }
}

#[cfg(test)]
mod ranked_store_tests {
    use crate::writer::{RankedStore, ranked_store_override};

    #[test]
    fn the_env_override_names_the_store() {
        assert_eq!(
            ranked_store_override("parallel").unwrap(),
            RankedStore::Parallel
        );
        assert_eq!(
            ranked_store_override("sequential").unwrap(),
            RankedStore::Sequential
        );
        assert_eq!(ranked_store_override("mpiio").unwrap(), RankedStore::MpiIo);
        assert!(ranked_store_override("ext4").is_err());
        assert!(ranked_store_override("").is_err());
    }
}

#[cfg(test)]
mod ranked_sink_tests {
    use super::copy_mapped;
    use std::os::unix::fs::FileExt;

    #[test]
    fn a_tmpfs_ranked_slice_lands_at_its_offset() {
        let path =
            std::path::PathBuf::from(format!("/dev/shm/readcon-rank-map-{}", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.set_len(16).unwrap();
        assert!(
            crate::writer::file_is_tmpfs(&file),
            "a shm file is the mapped ranked sink"
        );
        copy_mapped(&file, b"abcd", 0).unwrap();
        copy_mapped(&file, b"WXYZ", 8).unwrap();
        let got = std::fs::read(&path).unwrap();
        assert_eq!(&got[..4], b"abcd");
        assert_eq!(&got[8..12], b"WXYZ");
        let _ = std::fs::remove_file(&path);
    }

    /// A handle without read access cannot be mapped for writing.
    #[test]
    fn a_refused_map_is_written_instead() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        let mut builder = crate::types::ConFrameBuilder::new([10.0; 3], [90.0; 3]);
        builder.add_atom("Cu", 0.1, 0.2, 0.3, [false; 3], 0, 63.546);
        let frame = builder.build().unwrap();
        let (text, _) = super::format_frames(&[&frame], None).unwrap();

        let file = std::fs::File::create(&path).unwrap();
        copy_mapped(&file, b"head", 0).unwrap();
        let spelled = super::spell_frames(&file, &[&frame], 4, text.len()).unwrap();
        assert!(matches!(spelled, super::Spelled::Text(bytes) if bytes == text));
        assert_eq!(std::fs::read(&path).unwrap(), [b"head", &text[..]].concat());

        let file = super::open_store(&path).unwrap();
        let spelled = super::spell_frames(&file, &[&frame], 0, text.len()).unwrap();
        assert!(matches!(spelled, super::Spelled::Map(bytes) if bytes[..] == text));
    }

    /// Resident pages of `path`. `mincore` does not fault.
    fn resident_pages(path: &std::path::Path) -> usize {
        let file = std::fs::File::open(path).unwrap();
        let len = file.metadata().unwrap().len() as usize;
        assert!(len > 0);
        let map = unsafe { memmap2::Mmap::map(&file).unwrap() };
        let pages = len.div_ceil(4096);
        let mut present = vec![0u8; pages];
        let rc =
            unsafe { libc::mincore(map.as_ptr() as *mut libc::c_void, len, present.as_mut_ptr()) };
        assert_eq!(rc, 0, "mincore: {}", std::io::Error::last_os_error());
        present.iter().filter(|byte| *byte & 1 == 1).count()
    }

    /// A same-length ranked rewrite used to truncate the file on rank 0.
    /// That dropped every page, then the ranks faulted them back. The
    /// bytes of the previous write have to stay until the new bytes land,
    /// and a shorter file still truncates.
    #[test]
    fn a_same_length_rewrite_keeps_pages_and_bytes() {
        let path =
            std::path::PathBuf::from(format!("/dev/shm/readcon-reuse-{}", std::process::id()));
        let first = vec![0xABu8; 8192];
        std::fs::write(&path, &first).unwrap();
        // Fault the pages. A later mincore then sees the resident set.
        assert_eq!(std::fs::read(&path).unwrap(), first);
        let resident = resident_pages(&path);
        assert_eq!(resident, 2, "the first write should be fully resident");

        super::prepare_ranked_file(&path, first.len() as u64).unwrap();
        assert_eq!(
            resident_pages(&path),
            resident,
            "a same-length prepare must not drop the pages"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            first,
            "the previous bytes stay until the rewrite stores new ones"
        );

        let second = vec![0xCDu8; first.len()];
        {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            copy_mapped(&file, &second, 0).unwrap();
        }
        assert_eq!(std::fs::read(&path).unwrap(), second);
        assert_eq!(resident_pages(&path), resident);

        super::prepare_ranked_file(&path, 8).unwrap();
        assert_eq!(std::fs::read(&path).unwrap().len(), 8);
        let _ = std::fs::remove_file(&path);
    }

    /// A same-length file keeps its pages, and the ranked writes still
    /// have to replace every byte. A hole, an empty rank, or a page
    /// boundary must not leave the previous contents in place.
    #[test]
    fn a_same_length_rewrite_replaces_every_byte() {
        let _scratch = tempfile::tempdir().unwrap();
        let splits: &[&[usize]] = &[&[16], &[10, 6], &[1, 0, 15], &[4090, 20], &[3, 5, 0, 8]];
        for (case, split) in splits.iter().enumerate() {
            let total: usize = split.iter().sum();
            let path = std::path::PathBuf::from(format!(
                "/dev/shm/readcon-rewrite-{}-{case}",
                std::process::id()
            ));
            if std::fs::write(&path, vec![b'x'; total]).is_err() {
                let path = _scratch
                    .path()
                    .join(format!("readcon-rewrite-{}-{case}", std::process::id()));
                rewrite_same_length(&path, split);
                let _ = std::fs::remove_file(&path);
            } else {
                rewrite_same_length(&path, split);
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    fn rewrite_same_length(path: &std::path::Path, split: &[usize]) {
        let total: usize = split.iter().sum();
        std::fs::write(path, vec![b'x'; total]).unwrap();
        super::prepare_ranked_file(path, total as u64).unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let tmpfs = crate::writer::file_is_tmpfs(&file);
        let mut expect = Vec::with_capacity(total);
        let mut offset = 0u64;
        for (rank, &len) in split.iter().enumerate() {
            let bytes: Vec<u8> = (0..len).map(|i| b'A' + ((rank + i) % 26) as u8).collect();
            if !bytes.is_empty() && tmpfs {
                super::copy_mapped(&file, &bytes, offset).unwrap();
            } else {
                file.write_all_at(&bytes, offset).unwrap();
            }
            expect.extend_from_slice(&bytes);
            offset += len as u64;
        }
        drop(file);
        let got = std::fs::read(path).unwrap();
        assert_eq!(got, expect, "stale bytes after a same-length rewrite");
    }

    /// The sync of a remote store finds a full disk, so nothing is reserved.
    #[test]
    fn a_remote_store_is_not_sized_before_it_is_written() {
        use crate::fsclass::{FsClass, forced};
        let dir = tempfile::tempdir().unwrap();
        let len = |class| {
            let path = dir.path().join("out.con");
            let store = forced(class, None, || crate::writer::begin_shared_store(&path, 9));
            store.unwrap().file().metadata().unwrap().len()
        };
        assert_eq!(len(FsClass::Network), 0);
        assert_eq!(len(FsClass::Local), 9);
        assert_eq!(len(FsClass::Parallel), 9);
    }

    /// The default store is the shared publisher. It leaves no `.rewrite` file.
    #[test]
    fn a_fresh_ranked_file_leaves_no_rewrite_sibling() {
        let _scratch = tempfile::tempdir().unwrap();
        let path = _scratch
            .path()
            .join(format!("readcon-fresh-rank-{}.con", std::process::id()));
        let spare = path.with_file_name(format!(
            "{}.rewrite",
            path.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&spare);
        let bytes = vec![4u8; 8192];
        let store = crate::writer::begin_shared_store(&path, bytes.len() as u64).unwrap();
        let exposed = store.path().to_path_buf();
        assert!(
            !exposed
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(".rewrite"),
            "the fresh store is not the spare"
        );
        {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(&exposed)
                .unwrap();
            file.write_all_at(&bytes, 0).unwrap();
        }
        crate::writer::commit_shared_store(store, &path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(!exposed.exists(), "the scratch name is not left behind");
        assert!(
            !spare.exists(),
            "a default ranked write leaves no .rewrite file"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// Opt-in spare: the published file stays whole until rename, and the
    /// third same-length store fills the first inode.
    #[test]
    fn a_ranked_spare_reuses_the_inode_and_leaves_the_published_file() {
        let _scratch = tempfile::tempdir().unwrap();
        use std::os::unix::fs::MetadataExt;
        let path = _scratch
            .path()
            .join(format!("readcon-rank-spare-{}.con", std::process::id()));
        let spare_name = path.with_file_name(format!(
            "{}.rewrite",
            path.file_name().unwrap().to_string_lossy()
        ));
        let hold_name = path.with_file_name(format!(
            "{}.rewrite-hold",
            path.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&spare_name);
        let _ = std::fs::remove_file(&hold_name);
        let store = |bytes: &[u8]| {
            let spare = super::open_ranked_spare(&path, bytes.len() as u64).unwrap();
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(&spare)
                .unwrap();
            file.write_all_at(bytes, 0).unwrap();
            spare
        };
        let first = vec![1u8; 8192];
        let spare = store(&first);
        assert!(!path.exists());
        crate::writer::publish_rewrite(&spare, &path, true).unwrap();
        let first_ino = std::fs::metadata(&path).unwrap().ino();
        assert_eq!(std::fs::read(&path).unwrap(), first);
        let second = vec![2u8; 8192];
        let spare = store(&second);
        assert_eq!(std::fs::read(&path).unwrap(), first);
        crate::writer::publish_rewrite(&spare, &path, true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), second);
        let third = vec![3u8; 8192];
        let spare = store(&third);
        assert_eq!(std::fs::metadata(&spare).unwrap().ino(), first_ino);
        assert_eq!(std::fs::read(&path).unwrap(), second);
        crate::writer::publish_rewrite(&spare, &path, true).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().ino(), first_ino);
        assert_eq!(std::fs::read(&path).unwrap(), third);
        let _ = store(&vec![9u8; 8192]);
        assert_eq!(std::fs::read(&path).unwrap(), third);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&spare_name);
        let _ = std::fs::remove_file(&hold_name);
    }
}

#[cfg(test)]
mod slice_part_codec {
    use super::{pack_slice_parts, unpack_slice_parts};

    #[test]
    fn packed_slice_parts_round_trip() {
        let data: Vec<u8> = (0..3000).map(|i| (i % 251) as u8).collect();
        let parts = crate::frame_index::slice_block_parts(10, &data);
        let back = unpack_slice_parts(&pack_slice_parts(&parts)).unwrap();
        assert_eq!(back.hashed, parts.hashed);
        assert_eq!(back.fragments, parts.fragments);
    }
}

#[cfg(test)]
mod split_hash {
    use super::{fold_ranked_slices, local_ready, planned_hashes};
    use crate::frame_index::{HASH_BLOCK, block_hash, fold_block_hashes};

    fn one_shot(data: &[u8]) -> u64 {
        let blocks: Vec<u64> = data.chunks(HASH_BLOCK).map(block_hash).collect();
        fold_block_hashes(data.len() as u64, &blocks)
    }

    #[test]
    fn ranked_slices_match_a_one_shot_hash() {
        let data: Vec<u8> = (0..HASH_BLOCK * 2 + 3_000)
            .map(|i| (i.wrapping_mul(17)) as u8)
            .collect();
        let expect = one_shot(&data);
        let splits: &[&[usize]] = &[
            &[data.len()],
            &[1, data.len() - 1],
            &[HASH_BLOCK - 1, 1, data.len() - HASH_BLOCK],
            &[HASH_BLOCK, data.len() - HASH_BLOCK],
            &[0, 10, 0, HASH_BLOCK + 5, 0],
            &[3, 0, 8, HASH_BLOCK - 1, 40, HASH_BLOCK, 100],
            &[data.len() / 8; 8],
        ];
        for split in splits {
            let mut parts: Vec<&[u8]> = Vec::new();
            let mut at = 0usize;
            let mut owned = 0usize;
            for &len in *split {
                let end = (at + len).min(data.len());
                parts.push(&data[at..end]);
                let start = at as u64;
                let ready = local_ready(start, &data[at..end], data.len() as u64);
                let lead = if end > at && !start.is_multiple_of(HASH_BLOCK as u64) {
                    let block_end = (start / HASH_BLOCK as u64 + 1) * HASH_BLOCK as u64;
                    end as u64 >= block_end || end == data.len()
                } else {
                    false
                };
                assert_eq!(
                    ready.hashes.len() + usize::from(lead),
                    planned_hashes(start, end as u64, data.len() as u64),
                    "plan drifted at {start}"
                );
                owned += ready.hashes.len() + usize::from(lead);
                at = end;
                if at == data.len() {
                    break;
                }
            }
            if at < data.len() {
                parts.push(&data[at..]);
            }
            assert!(owned > 0 || data.is_empty(), "no rank owned a block");
            assert_eq!(fold_ranked_slices(&parts), expect, "split {split:?}");
        }
    }
}

#[cfg(all(test, feature = "mpi"))]
mod wide_rank_sha {
    use super::{
        RankedPlan, collective, share_counts, write_block, write_ranked_bytes,
        write_ranked_sequential, write_store,
    };
    use crate::distrib::{Comm, block_range};
    use crate::distrib_write::WriteMode;
    use crate::types::ConFrameBuilder;
    use crate::writer::{ConFrameWriter, RankedStore};
    use mpi::collective::CommunicatorCollectives;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::time::{Duration, Instant};

    /// The `.con`, the `.rcidx` beside it, and a killed writer's
    /// `.readcon-write-*-<pid>-*.tmp`. Drop removes them, including when the
    /// test panics or the child is killed at the timeout.
    struct RankedOut {
        path: PathBuf,
        pids: Vec<u32>,
    }

    impl RankedOut {
        fn new(path: PathBuf) -> Self {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            Self {
                path,
                pids: Vec::new(),
            }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn note_pids(&mut self, pids: &[u32]) {
            for pid in pids {
                if *pid != 0 && !self.pids.contains(pid) {
                    self.pids.push(*pid);
                }
            }
        }
    }

    impl Drop for RankedOut {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            let mut side = self.path.as_os_str().to_os_string();
            side.push(".rcidx");
            let _ = std::fs::remove_file(side);
            let Some(dir) = self.path.parent() else {
                return;
            };
            for pid in self.pids.clone() {
                let marker = format!("-{pid}-");
                if let Ok(entries) = std::fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        let text = name.to_string_lossy();
                        if text.starts_with(".readcon-write-")
                            && text.contains(&marker)
                            && text.ends_with(".tmp")
                        {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                }
            }
        }
    }

    fn descendant_pids(root: u32) -> Vec<u32> {
        let mut pids = vec![root];
        let mut index = 0;
        while index < pids.len() {
            let pid = pids[index];
            index += 1;
            let path = format!("/proc/{pid}/task/{pid}/children");
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            for part in text.split_whitespace() {
                if let Ok(child) = part.parse()
                    && !pids.contains(&child)
                {
                    pids.push(child);
                }
            }
        }
        pids
    }

    fn finish_within(
        cmd: &mut Command,
        limit: Duration,
        label: &str,
        out: &mut RankedOut,
    ) -> Output {
        let mut child = cmd
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap_or_else(|err| panic!("{label}: {err}"));
        let root = child.id();
        out.note_pids(&[root]);
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    out.note_pids(&descendant_pids(root));
                    return child.wait_with_output().expect("output");
                }
                Ok(None) if started.elapsed() > limit => {
                    let pids = descendant_pids(root);
                    out.note_pids(&pids);
                    for pid in pids.iter().rev() {
                        let _ = Command::new("kill")
                            .args(["-KILL", &pid.to_string()])
                            .status();
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("{label} exceeded {limit:?}");
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(err) => panic!("{label}: {err}"),
            }
        }
    }

    /// Run `body` on `ranks` ranks: `name` is the calling test, which
    /// `mpirun` starts again. `body` gets a scratch directory of its own.
    fn on_ranks(ranks: u32, name: &str, body: impl FnOnce(&Comm, &Path)) {
        if let Some(dir) = std::env::var_os("READCON_WIDE_CHILD") {
            let universe = mpi::initialize().expect("mpi");
            body(&Comm::dup_of(&universe.world()), Path::new(&dir));
            return;
        }
        let scratch = tempfile::tempdir().unwrap();
        let mut cmd = crate::mpi_launch::mpi_command();
        cmd.args(["-n", &ranks.to_string()])
            .arg(std::env::current_exe().expect("test binary"))
            .arg(name)
            .env("READCON_WIDE_CHILD", scratch.path());
        let mut out = RankedOut::new(scratch.path().join("unused"));
        let output = finish_within(&mut cmd, Duration::from_secs(60), name, &mut out);
        crate::mpi_launch::assert_success(&output, name);
    }

    #[test]
    fn a_failed_gather_is_an_error_on_every_rank() {
        on_ranks(
            3,
            "a_failed_gather_is_an_error_on_every_rank",
            |comm, dir| {
                // Larger than an eager message, so a send waits for its receive.
                let bytes = vec![b'x'; 8 << 20];
                // `/dev/full` refuses each write, and the other path the open.
                for tmp in [Path::new("/dev/full"), &dir.join("absent")] {
                    let plan = plan(RankedStore::Sequential, false);
                    let wrote = write_ranked_sequential(comm, tmp, None, &bytes, plan);
                    let err = collective(comm, wrote, "write").expect_err("a failed store");
                    assert!(err.to_string().starts_with("rank 0: write: "), "{err}");
                }
            },
        );
    }

    fn plan(store: RankedStore, shared: bool) -> RankedPlan {
        RankedPlan {
            store,
            forced: false,
            shared,
            tmpfs: false,
            piece: 1 << 30,
        }
    }

    /// Ranks that split a slice differently wait for each other forever.
    #[test]
    fn the_piece_of_rank_zero_is_used_on_every_rank() {
        on_ranks(
            2,
            "the_piece_of_rank_zero_is_used_on_every_rank",
            |comm, dir| {
                let set = |name: &str, value: &str| {
                    // SAFETY: no other thread of this rank reads the environment.
                    unsafe { std::env::set_var(name, value) }
                };
                set("READCON_MPI_TEST_CHUNK", ["3", "2147483648"][comm.rank()]);
                for store in ["sequential", "mpiio"] {
                    set("READCON_RANKED_WRITE", store);
                    let out = dir.join(store);
                    let mine = [b'a' + comm.rank() as u8; 7];
                    write_ranked_bytes(comm, &out, &mine, false, false).expect("write");
                    assert_eq!(std::fs::read(&out).unwrap(), b"aaaaaaabbbbbbb");
                }
            },
        );
    }

    /// Offsets take 8 bytes each, and the count of a gather is 32 bits wide.
    #[test]
    fn an_index_past_the_count_of_a_gather_is_not_gathered() {
        let len = u64::from(i32::MAX as u32) / 8;
        let counts = share_counts(&[0, 0], &[3, 4], 0);
        assert_eq!(counts, Some(vec![8 + 24, 8 + 32]));
        assert_eq!(share_counts(&[0], &[len], 0), None);
        assert_eq!(share_counts(&[0, 0], &[len / 2, len / 2], 0), None);
    }

    /// The function that fails: 1 is `fdatasync`, and the others are below.
    static FAILS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    /// Calls of `fdatasync` so far.
    static SYNCS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// This definition replaces the one of the C library.
    #[unsafe(no_mangle)]
    extern "C" fn fdatasync(fd: i32) -> i32 {
        SYNCS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if FAILS.load(std::sync::atomic::Ordering::SeqCst) == 1 {
            unsafe { *libc::__errno_location() = libc::EDQUOT };
            return -1;
        }
        unsafe { libc::syscall(libc::SYS_fdatasync, fd) as i32 }
    }

    /// The MPI profiling interface: a definition here replaces the library's.
    macro_rules! fail_after {
        ($number:literal, $name:ident, $real:ident, $($arg:ident: $kind:ty),*) => {
            #[unsafe(no_mangle)]
            extern "C" fn $name($($arg: $kind),*) -> i32 {
                unsafe extern "C" {
                    fn $real($($arg: $kind),*) -> i32;
                }
                let rc = unsafe { $real($($arg),*) };
                if FAILS.load(std::sync::atomic::Ordering::SeqCst) == $number {
                    1
                } else {
                    rc
                }
            }
        };
    }
    use mpi::ffi::{MPI_Datatype, MPI_File, MPI_Offset, MPI_Status};
    fail_after!(2, MPI_File_sync, PMPI_File_sync, file: MPI_File);
    fail_after!(3, MPI_File_close, PMPI_File_close, file: *mut MPI_File);
    fail_after!(4, MPI_File_set_size, PMPI_File_set_size, file: MPI_File, size: MPI_Offset);
    fail_after!(5, MPI_File_write_at_all, PMPI_File_write_at_all, file: MPI_File,
        at: MPI_Offset, bytes: *const std::ffi::c_void, count: i32, kind: MPI_Datatype,
        status: *mut MPI_Status);

    #[test]
    fn a_failed_store_keeps_the_destination() {
        on_ranks(2, "a_failed_store_keeps_the_destination", |comm, dir| {
            let out = dir.join("out.con");
            let rank = comm.rank();
            let store = |byte: u8, by, rewrite| {
                let plan = RankedPlan {
                    forced: true,
                    ..plan(by, true)
                };
                let offset = rank as u64 * 4;
                write_store(comm, &out, &[byte; 4], offset, 8, plan, rewrite, false)
            };
            store(b'a', RankedStore::MpiIo, false).expect("write");
            for (by, fails) in [
                (RankedStore::Parallel, 1),
                (RankedStore::MpiIo, 1),
                (RankedStore::MpiIo, 2),
                (RankedStore::MpiIo, 3),
                (RankedStore::MpiIo, 4),
                (RankedStore::MpiIo, 5),
            ] {
                let fails = if rank == 1 { fails } else { 0 };
                FAILS.store(fails, std::sync::atomic::Ordering::SeqCst);
                for rewrite in [false, true] {
                    let err = store(b'b', by, rewrite).expect_err("a failed store");
                    assert!(err.to_string().contains("rank 1: "), "{err}");
                    assert_eq!(std::fs::read(&out).unwrap(), b"aaaaaaaa");
                    assert!(rank != 0 || !dir.join("out.con.rewrite").exists());
                }
            }
        });
    }

    #[test]
    fn rank_zero_syncs_a_remote_store_once_before_the_rename() {
        use crate::fsclass::{FsClass, forced};
        use std::sync::atomic::Ordering::SeqCst;
        on_ranks(
            2,
            "rank_zero_syncs_a_remote_store_once_before_the_rename",
            |comm, dir| {
                let out = dir.join("out.con");
                let rank = comm.rank();
                let plan = plan(RankedStore::Sequential, true);
                for rewrite in [false, true] {
                    let store = |byte: u8| {
                        let offset = rank as u64 * 4;
                        forced(FsClass::Network, None, || {
                            write_store(comm, &out, &[byte; 4], offset, 8, plan, rewrite, false)
                        })
                    };
                    let before = SYNCS.load(SeqCst);
                    store(b'a').expect("write");
                    assert_eq!(SYNCS.load(SeqCst) - before, 1 - rank, "{rewrite}");
                    FAILS.store(1, SeqCst);
                    let err = store(b'b').expect_err("a failed sync");
                    FAILS.store(0, SeqCst);
                    assert!(err.to_string().contains("rank 0: "), "{err}");
                    assert_eq!(std::fs::read(&out).unwrap(), b"aaaaaaaa");
                }
            },
        );
    }

    #[test]
    fn a_plan_comes_from_the_nearest_directory_of_rank_zero() {
        on_ranks(
            2,
            "a_plan_comes_from_the_nearest_directory_of_rank_zero",
            |comm, dir| {
                use crate::fsclass::{FsClass, forced};
                let missing = Path::new("/dev/shm/readcon-absent/deeper/out.con");
                let path = if comm.rank() == 0 { missing } else { dir };
                let agreed = RankedPlan::agreed(comm, path, WriteMode::Auto).expect("plan");
                let tmpfs = RankedPlan {
                    tmpfs: true,
                    ..plan(RankedStore::Parallel, false)
                };
                assert_eq!(agreed, tmpfs);
                // The disk of rank 0 is a network mount on rank 1.
                let class = [FsClass::Local, FsClass::Network][comm.rank()];
                let agreed = forced(class, None, || {
                    RankedPlan::agreed(comm, dir, WriteMode::Auto).expect("plan")
                });
                assert_eq!(agreed, plan(RankedStore::Sequential, true));
                if comm.rank() == 0 {
                    // SAFETY: no other thread of this rank reads the environment.
                    unsafe { std::env::set_var("READCON_RANKED_WRITE", "ext4") }
                }
                let err =
                    RankedPlan::agreed(comm, path, WriteMode::Auto).expect_err("a bad override");
                assert!(
                    err.to_string().contains("READCON_RANKED_WRITE=ext4"),
                    "{err}"
                );
            },
        );
    }

    #[test]
    fn a_small_write_on_a_shared_filesystem_goes_through_rank_zero() {
        const MIB: u64 = 1 << 20;
        let mpiio = plan(RankedStore::MpiIo, true);
        assert_eq!(mpiio.store_for(8 * MIB - 1, 8), RankedStore::Sequential);
        assert_eq!(mpiio.store_for(8 * MIB, 8), RankedStore::MpiIo);
        assert_eq!(mpiio.store_for(64 * MIB, 4096), RankedStore::MpiIo);
        let forced = RankedPlan {
            forced: true,
            ..mpiio
        };
        assert_eq!(forced.store_for(1, 8), RankedStore::MpiIo);
        let local = plan(RankedStore::Parallel, false);
        assert_eq!(local.store_for(1, 8), RankedStore::Parallel);
    }

    /// A reader that holds the previous file still sees all of it.
    #[test]
    fn a_gather_write_publishes_a_new_file() {
        on_ranks(3, "a_gather_write_publishes_a_new_file", |comm, dir| {
            let out = dir.join("out.con");
            let frames = frames();
            // The last rank holds no frames.
            let range = block_range(frames.len(), 2, comm.rank());
            for rewrite in [false, true] {
                let mut held = None;
                if comm.rank() == 0 {
                    std::fs::write(&out, b"previous").unwrap();
                    held = Some(std::fs::File::open(&out).unwrap());
                }
                let mine = &frames[range.clone()];
                write_block(comm, &out, mine, WriteMode::Gather, None, rewrite, false)
                    .expect("write");
                if let Some(held) = held {
                    assert_eq!(std::io::read_to_string(held).unwrap(), "previous");
                    assert_eq!(std::fs::read(&out).unwrap(), bound_bytes(&frames));
                }
            }
        });
    }

    #[test]
    fn a_broadcast_blob_keeps_every_byte() {
        on_ranks(2, "a_broadcast_blob_keeps_every_byte", |comm, _| {
            for len in [0, 1, 1015, 1016, 1017, 5000] {
                let blob: Vec<u8> = (0..len).map(|i| i as u8).collect();
                for root in 0..2 {
                    let mine = if comm.rank() == root { &blob[..] } else { &[] };
                    assert_eq!(comm.bcast_bytes(root, mine), blob, "{len} from {root}");
                }
            }
        });
    }

    /// Eight frames. Frame `n` is not a copy of frame 0: its coordinates move.
    fn frames() -> Vec<crate::types::ConFrame> {
        (0..8)
            .map(|frame| {
                let mut builder = ConFrameBuilder::new([10.0, 10.0, 10.0], [90.0, 90.0, 90.0]);
                for atom in 0..4 {
                    builder.add_atom(
                        "Cu",
                        frame as f64 + atom as f64 * 0.25,
                        0.5,
                        1.5,
                        [false, false, false],
                        atom,
                        63.546,
                    );
                }
                builder.build().expect("frame")
            })
            .collect()
    }

    fn bound_bytes(frames: &[crate::types::ConFrame]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut writer = ConFrameWriter::new(&mut buf);
            for frame in frames {
                writer.write_frame_bound(frame).expect("bound");
            }
            writer.flush().expect("flush");
        }
        buf
    }

    fn child() {
        let universe = mpi::initialize().expect("mpi");
        let world = universe.world();
        let comm = Comm::dup_of(&world);
        // The parent exports the override to every rank. Drop it everywhere
        // except rank 0 so the broadcast, not the local environment, decides.
        if std::env::var_os("READCON_RANK0_ONLY").is_some() && comm.rank() != 0 {
            // SAFETY: this MPI rank is one process running this test, and no
            // other thread reads the variable. Rank 0 keeps its copy.
            unsafe { std::env::remove_var("READCON_RANKED_WRITE") }
        }
        let frames = frames();
        let expect = bound_bytes(&frames);
        let range = block_range(frames.len(), comm.size(), comm.rank());
        let mine = &frames[range];
        let out = PathBuf::from(std::env::var("READCON_RANK_OUT").expect("out"));
        write_block(&comm, &out, mine, WriteMode::MpiIo, None, false, false).expect("write");
        comm.raw().barrier();
        if comm.rank() == 0 {
            let got = std::fs::read(&out).expect("read");
            assert_eq!(got, expect, "ranks {}", comm.size());
        }
    }

    #[test]
    fn one_two_four_and_eight_ranks_share_one_file() {
        if std::env::var("READCON_WIDE_CHILD").is_ok() {
            child();
            return;
        }
        let exe = std::env::current_exe().expect("test binary");
        let mut digest = None;
        for ranks in [1u32, 2, 4, 8] {
            for mode in ["sequential", "parallel", "mpiio"] {
                let mut out = RankedOut::new(
                    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("build")
                        .join("test")
                        .join(format!(
                            "readcon-wide-{ranks}-{mode}-{}.con",
                            std::process::id()
                        )),
                );
                let mut cmd = crate::mpi_launch::mpi_command();
                cmd.args([
                    "-n",
                    &ranks.to_string(),
                    exe.to_str().expect("utf8"),
                    "one_two_four_and_eight_ranks_share_one_file",
                ])
                .env("READCON_WIDE_CHILD", "1")
                .env("READCON_RANKED_WRITE", mode)
                .env("READCON_RANK_OUT", out.path());
                let output = finish_within(
                    &mut cmd,
                    Duration::from_secs(60),
                    &format!("mpirun -n {ranks} {mode}"),
                    &mut out,
                );
                crate::mpi_launch::assert_success(&output, &format!("mpirun -n {ranks} {mode}"));
                let bytes = std::fs::read(out.path()).expect("written");
                let got = sha256_hex(&bytes);
                match &digest {
                    None => digest = Some(got),
                    Some(expected) => assert_eq!(&got, expected, "ranks {ranks} {mode}"),
                }
            }
        }
    }

    #[test]
    fn ranked_override_is_read_on_rank_zero() {
        if std::env::var("READCON_WIDE_CHILD").is_ok() {
            child();
            return;
        }
        let exe = std::env::current_exe().expect("test binary");
        let mut digest = None;
        // One rank keeps the variable because it is rank 0. Two ranks drop
        // it after `MPI_Init` on every rank but 0.
        for (ranks, rank0_only) in [(1u32, false), (2, true)] {
            let mut out = RankedOut::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("build")
                    .join("test")
                    .join(format!("readcon-rank0-{ranks}-{}.con", std::process::id())),
            );
            let mut cmd = crate::mpi_launch::mpi_command();
            cmd.args([
                "-n",
                &ranks.to_string(),
                exe.to_str().expect("utf8"),
                "ranked_override_is_read_on_rank_zero",
            ])
            .env("READCON_WIDE_CHILD", "1")
            .env("READCON_RANKED_WRITE", "sequential")
            .env("READCON_RANK_OUT", out.path());
            if rank0_only {
                cmd.env("READCON_RANK0_ONLY", "1");
            }
            let output = finish_within(
                &mut cmd,
                Duration::from_secs(30),
                &format!("mpirun -n {ranks} rank0-only"),
                &mut out,
            );
            crate::mpi_launch::assert_success(&output, &format!("mpirun -n {ranks} rank0-only"));
            let got = sha256_hex(&std::fs::read(out.path()).expect("written"));
            match &digest {
                None => digest = Some(got),
                Some(expected) => assert_eq!(&got, expected, "ranks {ranks}"),
            }
        }
    }

    #[test]
    fn a_timeout_removes_the_killed_scratch() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("build")
            .join("test");
        let pid = std::process::id();
        let scratch = crate::writer::scratch_name(&dir);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut out = RankedOut::new(dir.join(format!("readcon-timeout-scratch-{pid}.con")));
            std::fs::write(&scratch, b"partial").expect("scratch");
            out.note_pids(&[pid]);
            let mut cmd = Command::new("sleep");
            cmd.arg("30");
            finish_within(&mut cmd, Duration::from_millis(200), "sleep", &mut out);
        }));
        assert!(caught.is_err());
        assert!(
            !scratch.exists(),
            "killed writer left {}",
            scratch.display()
        );
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        // Compare through the system digest so the assertion is a sha256, not
        // only a byte-wise assert_eq.
        let mut child = std::process::Command::new("sha256sum")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("sha256sum");
        use std::io::Write;
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(bytes)
            .expect("write");
        let output = child.wait_with_output().expect("sha256sum");
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .expect("utf8")
            .split_whitespace()
            .next()
            .expect("digest")
            .to_string()
    }
}
