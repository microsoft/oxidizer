// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// The maximum number of bytes that Offspring keeps from one output stream.
///
/// A limit has two parts. The head keeps the first bytes of the stream. After
/// the head is full, the tail keeps the last bytes. Bytes between the head and
/// the tail are counted but not kept, so memory use stays within the limit
/// while the child runs.
///
/// # Examples
///
/// ```
/// use offspring::CaptureLimit;
///
/// let limit = CaptureLimit::new(1024, 256);
/// assert_eq!(limit.head(), 1024);
/// assert_eq!(limit.tail(), 256);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CaptureLimit {
    head: usize,
    tail: usize,
}

impl CaptureLimit {
    /// The default head size: 4 MiB.
    pub const DEFAULT_HEAD: usize = 4 * 1024 * 1024;

    /// The default tail size: 64 KiB.
    pub const DEFAULT_TAIL: usize = 64 * 1024;

    /// Creates a limit that keeps `head` bytes from the start of the stream and
    /// `tail` bytes from the end.
    #[must_use]
    pub const fn new(head: usize, tail: usize) -> Self {
        Self { head, tail }
    }

    /// Returns the number of bytes that the limit keeps from the start of the stream.
    #[must_use]
    pub const fn head(&self) -> usize {
        self.head
    }

    /// Returns the number of bytes that the limit keeps from the end of the stream.
    #[must_use]
    pub const fn tail(&self) -> usize {
        self.tail
    }
}

impl Default for CaptureLimit {
    fn default() -> Self {
        Self::new(Self::DEFAULT_HEAD, Self::DEFAULT_TAIL)
    }
}

/// The bytes that Offspring captured from one output stream.
///
/// If the stream was larger than its [`CaptureLimit`], the head and the tail
/// hold the kept bytes, and [`omitted_len`](Self::omitted_len) gives the number
/// of bytes that were not kept.
///
/// `Debug` shows the sizes and not the bytes, which can be large or hold
/// secrets. This also applies to an [`Output`](crate::Output) or an
/// [`Error`](crate::Error) that holds the capture.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Captured {
    head: Vec<u8>,
    tail: Vec<u8>,
    total: u64,
    complete: bool,
}

impl Captured {
    /// Creates a capture result. The fake platform and the supervisor use it.
    pub(crate) fn from_parts(head: Vec<u8>, tail: Vec<u8>, total: u64, complete: bool) -> Self {
        Self {
            head,
            tail,
            total,
            complete,
        }
    }

    /// Returns a result for a stream that Offspring did not capture.
    pub(crate) fn not_captured() -> Self {
        Self::from_parts(Vec::new(), Vec::new(), 0, true)
    }

    /// Returns the first bytes of the stream.
    #[must_use]
    pub fn head(&self) -> &[u8] {
        &self.head
    }

    /// Returns the last bytes of the stream that are not in the head.
    ///
    /// The tail is empty if the whole stream fits in the head.
    #[must_use]
    pub fn tail(&self) -> &[u8] {
        &self.tail
    }

    /// Returns the number of bytes that Offspring read from the stream.
    ///
    /// This includes the bytes that were not kept because of the
    /// [`CaptureLimit`]. If the capture is not [complete](Self::is_complete),
    /// the child may have written more.
    #[must_use]
    pub const fn total_len(&self) -> u64 {
        self.total
    }

    /// Returns the number of bytes between the head and the tail that were
    /// read but not kept.
    #[must_use]
    pub fn omitted_len(&self) -> u64 {
        self.total.saturating_sub((self.head.len() + self.tail.len()) as u64)
    }

    /// Returns `true` if some bytes that were read were not kept.
    ///
    /// This describes the [`CaptureLimit`] only. Use
    /// [`is_complete`](Self::is_complete) to know if the whole stream was read.
    #[must_use]
    pub fn is_truncated(&self) -> bool {
        self.omitted_len() > 0
    }

