//! A gzip or zstd named pipe stays on one handle in the streaming and
//! serial path readers.
//!
//! Each reader runs on its own thread with a timeout, and each result is
//! compared with the same bytes in a regular file. A second open of a fifo
//! waits for a new writer, and the bytes already queued are gone, so a
//! reader that probes and reopens hangs.
#![cfg(unix)]

use readcon_core::extxyz_scan::scan_extxyz_path;
#[cfg(feature = "parallel")]
use readcon_core::iterators::read_all_frames_indexed;
use readcon_core::iterators::{
    read_all_frames, read_all_frames_located, read_all_frames_phased, read_all_frames_with_threads,
    read_coord_columns, read_positions_with_threads,
};
use readcon_core::stream::ConFrameReader;
use readcon_core::trajectory::ConTrajectory;
use readcon_core::types::ConFrame;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(10);

fn fixture() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/test/tiny_multi_cuh2.con"))
        .expect("fixture")
}

/// Past 16 KiB, so the pipe holds only part of it at a time.
fn payload() -> Vec<u8> {
    let one = fixture();
    one.repeat(16 * 1024 / one.len() + 1)
}

/// Stored blocks, so the gzip bytes are as long as the text.
fn gzip_stored(bytes: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
    enc.write_all(bytes).expect("encode");
    enc.finish().expect("finish")
}

#[cfg(feature = "zstd")]
fn zstd_bytes(bytes: &[u8]) -> Vec<u8> {
    zstd::encode_all(bytes, 0).expect("zstd")
}

fn make_fifo(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    let mut raw = path.as_os_str().as_bytes().to_vec();
    raw.push(0);
    // SAFETY: `raw` is a NUL-terminated path. `mkfifo` only creates that node.
    let rc = unsafe { libc::mkfifo(raw.as_ptr().cast(), 0o600) };
    assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());
    path
}

fn block_sigpipe() {
    // SAFETY: the set is emptied, then only SIGPIPE is added. Blocking it
    // on this thread turns a write to a closed pipe into EPIPE.
    unsafe {
        let mut set = std::mem::zeroed::<libc::sigset_t>();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGPIPE);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
}

/// Wait until the reader has taken every byte still queued on `out`.
fn wait_until_drained(out: &std::fs::File) -> std::io::Result<()> {
    let start = std::time::Instant::now();
    loop {
        let mut avail: libc::c_int = 0;
        // SAFETY: `out` is the write end of this fifo. FIONREAD stores how
        // many bytes are still queued on that pipe.
        let rc = unsafe { libc::ioctl(out.as_raw_fd(), libc::FIONREAD, &mut avail) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        if avail == 0 {
            return Ok(());
        }
        if start.elapsed() > WAIT {
            return Err(std::io::Error::other("queued bytes were not read"));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Write `bytes` from its own thread. At each offset in `cuts`, wait until
/// the reader has taken every byte written so far.
///
/// On Linux the pipe is shrunk to one page, so a payload past that size
/// blocks the write with an unread tail. A reader that closes and opens
/// again would then find the writer still there and read a truncated stream.
fn spawn_writer(
    path: &Path,
    bytes: Vec<u8>,
    cuts: Vec<usize>,
) -> std::thread::JoinHandle<std::io::Result<()>> {
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        block_sigpipe();
        let mut out = std::fs::OpenOptions::new().write(true).open(&path)?;
        #[cfg(target_os = "linux")]
        {
            // SAFETY: `out` is the write end of this fifo. The call only
            // changes that pipe's capacity.
            let rc = unsafe { libc::fcntl(out.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) };
            if rc < 4096 {
                return Err(std::io::Error::last_os_error());
            }
        }
        let mut sent = 0;
        for at in cuts {
            let at = at.min(bytes.len());
            if at > sent {
                out.write_all(&bytes[sent..at])?;
                sent = at;
                wait_until_drained(&out)?;
            }
        }
        out.write_all(&bytes[sent..])
    })
}

/// Run `job` on its own thread. `None` means it did not finish in time.
fn timed<T: Send + 'static>(
    path: &Path,
    job: impl FnOnce(&Path) -> T + Send + 'static,
) -> Option<T> {
    let owned = path.to_path_buf();
    let kick = path.to_path_buf();
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let _ = tx.send(job(&owned));
    });
    match rx.recv_timeout(WAIT) {
        Ok(value) => {
            handle.join().expect("reader thread");
            Some(value)
        }
        Err(_) => {
            // A second open is waiting for a writer. A nonblocking write
            // open returns at once and frees it.
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&kick);
            drop(handle);
            None
        }
    }
}

type Summary = (usize, Option<ConFrame>);

#[derive(Clone, Copy, Debug)]
enum Reader {
    /// `read_all_frames_with_threads` with one thread.
    SerialOne,
    /// `read_all_frames`, which reads on the calling thread.
    SerialDefault,
    /// `read_all_frames_with_threads` with zero threads.
    SerialZero,
    /// `ConFrameReader::open`, the streaming path.
    Streaming,
    Located,
    Phased,
    Positions,
    Coords,
    Trajectory,
    #[cfg(feature = "parallel")]
    Indexed,
}

