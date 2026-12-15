// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::fmt;
use std::io::{self, IoSlice, Write as _};
use std::mem::MaybeUninit;
use std::net::Shutdown;
use std::pin::Pin;
use std::task::{Context, Poll};

use arty_mio::{Registered, RegistrationClosed};
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper_util::client::legacy::connect::{Connected, Connection};
use mio::net::TcpStream;
use socket2::SockRef;

/// Defines the endpoint I/O and readiness operations used by the stream core.
///
/// Production sockets and scripted test doubles share the same eager
/// I/O/readiness retry loop through this abstraction (see
/// `docs/implementation.md`, "Stream readiness loop, closure mapping, and
/// buffer safety").
///
/// # Safety
///
/// Implementations must not assume that `buffer` is initialized on entry to
/// `read`. On every return path, `read` must preserve the initialized state of
/// all bytes that were initialized before the call. On `Ok(length)`, `length`
/// must not exceed `buffer.len()`, and the first `length` bytes must be
/// initialized.
pub(crate) unsafe trait StreamIo: Send + Unpin + 'static {
    /// Attempts a nonblocking read into uninitialized buffer storage.
    fn read(&mut self, buffer: &mut [MaybeUninit<u8>]) -> io::Result<usize>;
    /// Attempts a nonblocking scalar write.
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize>;
    /// Attempts a nonblocking vectored write.
    fn write_vectored(&mut self, buffers: &[IoSlice<'_>]) -> io::Result<usize>;
    /// Shuts down the endpoint's write half.
    fn shutdown(&self) -> io::Result<()>;
    /// Polls the endpoint for read readiness.
    fn poll_read_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>>;
    /// Polls the endpoint for write readiness.
    fn poll_write_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>>;
}

/// A nonblocking TCP stream registered with an Arty Mio worker.
///
/// The stream implements [`Read`](https://docs.rs/hyper/latest/hyper/rt/trait.Read.html),
/// [`Write`](https://docs.rs/hyper/latest/hyper/rt/trait.Write.html) (including
/// vectored writes), and
/// [`Connection`](https://docs.rs/hyper-util/latest/hyper_util/client/legacy/connect/trait.Connection.html).
/// It remains bound to the registration selected by
/// [`MioConnector`](crate::MioConnector) for its entire lifetime.
///
/// Partial reads and partial writes are normal. `poll_flush` completes
/// immediately because the stream performs no user-space output buffering.
/// `poll_shutdown` shuts down the TCP write half.
///
/// Read and write readiness are tracked independently and treated as hints.
/// Any operation that must consult a registration closed by driver shutdown
/// returns [`io::ErrorKind::BrokenPipe`] with `RegistrationClosed` as its
/// source. Flush and a read into a zero-capacity buffer do not consult the
/// registration, so they can complete successfully after driver shutdown.
pub struct MioStream {
    /// Drives the registered socket through the shared readiness-retry loop.
    core: StreamCore<RegisteredIo>,
}

impl MioStream {
    /// Wraps a connected registration in the shared stream core.
    pub(crate) fn new(registration: Registered<TcpStream>) -> Self {
        Self {
            core: StreamCore::new(RegisteredIo { registration }),
        }
    }

    /// Exposes the registered socket to socket-option verification tests.
    #[cfg(test)]
    pub(crate) fn tcp_stream(&self) -> &TcpStream {
        self.core
            .io
            .registration
            .source()
            .expect("socket-option tests query before the owning driver shuts down")
    }
}

impl fmt::Debug for MioStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("token", &self.core.io.registration.token())
            .finish_non_exhaustive()
    }
}

impl Read for MioStream {
    #[inline]
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: ReadBufCursor<'_>) -> Poll<io::Result<()>> {
        self.core.poll_read(cx, buf)
    }
}

impl Write for MioStream {
    #[inline]
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.core.poll_write(cx, buf)
    }

    #[inline]
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        StreamCore::<RegisteredIo>::poll_flush()
    }

    #[inline]
    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.core.poll_shutdown()
    }

    #[inline]
    fn is_write_vectored(&self) -> bool {
        true
    }

    #[inline]
    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[IoSlice<'_>]) -> Poll<io::Result<usize>> {
        self.core.poll_write_vectored(cx, bufs)
    }
}

