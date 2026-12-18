// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests in-memory reads, read errors, and pending operations.

#![cfg(all(test, feature = "test-util"))]

use std::alloc::Allocator;
#[cfg(feature = "futures-stream")]
use std::future::pending;
use std::io::Error as StdIoError;
use std::num::NonZero;
use std::pin::pin;
#[cfg(feature = "futures-stream")]
use std::task::Poll;
use std::task::{Context, Waker};

use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::ext::ReadExt;
use bytesbuf_io::testing::{FakeRead, Null, Pending};
use bytesbuf_io::{Read, Write};
use futures::executor::block_on;

#[derive(Debug)]
struct SingleRead(Option<Result<(), StdIoError>>);

impl Read for SingleRead {
    type Error = StdIoError;

    fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _: usize,
        into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Self::Error>> {
        std::future::ready(
            self.0
                .take()
                .unwrap_or_else(|| Err(StdIoError::other("unexpected read after EOF or an error")))
                .map(|()| (0, into)),
        )
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        self.read_at_most_into(1, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        self.read_at_most_into(1, BytesBuf::new()).await.map(|(_, buffer)| buffer)
    }
}

#[test]
fn exact_read_errors_preserve_cause() {
    block_on(async {
        let mut source = SingleRead(Some(Err(StdIoError::other("scripted read failure"))));
        let error = source.read_exactly(2).await.unwrap_err();
        assert!(format!("{error:?}").contains("scripted read failure"));
        // Reuse the source to check that the zero-length read leaves its only response intact.
        let mut source = SingleRead(Some(Ok(())));
        assert!(source.read_exactly(0).await.unwrap().is_empty());
        let error = source.read_exactly(1).await.unwrap_err();
        assert!(format!("{error:?}").contains("source was closed before exact number of bytes could be read"));
    });
}

#[test]
fn partial_reads_combine_in_read_exactly() {
    block_on(async {
        let mut source = FakeRead::builder()
            .contents(BytesView::from(b"abcdefgh".to_vec()))
            .max_read_size(NonZero::new(1).unwrap())
            .build();
        assert_eq!(source.read_exactly(3).await.unwrap(), b"abc");
        assert_eq!(source.read_exactly(5).await.unwrap(), b"defgh");
    });
}

#[test]
fn fake_read_zero_and_preferred_size() {
    block_on(async {
        let content: Vec<u8> = (0..205).map(|index| u8::try_from(index).unwrap()).collect();
        let mut source = FakeRead::new(BytesView::from(content.clone()));
        let mut buffer = BytesBuf::with_capacity(9);
        buffer.put_slice(b"pre");
        let (read, buffer) = source.read_at_most_into(0, buffer).await.unwrap();
        assert_eq!(read, 0);
        assert_eq!(buffer.peek(), b"pre");
        let (read, mut buffer) = Read::read_more_into(&mut source, buffer).await.unwrap();
        assert_eq!(read, 100);
        assert_eq!(buffer.consume(3), b"pre");
        assert_eq!(buffer.consume_all(), &content[..100]);
        assert_eq!(source.read_any().await.unwrap().consume_all(), &content[100..200]);
        assert_eq!(source.read_any().await.unwrap().consume_all(), &content[200..]);
        assert!(source.read_any().await.unwrap().is_empty());
        let mut null = Null::new();
        let mut buffer = BytesBuf::with_capacity(9);
        buffer.put_slice(b"kept");
        let (read, buffer) = Read::read_at_most_into(&mut null, 0, buffer).await.unwrap();
        assert_eq!(read, 0);
        assert_eq!(buffer.peek(), b"kept");
        let (read, buffer) = Read::read_at_most_into(&mut null, usize::MAX, buffer).await.unwrap();
        assert_eq!(read, 0);
        assert_eq!(buffer.peek(), b"kept");
        let (read, buffer) = null.read_more_into(buffer).await.unwrap();
        assert_eq!(read, 0);
        assert_eq!(buffer.peek(), b"kept");
        let (read, buffer) = Read::read_more_into(&mut null, buffer).await.unwrap();
        assert_eq!(read, 0);
        assert_eq!(buffer.peek(), b"kept");
        Write::write(&mut null, BytesView::from(b"discard".to_vec())).await.unwrap();
    });
}

#[test]
fn pending_read_and_write_stay_pending_without_runtime() {
    let mut source = Pending::new();
    let mut context = Context::from_waker(Waker::noop());
    for length in [0, 1, 7, usize::MAX] {
        let future = Read::read_at_most_into(&mut source, length, BytesBuf::new());
        let mut future = pin!(future);
        assert!(future.as_mut().poll(&mut context).is_pending());
        assert!(future.as_mut().poll(&mut context).is_pending());
    }
    {
        let future = Read::read_more_into(&mut source, BytesBuf::new());
        let mut future = pin!(future);
        assert!(future.as_mut().poll(&mut context).is_pending());
        assert!(future.as_mut().poll(&mut context).is_pending());
    }
    let future = Write::write(&mut source, BytesView::from(b"pending".to_vec()));
    let mut future = pin!(future);
    assert!(future.as_mut().poll(&mut context).is_pending());
    assert!(future.as_mut().poll(&mut context).is_pending());
}

#[cfg(feature = "futures-stream")]
#[derive(Debug, Default)]
struct BorrowedRead {
    released: bool,
}

#[cfg(feature = "futures-stream")]
impl Read for BorrowedRead {
    type Error = std::convert::Infallible;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _: usize,
        _: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        pending().await
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(&mut self, _: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Self::Error> {
        pending().await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        struct BorrowRelease<'a>(&'a mut bool);
        impl Drop for BorrowRelease<'_> {
            fn drop(&mut self) {
                *self.0 = true;
            }
        }
        let _release = BorrowRelease(&mut self.released);
        pending().await
    }
}

#[cfg(feature = "futures-stream")]
#[test]
fn stream_cancels_borrow_before_returning_inner() {
    use futures_core::Stream;

    let mut stream = BorrowedRead::default().into_futures_stream();
    let debug = format!("{stream:?}");
    assert!(debug.contains("inner: BorrowedRead { released: false }"));
    assert!(debug.contains("active_read.is_some(): false"));
    let mut context = Context::from_waker(Waker::noop());
    assert_eq!(stream.as_mut().poll_next(&mut context), Poll::Pending);
    assert!(format!("{stream:?}").contains("active_read.is_some(): true"));
    assert_eq!(stream.as_mut().poll_next(&mut context), Poll::Pending);
    let source = stream.into_inner();
    assert!(source.released);
}
