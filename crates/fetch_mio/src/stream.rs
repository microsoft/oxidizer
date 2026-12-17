// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::fmt;
use std::io::{self, IoSlice, Write as _};
use std::mem::MaybeUninit;
use std::net::Shutdown;
use std::pin::Pin;
use std::task::{Context, Poll};

use arty_mio::{ReadinessError, Registered, RegistrationClosed};
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper_util::client::legacy::connect::{Connected, Connection};
use mio::net::TcpStream;
use socket2::SockRef;

/// Defines endpoint I/O used by the stream bridge.
///
/// Ref: `docs/implementation.md`, "Stream readiness loop, closure mapping, and buffer safety".
///
/// # Safety
///
/// `read` must preserve bytes initialized before entry. On `Ok(length)`,
/// `length` must not exceed `buffer.len()`, and the first `length` bytes must be
/// initialized.
pub(crate) unsafe trait StreamIo: Send + Unpin + 'static {
    /// Performs one nonblocking read.
    fn read(&mut self, buffer: &mut [MaybeUninit<u8>]) -> io::Result<usize>;
    /// Performs one nonblocking scalar write.
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize>;
    /// Performs one nonblocking vectored write.
    fn write_vectored(&mut self, buffers: &[IoSlice<'_>]) -> io::Result<usize>;
    /// Shuts down endpoint writing.
    fn shutdown(&self) -> io::Result<()>;
    /// Polls read readiness.
    fn poll_read_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>>;
    /// Polls write readiness.
    fn poll_write_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>>;
}

/// Bridges an Arty Mio TCP registration to Hyper's asynchronous I/O.
///
/// The stream implements [`Read`](https://docs.rs/hyper/latest/hyper/rt/trait.Read.html),
/// [`Write`](https://docs.rs/hyper/latest/hyper/rt/trait.Write.html) (including
/// vectored writes), and
/// [`Connection`](https://docs.rs/hyper-util/latest/hyper_util/client/legacy/connect/trait.Connection.html).
/// It keeps the registration selected by
/// [`MioConnector`](crate::MioConnector) for its lifetime.
///
/// Callers handle partial reads and writes. Flush completes immediately because
/// raw TCP writes have no user-space output buffer. Shutdown closes the write
/// half.
///
/// Readiness is only a hint, and each direction is tracked independently. If an
/// operation borrows a closed registration, it reports
/// [`io::ErrorKind::BrokenPipe`] with `RegistrationClosed` as its inner error
/// ([`io::Error::get_ref`]). A readiness wait on a closed registration reports
/// [`io::ErrorKind::BrokenPipe`] with `ReadinessError` as its inner error
/// (retaining `RegistrationClosed` in its source chain). Flush and
/// zero-capacity reads do not need registration state.
pub struct MioStream {
    /// Drives the registered socket.
    core: StreamCore<RegisteredIo>,
}

impl MioStream {
    /// Wraps a connected registration.
    pub(crate) fn new(registration: Registered<TcpStream>) -> Self {
        Self {
            core: StreamCore::new(RegisteredIo { registration }),
        }
    }

    /// Exposes the socket for option verification.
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
            .field("registration", &self.core.io.registration)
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

/// Adapts a registered TCP socket to `StreamIo`.
///
/// Reads use caller-owned `ReadBufCursor` storage without filling unused
/// capacity. Ref: `docs/implementation.md`, "Reading directly into
/// `ReadBufCursor`".
struct RegisteredIo {
    /// Owns the worker-bound TCP registration.
    registration: Registered<TcpStream>,
}

/// Bridges endpoint I/O through an eager readiness loop.
///
/// Ref: `docs/implementation.md`, "Stream readiness loop, closure mapping, and buffer safety".
pub(crate) struct StreamCore<I> {
    /// Performs endpoint I/O and readiness polling.
    io: I,
}

impl<I> StreamCore<I> {
    /// Wraps an endpoint in the readiness loop.
    pub(crate) fn new(io: I) -> Self {
        Self { io }
    }
}

impl<I: StreamIo> StreamCore<I> {
    /// Retries a blocked read after read readiness.
    ///
    /// A zero-capacity destination completes without endpoint access.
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

    /// Retries a blocked scalar write after write readiness.
    pub(crate) fn poll_write(&mut self, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.poll_write_with(cx, |io| io.write(buf))
    }

    /// Runs an injected write through the readiness loop.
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

    /// Completes a raw TCP flush immediately.
    pub(crate) const fn poll_flush() -> Poll<io::Result<()>> {
        // Raw TCP writes go directly to the socket. There is no user-space buffer to flush.
        Poll::Ready(Ok(()))
    }

    /// Shuts down endpoint writing.
    fn poll_shutdown(&self) -> Poll<io::Result<()>> {
        Poll::Ready(self.io.shutdown())
    }

    /// Retries a blocked vectored write after write readiness.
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
            .map(|result| result.map_err(readiness_error))
    }

    fn poll_write_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.registration
            .poll_write_ready(context)
            .map(|result| result.map_err(readiness_error))
    }
}