impl Connection for MioStream {
    #[inline]
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

/// Adapts a registered TCP socket to the stream I/O contract.
///
/// Reads enter `mio::net::TcpStream::try_io` and `socket2::SockRef::recv` without
/// zeroing unused capacity. This preserves Windows `AFD` readiness re-arming and
/// the `ReadBufCursor` initialization contract (see `docs/implementation.md`,
/// "Reading directly into `ReadBufCursor`").
struct RegisteredIo {
    /// Worker-bound registration that owns the TCP socket.
    registration: Registered<TcpStream>,
}

/// Implements the eager-attempt, hint-based readiness loop.
///
/// Production streams and scripted tests share this state machine (see
/// `docs/implementation.md`, "Stream readiness loop, closure mapping, and
/// buffer safety").
pub(crate) struct StreamCore<I> {
    /// Endpoint that performs nonblocking I/O and readiness polling.
    io: I,
}

impl<I> StreamCore<I> {
    /// Wraps an endpoint in the readiness-retry state machine.
    pub(crate) fn new(io: I) -> Self {
        Self { io }
    }
}

impl<I: StreamIo> StreamCore<I> {
    /// Attempts a read immediately, then waits and retries on `WouldBlock`.
    ///
    /// A zero-capacity destination completes without consulting the endpoint.
    pub(crate) fn poll_read(&mut self, cx: &mut Context<'_>, mut buf: ReadBufCursor<'_>) -> Poll<io::Result<()>> {
        loop {
            if buf.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }

            // SAFETY: `StreamIo::read` preserves initialized bytes and reports
            // exactly how many leading entries it initialized.
            let result = self.io.read(unsafe { buf.as_mut() });

            match result {
                Ok(length) => {
                    // SAFETY: `StreamIo::read` initialized the first `length`
                    // entries in the cursor's unfilled region.
                    unsafe {
                        buf.advance(length);
                    }
                    return Poll::Ready(Ok(()));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Poll::Ready(Err(error)),
            }

            match self.io.poll_read_ready(cx) {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    /// Attempts a scalar write immediately, then waits and retries on
    /// `WouldBlock`.
    pub(crate) fn poll_write(&mut self, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.poll_write_with(cx, |io| io.write(buf))
    }

    /// Runs an injected write operation through the shared readiness loop.
    fn poll_write_with(&mut self, cx: &mut Context<'_>, mut write: impl FnMut(&mut I) -> io::Result<usize>) -> Poll<io::Result<usize>> {
        loop {
            match write(&mut self.io) {
                Ok(length) => return Poll::Ready(Ok(length)),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Poll::Ready(Err(error)),
            }

            match self.io.poll_write_ready(cx) {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    /// Completes a flush immediately because raw TCP writes have no user-space
    /// buffer.
    pub(crate) const fn poll_flush() -> Poll<io::Result<()>> {
        // Raw TCP writes go directly to the socket. There is no user-space buffer to flush.
        Poll::Ready(Ok(()))
    }

    /// Shuts down the endpoint's write half directly.
    fn poll_shutdown(&self) -> Poll<io::Result<()>> {
        Poll::Ready(self.io.shutdown())
    }

    /// Attempts a vectored write immediately, then waits and retries on
    /// `WouldBlock`.
    pub(crate) fn poll_write_vectored(&mut self, cx: &mut Context<'_>, bufs: &[IoSlice<'_>]) -> Poll<io::Result<usize>> {
        self.poll_write_with(cx, |io| io.write_vectored(bufs))
    }
}

// SAFETY: `recv` accepts an uninitialized destination, preserves every byte
// outside the initialized success prefix, and reports no more bytes than the
// destination can contain.
unsafe impl StreamIo for RegisteredIo {
    fn read(&mut self, buffer: &mut [MaybeUninit<u8>]) -> io::Result<usize> {
        let stream = self.registration.source().map_err(registration_closed)?;
        stream.try_io(|| SockRef::from(stream).recv(buffer))
    }

    // #[gamma::skip(fn_value.ok, tag = "timeout", reason = "Returning Ok(0) for a non-empty TCP write makes TLS/Schannel spin inside a single handshake poll if the TLS integration test runs first.")]
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.registration.source_mut().map_err(registration_closed)?.write(buffer)
    }

    fn write_vectored(&mut self, buffers: &[IoSlice<'_>]) -> io::Result<usize> {
        self.registration.source_mut().map_err(registration_closed)?.write_vectored(buffers)
    }

    fn shutdown(&self) -> io::Result<()> {
        self.registration.source().map_err(registration_closed)?.shutdown(Shutdown::Write)
    }

    fn poll_read_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.registration
            .poll_read_ready(context)
            .map(|result| result.map_err(registration_closed))
    }

    fn poll_write_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.registration
            .poll_write_ready(context)
            .map(|result| result.map_err(registration_closed))
    }
}

/// Maps a closed Mio registration to a broken-pipe I/O error.
///
/// The returned error retains `RegistrationClosed` in its source chain (see
/// `docs/implementation.md`, "Stream readiness loop, closure mapping, and
/// buffer safety").
pub(crate) fn registration_closed(error: RegistrationClosed) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, error)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::VecDeque;
    use std::mem::take;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Wake, Waker};

