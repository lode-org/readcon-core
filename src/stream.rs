//! Frames parsed from a byte stream with about one frame in memory.

use crate::error::{LocatedParseError, ParseError};
use crate::iterators::{ConFrameIterator, LoadError};
use crate::types::{ConFrame, PersistentIds, observe_persistent_ids};
use std::io::{self, Read};
use std::path::Path;

/// Error type of [`ConFrameReader`]: a [`ParseError`], or an input or
/// output error from the source.
pub type StreamError = Box<dyn std::error::Error + Send + Sync>;

/// Bytes requested from the source when the buffer has no whole frame.
pub const DEFAULT_READ_SIZE: usize = 1 << 20;

/// Parses frames from any [`Read`], such as a gzip or Zstandard decoder.
///
/// A plain CON stream on standard input is the same kind of reader.
/// Lock stdin and pass it here. The example uses a cursor so the
/// doctest does not wait on a terminal.
///
/// ```
/// use readcon_core::stream::ConFrameReader;
/// use std::io::Cursor;
/// let text = include_str!("../resources/test/tiny_cuh2.con");
/// let count = ConFrameReader::new(Cursor::new(text.as_bytes()))
///     .map(|frame| frame.expect("frame"))
///     .count();
/// assert!(count >= 1);
/// ```
///
/// The buffer keeps the bytes not yet returned and room for one read.
/// Before each read it moves those bytes to its front, and it grows only
/// to fit them plus that read.
/// Each read asks for `read_size` bytes.
/// The request grows to an eighth of the unread bytes when that exceeds
/// `read_size`, so a large frame needs few reads.
/// The capacity therefore stays near the largest frame, with the lines
/// the parser looks at after it, plus one read.
/// For a frame longer than eight reads, the read term is up to an eighth
/// of that frame.
///
/// Frames and errors are those of [`ConFrameIterator::from_bytes`] over
/// the whole stream, up to and including the first error.
/// When the source fails, the reader returns the frames that `from_bytes`
/// returns over the bytes read before the failure, up to its first error,
/// and then the source error.
/// After an error the reader returns `None`.
/// A settled frame already in the buffer is returned before another read.
/// A short tail takes its class only after a read returns no bytes,
/// unless that class is already fixed by the bytes in hand.
pub struct ConFrameReader<R> {
    src: R,
    /// Initialized storage, with the unread bytes in `buf[start..end]`.
    buf: Vec<u8>,
    start: usize,
    end: usize,
    read_size: usize,
    eof: bool,
    failed: Option<io::Error>,
    done: bool,
    /// The frame already returned had no `sections` key.
    ///
    /// The next buffer is only the unread tail. A short blank-led tail at
    /// EOF is `IncompleteFrame` when this is set, and a bad cell otherwise.
    follows_legacy: bool,
    /// Lines before `buf[start]`, and after an error the line it names.
    line: u32,
    /// Frames returned or skipped.
    frame_index: u64,
    persistent_ids: Option<PersistentIds>,
}

impl ConFrameReader<Box<dyn Read + Send>> {
    /// A reader over `path`, decompressed by
    /// [`crate::compression::open_decoded`].
    pub fn open(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        Ok(Self::new(crate::compression::open_decoded(path)?))
    }
}

impl<R: Read> ConFrameReader<R> {
    /// A reader that asks `src` for [`DEFAULT_READ_SIZE`] bytes at a time.
    pub fn new(src: R) -> Self {
        Self::with_read_size(src, DEFAULT_READ_SIZE)
    }

    /// Like [`Self::new`], asking the source for `read_size` bytes (at
    /// least 1) whenever the buffer has no whole frame.
    pub fn with_read_size(src: R, read_size: usize) -> Self {
        Self {
            src,
            buf: Vec::new(),
            start: 0,
            end: 0,
            read_size: read_size.max(1),
            eof: false,
            failed: None,
            done: false,
            follows_legacy: false,
            line: 0,
            frame_index: 0,
            persistent_ids: None,
        }
    }