    /// Returns `false` if Offspring did not read the whole stream.
    ///
    /// This occurs when a process outside the container keeps the pipe open
    /// after the run, or when a read from the pipe fails. The result then
    /// holds the bytes that arrived before that point. A stream that was not
    /// captured, such as an inherited one, is empty and complete.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.complete
    }

    /// Returns `true` if Offspring read no bytes from the stream.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// Returns the kept bytes: the head followed by the tail.
    ///
    /// If [`is_truncated`](Self::is_truncated) is `true`, bytes are missing
    /// between the head and the tail.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        [self.head.as_slice(), self.tail.as_slice()].concat()
    }

    /// Returns the kept bytes as text. Invalid UTF-8 becomes `U+FFFD`.
    ///
    /// If bytes are missing between the head and the tail, a marker line gives
    /// their number.
    ///
    /// # Examples
    ///
    /// ```
    /// use offspring::Captured;
    ///
    /// let captured = Captured::default();
    /// assert_eq!(captured.to_string_lossy(), "");
    /// assert!(captured.is_complete());
    /// ```
    #[must_use]
    pub fn to_string_lossy(&self) -> Cow<'_, str> {
        if self.is_truncated() {
            Cow::Owned(format!(
                "{}\n[... {} bytes omitted ...]\n{}",
                String::from_utf8_lossy(&self.head),
                self.omitted_len(),
                String::from_utf8_lossy(&self.tail)
            ))
        } else if self.tail.is_empty() {
            String::from_utf8_lossy(&self.head)
        } else {
            Cow::Owned(String::from_utf8_lossy(&self.to_bytes()).into_owned())
        }
    }

    /// Returns at most the last `max` characters of the text, for error messages.
    pub(crate) fn last_chars(&self, max: usize) -> String {
        let text = self.to_string_lossy();
        let text = text.trim_end();
        let count = text.chars().count();
        text.chars().skip(count.saturating_sub(max)).collect()
    }
}

impl Default for Captured {
    /// Returns an empty, complete capture, the same as a stream that was not captured.
    fn default() -> Self {
        Self::not_captured()
    }
}

impl fmt::Debug for Captured {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Captured")
            .field("total_len", &self.total)
            .field("omitted_len", &self.omitted_len())
            .field("complete", &self.complete)
            .finish_non_exhaustive()
    }
}

/// A capture buffer that stays within its [`CaptureLimit`].
#[derive(Debug)]
pub(crate) struct CaptureBuffer {
    limit: CaptureLimit,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: u64,
}

impl CaptureBuffer {
    pub(crate) fn new(limit: CaptureLimit) -> Self {
        Self {
            limit,
            head: Vec::new(),
            tail: VecDeque::new(),
            total: 0,
        }
    }

    pub(crate) fn push(&mut self, data: &[u8]) {
        self.total = self.total.saturating_add(data.len() as u64);

        let room = self.limit.head - self.head.len();
        let (to_head, rest) = data.split_at(room.min(data.len()));
        self.head.extend_from_slice(to_head);

        let tail_limit = self.limit.tail;
        // #[gamma::skip(relational.ge_to_gt, tag = "equivalent", reason = "When rest is exactly as long as the tail limit, the other branch drains the whole tail and appends rest, which keeps the same bytes.")]
        if rest.len() >= tail_limit {
            self.tail.clear();
            self.tail.extend(&rest[rest.len() - tail_limit..]);
        } else {
            let overflow = (self.tail.len() + rest.len()).saturating_sub(tail_limit);
            self.tail.drain(..overflow);
            self.tail.extend(rest);
        }
    }

    pub(crate) fn snapshot(&self, complete: bool) -> Captured {
        Captured::from_parts(self.head.clone(), self.tail.iter().copied().collect(), self.total, complete)
    }
}

/// A capture buffer that a reader thread fills while the supervisor waits.
#[derive(Debug)]
pub(crate) struct CaptureSink {
    buffer: Mutex<CaptureBuffer>,
    done: AtomicBool,
    failed: AtomicBool,
}

impl CaptureSink {
    pub(crate) fn new(limit: CaptureLimit) -> Self {
        Self {
            buffer: Mutex::new(CaptureBuffer::new(limit)),
            done: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        }
    }

    /// Adds `data` to the buffer without closing the stream.
    pub(crate) fn push(&self, data: &[u8]) {
        self.lock().push(data);
    }

