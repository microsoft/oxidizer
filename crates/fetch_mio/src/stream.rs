// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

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

/// Abstracts the endpoint operations needed by the readiness retry loop.
pub(crate) trait StreamIo: Send + Unpin + 'static {
    /// On success, returns at most `buffer.len()`, initializes that many leading
    /// entries, and does not inspect the buffer's previous contents.
    fn read(&mut self, buffer: &mut [MaybeUninit<u8>]) -> io::Result<usize>;
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize>;
    fn write_vectored(&mut self, buffers: &[IoSlice<'_>]) -> io::Result<usize>;
    fn shutdown(&self) -> io::Result<()>;
    fn poll_read_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>>;
    fn poll_write_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>>;
}

/// A registered TCP stream that implements asynchronous Hyper I/O.
///
/// The stream supports asynchronous reads and writes, vectored writes, and
/// shutdown of the write side. An operation returns
/// [`BrokenPipe`](io::ErrorKind::BrokenPipe) when it needs a registration that
/// the driver has closed.
pub struct MioStream {
    /// Shared read, write, flush, and shutdown loop for the registered socket.
    core: StreamCore<RegisteredIo>,
}

/// Adapts one registered Mio stream to the private `StreamIo` contract.
struct RegisteredIo {
    /// Registration that owns the Mio TCP stream on its assigned Arty worker.
    registration: Registered<TcpStream>,
}

/// Reusable readiness loop shared by production and scripted endpoint streams.
pub(crate) struct StreamCore<I> {
    /// Endpoint operations that perform direct I/O and expose readiness.
    io: I,
}

impl MioStream {
    pub(crate) fn new(registration: Registered<TcpStream>) -> Self {
        Self {
            core: StreamCore::new(RegisteredIo { registration }),
        }
    }

    /// Exposes the configured `TCP_NODELAY` state to socket-option tests.
    #[cfg(test)]
    pub(crate) fn nodelay(&self) -> io::Result<bool> {
        self.core.io.registration.source().map_err(registration_closed)?.nodelay()
    }
}

impl<I> StreamCore<I> {
    pub(crate) fn new(io: I) -> Self {
        Self { io }
    }
}

impl fmt::Debug for MioStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MioStream")
            .field("token", &self.core.io.registration.token())
            .finish_non_exhaustive()
    }
}

impl<I: StreamIo> StreamCore<I> {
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

    pub(crate) fn poll_write(&mut self, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.poll_write_with(cx, |io| io.write(buf))
    }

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

    pub(crate) const fn poll_flush() -> Poll<io::Result<()>> {
        // Raw TCP writes go directly to the socket. There is no user-space buffer to flush.
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(&self) -> Poll<io::Result<()>> {
        Poll::Ready(self.io.shutdown())
    }

    pub(crate) fn poll_write_vectored(&mut self, cx: &mut Context<'_>, bufs: &[IoSlice<'_>]) -> Poll<io::Result<usize>> {
        self.poll_write_with(cx, |io| io.write_vectored(bufs))
    }
}

impl StreamIo for RegisteredIo {
    fn read(&mut self, buffer: &mut [MaybeUninit<u8>]) -> io::Result<usize> {
        let stream = self.registration.source().map_err(registration_closed)?;
        stream.try_io(|| socket2::SockRef::from(stream).recv(buffer))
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

pub(crate) fn registration_closed(error: RegistrationClosed) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, error)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::VecDeque;
    use std::net::{TcpListener, TcpStream as StdTcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::task::{Wake, Waker};

    use arty_io_core::{DriverOptions, DriverRole, IoContext as _};
    use arty_mio::{MioContext, MioDriver, MioOptions};
    use thread_aware::{ThreadAware as _, ThreadBuilder};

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
        let mut buffer = hyper::rt::ReadBuf::new(&mut bytes);

        assert!(poll_read(&mut core, Waker::noop(), buffer.unfilled()).is_pending());
        io.readable.signal();
        assert!(poll_read(&mut core, Waker::noop(), buffer.unfilled()).is_ready());
        assert_eq!(buffer.filled(), b"ok");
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
        let mut buffer = hyper::rt::ReadBuf::new(&mut bytes);

        assert!(poll_read(&mut core, &Waker::from(Arc::clone(&first_read)), buffer.unfilled()).is_pending());
        assert!(poll_read(&mut core, &Waker::from(Arc::clone(&second_read)), buffer.unfilled()).is_pending());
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
        let mut buffer = hyper::rt::ReadBuf::new(&mut bytes);

        assert!(poll_read(&mut core, Waker::noop(), buffer.unfilled()).is_ready());
        assert_eq!(buffer.filled(), b"");
    }

