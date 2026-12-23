//! The path readers behind the iterator API open a named pipe once.
//!
//! Each reader here loads a path through `read_bytes_owned`: the C
//! iterator, `rkr_read_first_frame`, `read_first_frame`, `read_nth_frame`,
//! `count_frames` and the pooled `read_all_frames_with_threads`. A gzip or
//! zstd pipe used to be probed, closed and opened again. The second open
//! of a fifo waits for a new writer, and the queued bytes are gone, so the
//! reader hung. `read_all_frames` and `read_all_frames_with_threads` with
//! one worker call `stream_frames` instead. Every reader runs on its own
//! thread with a timeout, and each result is compared with the same bytes
//! in a regular file.
#![cfg(unix)]

use readcon_core::compression::read_bytes_owned;
use readcon_core::iterators::{
    count_frames, read_all_frames, read_all_frames_with_threads, read_first_frame, read_nth_frame,
};
use readcon_core::types::ConFrame;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(10);

fn payload() -> Vec<u8> {
    let one = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/test/tiny_multi_cuh2.con"),
    )
    .expect("fixture");
    // Past 16 KiB, so the pipe holds only part of it at a time.
    one.repeat(16 * 1024 / one.len() + 1)
}

/// Stored blocks, so the gzip bytes are as long as the text.
fn gzip_stored(bytes: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
    enc.write_all(bytes).expect("encode");
    enc.finish().expect("finish")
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
    // SAFETY: `set` is emptied, then only `SIGPIPE` is added. Blocking it
    // on this thread makes a write to a closed pipe return `EPIPE` instead
    // of killing the test process.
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
        // SAFETY: `out` is the write end of this fifo. `FIONREAD` stores
        // how many bytes are still queued on that pipe.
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

/// Write `bytes` from its own thread. With `cut`, wait after that many bytes.
///
/// On Linux the pipe is shrunk to one page. A payload past that size blocks
/// the write with an unread tail, so a reader that closes and opens again
/// would find the writer still there and read a truncated stream.
fn spawn_writer(
    path: &Path,
    bytes: Vec<u8>,
    cut: Option<(usize, Duration)>,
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
        match cut {
            Some((at, pause)) => {
                out.write_all(&bytes[..at])?;
                std::thread::sleep(pause);
                out.write_all(&bytes[at..])
            }
            None => out.write_all(&bytes),
        }
    })
}

/// Write `at` bytes, wait until the reader has taken them, then write the rest.
///
/// A one-shot probe then sees a short count. A sleep cannot promise that,
/// because the reader may not have called `read` yet.
fn spawn_writer_after_drain(
    path: &Path,
    bytes: Vec<u8>,
    at: usize,
) -> std::thread::JoinHandle<std::io::Result<()>> {
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        block_sigpipe();
        let mut out = std::fs::OpenOptions::new().write(true).open(&path)?;
        let at = at.min(bytes.len());
        out.write_all(&bytes[..at])?;
        wait_until_drained(&out)?;
        out.write_all(&bytes[at..])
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
            // open returns at once and frees it. The thread is left alone
            // if it is stuck somewhere else.
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&kick);
            drop(handle);
            None
        }
    }
}

/// `bytes` through a fifo, read by `read` on its own thread.
fn through_fifo<T: Send + 'static>(
    label: &str,
    bytes: &[u8],
    cut: Option<(usize, Duration)>,
    read: impl Fn(&Path) -> T + Copy + Send + 'static,
) -> T {
    let dir = tempfile::tempdir().expect("tempdir");
    let fifo = make_fifo(dir.path(), "in.con");
    let writer = spawn_writer(&fifo, bytes.to_vec(), cut);
    let got = timed(&fifo, move |path| read(path))
        .unwrap_or_else(|| panic!("{label}: the fifo read did not finish"));
    writer.join().expect("writer thread").expect("writer");
    got
}