    /// Reads `reader` to its end. A read error ends the stream, and the
    /// capture is then incomplete.
    pub(crate) fn drain(&self, mut reader: impl Read) {
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Only the bytes that a read writes are pushed, so the initial value is never seen.")]
        let mut chunk = [0_u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "The mutant makes a wait loop never end, so the test times out.")]
                Ok(0) => break,
                Ok(read) => self.push(&chunk[..read]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    self.failed.store(true, Ordering::Release);
                    break;
                }
            }
        }
        self.done.store(true, Ordering::Release);
    }

    pub(crate) fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    pub(crate) fn snapshot(&self) -> Captured {
        let complete = self.is_done() && !self.failed.load(Ordering::Acquire);
        self.lock().snapshot(complete)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CaptureBuffer> {
        // A panic while the lock is held can only come from `push`, which keeps
        // the buffer consistent at every step, so the data is still usable.
        self.buffer.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(limit: CaptureLimit, chunks: &[&[u8]]) -> Captured {
        let mut buffer = CaptureBuffer::new(limit);
        for chunk in chunks {
            buffer.push(chunk);
        }
        buffer.snapshot(true)
    }

    #[test]
    fn keeps_everything_within_head() {
        let captured = capture(CaptureLimit::new(8, 4), &[b"abc", b"def"]);
        assert_eq!(captured.head(), b"abcdef");
        assert!(captured.tail().is_empty());
        assert_eq!(captured.total_len(), 6);
        assert!(!captured.is_truncated());
        assert_eq!(captured.to_string_lossy(), "abcdef");
    }

    #[test]
    fn fills_tail_after_head_without_gap() {
        let captured = capture(CaptureLimit::new(3, 4), &[b"abcdef"]);
        assert_eq!(captured.head(), b"abc");
        assert_eq!(captured.tail(), b"def");
        assert!(!captured.is_truncated());
        assert_eq!(captured.to_bytes(), b"abcdef");
        assert_eq!(captured.to_string_lossy(), "abcdef");
    }

    #[test]
    fn keeps_last_bytes_in_tail_across_chunks() {
        let captured = capture(CaptureLimit::new(2, 3), &[b"ab", b"cd", b"ef", b"g"]);
        assert_eq!(captured.head(), b"ab");
        assert_eq!(captured.tail(), b"efg");
        assert_eq!(captured.omitted_len(), 2);
        assert_eq!(captured.to_string_lossy(), "ab\n[... 2 bytes omitted ...]\nefg");
    }

    #[test]
    fn large_chunk_replaces_tail() {
        let captured = capture(CaptureLimit::new(1, 2), &[b"a", b"xy", b"123456"]);
        assert_eq!(captured.head(), b"a");
        assert_eq!(captured.tail(), b"56");
        assert_eq!(captured.omitted_len(), 6);
    }

    #[test]
    fn zero_limits_count_bytes_only() {
        let captured = capture(CaptureLimit::new(0, 0), &[b"abc"]);
        assert!(captured.head().is_empty());
        assert!(captured.tail().is_empty());
        assert_eq!(captured.total_len(), 3);
        assert!(captured.is_truncated());
        assert!(!captured.is_empty());
    }

    #[test]
    fn one_omitted_byte_is_truncated() {
        let captured = capture(CaptureLimit::new(2, 0), &[b"abc"]);
        assert_eq!(captured.omitted_len(), 1);
        assert!(captured.is_truncated());
    }

    #[test]
    fn tail_longer_than_head_is_joined_in_sequence() {
        let captured = capture(CaptureLimit::new(1, 3), &[b"abcd"]);
        assert_eq!(captured.to_bytes(), b"abcd");
    }

    #[test]
    fn head_only_text_is_borrowed() {
        let captured = capture(CaptureLimit::default(), &[b"abc"]);
        assert!(matches!(captured.to_string_lossy(), Cow::Borrowed("abc")));
    }

    #[test]
    fn last_chars_returns_end_of_text() {
        let captured = capture(CaptureLimit::default(), &[b"first\nsecond\n"]);
        assert_eq!(captured.last_chars(6), "second");
        assert_eq!(captured.last_chars(12), "first\nsecond");
        assert_eq!(captured.last_chars(100), "first\nsecond");
    }

    #[test]
    fn invalid_utf8_is_replaced() {
        let captured = capture(CaptureLimit::default(), &[b"a\xffb"]);
        assert_eq!(captured.to_string_lossy(), "a\u{fffd}b");
    }

    #[test]
    fn default_limit_matches_constants() {
        let limit = CaptureLimit::default();
        assert_eq!(limit.head(), CaptureLimit::DEFAULT_HEAD);
        assert_eq!(limit.tail(), CaptureLimit::DEFAULT_TAIL);
    }

    struct ScriptedReader(Vec<io::Result<Vec<u8>>>);

    impl Read for ScriptedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let bytes = self.0.remove(0)?;
            buf[..bytes.len()].copy_from_slice(&bytes);
            Ok(bytes.len())
        }
    }

    #[test]
    fn sink_retries_interrupted_reads_and_stops_on_errors() {
        let sink = CaptureSink::new(CaptureLimit::default());
        assert!(!sink.is_done());
        sink.drain(ScriptedReader(vec![
            Ok(b"one".to_vec()),
            Err(io::Error::from(io::ErrorKind::Interrupted)),
            Ok(b"two".to_vec()),
            Err(io::Error::from(io::ErrorKind::BrokenPipe)),
            Ok(b"never".to_vec()),
        ]));
        let captured = sink.snapshot();
        // The read error lost the rest of the stream.
        assert!(sink.is_done());
        assert!(!captured.is_complete());
        assert_eq!(captured.to_bytes(), b"onetwo");
    }

    #[test]
    fn sink_that_reaches_end_is_complete() {
        let sink = CaptureSink::new(CaptureLimit::default());
        sink.drain(ScriptedReader(vec![
            Ok(b"one".to_vec()),
            Err(io::Error::from(io::ErrorKind::Interrupted)),
        ]));
        assert!(sink.snapshot().is_complete());
    }

    #[test]
    fn not_captured_is_empty_and_complete() {
        let captured = Captured::not_captured();
        assert!(captured.is_empty());
        assert!(captured.is_complete());
        // A default capture is the same as a stream that was not captured.
        assert_eq!(Captured::default(), captured);
    }

    /// A pipe whose reads come from a channel, so a test decides when each read returns.
    struct ChannelReader(std::sync::mpsc::Receiver<io::Result<Vec<u8>>>);

    impl Read for ChannelReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Ok(item) = self.0.recv() else {
                return Ok(0);
            };
            let bytes = item?;
            buf[..bytes.len()].copy_from_slice(&bytes);
            Ok(bytes.len())
        }
    }

    #[test]
    fn open_stream_is_incomplete_and_a_later_read_error_keeps_it_incomplete() {
        let sink = CaptureSink::new(CaptureLimit::default());
        std::thread::scope(|scope| {
            // The pipe lives inside the scope, so a failed assertion closes it
            // before the scope waits for the reader.
            let (pipe, reads) = std::sync::mpsc::channel();
            let reader = &sink;
            let worker = scope.spawn(move || reader.drain(ChannelReader(reads)));
            pipe.send(Ok(b"one".to_vec())).unwrap();
            assert!(!sink.snapshot().is_complete());
            assert!(!sink.is_done());

            pipe.send(Err(io::Error::from(io::ErrorKind::BrokenPipe))).unwrap();
            // A reader that does not stop at the error then reads the end of the pipe.
            drop(pipe);
            // Observe the end from this thread, as the supervisor does.
            while !sink.is_done() {
                if worker.is_finished() {
                    assert!(sink.is_done(), "the reader ended without marking the stream done");
                }
                std::thread::yield_now();
            }
            let closed = sink.snapshot();
            assert_eq!(closed.to_bytes(), b"one");
            assert!(!closed.is_complete());
        });
    }

    #[test]
    fn debug_shows_sizes_and_not_bytes() {
        let captured = Captured::from_parts(b"token".to_vec(), Vec::new(), 9, false);
        assert_eq!(
            format!("{captured:?}"),
            "Captured { total_len: 9, omitted_len: 4, complete: false, .. }"
        );
    }
}