    use hyper::rt::ReadBuf;

    use super::*;

    #[test]
    fn spurious_readiness_retries_io_before_waiting_again() {
        let io = ScriptedIo::new(
            vec![ReadStep::WouldBlock, ReadStep::WouldBlock, ReadStep::Data(b"ok".to_vec())],
            vec![],
        );
        io.readable.signal();
        let mut core = StreamCore::new(io.clone());
        let mut bytes = [0; 2];
        let mut bytes = ReadBuf::new(&mut bytes);

        assert!(poll_read(&mut core, Waker::noop(), &mut bytes).is_pending());
        io.readable.signal();
        assert!(poll_read(&mut core, Waker::noop(), &mut bytes).is_ready());
        assert_eq!(bytes.filled(), b"ok");
        assert_eq!(io.read_calls(), 3);
    }

    #[test]
    fn spurious_write_readiness_retries_io_before_waiting_again() {
        let io = ScriptedIo::new(vec![], vec![WriteStep::WouldBlock, WriteStep::WouldBlock, WriteStep::Count(2)]);
        io.writable.signal();
        let mut core = StreamCore::new(io.clone());

        assert!(poll_write(&mut core, Waker::noop(), b"ok").is_pending());
        io.writable.signal();
        assert!(matches!(poll_write(&mut core, Waker::noop(), b"ok"), Poll::Ready(Ok(2))));
    }

    #[test]
    fn read_and_write_waiters_replace_only_their_latest_waker() {
        let io = ScriptedIo::new(vec![], vec![]);
        let mut core = StreamCore::new(io.clone());
        let first_read = Arc::new(WakeCounter::default());
        let second_read = Arc::new(WakeCounter::default());
        let first_write = Arc::new(WakeCounter::default());
        let second_write = Arc::new(WakeCounter::default());
        let mut bytes = [0; 1];
        let mut bytes = ReadBuf::new(&mut bytes);

        assert!(poll_read(&mut core, &Waker::from(Arc::clone(&first_read)), &mut bytes).is_pending());
        assert!(poll_read(&mut core, &Waker::from(Arc::clone(&second_read)), &mut bytes).is_pending());
        assert!(poll_write(&mut core, &Waker::from(Arc::clone(&first_write)), b"x").is_pending());
        assert!(poll_write(&mut core, &Waker::from(Arc::clone(&second_write)), b"x").is_pending());

        io.readable.signal();
        assert_eq!((first_read.count(), second_read.count()), (0, 1));
        assert_eq!((first_write.count(), second_write.count()), (0, 0));

        io.writable.signal();
        assert_eq!((first_write.count(), second_write.count()), (0, 1));
    }

    #[test]
    fn eof_does_not_advance_the_hyper_buffer() {
        let mut core = StreamCore::new(ScriptedIo::new(vec![ReadStep::Eof], vec![]));
        let mut bytes = [0; 4];
        let mut bytes = ReadBuf::new(&mut bytes);

        assert!(matches!(poll_read(&mut core, Waker::noop(), &mut bytes), Poll::Ready(Ok(()))));
        assert_eq!(bytes.filled(), b"");
    }

    #[test]
    fn partial_read_advances_only_the_initialized_prefix() {
        let mut core = StreamCore::new(ScriptedIo::new(vec![ReadStep::Data(b"abc".to_vec())], vec![]));
        let mut bytes = [MaybeUninit::uninit(); 5];
        let mut bytes = ReadBuf::uninit(&mut bytes);

        assert!(poll_read(&mut core, Waker::noop(), &mut bytes).is_ready());
        assert_eq!(bytes.filled(), b"abc");
    }