    #[test]
    fn partial_read_advances_only_the_initialized_prefix() {
        let mut core = StreamCore::new(ScriptedIo::new(vec![ReadStep::Data(b"abc".to_vec())], vec![]));
        let mut bytes = [MaybeUninit::uninit(); 5];
        let mut buffer = hyper::rt::ReadBuf::uninit(&mut bytes);

        assert!(poll_read(&mut core, Waker::noop(), buffer.unfilled()).is_ready());
        assert_eq!(buffer.filled(), b"abc");
    }

    #[test]
    fn read_initializes_the_full_hyper_buffer_without_an_intermediate_cap() {
        const LENGTH: usize = 256 * 1_024;

        let expected = (0_u8..=u8::MAX).cycle().take(LENGTH).collect::<Vec<_>>();
        let mut core = StreamCore::new(ScriptedIo::new(vec![ReadStep::Data(expected.clone())], vec![]));
        let mut bytes = vec![MaybeUninit::uninit(); LENGTH];
        let mut buffer = hyper::rt::ReadBuf::uninit(&mut bytes);

        assert!(poll_read(&mut core, Waker::noop(), buffer.unfilled()).is_ready());
        assert_eq!(buffer.filled(), expected);
        assert_eq!(core.io.read_calls(), 1);
    }