/// `bytes` through a fifo whose first `at` bytes are consumed before the rest.
fn through_fifo_drained<T: Send + 'static>(
    label: &str,
    bytes: &[u8],
    at: usize,
    read: impl Fn(&Path) -> T + Copy + Send + 'static,
) -> T {
    let dir = tempfile::tempdir().expect("tempdir");
    let fifo = make_fifo(dir.path(), "in.con");
    let writer = spawn_writer_after_drain(&fifo, bytes.to_vec(), at);
    let got = timed(&fifo, move |path| read(path))
        .unwrap_or_else(|| panic!("{label}: the fifo read did not finish"));
    writer.join().expect("writer thread").expect("writer");
    got
}

/// `bytes` through a fifo and through a regular file must read the same.
fn check_with<T>(
    label: &str,
    bytes: &[u8],
    cut: Option<(usize, Duration)>,
    read: impl Fn(&Path) -> T + Copy + Send + 'static,
) where
    T: PartialEq + std::fmt::Debug + Send + 'static,
{
    let got = through_fifo(label, bytes, cut, read);
    let dir = tempfile::tempdir().expect("tempdir");
    let regular = dir.path().join("same.bin");
    std::fs::write(&regular, bytes).expect("regular copy");
    assert_eq!(got, read(&regular), "{label}: fifo and regular file differ");
}

/// Same as [`check_with`], after the reader has consumed the first `at` bytes.
fn check_with_drained<T>(
    label: &str,
    bytes: &[u8],
    at: usize,
    read: impl Fn(&Path) -> T + Copy + Send + 'static,
) where
    T: PartialEq + std::fmt::Debug + Send + 'static,
{
    let got = through_fifo_drained(label, bytes, at, read);
    let dir = tempfile::tempdir().expect("tempdir");
    let regular = dir.path().join("same.bin");
    std::fs::write(&regular, bytes).expect("regular copy");
    assert_eq!(got, read(&regular), "{label}: fifo and regular file differ");
}

type Summary = (usize, Option<ConFrame>);

#[derive(Clone, Copy, Debug)]
enum Reader {
    First,
    Nth(usize),
    Count,
    Pooled,
}

const READERS: [Reader; 4] = [Reader::First, Reader::Nth(1), Reader::Count, Reader::Pooled];

fn run(reader: Reader, path: &Path) -> Result<Summary, String> {
    match reader {
        Reader::First => read_first_frame(path)
            .map(|frame| (1, Some(frame)))
            .map_err(|err| err.to_string()),
        Reader::Nth(index) => read_nth_frame(path, index)
            .map(|frame| (1, Some(frame)))
            .map_err(|err| err.to_string()),
        Reader::Count => count_frames(path)
            .map(|n| (n, None))
            .map_err(|err| err.to_string()),
        Reader::Pooled => read_all_frames_with_threads(path, Some(2))
            .map(|mut frames| (frames.len(), frames.pop()))
            .map_err(|err| err.to_string()),
    }
}

fn check_readers(label: &str, bytes: &[u8], cut: Option<(usize, Duration)>) {
    for reader in READERS {
        check_with(&format!("{label} {reader:?}"), bytes, cut, move |path| {
            run(reader, path)
        });
    }
}

fn check_readers_drained(label: &str, bytes: &[u8], at: usize) {
    for reader in READERS {
        check_with_drained(&format!("{label} {reader:?}"), bytes, at, move |path| {
            run(reader, path)
        });
    }
}

/// `Serial` is `read_all_frames`. `Stream` is one worker, which calls
/// `stream_frames` the same way. A second open of a fifo waits here until
/// `timed` gives up.
#[derive(Clone, Copy, Debug)]
enum Entry {
    Serial,
    Stream,
}

fn run_entry(entry: Entry, path: &Path) -> Result<Summary, String> {
    let loaded = match entry {
        Entry::Serial => read_all_frames(path),
        Entry::Stream => read_all_frames_with_threads(path, Some(1)),
    };
    loaded
        .map(|mut frames| (frames.len(), frames.pop()))
        .map_err(|err| err.to_string())
}