    /// `err`, which this reader has just returned, with its line and frame.
    pub(crate) fn located(&self, err: StreamError) -> LoadError {
        let err = match err.downcast::<ParseError>() {
            Ok(err) => {
                let located = LocatedParseError::new(*err, self.line, self.frame_index);
                return LoadError::Parse(located);
            }
            Err(err) => err,
        };
        LoadError::Io(match err.downcast::<io::Error>() {
            Ok(err) => *err,
            Err(err) => io::Error::other(err),
        })
    }

    /// Skip one frame without parsing its atoms, as
    /// [`ConFrameIterator::forward`] does.
    pub fn forward(&mut self) -> Option<Result<(), StreamError>> {
        self.step(|it| it.forward())
    }

    /// An iterator over `text`, the lines after the last frame returned.
    /// `whole` is set when no more bytes follow them.
    fn resume<'a>(&self, text: &'a [u8], whole: bool) -> ConFrameIterator<'a> {
        let mut it = ConFrameIterator::from_bytes(text);
        if !whole {
            it.mark_prefix();
        }
        it.follows_legacy_frame = self.follows_legacy;
        it.lines.resume_at_line(self.line);
        it
    }

    /// Run `op` on a fresh iterator over the buffered whole lines.
    /// Its result is final once the stream has ended, or once the lines
    /// after its cursor fix every look-ahead decision.
    /// Otherwise read more.
    ///
    /// After a source error no more bytes arrive, so the buffer is parsed
    /// as a whole input.
    /// A frame from it is returned, and an error or the end of the buffer
    /// gives way to the source error.
    fn step<T>(
        &mut self,
        mut op: impl FnMut(&mut ConFrameIterator<'_>) -> Option<Result<T, ParseError>>,
    ) -> Option<Result<T, StreamError>> {
        let mut cut = false;
        while !self.done {
            let ended = self.eof || self.failed.is_some();
            let rest = &self.buf[self.start..self.end];
            let text = if ended {
                rest
            } else {
                memchr::memrchr(b'\n', rest).map_or(&rest[..0], |i| &rest[..=i])
            };
            // Once a frame was cut by the buffer end, a skip walk checks
            // each longer buffer first, so a frame larger than one read is
            // not parsed in full once per read.
            if ended || !cut || {
                let mut probe = self.resume(text, ended);
                probe.forward();
                settled(text, probe.byte_pos()) && !probe.needs_more()
            } {
                let mut it = self.resume(text, ended);
                let result = op(&mut it);
                if ended || (settled(text, it.byte_pos()) && !it.needs_more()) {
                    match result {
                        Some(Ok(value)) => {
                            let (used, line) = it.lines.next_line_start();
                            self.follows_legacy = it.follows_legacy_frame;
                            self.start += used;
                            self.line = line;
                            self.frame_index += 1;
                            return Some(Ok(value));
                        }
                        // A short legacy tail is `InvalidNumberFormat` on a
                        // prefix and `IncompleteFrame` once the input is
                        // complete. Those two parses disagree until a read
                        // returns 0, or until further bytes make the class
                        // stable. Keep every byte. A settled frame was
                        // returned above, so this read does not delay it.
                        Some(Err(err)) if !ended => {
                            let mut complete = self.resume(text, true);
                            let complete_result = op(&mut complete);
                            let stable = match complete_result {
                                Some(Err(ref other)) => other.class_name() == err.class_name(),
                                _ => false,
                            };
                            if stable {
                                self.done = true;
                                self.line = it.error_line(&err);
                                return Some(Err(err.into()));
                            }
                        }
                        other if self.failed.is_none() => {
                            self.done = true;
                            if let Some(Err(err)) = &other {
                                self.line = it.error_line(err);
                            }
                            return other.map(|r| r.map_err(Into::into));
                        }
                        _ => {}
                    }
                }
            }
            cut = true;
            if let Some(e) = self.failed.take() {
                self.done = true;
                return Some(Err(e.into()));
            }
            self.fill();
        }
        None
    }

    /// Move the unread bytes to the front, and grow the buffer to fit them
    /// plus one read.
    /// Then read until that read is full, the source ends, or it fails.
    /// The bytes read before a failure are kept.
    fn fill(&mut self) {
        self.buf.copy_within(self.start..self.end, 0);
        self.end -= self.start;
        self.start = 0;
        let target = self.end + self.read_size.max(self.end / 8);
        if target > self.buf.len() {
            self.buf.reserve_exact(target - self.buf.len());
            self.buf.resize(target, 0);
        }
        while self.end < target {
            let read = self.src.read(&mut self.buf[self.end..target]);
            #[cfg(test)]
            let read = crate::fsclass::read_fault().and(read);
            match read {
                Ok(0) => {
                    self.eof = true;
                    return;
                }
                Ok(n) => self.end += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.failed = Some(e);
                    return;
                }
            }
        }
    }
}