    #[test]
    fn full_hyper_buffer_skips_io_and_readiness() {
        let io = ScriptedIo::new(vec![ReadStep::Data(b"unused".to_vec())], vec![]);
        let mut core = StreamCore::new(io.clone());
        let mut bytes = [];
        let mut buffer = hyper::rt::ReadBuf::new(&mut bytes);

        assert!(poll_read(&mut core, Waker::noop(), buffer.unfilled()).is_ready());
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
        let mut buffer = hyper::rt::ReadBuf::new(&mut bytes);

        let error = poll_read(&mut core, Waker::noop(), buffer.unfilled()).unwrap_ready().unwrap_err();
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
        let mut buffer = hyper::rt::ReadBuf::new(&mut bytes);
        let read_error = poll_read(&mut reader, Waker::noop(), buffer.unfilled()).unwrap_ready().unwrap_err();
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

    #[arty::test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    async fn read_rearms_readiness_after_draining_socket(context: arty::task::Context) {
        let (source, mut peer) = connected_mio_stream();
        let io_context = context.io().context::<MioContext>(&MioOptions::default());
        let registration = io_context.register(source, mio::Interest::READABLE).unwrap();
        let mut stream = MioStream::new(registration);
        let (wake_sender, wake_receiver) = mpsc::channel();

        std::future::poll_fn(|cx| {
            let waker = Waker::from(Arc::new(WakeForwarder {
                sender: wake_sender.clone(),
                inner: cx.waker().clone(),
            }));
            let mut first = [0];
            let mut first_buffer = hyper::rt::ReadBuf::new(&mut first);
            assert!(
                Pin::new(&mut stream)
                    .poll_read(&mut Context::from_waker(&waker), first_buffer.unfilled())
                    .is_pending()
            );
            Poll::Ready(())
        })
        .await;
        peer.write_all(b"a").unwrap();
        tick::FutureExt::timeout(
            std::future::poll_fn(|_| match wake_receiver.try_recv() {
                Ok(()) => Poll::Ready(()),
                Err(mpsc::TryRecvError::Empty) => Poll::Pending,
                Err(mpsc::TryRecvError::Disconnected) => panic!("wake sender disconnected"),
            }),
            context.clock(),
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();
        let mut first = [0];
        let mut first_buffer = hyper::rt::ReadBuf::new(&mut first);
        Pin::new(&mut stream)
            .poll_read(&mut Context::from_waker(Waker::noop()), first_buffer.unfilled())
            .unwrap_ready()
            .unwrap();
        assert_eq!(first_buffer.filled(), b"a");

        std::future::poll_fn(|cx| {
            let waker = Waker::from(Arc::new(WakeForwarder {
                sender: wake_sender.clone(),
                inner: cx.waker().clone(),
            }));
            let mut waiting = [0];
            let mut waiting_buffer = hyper::rt::ReadBuf::new(&mut waiting);
            assert!(
                Pin::new(&mut stream)
                    .poll_read(&mut Context::from_waker(&waker), waiting_buffer.unfilled())
                    .is_pending()
            );
            Poll::Ready(())
        })
        .await;
        peer.write_all(b"b").unwrap();
        tick::FutureExt::timeout(
            std::future::poll_fn(|_| match wake_receiver.try_recv() {
                Ok(()) => Poll::Ready(()),
                Err(mpsc::TryRecvError::Empty) => Poll::Pending,
                Err(mpsc::TryRecvError::Disconnected) => panic!("wake sender disconnected"),
            }),
            context.clock(),
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();
        let mut second = [0];
        let mut second_buffer = hyper::rt::ReadBuf::new(&mut second);
        Pin::new(&mut stream)
            .poll_read(&mut Context::from_waker(Waker::noop()), second_buffer.unfilled())
            .unwrap_ready()
            .unwrap();
        assert_eq!(second_buffer.filled(), b"b");
    }

    #[arty::test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    async fn mio_stream_supports_writes_shutdown_and_vectored_io(context: arty::task::Context) {
        let (source, mut peer) = connected_mio_stream();
        let context = context.io().context::<MioContext>(&MioOptions::default());
        let registration = context.register(source, mio::Interest::READABLE | mio::Interest::WRITABLE).unwrap();
        let mut stream = MioStream::new(registration);

        assert!(format!("{stream:?}").contains("MioStream"));
        assert!(Pin::new(&stream).is_write_vectored());
        let first_payload = b"first";
        let mut first_written = 0;
        std::future::poll_fn(|cx| {
            loop {
                let result = Pin::new(&mut stream).poll_write(cx, &first_payload[first_written..]);
                match result {
                    Poll::Ready(Ok(length)) => {
                        assert!(length > 0, "a nonempty stream write must make progress");
                        first_written += length;
                        if first_written == first_payload.len() {
                            return Poll::Ready(Ok(()));
                        }
                    }
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                    Poll::Pending => return Poll::Pending,
                }
            }
        })
        .await
        .unwrap();
        let second_payload = b"second-part";
        let mut second_written = 0;
        std::future::poll_fn(|cx| {
            loop {
                let buffers = if second_written < 6 {
                    vec![IoSlice::new(&second_payload[second_written..6]), IoSlice::new(&second_payload[6..])]
                } else {
                    vec![IoSlice::new(&second_payload[second_written..])]
                };
                match Pin::new(&mut stream).poll_write_vectored(cx, &buffers) {
                    Poll::Ready(Ok(length)) => {
                        assert!(length > 0, "a nonempty vectored stream write must make progress");
                        second_written += length;
                        if second_written == second_payload.len() {
                            return Poll::Ready(Ok(()));
                        }
                    }
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                    Poll::Pending => return Poll::Pending,
                }
            }
        })
        .await
        .unwrap();
        Pin::new(&mut stream)
            .poll_shutdown(&mut Context::from_waker(Waker::noop()))
            .unwrap_ready()
            .unwrap();
        peer.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut received = Vec::new();
        io::Read::read_to_end(&mut peer, &mut received).unwrap();
        assert_eq!(received, b"firstsecond-part");

        peer.write_all(b"read").unwrap();
        let mut read = [0; 4];
        let mut read_length = 0;
        std::future::poll_fn(|cx| {
            loop {
                let mut read_buffer = hyper::rt::ReadBuf::new(&mut read[read_length..]);
                match Pin::new(&mut stream).poll_read(cx, read_buffer.unfilled()) {
                    Poll::Ready(Ok(())) => {
                        let length = read_buffer.filled().len();
                        assert!(length > 0, "a connected stream read must make progress");
                        read_length += length;
                        if read_length == read.len() {
                            return Poll::Ready(Ok(()));
                        }
                    }
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                    Poll::Pending => return Poll::Pending,
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(&read, b"read");
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn closed_registration_propagates_through_all_stream_operations() {
        let (context, driver) = manual_driver();
        let (source, _peer) = connected_mio_stream();
        let registration = context.register(source, mio::Interest::READABLE | mio::Interest::WRITABLE).unwrap();
        let mut stream = MioStream::new(registration);
        arty_io_core::Driver::shutdown(driver).unwrap();
        let mut bytes = [0; 1];
        let mut read_buffer = hyper::rt::ReadBuf::new(&mut bytes);

        assert_closed_stream_error(
            &Pin::new(&mut stream)
                .poll_read(&mut Context::from_waker(Waker::noop()), read_buffer.unfilled())
                .unwrap_ready()
                .unwrap_err(),
        );
        assert_closed_stream_error(
            &Pin::new(&mut stream)
                .poll_write(&mut Context::from_waker(Waker::noop()), b"x")
                .unwrap_ready()
                .unwrap_err(),
        );
        assert_closed_stream_error(
            &Pin::new(&mut stream)
                .poll_write_vectored(&mut Context::from_waker(Waker::noop()), &[IoSlice::new(b"x")])
                .unwrap_ready()
                .unwrap_err(),
        );
        assert_closed_stream_error(
            &Pin::new(&mut stream)
                .poll_shutdown(&mut Context::from_waker(Waker::noop()))
                .unwrap_ready()
                .unwrap_err(),
        );
        assert_closed_stream_error(
            &stream
                .core
                .io
                .poll_read_ready(&mut Context::from_waker(Waker::noop()))
                .unwrap_ready()
                .unwrap_err(),
        );
        assert_closed_stream_error(
            &stream
                .core
                .io
                .poll_write_ready(&mut Context::from_waker(Waker::noop()))
                .unwrap_ready()
                .unwrap_err(),
        );
    }

    #[test]
    fn dropping_pending_stream_cleans_up_io_and_waiter() {
        let io = ScriptedIo::new(vec![], vec![]);
        let drops = Arc::clone(&io.drops);
        let waiter = Arc::new(WakeCounter::default());
        let mut core = StreamCore::new(io);
        let mut bytes = [0; 1];
        let mut buffer = hyper::rt::ReadBuf::new(&mut bytes);

        assert!(poll_read(&mut core, &Waker::from(Arc::clone(&waiter)), buffer.unfilled()).is_pending());
        assert_eq!(Arc::strong_count(&waiter), 2);
        drop(core);

        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(Arc::strong_count(&waiter), 1);
    }

    fn poll_read<I: StreamIo>(core: &mut StreamCore<I>, waker: &Waker, buffer: ReadBufCursor<'_>) -> Poll<io::Result<()>> {
        core.poll_read(&mut Context::from_waker(waker), buffer)
    }

    fn poll_write<I: StreamIo>(core: &mut StreamCore<I>, waker: &Waker, buffer: &[u8]) -> Poll<io::Result<usize>> {
        core.poll_write(&mut Context::from_waker(waker), buffer)
    }

    fn poll_write_vectored<I: StreamIo>(core: &mut StreamCore<I>, waker: &Waker, buffers: &[IoSlice<'_>]) -> Poll<io::Result<usize>> {
        core.poll_write_vectored(&mut Context::from_waker(waker), buffers)
    }

    fn assert_closed_stream_error(error: &io::Error) {
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(error.get_ref().unwrap().downcast_ref::<RegistrationClosed>().is_some());
    }

    fn connected_mio_stream() -> (TcpStream, StdTcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = StdTcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream.set_nonblocking(true).unwrap();
        (TcpStream::from_std(stream), peer)
    }

    fn manual_driver() -> (MioContext, MioDriver) {
        let mut context = MioContext::new(MioOptions::default());
        let worker = ThreadBuilder::default().build(std::thread::current().id());
        context.relocate(None, &worker);
        let driver = context
            .driver(DriverOptions::new(worker, Waker::noop().clone(), DriverRole::Primary))
            .unwrap();
        (context, driver)
    }

    /// Extracts ready values from futures and stream polls in deterministic tests.
    trait PollReadyExt<T> {
        /// Returns the ready value or fails the test after a pending poll.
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

    /// Supplies deterministic I/O results to stream-core unit tests.
    #[derive(Clone)]
    struct ScriptedIo {
        /// Holds the remaining scripted read results.
        reads: Arc<Mutex<VecDeque<ReadStep>>>,
        /// Holds the remaining scripted write results.
        writes: Arc<Mutex<VecDeque<WriteStep>>>,
        /// Counts read calls so tests can detect repeated polling.
        read_calls: Arc<AtomicUsize>,
        /// Controls readiness notifications for reads.
        readable: Signal,
        /// Controls readiness notifications for writes.
        writable: Signal,
        /// Counts dropped clones to test cleanup behavior.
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
            self.read_calls.load(Ordering::SeqCst)
        }
    }

    impl Drop for ScriptedIo {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl StreamIo for ScriptedIo {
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

    /// Defines the next result returned by a scripted read.
    enum ReadStep {
        /// Copies the supplied bytes into the destination.
        Data(Vec<u8>),
        /// Reports that the stream reached end of file.
        Eof,
        /// Reports that the read must wait for readiness.
        WouldBlock,
        /// Completes the read with an I/O error.
        Error(io::ErrorKind),
    }

    /// Defines the next result returned by a scripted write.
    enum WriteStep {
        /// Reports the supplied number of written bytes.
        Count(usize),
        /// Reports that the write must wait for readiness.
        WouldBlock,
        /// Completes the write with an I/O error.
        Error(io::ErrorKind),
    }

    /// Provides a manually controlled readiness notification shared by test I/O.
    #[derive(Clone, Default)]
    struct Signal {
        /// Stores readiness and the task that waits for it.
        state: Arc<Mutex<SignalState>>,
    }

    /// Holds one test signal's readiness and registered waiter.
    #[derive(Default)]
    struct SignalState {
        /// Stores whether the next readiness poll completes immediately.
        ready: bool,
        /// Stores an error returned by the next readiness poll.
        error: Option<io::ErrorKind>,
        /// Stores the task to wake when the signal becomes ready.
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
                if std::mem::take(&mut state.ready) {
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

    /// Counts wake calls made by stream-core unit tests.
    #[derive(Default)]
    struct WakeCounter {
        /// Stores wake calls across shared references to the counter.
        count: AtomicUsize,
    }

    impl WakeCounter {
        fn count(&self) -> usize {
            self.count.load(Ordering::SeqCst)
        }
    }

    impl Wake for WakeCounter {
        fn wake(self: Arc<Self>) {
            self.count.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Records a wake and forwards it to the task that waits for readiness.
    struct WakeForwarder {
        /// Receives wake notifications for the regression assertion.
        sender: mpsc::Sender<()>,
        /// Wakes the task that waits for the next readiness notification.
        inner: Waker,
    }

    impl Wake for WakeForwarder {
        fn wake(self: Arc<Self>) {
            _ = self.sender.send(());
            self.inner.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            _ = self.sender.send(());
            self.inner.wake_by_ref();
        }
    }
}