fn check_entry(label: &str, bytes: &[u8], entry: Entry) {
    check_with(&format!("{label} {entry:?}"), bytes, None, move |path| {
        run_entry(entry, path)
    });
}

fn check_entry_drained(label: &str, bytes: &[u8], at: usize, entry: Entry) {
    check_with_drained(&format!("{label} {entry:?}"), bytes, at, move |path| {
        run_entry(entry, path)
    });
}

fn small_gzip() -> Vec<u8> {
    let one = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/test/tiny_multi_cuh2.con"),
    )
    .expect("fixture");
    gzip_stored(&one)
}

#[test]
fn plain_pipe_reads_like_a_file() {
    check_readers("plain", &payload(), None);
}

#[test]
fn gzip_pipe_reads_like_a_file() {
    let gz = gzip_stored(&payload());
    assert!(gz.len() > 16 * 1024);
    check_readers("gzip", &gz, None);
}

#[test]
fn small_gzip_pipe_reads_like_a_file() {
    let one = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/test/tiny_multi_cuh2.con"),
    )
    .expect("fixture");
    check_readers("small gzip", &gzip_stored(&one), None);
}

/// The first read of a pipe can return one byte of the two gzip magic bytes.
#[test]
fn gzip_magic_split_across_writes_is_still_gzip() {
    let gz = gzip_stored(&payload());
    check_readers("split gzip", &gz, Some((1, Duration::from_millis(200))));
}

/// One byte of the gzip magic is consumed before the rest is written.
/// A probe that returns after a single short `read` misses those bytes
/// and parses the compressed input as text.
#[test]
fn gzip_magic_split_after_one_consumed_byte_is_still_gzip() {
    let gz = small_gzip();
    assert!(gz.len() > 2, "gzip magic is two bytes");
    check_readers_drained("split gzip", &gz, 1);
}

/// A fifo reports length zero and is not a regular file. An empty regular
/// file has the same length and is still a file. Both reads agree.
#[test]
fn empty_pipe_matches_an_empty_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fifo = make_fifo(dir.path(), "pipe");
    let pipe_meta = std::fs::metadata(&fifo).expect("stat pipe");
    assert!(!pipe_meta.file_type().is_file());
    assert_eq!(pipe_meta.len(), 0);
    let empty = dir.path().join("empty.con");
    std::fs::write(&empty, b"").expect("empty file");
    let file_meta = std::fs::metadata(&empty).expect("stat file");
    assert!(file_meta.is_file());
    assert_eq!(file_meta.len(), 0);
    check_readers("empty", b"", None);
}

#[test]
fn truncated_gzip_pipe_reports_the_file_error() {
    let gz = gzip_stored(&payload());
    let cut = &gz[..gz.len() / 2];
    check_readers("truncated gzip", cut, None);
    let got = through_fifo("truncated gzip", cut, None, |path| run(Reader::First, path));
    assert!(got.is_err(), "{got:?}");
}

/// Four zstd magic bytes and then end of input. A build without the
/// `zstd` feature reports that it cannot decode. A build with it reports
/// a short stream. Neither is a hang.
#[test]
fn zstd_magic_alone_is_an_error_and_not_a_hang() {
    let magic = [0x28u8, 0xb5, 0x2f, 0xfd];
    check_readers("zstd magic", &magic, None);
    #[cfg(not(feature = "zstd"))]
    {
        let got = through_fifo("zstd magic", &magic, None, |path| run(Reader::Count, path));
        assert!(got.is_err(), "{got:?}");
    }
}