/// Whether `text` has, after `pos`, any whitespace-only lines, then a
/// line with text and one more line.
/// The parser reads no further past its cursor.
/// A scan for trailing whitespace stops at the line with text.
/// A section probe after a peeked blank reads the velocity block.
/// A prefix that ends inside that block reports [`ConFrameIterator::needs_more`]
/// and is not settled. It stops early when the first line is whitespace.
/// `text` ends in a newline, so every piece is a whole line.
pub(crate) fn settled(text: &[u8], pos: usize) -> bool {
    let mut lines = text[pos.min(text.len())..].split_inclusive(|&b| b == b'\n');
    lines.any(|line| !line.iter().all(u8::is_ascii_whitespace)) && lines.next().is_some()
}

impl<R: Read> Iterator for ConFrameReader<R> {
    type Item = Result<ConFrame, StreamError>;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.step(|it| {
            Some(it.next()?.map(|frame| {
                let line = it.lines.line_no();
                // The look-ahead that decides whether the frame is settled.
                it.lines.peek_line();
                (frame, line)
            }))
        })?;
        Some(item.and_then(|(frame, line)| {
            // CON-id.11 spans frames, and each step has its own iterator.
            observe_persistent_ids(&mut self.persistent_ids, &frame).inspect_err(|_| {
                self.done = true;
                self.line = line;
                self.frame_index -= 1;
            })?;
            Ok(frame)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A zero-atom frame of `len` bytes, padded by its user line.
    fn zero_atom_frame(len: usize) -> Vec<u8> {
        let tail = "\n{\"con_spec_version\":2}\n10.000000 10.000000 10.000000\n\
                    90.000000 90.000000 90.000000\n\n\n0\n\n\n";
        let mut frame = vec![b'U'; len - tail.len()];
        frame.extend_from_slice(tail.as_bytes());
        frame
    }

    /// The buffer after the first frame of `frame` then `after`.
    fn after_first(frame: &[u8], after: &[u8]) -> (usize, usize) {
        let text = [frame, after].concat();
        let mut reader = ConFrameReader::new(&text[..]);
        let want = ConFrameIterator::from_bytes(frame).next().unwrap().unwrap();
        assert_eq!(reader.next().unwrap().unwrap(), want);
        assert_eq!(reader.start, frame.len());
        (reader.buf.len(), reader.buf.capacity())
    }

    #[test]
    fn a_frame_over_one_read_grows_the_buffer_to_about_one_frame_and_one_read() {
        let small = zero_atom_frame(100).repeat(2);
        for len in [(1 << 20) + 57, (1 << 21) + 57] {
            let frame = zero_atom_frame(len);
            for after in [&small[..], &[][..]] {
                let (filled, capacity) = after_first(&frame, after);
                assert!(filled <= capacity);
                assert!(
                    capacity <= len + DEFAULT_READ_SIZE,
                    "frame {len}, {} bytes after it: capacity {capacity}",
                    after.len()
                );
            }
        }
    }

    #[test]
    fn a_frame_of_many_reads_grows_the_buffer_by_an_eighth_at_most() {
        let read_size = 4096;
        let len = 64 * read_size + 57;
        let text = [zero_atom_frame(len), zero_atom_frame(100)]
            .concat()
            .repeat(2);
        let mut reader = ConFrameReader::with_read_size(&text[..], read_size);
        for _ in 0..4 {
            assert!(reader.next().unwrap().is_ok());
            assert!(reader.buf.capacity() <= len + len / 8 + read_size);
        }
        assert!(reader.next().is_none());
    }

    /// `user` line, two atoms, and a legacy tail shorter than six lines.
    fn pads_tail() -> &'static str {
        "\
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
pad
"
    }

    /// Frames before the first error, and that error's class.
    /// The reader stops after its first error.
    fn frames_and_class(bytes: &[u8], size: Option<usize>) -> (Vec<ConFrame>, Option<String>) {
        let mut frames = Vec::new();
        if let Some(size) = size {
            for item in ConFrameReader::with_read_size(std::io::Cursor::new(bytes), size) {
                match item {
                    Ok(frame) => frames.push(frame),
                    Err(err) => {
                        let class = err
                            .downcast_ref::<ParseError>()
                            .map(|err| err.class_name().to_string())
                            .unwrap_or_else(|| err.to_string());
                        return (frames, Some(class));
                    }
                }
            }
        } else {
            for item in ConFrameIterator::from_bytes(bytes) {
                match item {
                    Ok(frame) => frames.push(frame),
                    Err(err) => return (frames, Some(err.class_name().to_string())),
                }
            }
        }
        (frames, None)
    }

    /// Every read size agrees with `from_bytes` on frames and class.
    #[test]
    fn read_size_sweep_matches_from_bytes_on_a_truncated_tail() {
        let pads = pads_tail();
        assert_eq!(pads.len(), 148);
        let crlf = pads.replace('\n', "\r\n");
        let header = "\
gen
{\"con_spec_version\":2}
10.0 10.0 10.0
90.0 90.0 90.0


1
1
1.0
H
Coordinates of Component 1
0.0 0.0 0.0 0 0
";
        let four = format!("{header}\nPt\nVelocities of Component 1\n0 0 0 0\n");
        let mut samples: Vec<(&str, std::borrow::Cow<[u8]>)> = vec![
            ("pads", std::borrow::Cow::Borrowed(pads.as_bytes())),
            ("crlf", std::borrow::Cow::Owned(crlf.into_bytes())),
            ("four-field", std::borrow::Cow::Owned(four.into_bytes())),
        ];
        // One byte past the default read, with the pads tail unchanged.
        let gap = (1 << 20) + 1 - pads.len();
        let mut wide = Vec::with_capacity((1 << 20) + 1);
        wide.extend(b"user");
        wide.extend(std::iter::repeat_n(b' ', gap));
        wide.extend(&pads.as_bytes()[4..]);
        assert_eq!(wide.len(), (1 << 20) + 1);
        samples.push(("mib+1", std::borrow::Cow::Owned(wide)));

        for (label, bytes) in &samples {
            let (want_frames, want_class) = frames_and_class(bytes, None);
            assert!(
                want_class.is_some(),
                "{label} should end in an error, frames {}",
                want_frames.len()
            );
            let sizes: Vec<usize> = if *label == "mib+1" {
                vec![1 << 20]
            } else {
                (1..=bytes.len() + 1).collect()
            };
            for size in sizes {
                let (got_frames, got_class) = frames_and_class(bytes, Some(size));
                assert_eq!(
                    got_frames,
                    want_frames,
                    "{label} read size {size}: frame count {} vs {}",
                    got_frames.len(),
                    want_frames.len()
                );
                assert_eq!(
                    got_class, want_class,
                    "{label} read size {size}: from_bytes {want_class:?} reader {got_class:?}"
                );
            }
        }

        // A finished frame, then a suffix. Every read size matches `next`
        // on the whole buffer.
        let suffixes = [
            ("x", format!("{header}x")),
            ("xx", format!("{header}xx")),
            ("nl", format!("{header}\n")),
            ("pad", format!("{header}pad\n")),
            ("pads", format!("{header}pad\npad\n")),
            ("frame", format!("{header}{header}")),
        ];
        for (label, text) in suffixes {
            let bytes = text.as_bytes();
            let (want_frames, want_class) = frames_and_class(bytes, None);
            for size in 1..=bytes.len() + 1 {
                let (got_frames, got_class) = frames_and_class(bytes, Some(size));
                assert_eq!(
                    got_frames,
                    want_frames,
                    "suffix {label} read size {size}: frame count {} vs {}",
                    got_frames.len(),
                    want_frames.len()
                );
                assert_eq!(
                    got_class, want_class,
                    "suffix {label} read size {size}: from_bytes {want_class:?} reader {got_class:?}"
                );
            }
        }
    }

    /// A full buffer already holds frame 1. Do not read again before it
    /// is returned. The next read would block on a pipe whose writer is
    /// still open.
    #[test]
    fn buffered_frame_is_yielded_before_the_next_read() {
        let bytes = pads_tail().as_bytes();
        struct Halt<'a> {
            data: &'a [u8],
        }
        impl std::io::Read for Halt<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.data.is_empty() {
                    panic!("read past the file before frame 1");
                }
                let n = buf.len().min(self.data.len());
                buf[..n].copy_from_slice(&self.data[..n]);
                self.data = &self.data[n..];
                Ok(n)
            }
        }
        let mut reader = ConFrameReader::with_read_size(Halt { data: bytes }, bytes.len());
        let frame = reader.next().expect("frame 1").expect("parsed");
        let want = ConFrameIterator::from_bytes(bytes)
            .next()
            .expect("frame")
            .expect("parsed");
        assert_eq!(frame, want);
    }

