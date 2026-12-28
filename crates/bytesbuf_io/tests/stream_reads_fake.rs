// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Stream reads through public test utilities.

#![cfg(test)]

use std::sync::LazyLock;

use bytesbuf::mem::GlobalPool;

static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);

mod read_futures {
    use std::convert::Infallible;
    use std::pin::Pin;
    use std::task::{self, Waker};

    use bytesbuf::mem::testing::TransparentMemory;
    use bytesbuf::mem::{HasMemory, Memory, MemoryShared};
    use bytesbuf::{BytesBuf, BytesView};
    use bytesbuf_io::testing::FakeRead;
    use bytesbuf_io::{Read, ReadAsFuturesStream, ReadExt};
    use futures::{Stream, StreamExt};
    use new_zealand::nz;
    use testing::{YieldFuture, async_test};

    #[test]
    fn smoke_test() {
        async_test(async || {
            let memory = crate::MEMORY.clone();
            let contents = BytesView::copied_from_slice(b"Hello, w", &memory);
            let inner = FakeRead::builder().contents(contents).max_read_size(nz!(2)).build();

            let mut futures_stream = inner.into_futures_stream();

            // It can be read from.
            let mut payload1 = futures_stream.next().await.unwrap().unwrap();
            assert_eq!(payload1.len(), 2);
            assert_eq!(payload1.get_byte(), b'H');
            assert_eq!(payload1.get_byte(), b'e');

            let mut payload2 = futures_stream.next().await.unwrap().unwrap();
            assert_eq!(payload2.len(), 2);
            assert_eq!(payload2.get_byte(), b'l');
            assert_eq!(payload2.get_byte(), b'l');

            // We can get back the original.
            let mut original = futures_stream.into_inner();

            let mut payload3 = original.read_exactly(2).await.unwrap();
            assert_eq!(payload3.len(), 2);
            assert_eq!(payload3.get_byte(), b'o');
            assert_eq!(payload3.get_byte(), b',');

            // Back to the futures::Stream!
            let mut futures_stream = original.into_futures_stream();

            let mut payload4 = futures_stream.next().await.unwrap().unwrap();
            assert_eq!(payload4.len(), 2);
            assert_eq!(payload4.get_byte(), b' ');
            assert_eq!(payload4.get_byte(), b'w');

            // And once we hit end of stream, it needs to return `None`.
            assert!(futures_stream.next().await.is_none());
        });
    }

    /// A Read implementation that yields on first poll then returns data.
    /// This is used to test that `ReadAsFuturesStream` correctly handles `Poll::Pending`.
    #[derive(Debug)]
    struct YieldThenRead {
        inner: FakeRead,
    }

    impl Memory for YieldThenRead {
        fn reserve(&self, min_bytes: usize) -> BytesBuf {
            self.inner.reserve(min_bytes)
        }
    }

    impl HasMemory for YieldThenRead {
        fn memory(&self) -> impl MemoryShared {
            self.inner.memory()
        }
    }

    impl Read for YieldThenRead {
        type Error = Infallible;

        async fn read_at_most_into(&mut self, len: usize, into: BytesBuf) -> Result<(usize, BytesBuf), Self::Error> {
            YieldFuture::default().await;
            self.inner.read_at_most_into(len, into).await
        }

        async fn read_more_into(&mut self, into: BytesBuf) -> Result<(usize, BytesBuf), Self::Error> {
            YieldFuture::default().await;
            self.inner.read_more_into(into).await
        }

        async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
            YieldFuture::default().await;
            self.inner.read_any().await
        }
    }

    #[test]
    fn formatting_pending_read_preserves_the_active_borrow() {
        let contents = BytesView::copied_from_slice(b"Hello", &TransparentMemory::new());
        let inner = YieldThenRead {
            inner: FakeRead::builder().contents(contents).build(),
        };
        let mut stream = inner.into_futures_stream();
        let mut cx = task::Context::from_waker(Waker::noop());

        assert!(stream.as_mut().poll_next(&mut cx).is_pending());
        let pending_debug = format!("{stream:?}");
        assert!(pending_debug.contains("active_read.is_some(): true"));
        assert!(!pending_debug.contains("inner:"));

        let task::Poll::Ready(Some(Ok(mut data))) = stream.as_mut().poll_next(&mut cx) else {
            panic!("the same read must complete after its first yield");
        };
        assert_eq!(data.len(), 5);
        for expected in b"Hello" {
            assert_eq!(data.get_byte(), *expected);
        }
        assert!(format!("{stream:?}").contains("inner:"));
    }

    #[test]
    fn pending_on_first_poll_then_returns_result() {
        async_test(async || {
            let memory = crate::MEMORY.clone();
            let contents = BytesView::copied_from_slice(b"Hello", &memory);
            let inner = YieldThenRead {
                inner: FakeRead::builder().contents(contents).build(),
            };

            let mut futures_stream = inner.into_futures_stream();

            // First poll should be Pending due to YieldFuture
            let waker = Waker::noop();
            let mut cx = task::Context::from_waker(waker);
            let poll_result = futures_stream.as_mut().poll_next(&mut cx);
            assert!(matches!(poll_result, task::Poll::Pending));

            // Second poll should return the actual data
            let poll_result = futures_stream.as_mut().poll_next(&mut cx);
            if let task::Poll::Ready(Some(Ok(mut data))) = poll_result {
                assert_eq!(data.len(), 5);
                assert_eq!(data.get_byte(), b'H');
                assert_eq!(data.get_byte(), b'e');
                assert_eq!(data.get_byte(), b'l');
                assert_eq!(data.get_byte(), b'l');
                assert_eq!(data.get_byte(), b'o');
            } else {
                panic!("Expected Ready(Some(Ok(_)))");
            }
        });
    }

    #[test]
    fn stream_is_send_when_source_is_send() {
        const fn assert_send<T: Send>() {}

        // The `Read` contract requires `Send` from both the implementation and any returned
        // futures, so the adapter stream must remain `Send` for any `Send` source.
        assert_send::<Pin<Box<ReadAsFuturesStream<FakeRead>>>>();
    }
}