/// `read_all_frames` and one worker both call `stream_frames`.
///
/// A gzip or zstd pipe that is probed and opened again does not finish:
/// `timed` stops that read. The same bytes in a regular file are the
/// expected result, including the error text.
fn assert_truncated(entry: Entry, cut: &[u8]) {
    let got = through_fifo("truncated gzip", cut, None, move |path| {
        run_entry(entry, path)
    });
    assert!(got.is_err(), "{entry:?} {got:?}");
}

#[test]
fn serial_plain_pipe_reads_like_a_file() {
    check_entry("plain", &payload(), Entry::Serial);
}

#[test]
fn stream_plain_pipe_reads_like_a_file() {
    check_entry("plain", &payload(), Entry::Stream);
}

#[test]
fn serial_gzip_pipe_reads_like_a_file() {
    let gz = gzip_stored(&payload());
    assert!(gz.len() > 16 * 1024, "gzip {}", gz.len());
    check_entry("gzip", &gz, Entry::Serial);
}

#[test]
fn stream_gzip_pipe_reads_like_a_file() {
    let gz = gzip_stored(&payload());
    assert!(gz.len() > 16 * 1024, "gzip {}", gz.len());
    check_entry("gzip", &gz, Entry::Stream);
}

/// The first gzip byte is consumed before the rest is written.
#[test]
fn serial_split_gzip_magic_reads_like_a_file() {
    let gz = gzip_stored(&payload());
    assert_eq!(&gz[..2], b"\x1f\x8b");
    check_entry_drained("split gzip", &gz, 1, Entry::Serial);
}

#[test]
fn stream_split_gzip_magic_reads_like_a_file() {
    let gz = gzip_stored(&payload());
    assert_eq!(&gz[..2], b"\x1f\x8b");
    check_entry_drained("split gzip", &gz, 1, Entry::Stream);
}

#[test]
fn serial_truncated_gzip_pipe_reports_the_file_error() {
    let gz = gzip_stored(&payload());
    let cut = &gz[..gz.len() / 2];
    check_entry("truncated gzip", cut, Entry::Serial);
    assert_truncated(Entry::Serial, cut);
}

#[test]
fn stream_truncated_gzip_pipe_reports_the_file_error() {
    let gz = gzip_stored(&payload());
    let cut = &gz[..gz.len() / 2];
    check_entry("truncated gzip", cut, Entry::Stream);
    assert_truncated(Entry::Stream, cut);
}

/// Four zstd magic bytes, then end of input. With the `zstd` feature a
/// whole frame is the plain text. Either way the read finishes.
#[test]
fn serial_zstd_pipe_matches_the_file() {
    let magic = [0x28u8, 0xb5, 0x2f, 0xfd];
    check_entry("zstd magic", &magic, Entry::Serial);
    let got = through_fifo("zstd magic", &magic, None, |path| {
        run_entry(Entry::Serial, path)
    });
    assert!(got.is_err(), "{got:?}");
    #[cfg(feature = "zstd")]
    {
        let text = payload();
        let frame = zstd::stream::encode_all(text.as_slice(), 3).expect("zstd");
        assert_eq!(&frame[..4], &magic);
        check_entry("zstd", &frame, Entry::Serial);
    }
}

/// `ConFrameReader::open` decompresses while it reads. A second open hangs.
#[test]
fn decoded_reader_gzip_pipe_reads_like_a_file() {
    use readcon_core::stream::ConFrameReader;
    let gz = gzip_stored(&payload());
    let read = |path: &Path| -> Result<usize, String> {
        let reader = ConFrameReader::open(path).map_err(|err| err.to_string())?;
        let mut n = 0usize;
        for item in reader {
            item.map_err(|err| err.to_string())?;
            n += 1;
        }
        Ok(n)
    };
    check_with("decoded gzip", &gz, None, read);
}

