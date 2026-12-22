// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(
    all(test, feature = "private-test-util"),
    expect(
        clippy::allow_attributes,
        reason = "stream source is also compiled by harness-free benchmarks with different test-import lints"
    )
)]
#![cfg_attr(
    not(feature = "private-test-util"),
    expect(
        unreachable_pub,
        reason = "the benchmark feature re-exports the stream seam while normal builds keep it private"
    )
)]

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

/// Bridges an `arty_mio` TCP registration to Hyper's asynchronous I/O.
///
/// The connector returns this raw, unencrypted TCP stream. It implements
/// [`Read`](https://docs.rs/hyper/latest/hyper/rt/trait.Read.html),
/// [`Write`](https://docs.rs/hyper/latest/hyper/rt/trait.Write.html) (including
/// vectored writes), and
/// [`Connection`](https://docs.rs/hyper-util/latest/hyper_util/client/legacy/connect/trait.Connection.html).
/// The connector registers the socket with the Mio driver to which its
/// [`MioConnector`](crate::MioConnector) was bound at registration time. Moving
/// the connector without relocation does not rebind it, and moving the
/// `MioStream` value does not migrate the socket registration. Relocating the
/// connector through `ThreadAware::relocate` rebinds it for future socket
/// registrations.
///
/// An operation that consults registration state returns
/// `io::ErrorKind::BrokenPipe` when the registration is closed. Operations such
/// as flushes or zero-capacity reads can complete without consulting that
/// state.
///
/// A successful `poll_shutdown` closes the local write half with
/// `Shutdown::Write` without shutting down the read half. Subsequent reads may
/// return pending data, EOF, or an error according to the peer and socket state.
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

/// Bridges endpoint I/O through an eager readiness loop.
///
/// Ref: `docs/implementation.md`, "Stream readiness loop, closure mapping, and buffer safety".
pub struct StreamCore<I> {
    /// Performs endpoint I/O and readiness polling.
    io: I,
}

impl<I> fmt::Debug for StreamCore<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

impl<I> StreamCore<I> {
    /// Wraps an endpoint in the readiness loop.
    pub fn new(io: I) -> Self {
        Self { io }
    }
}