    #[test]
    fn large_read_preserves_data_across_partial_polls() {
        // Exceeds typical stream buffers to keep this a large-destination case.
        const LENGTH: usize = 256 * 1_024;
        // Splits the scripted source so the test permits a partial first poll.
        const CHUNK_LENGTH: usize = LENGTH / 2;

        let expected = (0_u8..=u8::MAX).cycle().take(LENGTH).collect::<Vec<_>>();
        let mut core = StreamCore::new(ScriptedIo::new(
            vec![
                ReadStep::Data(expected[..CHUNK_LENGTH].to_vec()),
                ReadStep::Data(expected[CHUNK_LENGTH..].to_vec()),
            ],
            vec![],
        ));
        let mut bytes = vec![MaybeUninit::uninit(); LENGTH];
        let mut initialized = 0;

        while initialized < bytes.len() {
            let mut buffer = ReadBuf::uninit(&mut bytes[initialized..]);
            assert!(matches!(poll_read(&mut core, Waker::noop(), &mut buffer), Poll::Ready(Ok(()))));
            assert!(!buffer.filled().is_empty());
            let length = buffer.filled().len();
            assert_eq!(buffer.filled(), &expected[initialized..initialized + length]);
            initialized += length;
        }
    }

    #[test]
    fn full_hyper_buffer_skips_io_and_readiness() {
        let io = ScriptedIo::new(vec![ReadStep::Data(b"unused".to_vec())], vec![]);
        let mut core = StreamCore::new(io.clone());
        let mut bytes = [];
        let mut bytes = ReadBuf::new(&mut bytes);

        assert!(matches!(poll_read(&mut core, Waker::noop(), &mut bytes), Poll::Ready(Ok(()))));
        assert_eq!(io.read_calls(), 0);
    }

    #[test]
    fn partial_and_zero_writes_are_returned_verbatim() {
        let mut core = StreamCore::new(ScriptedIo::new(vec![], vec![WriteStep::Count(2), WriteStep::Count(0)]));

        assert!(matches!(poll_write(&mut core, Waker::noop(), b"four"), Poll::Ready(Ok(2))));
        assert!(matches!(
            poll_write_vectored(&mut core, Waker::noop(), &[IoSlice::new(b"one"), IoSlice::new(b"two")]),
            Poll::Ready(Ok(0))
        ));
    }

    #[test]
    fn non_would_block_read_errors_complete_immediately() {
        let mut core = StreamCore::new(ScriptedIo::new(vec![ReadStep::Error(io::ErrorKind::BrokenPipe)], vec![]));
        let mut bytes = [0; 1];
        let mut bytes = ReadBuf::new(&mut bytes);

        let error = poll_read(&mut core, Waker::noop(), &mut bytes).unwrap_ready().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(core.io.read_calls(), 1);
    }

    #[test]
    fn non_would_block_write_errors_complete_immediately() {
        let mut core = StreamCore::new(ScriptedIo::new(vec![], vec![WriteStep::Error(io::ErrorKind::ConnectionReset)]));

        let error = poll_write(&mut core, Waker::noop(), b"x").unwrap_ready().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    }