/// Maps a Mio readiness failure to `BrokenPipe`.
///
/// The mapped error retains the readiness failure and its source chain. Ref:
/// `docs/implementation.md`, "Stream readiness loop, closure mapping, and
/// buffer safety".
pub(crate) fn readiness_error(error: ReadinessError) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, error)
}

/// Maps a closed Mio registration to `BrokenPipe`.
///
/// The mapped error retains `RegistrationClosed` as its inner error
/// (`io::Error::get_ref`). Ref: `docs/implementation.md`, "Stream readiness
/// loop, closure mapping, and buffer safety".
pub(crate) fn registration_closed(error: RegistrationClosed) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, error)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::VecDeque;
    use std::mem::take;
    use std::net::{TcpListener, TcpStream as StdTcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Wake, Waker};

    use arty_io_core::{DriverOptions, DriverRole, IoContext};
    use arty_mio::{MioContext, MioOptions};
    use hyper::rt::ReadBuf;
    use thread_aware::{ThreadAware as _, ThreadBuilder};

    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn debug_output_identifies_stream_and_registration() {
        let (context, _driver) = manual_driver();
        let (source, _peer) = connected_mio_stream();
        let stream = MioStream::new(context.register(source, mio::Interest::READABLE).unwrap());

        let output = format!("{stream:?}");

        assert!(output.contains("MioStream"));
        assert!(output.contains("registration"));
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn registered_io_write_readiness_maps_driver_shutdown_to_broken_pipe() {
        let (context, driver) = manual_driver();
        let (source, _peer) = connected_mio_stream();
        let io = RegisteredIo {
            registration: context.register(source, mio::Interest::WRITABLE).unwrap(),
        };
        let mut context = Context::from_waker(Waker::noop());

        // A live connected socket may report ready immediately or wait for the
        // driver; either outcome proves the readiness call reached Mio.
        assert!(matches!(io.poll_write_ready(&mut context), Poll::Pending | Poll::Ready(Ok(()))));

        arty_io_core::Driver::shutdown(driver).unwrap();
        let error = io.poll_write_ready(&mut context).unwrap_ready().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(error.get_ref().unwrap().downcast_ref::<arty_mio::ReadinessError>().is_some());
        let readiness_error = error.get_ref().unwrap().downcast_ref::<arty_mio::ReadinessError>().unwrap();
        assert!(
            std::error::Error::source(readiness_error)
                .unwrap()
                .downcast_ref::<arty_mio::RegistrationClosed>()
                .is_some()
        );
    }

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

    /// Creates a registered-socket fixture with a live loopback peer.
    fn connected_mio_stream() -> (TcpStream, StdTcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = StdTcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream.set_nonblocking(true).unwrap();
        (TcpStream::from_std(stream), peer)
    }

    /// Creates a same-thread Mio context whose driver can be shut down directly.
    fn manual_driver() -> (MioContext, <MioContext as IoContext>::Driver) {
        let mut context = MioContext::new(MioOptions::default());
        let worker = ThreadBuilder::default().build(std::thread::current().id());
        context.relocate(None, &worker);
        let driver = context
            .driver(DriverOptions::new(worker, Waker::noop().clone(), DriverRole::Primary))
            .unwrap();
        (context, driver)
    }

    /// Extracts values from scripted polls.
    trait PollReadyExt<T> {
        /// Fails the test if the poll remains pending.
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

    /// Scripts endpoint I/O for stream-core tests.
    ///
    /// Counters support same-thread observations after synchronous polls.
    #[derive(Clone)]
    struct ScriptedIo {
        /// Queued read results.
        reads: Arc<Mutex<VecDeque<ReadStep>>>,
        /// Queued write results.
        writes: Arc<Mutex<VecDeque<WriteStep>>>,
        /// Read call count.
        read_calls: Arc<AtomicUsize>,
        /// Read readiness control.
        readable: Signal,
        /// Write readiness control.
        writable: Signal,
        /// Endpoint drop count.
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

    /// Selects one scripted read result.
    enum ReadStep {
        /// Supplies bytes.
        Data(Vec<u8>),
        /// Reports EOF.
        Eof,
        /// Requires another readiness wait.
        WouldBlock,
        /// Produces an error.
        Error(io::ErrorKind),
    }

    /// Selects one scripted write result.
    enum WriteStep {
        /// Reports a written byte count.
        Count(usize),
        /// Requires another readiness wait.
        WouldBlock,
        /// Produces an error.
        Error(io::ErrorKind),
    }

    /// Coordinates controlled readiness notifications.
    ///
    /// The mutex keeps readiness, errors, and waiter replacement in one state
    /// transition. Wakers run outside the lock.
    #[derive(Clone, Default)]
    struct Signal {
        /// Protected signal state.
        state: Arc<Mutex<SignalState>>,
    }

    /// Stores one controlled readiness signal.
    #[derive(Default)]
    struct SignalState {
        /// Whether the next poll completes.
        ready: bool,
        /// Error for the next poll.
        error: Option<io::ErrorKind>,
        /// Task to wake when readiness changes.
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

    /// Counts wake calls in stream-core tests.
    ///
    /// Observations happen after synchronous or inline wake calls.
    #[derive(Default)]
    struct WakeCounter {
        /// Shared wake-call count.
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