const READERS: [Reader; 9 + cfg!(feature = "parallel") as usize] = [
    Reader::SerialOne,
    Reader::SerialDefault,
    Reader::SerialZero,
    Reader::Streaming,
    Reader::Located,
    Reader::Phased,
    Reader::Positions,
    Reader::Coords,
    Reader::Trajectory,
    #[cfg(feature = "parallel")]
    Reader::Indexed,
];

fn run(reader: Reader, path: &Path) -> Result<Summary, String> {
    let all = |mut frames: Vec<ConFrame>| (frames.len(), frames.pop());
    match reader {
        Reader::SerialOne => read_all_frames_with_threads(path, Some(1))
            .map(all)
            .map_err(|err| err.to_string()),
        Reader::SerialDefault => read_all_frames(path)
            .map(all)
            .map_err(|err| err.to_string()),
        Reader::SerialZero => read_all_frames_with_threads(path, Some(0))
            .map(all)
            .map_err(|err| err.to_string()),
        Reader::Located => read_all_frames_located(path, Some(1))
            .map(all)
            .map_err(|err| err.to_string()),
        Reader::Phased => read_all_frames_phased(path, Some(1))
            .map(|p| all(p.frames))
            .map_err(|err| err.to_string()),
        Reader::Positions => read_positions_with_threads(path, Some(1))
            .map(|b| (b.n_frames, None))
            .map_err(|err| err.to_string()),
        Reader::Coords => read_coord_columns(path, Some(1))
            .map(|c| (c.block.n_frames, None))
            .map_err(|err| err.to_string()),
        Reader::Trajectory => ConTrajectory::open(path, false)
            .map(|t| (t.len(), None))
            .map_err(|err| err.to_string()),
        #[cfg(feature = "parallel")]
        Reader::Indexed => read_all_frames_indexed(path, Some(1))
            .map(all)
            .map_err(|err| err.to_string()),
        Reader::Streaming => {
            let reader = ConFrameReader::open(path).map_err(|err| err.to_string())?;
            let mut frames = Vec::new();
            for item in reader {
                frames.push(item.map_err(|err| err.to_string())?);
            }
            Ok(all(frames))
        }
    }
}

/// `bytes` through a fifo and through a regular file must read the same.
fn check_one<T>(
    name: &str,
    bytes: &[u8],
    cuts: &[usize],
    read: impl Fn(&Path) -> T + Copy + Send + 'static,
) where
    T: PartialEq + std::fmt::Debug + Send + 'static,
{
    let dir = tempfile::tempdir().expect("tempdir");
    let fifo = make_fifo(dir.path(), "in.con");
    let writer = spawn_writer(&fifo, bytes.to_vec(), cuts.to_vec());
    let got = timed(&fifo, read).unwrap_or_else(|| panic!("{name}: the fifo read did not finish"));
    // A reader that stops early leaves the writer on a closed pipe.
    let _ = writer.join().expect("writer thread");
    let regular = dir.path().join("same.bin");
    std::fs::write(&regular, bytes).expect("regular copy");
    assert_eq!(got, read(&regular), "{name}: fifo and regular file differ");
}

/// Every frame reader, on `bytes` as CON text.
fn check(label: &str, bytes: &[u8], cuts: &[usize]) {
    for reader in READERS {
        check_one(&format!("{label} {reader:?}"), bytes, cuts, move |path| {
            run(reader, path)
        });
    }
}

/// Frames, atoms, a checksum of the positions, the species count and the uniform symbol.
type Tables = Result<(usize, usize, u64, usize, Option<String>), String>;