    #[test]
    fn read_readiness_errors_propagate_without_retrying_io() {
        let readable = ScriptedIo::new(vec![ReadStep::WouldBlock], vec![]);
        readable.readable.fail(io::ErrorKind::BrokenPipe);
        let mut reader = StreamCore::new(readable.clone());
        let mut bytes = [0; 1];
        let mut bytes = ReadBuf::new(&mut bytes);
        let read_error = poll_read(&mut reader, Waker::noop(), &mut bytes).unwrap_ready().unwrap_err();
        assert_eq!(read_error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(readable.read_calls(), 1);
    }

    #[test]
    fn write_readiness_errors_propagate_without_retrying_io() {
        let writable = ScriptedIo::new(vec![], vec![WriteStep::WouldBlock]);
        writable.writable.fail(io::ErrorKind::BrokenPipe);
        let mut writer = StreamCore::new(writable);
        let write_error = poll_write(&mut writer, Waker::noop(), b"x").unwrap_ready().unwrap_err();
        assert_eq!(write_error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn raw_tcp_flush_is_an_immediate_noop() {
        assert!(matches!(StreamCore::<ScriptedIo>::poll_flush(), Poll::Ready(Ok(()))));
    }

    #[test]
    fn dropping_pending_stream_cleans_up_io_and_waiter() {
        let io = ScriptedIo::new(vec![], vec![]);
        let drops = Arc::clone(&io.drops);
        let waiter = Arc::new(WakeCounter::default());
        let mut core = StreamCore::new(io);
        let mut bytes = [0; 1];
        let mut bytes = ReadBuf::new(&mut bytes);

        assert!(poll_read(&mut core, &Waker::from(Arc::clone(&waiter)), &mut bytes).is_pending());
        assert_eq!(Arc::strong_count(&waiter), 2);
        drop(core);

        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(Arc::strong_count(&waiter), 1);
    }

    fn poll_read<I: StreamIo>(core: &mut StreamCore<I>, waker: &Waker, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        core.poll_read(&mut Context::from_waker(waker), buffer.unfilled())
    }

    fn poll_write<I: StreamIo>(core: &mut StreamCore<I>, waker: &Waker, buffer: &[u8]) -> Poll<io::Result<usize>> {
        core.poll_write(&mut Context::from_waker(waker), buffer)
    }

    fn poll_write_vectored<I: StreamIo>(core: &mut StreamCore<I>, waker: &Waker, buffers: &[IoSlice<'_>]) -> Poll<io::Result<usize>> {
        core.poll_write_vectored(&mut Context::from_waker(waker), buffers)
    }

    /// Extends scripted stream polls with deterministic ready-value extraction.
    trait PollReadyExt<T> {
        /// Extracts a ready value and fails the test on `Pending`.
        fn unwrap_ready(self) -> T;
    }

    impl<T> PollReadyExt<T> for Poll<T> {
        fn unwrap_ready(self) -> T {
            match self {
                Self::Ready(value) => value,
                Self::Pending => panic!("expected scripted poll to be ready"),
            }
        }
    }

    /// Scripts endpoint I/O and readiness for stream-core unit tests.
    ///
    /// Tests observe these counters after synchronous polls and drops. The
    /// counters do not publish the mutex-protected scripts or readiness state,
    /// so sequential consistency is conservative and sufficient.
    #[derive(Clone)]
    struct ScriptedIo {
        /// Remaining scripted read results.
        reads: Arc<Mutex<VecDeque<ReadStep>>>,
        /// Remaining scripted write results.
        writes: Arc<Mutex<VecDeque<WriteStep>>>,
        /// Number of read calls made by the stream core.
        read_calls: Arc<AtomicUsize>,
        /// Manual read-readiness notifications.
        readable: Signal,
        /// Manual write-readiness notifications.
        writable: Signal,
        /// Number of endpoint clones dropped.
        drops: Arc<AtomicUsize>,
    }

    impl ScriptedIo {
        fn new(reads: Vec<ReadStep>, writes: Vec<WriteStep>) -> Self {
            Self {
                reads: Arc::new(Mutex::new(reads.into())),
                writes: Arc::new(Mutex::new(writes.into())),
                read_calls: Arc::new(AtomicUsize::new(0)),
                readable: Signal::default(),
                writable: Signal::default(),
                drops: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn read_calls(&self) -> usize {
            // This counter is observed after synchronous polls and is independent
            // of mutex-protected scripts and readiness state, so sequential
            // consistency is conservative and sufficient for the test invariant.
            self.read_calls.load(Ordering::SeqCst)
        }
    }

    impl Drop for ScriptedIo {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    // SAFETY: `Data` writes only into the destination and initializes exactly
    // the returned prefix. Every other return path initializes no bytes.
    unsafe impl StreamIo for ScriptedIo {
        fn read(&mut self, buffer: &mut [MaybeUninit<u8>]) -> io::Result<usize> {
            self.read_calls.fetch_add(1, Ordering::SeqCst);
            let step = self.reads.lock().unwrap().pop_front().unwrap_or(ReadStep::WouldBlock);
            match step {
                ReadStep::Data(data) => {
                    let length = data.len().min(buffer.len());
                    for (destination, source) in buffer.iter_mut().zip(data) {
                        destination.write(source);
                    }
                    Ok(length)
                }
                ReadStep::Eof => Ok(0),
                ReadStep::WouldBlock => Err(io::ErrorKind::WouldBlock.into()),
                ReadStep::Error(kind) => Err(kind.into()),
            }
        }

        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            self.next_write()
        }

        fn write_vectored(&mut self, _buffers: &[IoSlice<'_>]) -> io::Result<usize> {
            self.next_write()
        }

        fn shutdown(&self) -> io::Result<()> {
            Ok(())
        }

        fn poll_read_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.readable.poll_ready(context)
        }

        fn poll_write_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.writable.poll_ready(context)
        }
    }

    impl ScriptedIo {
        fn next_write(&self) -> io::Result<usize> {
            let step = self.writes.lock().unwrap().pop_front().unwrap_or(WriteStep::WouldBlock);
            match step {
                WriteStep::Count(length) => Ok(length),
                WriteStep::WouldBlock => Err(io::ErrorKind::WouldBlock.into()),
                WriteStep::Error(kind) => Err(kind.into()),
            }
        }
    }

    /// Selects the next scripted read result.
    enum ReadStep {
        /// Copies the supplied bytes.
        Data(Vec<u8>),
        /// Reports end of file.
        Eof,
        /// Reports that the endpoint must wait for readiness.
        WouldBlock,
        /// Produces an I/O error.
        Error(io::ErrorKind),
    }

    /// Selects the next scripted write result.
    enum WriteStep {
        /// Reports a byte count.
        Count(usize),
        /// Reports that the endpoint must wait for readiness.
        WouldBlock,
        /// Produces an I/O error.
        Error(io::ErrorKind),
    }

    /// Coordinates manually controlled readiness notifications for test I/O.
    ///
    /// The state mutex couples readiness and error publication with waiter
    /// registration and observation. This prevents a lost wake between a
    /// pending result and waiter installation. The fixture releases the mutex
    /// before calling wakers or dropping displaced wakers, which prevents
    /// re-entrant test code from entering the lock.
    #[derive(Clone, Default)]
    struct Signal {
        /// Mutex-protected readiness, error, and waiter state.
        state: Arc<Mutex<SignalState>>,
    }

    /// Stores one test signal's readiness, error, and registered waiter.
    #[derive(Default)]
    struct SignalState {
        /// Whether the next readiness poll completes immediately.
        ready: bool,
        /// Error returned by the next readiness poll.
        error: Option<io::ErrorKind>,
        /// Latest task to wake when the signal becomes ready.
        waker: Option<Waker>,
    }

    impl Signal {
        fn signal(&self) {
            let waker = {
                let mut state = self.state.lock().unwrap();
                state.ready = true;
                state.waker.take()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        }

        fn fail(&self, error: io::ErrorKind) {
            let waker = {
                let mut state = self.state.lock().unwrap();
                state.ready = true;
                state.error = Some(error);
                state.waker.take()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        }

        fn poll_ready(&self, context: &Context<'_>) -> Poll<io::Result<()>> {
            let waker = context.waker().clone();
            let (ready, error, displaced) = {
                let mut state = self.state.lock().unwrap();
                if take(&mut state.ready) {
                    (true, state.error.take(), None)
                } else if state.waker.as_ref().is_none_or(|existing| !existing.will_wake(&waker)) {
                    (false, None, state.waker.replace(waker))
                } else {
                    (false, None, Some(waker))
                }
            };
            drop(displaced);
            if let Some(error) = error {
                Poll::Ready(Err(error.into()))
            } else if ready {
                Poll::Ready(Ok(()))
            } else {
                Poll::Pending
            }
        }
    }

    /// Counts wake calls in stream-core unit tests.
    ///
    /// Tests observe this counter synchronously or after an inline wake. It
    /// does not publish readiness state, so sequential consistency is
    /// sufficient.
    #[derive(Default)]
    struct WakeCounter {
        /// Wake-call count shared by test references.
        count: AtomicUsize,
    }

    impl WakeCounter {
        fn count(&self) -> usize {
            // Wake counters are observed synchronously or after an inline wake.
            // They do not publish signal state, which is protected separately,
            // so sequential consistency is conservative and sufficient.
            self.count.load(Ordering::SeqCst)
        }
    }

    impl Wake for WakeCounter {
        fn wake(self: Arc<Self>) {
            self.count.fetch_add(1, Ordering::SeqCst);
        }
    }
}