impl<I: StreamIo> StreamCore<I> {
    /// Retries a blocked read after read readiness.
    ///
    /// A zero-capacity destination completes without endpoint access.
    pub fn poll_read(&mut self, cx: &mut Context<'_>, mut buf: ReadBufCursor<'_>) -> Poll<io::Result<()>> {
        loop {
            if buf.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }

            // SAFETY: `StreamIo::read` cannot deinitialize initialized entries
            // and its safety contract permits writing into this writable slice.
            let result = self.io.read(unsafe { buf.as_mut() });

            match result {
                Ok(length) => {
                    // SAFETY: `StreamIo::read` guarantees that `length` is in
                    // bounds and the first `length` entries are initialized.
                    unsafe {
                        buf.advance(length);
                    }
                    return Poll::Ready(Ok(()));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    debug_assert_eq!(error.kind(), io::ErrorKind::Interrupted);
                    continue;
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
    pub fn poll_write(&mut self, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.poll_write_with(cx, |io| io.write(buf))
    }

    /// Runs an injected write through the readiness loop.
    fn poll_write_with(&mut self, cx: &mut Context<'_>, mut write: impl FnMut(&mut I) -> io::Result<usize>) -> Poll<io::Result<usize>> {
        loop {
            match write(&mut self.io) {
                Ok(length) => return Poll::Ready(Ok(length)),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    debug_assert_eq!(error.kind(), io::ErrorKind::Interrupted);
                    continue;
                }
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
    pub const fn poll_flush() -> Poll<io::Result<()>> {
        // Raw TCP writes go directly to the socket. There is no user-space buffer to flush.
        Poll::Ready(Ok(()))
    }

    /// Shuts down endpoint writing.
    fn poll_shutdown(&self) -> Poll<io::Result<()>> {
        loop {
            match self.io.shutdown() {
                Ok(()) => return Poll::Ready(Ok(())),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    debug_assert_eq!(error.kind(), io::ErrorKind::Interrupted);
                    // #[gamma::skip(loop.delete_continue, reason = "This final arm statement naturally reaches the next iteration; deleting it preserves the immediate retry.")]
                    #[expect(
                        clippy::needless_continue,
                        reason = "the explicit retry arm documents and tests interruption behavior"
                    )]
                    continue;
                }
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
    }

    /// Retries a blocked vectored write after write readiness.
    pub fn poll_write_vectored(&mut self, cx: &mut Context<'_>, bufs: &[IoSlice<'_>]) -> Poll<io::Result<usize>> {
        self.poll_write_with(cx, |io| io.write_vectored(bufs))
    }
}

/// Defines endpoint I/O used by the stream bridge.
///
/// Ref: `docs/implementation.md`, "Stream readiness loop, closure mapping, and buffer safety".
///
/// # Safety
///
/// `read` may overwrite values in `buffer`, but it must not deinitialize any
/// slot that was initialized on entry on any return path. On `Ok(length)`,
/// `length` must not exceed `buffer.len()`, and the first `length` entries must
/// be initialized.
pub unsafe trait StreamIo: Send + Unpin + 'static {
    /// Performs one nonblocking read.
    ///
    /// # Errors
    ///
    /// Returns endpoint I/O errors, including `WouldBlock`.
    fn read(&mut self, buffer: &mut [MaybeUninit<u8>]) -> io::Result<usize>;
    /// Performs one nonblocking scalar write.
    ///
    /// # Errors
    ///
    /// Returns endpoint I/O errors, including `WouldBlock`.
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize>;
    /// Performs one nonblocking vectored write.
    ///
    /// # Errors
    ///
    /// Returns endpoint I/O errors, including `WouldBlock`.
    fn write_vectored(&mut self, buffers: &[IoSlice<'_>]) -> io::Result<usize>;
    /// Shuts down endpoint writing.
    ///
    /// # Errors
    ///
    /// Returns endpoint I/O errors.
    fn shutdown(&self) -> io::Result<()>;
    /// Polls read readiness.
    fn poll_read_ready(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>>;
    /// Polls write readiness.
    fn poll_write_ready(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>>;
}

/// Adapts a registered Mio source to `StreamIo`; production uses TCP.
///
/// Reads use caller-owned `ReadBufCursor` storage without filling unused
/// capacity. Ref: `docs/implementation.md`, "Reading directly into
/// `ReadBufCursor`".
struct RegisteredIo<S = TcpStream>
where
    S: mio::event::Source + Send + 'static,
{
    /// Owns the worker-bound source registration.
    registration: Registered<S>,
}

impl<S> RegisteredIo<S>
where
    S: mio::event::Source + Send + 'static,
{
    /// Maps read readiness failure to the connector's closed-registration error.
    fn poll_read_ready_inner(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.registration
            .poll_read_ready(context)
            .map(|result| result.map_err(registration_closed))
    }

    /// Maps write readiness failure to the connector's closed-registration error.
    fn poll_write_ready_inner(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.registration
            .poll_write_ready(context)
            .map(|result| result.map_err(registration_closed))
    }
}

// SAFETY: `SockRef::recv` may overwrite initialized values in `buffer` but never
// deinitializes a slot. It initializes the returned prefix, reports no more
// bytes than `buffer.len()`, and does not deinitialize slots on error.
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

    fn poll_read_ready(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_read_ready_inner(context)
    }

    fn poll_write_ready(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_write_ready_inner(context)
    }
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
    use std::mem::replace;
    use std::net::{TcpListener, TcpStream as StdTcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Wake, Waker};

    #[cfg(feature = "private-test-util")]
    #[allow(
        unused_imports,
        reason = "harness-free benchmarks lint the reused stream source without retaining test function bodies"
    )]
    use fetch_mio::testing::manual_driver;
    use hyper::rt::ReadBuf;

    use super::*;
    #[cfg(not(feature = "private-test-util"))]
    use crate::testing::manual_driver;

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn registered_io_write_readiness_maps_driver_shutdown_to_broken_pipe() {
        use mio::Interest;

        let (context, driver) = manual_driver();
        let mut io = RegisteredIo {
            registration: context.register(FakeSource, Interest::WRITABLE).unwrap(),
        };
        let mut context = Context::from_waker(Waker::noop());

        assert!(io.poll_write_ready_inner(&mut context).is_pending());

        arty_io_core::Driver::shutdown(driver).unwrap();
        let error = io.poll_write_ready_inner(&mut context).unwrap_ready().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn registered_io_trait_write_readiness_maps_driver_shutdown_to_broken_pipe() {
        let (context, driver) = manual_driver();
        let (source, _peer) = connected_mio_stream();
        let mut io = RegisteredIo {
            registration: context.register(source, mio::Interest::WRITABLE).unwrap(),
        };
        let mut context = Context::from_waker(Waker::noop());

        assert!(StreamIo::poll_write_ready(&mut io, &mut context).is_pending());

        arty_io_core::Driver::shutdown(driver).unwrap();
        let error = StreamIo::poll_write_ready(&mut io, &mut context).unwrap_ready().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn registered_io_read_readiness_maps_driver_shutdown_to_broken_pipe() {
        use mio::Interest;

        let (context, driver) = manual_driver();
        let mut io = RegisteredIo {
            registration: context.register(FakeSource, Interest::READABLE).unwrap(),
        };
        let mut context = Context::from_waker(Waker::noop());

        drop(driver);
        let error = io.poll_read_ready_inner(&mut context).unwrap_ready().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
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
    fn stream_core_debug_representation_is_nonempty() {
        let core = StreamCore::new(ScriptedIo::new(Vec::new(), Vec::new()));

        assert!(!format!("{core:?}").is_empty());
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
    fn interrupted_read_retries_without_waiting_for_readiness() {
        let io = ScriptedIo::new(
            vec![ReadStep::Error(io::ErrorKind::Interrupted), ReadStep::Data(b"x".to_vec())],
            vec![],
        );
        let mut core = StreamCore::new(io.clone());
        let mut bytes = [0; 1];
        let mut bytes = ReadBuf::new(&mut bytes);

        assert!(poll_read(&mut core, Waker::noop(), &mut bytes).is_ready());
        assert_eq!(bytes.filled(), b"x");
        assert_eq!(io.read_calls(), 2);
    }

    #[test]
    fn interrupted_scalar_write_retries_without_waiting_for_write_readiness() {
        let mut core = StreamCore::new(ScriptedIo::new(
            vec![],
            vec![WriteStep::Error(io::ErrorKind::Interrupted), WriteStep::Count(1)],
        ));

        assert!(matches!(poll_write(&mut core, Waker::noop(), b"x"), Poll::Ready(Ok(1))));
    }

    #[test]
    fn interrupted_vectored_write_retries_without_waiting_for_write_readiness() {
        let mut core = StreamCore::new(ScriptedIo::new(
            vec![],
            vec![WriteStep::Error(io::ErrorKind::Interrupted), WriteStep::Count(2)],
        ));

        assert!(matches!(
            poll_write_vectored(&mut core, Waker::noop(), &[IoSlice::new(b"x"), IoSlice::new(b"y")]),
            Poll::Ready(Ok(2))
        ));
    }

    #[test]
    fn interrupted_shutdown_retries_immediately() {
        let io = ScriptedIo::new(vec![], vec![]).shutdowns(vec![ShutdownStep::Error(io::ErrorKind::Interrupted), ShutdownStep::Success]);
        let core = StreamCore::new(io.clone());

        assert!(matches!(core.poll_shutdown(), Poll::Ready(Ok(()))));
        assert_eq!(io.shutdown_calls(), 2);
    }

    #[test]
    fn read_and_write_would_block_forward_wakers_to_matching_direction() {
        let io = ReadinessRecordingIo::default();
        let mut core = StreamCore::new(io.clone());
        let read_target = Arc::new(CountingWake::default());
        let write_target = Arc::new(CountingWake::default());
        let read_waker = Waker::from(Arc::clone(&read_target));
        let write_waker = Waker::from(Arc::clone(&write_target));
        let mut bytes = [0; 1];
        let mut bytes = ReadBuf::new(&mut bytes);

        assert!(poll_read(&mut core, &read_waker, &mut bytes).is_pending());
        {
            let calls = io.calls.lock().unwrap();
            assert_eq!(calls.reads.len(), 1);
            assert!(calls.writes.is_empty());
            calls.reads[0].wake_by_ref();
        }
        assert_eq!(read_target.count(), 1);
        assert_eq!(write_target.count(), 0);

        assert!(poll_write(&mut core, &write_waker, b"x").is_pending());
        let calls = io.calls.lock().unwrap();
        assert_eq!(calls.reads.len(), 1);
        assert_eq!(calls.writes.len(), 1);
        calls.writes[0].wake_by_ref();
        assert_eq!(read_target.count(), 1);
        assert_eq!(write_target.count(), 1);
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

        // A non-power-of-two period and a one-byte chunk offset keep the
        // partial results distinguishable.
        let expected = (0..LENGTH)
            .map(|index| u8::try_from((index % 251) + index / CHUNK_LENGTH).unwrap())
            .collect::<Vec<_>>();
        let mut core = StreamCore::new(ScriptedIo::new(
            vec![
                ReadStep::Data(expected[..CHUNK_LENGTH].to_vec()),
                ReadStep::Data(expected[CHUNK_LENGTH..].to_vec()),
            ],
            vec![],
        ));
        let mut bytes = vec![MaybeUninit::uninit(); LENGTH];
        let mut buffer = ReadBuf::uninit(&mut bytes);

        assert!(matches!(poll_read(&mut core, Waker::noop(), &mut buffer), Poll::Ready(Ok(()))));
        assert_eq!(buffer.filled().len(), CHUNK_LENGTH);
        assert!(matches!(poll_read(&mut core, Waker::noop(), &mut buffer), Poll::Ready(Ok(()))));
        assert_eq!(buffer.filled(), expected.as_slice());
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
    fn later_notifications_replace_unconsumed_ready_results() {
        let signal = Signal::default();
        signal.fail(io::ErrorKind::BrokenPipe);
        signal.signal();
        let context = Context::from_waker(Waker::noop());
        assert!(matches!(signal.poll_ready(&context), Poll::Ready(Ok(()))));

        signal.signal();
        signal.fail(io::ErrorKind::ConnectionReset);
        let error = signal.poll_ready(&context).unwrap_ready().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    }

    #[test]
    fn dropping_pending_stream_cleans_up_io_and_waiter() {
        let io = ScriptedIo::new(vec![], vec![]);
        let drops = Arc::clone(&io.drops);
        let waiter = Arc::new(CountingWake::default());
        let mut core = StreamCore::new(io);
        let mut bytes = [0; 1];
        let mut bytes = ReadBuf::new(&mut bytes);

        assert!(poll_read(&mut core, &Waker::from(Arc::clone(&waiter)), &mut bytes).is_pending());
        let weak_waiter = Arc::downgrade(&waiter);
        drop(waiter);

        // `Weak` observes whether the pending waiter keeps its target alive
        // without extending that target's lifetime.
        assert!(weak_waiter.upgrade().is_some());
        drop(core);

        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(weak_waiter.upgrade().is_none());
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

    fn connected_mio_stream() -> (TcpStream, StdTcpStream) {
        // Real loopback sockets are an accepted exception for registration
        // shutdown tests that perform no TCP I/O.
        let listener = TcpListener::bind("127.0.0.1:0").or_else(|_| TcpListener::bind("[::1]:0")).unwrap();
        let peer = StdTcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream.set_nonblocking(true).unwrap();
        (TcpStream::from_std(stream), peer)
    }

    /// Provides a Mio registration source without operating-system I/O.
    struct FakeSource;

    impl mio::event::Source for FakeSource {
        fn register(&mut self, _: &mio::Registry, _: mio::Token, _: mio::Interest) -> io::Result<()> {
            Ok(())
        }

        fn reregister(&mut self, _: &mio::Registry, _: mio::Token, _: mio::Interest) -> io::Result<()> {
            Ok(())
        }

        fn deregister(&mut self, _: &mio::Registry) -> io::Result<()> {
            Ok(())
        }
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

    /// Records readiness forwarding without modeling registration semantics.
    #[derive(Clone, Default)]
    struct ReadinessRecordingIo {
        /// Read and write readiness calls observed after each synchronous poll.
        calls: Arc<Mutex<ReadinessCalls>>,
    }

    /// Stores the readiness calls and their originating task wakers.
    #[derive(Default)]
    struct ReadinessCalls {
        /// Read-readiness polls in call order.
        reads: Vec<Waker>,
        /// Write-readiness polls in call order.
        writes: Vec<Waker>,
    }

    // SAFETY: Read operations never write to the destination and report
    // `WouldBlock`, so the buffer initialization contract is preserved.
    unsafe impl StreamIo for ReadinessRecordingIo {
        fn read(&mut self, _buffer: &mut [MaybeUninit<u8>]) -> io::Result<usize> {
            Err(io::ErrorKind::WouldBlock.into())
        }

        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::WouldBlock.into())
        }

        fn write_vectored(&mut self, _buffers: &[IoSlice<'_>]) -> io::Result<usize> {
            Err(io::ErrorKind::WouldBlock.into())
        }

        fn shutdown(&self) -> io::Result<()> {
            Ok(())
        }

        fn poll_read_ready(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
            let waker = context.waker().clone();
            self.calls.lock().unwrap().reads.push(waker);
            Poll::Pending
        }

        fn poll_write_ready(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
            let waker = context.waker().clone();
            self.calls.lock().unwrap().writes.push(waker);
            Poll::Pending
        }
    }

    /// Scripts endpoint I/O for stream-core tests.
    ///
    /// Counters support count-only observations after synchronous polls.
    /// No other state depends on their values, so relaxed ordering is enough.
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
        /// Queued shutdown results.
        shutdowns: Arc<Mutex<VecDeque<ShutdownStep>>>,
        /// Shutdown call count.
        shutdown_calls: Arc<AtomicUsize>,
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
                shutdowns: Arc::new(Mutex::new(VecDeque::new())),
                shutdown_calls: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn read_calls(&self) -> usize {
            self.read_calls.load(Ordering::Relaxed)
        }

        /// Replaces the scripted shutdown results.
        fn shutdowns(self, steps: Vec<ShutdownStep>) -> Self {
            *self.shutdowns.lock().unwrap() = steps.into();
            self
        }

        /// Returns the number of shutdown calls.
        fn shutdown_calls(&self) -> usize {
            self.shutdown_calls.load(Ordering::Relaxed)
        }
    }

    impl Drop for ScriptedIo {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    // SAFETY: `Data` writes only into the destination and initializes exactly
    // the returned prefix. Every other return path initializes no bytes.
    unsafe impl StreamIo for ScriptedIo {
        fn read(&mut self, buffer: &mut [MaybeUninit<u8>]) -> io::Result<usize> {
            self.read_calls.fetch_add(1, Ordering::Relaxed);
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
            self.shutdown_calls.fetch_add(1, Ordering::Relaxed);
            let step = self.shutdowns.lock().unwrap().pop_front();
            match step.unwrap_or(ShutdownStep::Success) {
                ShutdownStep::Success => Ok(()),
                ShutdownStep::Error(kind) => Err(kind.into()),
            }
        }

        fn poll_read_ready(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.readable.poll_ready(context)
        }

        fn poll_write_ready(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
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

    /// Selects one scripted shutdown result.
    enum ShutdownStep {
        /// Completes the shutdown.
        Success,
        /// Produces an error.
        Error(io::ErrorKind),
    }

    /// Coordinates controlled readiness notifications.
    ///
    /// The mutex keeps readiness and waiter replacement in one state
    /// transition. A later `signal` or `fail` replaces any ready result that a
    /// poll has not consumed. Wakers run outside the lock.
    #[derive(Clone, Default)]
    struct Signal {
        /// Protected signal state.
        state: Arc<Mutex<SignalState>>,
    }

    /// Represents waiting for readiness or holding one ready result.
    enum SignalState {
        /// Retains the current waiter while readiness remains unavailable.
        Waiting(Option<Waker>),
        /// Retains one readiness result until the next poll consumes it.
        Ready(Result<(), io::ErrorKind>),
    }

    impl Default for SignalState {
        fn default() -> Self {
            Self::Waiting(None)
        }
    }

    impl Signal {
        fn signal(&self) {
            self.notify(Ok(()));
        }

        fn fail(&self, error: io::ErrorKind) {
            self.notify(Err(error));
        }

        /// Stores the latest result and wakes the current waiter, if any.
        fn notify(&self, result: Result<(), io::ErrorKind>) {
            let waker = {
                let mut state = self.state.lock().unwrap();
                let waker = match &mut *state {
                    SignalState::Waiting(waker) => waker.take(),
                    SignalState::Ready(_) => None,
                };
                *state = SignalState::Ready(result);
                waker
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        }

        fn poll_ready(&self, context: &Context<'_>) -> Poll<io::Result<()>> {
            let incoming = context.waker().clone();
            let (result, displaced) = {
                let mut state = self.state.lock().unwrap();
                match replace(&mut *state, SignalState::Waiting(None)) {
                    SignalState::Waiting(existing) => {
                        *state = SignalState::Waiting(Some(incoming));
                        (Poll::Pending, existing)
                    }
                    SignalState::Ready(result) => (Poll::Ready(result.map_err(io::Error::from)), None),
                }
            };
            drop(displaced);
            result
        }
    }

    /// Counts wake requests for waker-forwarding and liveness tests.
    #[derive(Default)]
    struct CountingWake(AtomicUsize);

    impl CountingWake {
        /// Returns the number of wake requests observed by this test target.
        fn count(&self) -> usize {
            self.0.load(Ordering::Relaxed)
        }
    }

    impl Wake for CountingWake {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            // Test wake observations only count calls from the current thread;
            // relaxed ordering does not impose unrelated synchronization.
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}