/// Serial phased read of a gzip pipe. The probe must stay on one handle.
#[test]
fn phased_serial_gzip_pipe_reads_like_a_file() {
    use readcon_core::iterators::read_all_frames_phased;
    let gz = gzip_stored(&payload());
    let read = |path: &Path| -> Result<usize, String> {
        read_all_frames_phased(path, Some(1))
            .map(|got| got.frames.len())
            .map_err(|err| err.to_string())
    };
    check_with("phased gzip", &gz, None, read);
    let read_none = |path: &Path| -> Result<usize, String> {
        read_all_frames_phased(path, None)
            .map(|got| got.frames.len())
            .map_err(|err| err.to_string())
    };
    check_with("phased none gzip", &gz, None, read_none);
}

#[test]
fn stream_zstd_pipe_matches_the_file() {
    let magic = [0x28u8, 0xb5, 0x2f, 0xfd];
    check_entry("zstd magic", &magic, Entry::Stream);
    let got = through_fifo("zstd magic", &magic, None, |path| {
        run_entry(Entry::Stream, path)
    });
    assert!(got.is_err(), "{got:?}");
    #[cfg(feature = "zstd")]
    {
        let text = payload();
        let frame = zstd::stream::encode_all(text.as_slice(), 3).expect("zstd");
        assert_eq!(&frame[..4], &magic);
        check_entry("zstd", &frame, Entry::Stream);
    }
}

/// `read_all_frames_indexed` with one worker. A pipe must stay on one handle.
#[cfg(feature = "parallel")]
#[test]
fn indexed_serial_gzip_pipe_reads_like_a_file() {
    use readcon_core::iterators::read_all_frames_indexed;
    let gz = gzip_stored(&payload());
    assert!(gz.len() > 16 * 1024, "gzip {}", gz.len());
    let read = |path: &Path| -> Result<Summary, String> {
        read_all_frames_indexed(path, Some(1))
            .map(|mut frames| (frames.len(), frames.pop()))
            .map_err(|err| err.to_string())
    };
    check_with("indexed gzip", &gz, None, read);
}

/// Invalid UTF-8 inside a gzip pipe. The indexed reader used to open again.
#[cfg(feature = "parallel")]
#[test]
fn indexed_serial_bad_utf8_gzip_pipe_reads_like_a_file() {
    use readcon_core::iterators::read_all_frames_indexed;
    let mut text = payload();
    let at = text.len() / 2;
    text[at] = 0xff;
    let gz = gzip_stored(&text);
    let read = |path: &Path| -> Result<Summary, String> {
        read_all_frames_indexed(path, Some(1))
            .map(|mut frames| (frames.len(), frames.pop()))
            .map_err(|err| err.to_string())
    };
    check_with("indexed bad utf8 gzip", &gz, None, read);
}

/// Valid UTF-8 that is not a frame. The indexed reader used to open again.
#[cfg(feature = "parallel")]
#[test]
fn indexed_serial_bad_frame_gzip_pipe_reads_like_a_file() {
    use readcon_core::iterators::read_all_frames_indexed;
    let mut text = payload();
    let from = text
        .windows(6)
        .position(|window| window == b"6.9753")
        .expect("coord");
    text[from] = b'x';
    let gz = gzip_stored(&text);
    let read = |path: &Path| -> Result<Summary, String> {
        read_all_frames_indexed(path, Some(1))
            .map(|mut frames| (frames.len(), frames.pop()))
            .map_err(|err| err.to_string())
    };
    check_with("indexed bad frame gzip", &gz, None, read);
}

/// Two workers take the same second open. The pool must not hide it.
#[cfg(feature = "parallel")]
#[test]
fn indexed_two_workers_bad_frame_gzip_pipe_reads_like_a_file() {
    use readcon_core::iterators::read_all_frames_indexed;
    let mut text = payload();
    let from = text
        .windows(6)
        .position(|window| window == b"6.9753")
        .expect("coord");
    text[from] = b'x';
    let gz = gzip_stored(&text);
    let read = |path: &Path| -> Result<Summary, String> {
        read_all_frames_indexed(path, Some(2))
            .map(|mut frames| (frames.len(), frames.pop()))
            .map_err(|err| err.to_string())
    };
    check_with("indexed two bad frame gzip", &gz, None, read);
}