/// The extended-XYZ scan behind the Python `read_extxyz`, on `bytes`.
fn check_extxyz(label: &str, bytes: &[u8], cuts: &[usize]) {
    let table = |path: &Path| -> Tables {
        scan_extxyz_path(path, 1)
            .map(|t| {
                let sum = t.positions.iter().fold(0u64, |acc, x| {
                    acc.rotate_left(5) ^ x.to_bits().wrapping_mul(0x9e37_79b9_7f4a_7c15)
                });
                (
                    t.n_frames,
                    t.n_atoms,
                    sum,
                    t.species.len(),
                    t.uniform_species,
                )
            })
            .map_err(|err| format!("{err:?}"))
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let regular = dir.path().join("same.xyz");
    std::fs::write(&regular, bytes).expect("regular copy");
    // A truncated stream is an error in both. Anything else must scan.
    assert_eq!(
        table(&regular).is_err(),
        label.contains("truncated"),
        "{label}: the regular file does not scan as expected"
    );
    check_one(label, bytes, cuts, table);
}

/// Past 16 KiB of extended-XYZ text.
fn xyz_payload() -> Vec<u8> {
    let one = "3\nLattice=\"10 0 0 0 10 0 0 0 10\" Properties=species:S:1:pos:R:3 pbc=\"T T T\"\n\
               O 0.000000 0.000000 0.000000\n\
               H 0.758602 0.000000 0.504284\n\
               H 0.758602 0.000000 -0.504284\n";
    one.repeat(16 * 1024 / one.len() + 1).into_bytes()
}

#[test]
fn plain_pipe_reads_like_a_file() {
    check("plain", &payload(), &[]);
}

#[test]
fn gzip_pipe_reads_like_a_file() {
    let gz = gzip_stored(&payload());
    assert!(gz.len() > 16 * 1024);
    check("gzip", &gz, &[]);
}

/// The first read of a pipe returns one of the two gzip magic bytes.
#[test]
fn gzip_magic_split_after_one_consumed_byte_is_still_gzip() {
    let gz = gzip_stored(&payload());
    check("split gzip", &gz, &[1]);
}

/// The first read of a pipe returns three of the four bytes a probe asks for.
#[test]
fn gzip_probe_split_after_three_consumed_bytes_is_still_gzip() {
    let gz = gzip_stored(&payload());
    check("split gzip 3", &gz, &[3]);
}

/// A cut stream gives the error a cut regular file gives.
#[test]
fn truncated_gzip_pipe_fails_like_a_file() {
    let gz = gzip_stored(&payload());
    check("truncated gzip", &gz[..gz.len() - 64], &[]);
}

#[cfg(feature = "zstd")]
#[test]
fn zstd_pipe_reads_like_a_file() {
    let z = zstd_bytes(&payload());
    check("zstd", &z, &[]);
}

#[cfg(feature = "zstd")]
#[test]
fn zstd_magic_split_after_two_consumed_bytes_is_still_zstd() {
    let z = zstd_bytes(&payload());
    check("split zstd", &z, &[2]);
}

/// Every probe read returns a few bytes, so no single read sees the magic.
#[test]
fn bytes_arriving_one_at_a_time_read_like_a_file() {
    let plain = payload();
    let cuts: Vec<usize> = (1..=12).collect();
    check("dribble plain", &plain, &cuts);
    check("dribble gzip", &gzip_stored(&plain), &cuts);
    #[cfg(feature = "zstd")]
    check("dribble zstd", &zstd_bytes(&plain), &cuts);
}

type FrameRead = fn(&Path) -> Result<Vec<ConFrame>, String>;

/// A pipe opened through `/dev/fd` keeps its first bytes.
///
/// macOS reports the bytes queued in such a pipe as its length. Every
/// frame is compared, since a lost probe shows only in the first header.
#[test]
fn dev_fd_pipe_keeps_every_frame() {
    let bytes = fixture();
    let regular_dir = tempfile::tempdir().expect("tempdir");
    let regular = regular_dir.path().join("same.con");
    std::fs::write(&regular, &bytes).expect("regular copy");
    let readers: [(&str, FrameRead); 2] = [
        ("read_all_frames", |path| {
            read_all_frames(path).map_err(|err| err.to_string())
        }),
        ("read_all_frames_located", |path| {
            read_all_frames_located(path, Some(1)).map_err(|err| err.to_string())
        }),
    ];
    for (name, read) in readers {
        let (rx, mut tx) = std::io::pipe().expect("pipe");
        tx.write_all(&bytes).expect("fill pipe");
        drop(tx);
        let path = PathBuf::from(format!("/dev/fd/{}", rx.as_raw_fd()));
        let got =
            timed(&path, read).unwrap_or_else(|| panic!("{name}: the pipe read did not finish"));
        drop(rx);
        assert_eq!(got, read(&regular), "{name}: pipe and regular file differ");
    }
}

#[test]
fn regular_extxyz_file_scans_and_open_failures_say_read() {
    let bytes = xyz_payload();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("water.xyz");
    std::fs::write(&path, &bytes).expect("write");
    let got = scan_extxyz_path(&path, 1).expect("regular scan");
    assert!(got.n_frames > 0);
    let missing = scan_extxyz_path(Path::new("/no/such/readcon-extxyz.xyz"), 1);
    assert_eq!(missing.expect_err("missing").to_string(), "read");
    let as_dir = scan_extxyz_path(dir.path(), 1);
    assert_eq!(as_dir.expect_err("directory").to_string(), "read");
}

#[test]
fn extxyz_plain_pipe_reads_like_a_file() {
    check_extxyz("xyz plain", &xyz_payload(), &[]);
}

#[test]
fn extxyz_gzip_pipe_reads_like_a_file() {
    check_extxyz("xyz gzip", &gzip_stored(&xyz_payload()), &[]);
}

/// The first read of a pipe returns one of the two gzip magic bytes.
#[test]
fn extxyz_gzip_magic_split_is_still_gzip() {
    check_extxyz("xyz split gzip", &gzip_stored(&xyz_payload()), &[1]);
}

#[test]
fn extxyz_truncated_gzip_pipe_fails_like_a_file() {
    let gz = gzip_stored(&xyz_payload());
    check_extxyz("xyz truncated gzip", &gz[..gz.len() - 64], &[]);
}

#[cfg(feature = "zstd")]
#[test]
fn extxyz_zstd_pipe_reads_like_a_file() {
    check_extxyz("xyz zstd", &zstd_bytes(&xyz_payload()), &[]);
    check_extxyz("xyz split zstd", &zstd_bytes(&xyz_payload()), &[2]);
}