    /// A bad number that a complete parse of the same lines also rejects
    /// is final. Waiting for EOF would buffer the whole stream.
    #[test]
    fn a_stable_error_does_not_read_to_the_end() {
        let head = b"user\n{\"con_spec_version\":2}\n10 10 nope\n";
        let mut bytes = head.to_vec();
        for _ in 0..256 {
            bytes.extend_from_slice(b"b\n");
        }
        struct Count<'a> {
            data: &'a [u8],
            pulled: usize,
        }
        impl std::io::Read for Count<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(self.data.len());
                buf[..n].copy_from_slice(&self.data[..n]);
                self.data = &self.data[n..];
                self.pulled += n;
                Ok(n)
            }
        }
        let (_, want) = frames_and_class(&bytes, None);
        assert_eq!(want.as_deref(), Some("InvalidNumberFormat"));
        let src = Count {
            data: &bytes,
            pulled: 0,
        };
        let mut reader = ConFrameReader::with_read_size(src, head.len());
        let err = reader.next().expect("error").unwrap_err();
        assert_eq!(
            err.downcast_ref::<ParseError>().map(|err| err.class_name()),
            want.as_deref()
        );
        assert!(
            reader.src.pulled <= 3 * head.len(),
            "pulled {} of {}",
            reader.src.pulled,
            bytes.len()
        );
    }

    /// A source error still wins over a parse error in the bytes read
    /// before it.
    #[test]
    fn a_source_error_after_a_bad_row_is_the_source_error() {
        struct Fail<'a> {
            data: &'a [u8],
        }
        impl std::io::Read for Fail<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.data.is_empty() {
                    return Err(io::Error::other("source failed"));
                }
                let n = buf.len().min(self.data.len());
                buf[..n].copy_from_slice(&self.data[..n]);
                self.data = &self.data[n..];
                Ok(n)
            }
        }
        let bytes = b"user\n{\"con_spec_version\":2}\n10 10 nope\n";
        let mut reader = ConFrameReader::new(Fail { data: bytes });
        let err = reader.next().expect("error").unwrap_err();
        assert!(err.downcast_ref::<ParseError>().is_none(), "{err}");
        assert_eq!(err.to_string(), "source failed");
        assert!(reader.next().is_none());
    }
}