/// A plain pipe is not UTF-8. The indexed reader used to open it again.
#[cfg(feature = "parallel")]
#[test]
fn indexed_serial_bad_utf8_plain_pipe_reads_like_a_file() {
    use readcon_core::iterators::read_all_frames_indexed;
    let mut text = payload();
    let at = text.len() / 2;
    text[at] = 0xff;
    let read = |path: &Path| -> Result<Summary, String> {
        read_all_frames_indexed(path, Some(1))
            .map(|mut frames| (frames.len(), frames.pop()))
            .map_err(|err| err.to_string())
    };
    check_with("indexed bad utf8 plain", &text, None, read);
}

/// A zstd pipe takes the same second open on a bad frame or bad UTF-8.
#[cfg(all(feature = "parallel", feature = "zstd"))]
#[test]
fn indexed_serial_zstd_pipe_reads_like_a_file() {
    use readcon_core::iterators::read_all_frames_indexed;
    let text = payload();
    let read = |path: &Path| -> Result<Summary, String> {
        read_all_frames_indexed(path, Some(1))
            .map(|mut frames| (frames.len(), frames.pop()))
            .map_err(|err| err.to_string())
    };
    let whole = zstd::stream::encode_all(text.as_slice(), 3).expect("zstd");
    check_with("indexed zstd", &whole, None, read);

    let mut bad = text.clone();
    let at = bad.len() / 2;
    bad[at] = 0xff;
    let utf8 = zstd::stream::encode_all(bad.as_slice(), 3).expect("zstd");
    check_with("indexed zstd utf8", &utf8, None, read);

    let mut worse = text;
    let from = worse
        .windows(6)
        .position(|window| window == b"6.9753")
        .expect("coord");
    worse[from] = b'x';
    let frame = zstd::stream::encode_all(worse.as_slice(), 3).expect("zstd");
    check_with("indexed zstd frame", &frame, None, read);
}

#[test]
fn byte_source_of_a_pipe_is_the_inflated_text() {
    let text = payload();
    for (label, bytes) in [("plain", text.clone()), ("gzip", gzip_stored(&text))] {
        let got = through_fifo(label, &bytes, None, |path| {
            read_bytes_owned(path)
                .map(|source| source.as_slice().to_vec())
                .map_err(|err| err.to_string())
        });
        assert_eq!(got, Ok(text.clone()), "{label}");
    }
}

/// A regular gzip file is still opened again and reads as before.
#[test]
fn regular_gzip_file_is_unchanged() {
    let text = payload();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.con.gz");
    std::fs::write(&path, gzip_stored(&text)).expect("write");
    let source = read_bytes_owned(&path).expect("read");
    assert_eq!(source.as_slice(), &text[..]);
}

/// A fifo reports no length, even with bytes queued. On Linux that alone
/// keeps a fifo off the plain-file reopen in `stream_frames`, which needs a
/// length. A pipe that reports a length, such as one reached through
/// `/dev/fd` on macOS, is kept off by the regular-file check that
/// `a_pipe_stays_off_the_size_reopen` locks.
#[cfg(target_os = "linux")]
#[test]
fn a_fifo_with_queued_bytes_reports_no_length() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fifo = make_fifo(dir.path(), "queued.con");
    // Read and write on one handle never blocks on a fifo in Linux, so
    // the bytes stay queued with no reader waiting.
    let mut held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .expect("open fifo");
    held.write_all(&payload()[..8192]).expect("queue bytes");
    let meta = std::fs::metadata(&fifo).expect("stat");
    assert!(!meta.is_file());
    assert_eq!(meta.len(), 0, "a fifo reported a length");
}

/// Short regular files come back whole, with the same bytes as the file.
#[test]
fn short_regular_files_read_back_whole() {
    let dir = tempfile::tempdir().expect("tempdir");
    for len in [0usize, 1, 2, 3, 4, 5] {
        let path = dir.path().join(format!("short{len}.bin"));
        let bytes = vec![b'a'; len];
        std::fs::write(&path, &bytes).expect("write");
        let source = read_bytes_owned(&path).expect("read");
        assert_eq!(source.as_slice(), &bytes[..], "{len} bytes");
    }
}

#[cfg(feature = "capi")]
mod c_iterator {
    use super::*;
    use readcon_core::ffi::{
        con_frame_iterator_next, free_con_frame_iterator, free_rkr_frame, read_con_file_iterator,
        rkr_frame_atom_count, rkr_read_first_frame,
    };
    use std::ffi::CString;

    /// Frames from `read_con_file_iterator`, or an error for a NULL handle.
    fn frames_through_c(path: &Path) -> Result<usize, String> {
        let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|err| err.to_string())?;
        // SAFETY: `c_path` is NUL-terminated and outlives the calls. Each
        // frame and the iterator are freed once.
        unsafe {
            let it = read_con_file_iterator(c_path.as_ptr());
            if it.is_null() {
                return Err("null iterator".to_string());
            }
            let mut n = 0usize;
            loop {
                let frame = con_frame_iterator_next(it);
                if frame.is_null() {
                    break;
                }
                n += 1;
                free_rkr_frame(frame);
            }
            free_con_frame_iterator(it);
            Ok(n)
        }
    }

    #[test]
    fn plain_pipe_through_the_c_iterator() {
        check_with("c plain", &payload(), None, frames_through_c);
    }

    #[test]
    fn gzip_pipe_through_the_c_iterator() {
        let gz = gzip_stored(&payload());
        check_with("c gzip", &gz, None, frames_through_c);
        check_with(
            "c split gzip",
            &gz,
            Some((1, Duration::from_millis(200))),
            frames_through_c,
        );
    }

    /// Atoms from `rkr_read_first_frame`, or an error for a NULL handle.
    fn first_frame_atoms(path: &Path) -> Result<usize, String> {
        let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|err| err.to_string())?;
        // SAFETY: `c_path` is NUL-terminated and outlives the call. The
        // frame is freed once.
        unsafe {
            let frame = rkr_read_first_frame(c_path.as_ptr());
            if frame.is_null() {
                return Err("null frame".to_string());
            }
            let n = rkr_frame_atom_count(frame);
            free_rkr_frame(frame);
            Ok(n)
        }
    }

    #[test]
    fn empty_pipe_through_the_c_iterator() {
        check_with("c empty", b"", None, frames_through_c);
    }

    #[test]
    fn gzip_split_after_one_consumed_byte_through_the_c_iterator() {
        let gz = small_gzip();
        check_with_drained("c split gzip", &gz, 1, frames_through_c);
    }

    #[test]
    fn gzip_pipe_through_rkr_read_first_frame() {
        let gz = small_gzip();
        check_with("rkr first gzip", &gz, None, first_frame_atoms);
        check_with_drained("rkr first split gzip", &gz, 1, first_frame_atoms);
    }

    #[test]
    fn non_utf8_input_still_gives_an_iterator() {
        let mut text = payload();
        let at = text.len() / 2;
        text[at] = 0xff;
        let got = through_fifo("c bad utf8", &text, None, frames_through_c);
        assert!(got.is_ok(), "{got:?}");
        check_with("c bad utf8", &text, None, frames_through_c);
    }

    #[test]
    fn zstd_magic_alone_gives_a_null_iterator_and_not_a_hang() {
        let magic = [0x28u8, 0xb5, 0x2f, 0xfd];
        check_with("c zstd magic", &magic, None, frames_through_c);
        let got = through_fifo("c zstd magic", &magic, None, frames_through_c);
        #[cfg(not(feature = "zstd"))]
        assert!(got.is_err(), "{got:?}");
        let _ = got;
    }
}
