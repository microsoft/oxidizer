// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Stream reads through public APIs.

#![cfg(test)]

mod read_futures {
    use std::convert::Infallible;
    use std::fmt;
    use std::future::ready;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use bytesbuf::mem::testing::TransparentMemory;
    use bytesbuf::mem::{HasMemory, Memory, MemoryShared};
    use bytesbuf::{BytesBuf, BytesView};
    use bytesbuf_io::{Read, ReadExt};
    use futures::{Stream, StreamExt};
    use testing::{YieldFuture, async_test};

    #[derive(Debug)]
    struct Pending;

    impl Pending {
        fn new() -> Self {
            Self
        }
    }

    impl Memory for Pending {
        fn reserve(&self, min_bytes: usize) -> BytesBuf {
            TransparentMemory::new().reserve(min_bytes)
        }
    }

    impl HasMemory for Pending {
        fn memory(&self) -> impl MemoryShared {
            TransparentMemory::new()
        }
    }

    impl Read for Pending {
        type Error = Infallible;

        async fn read_at_most_into(&mut self, _: usize, _: BytesBuf) -> Result<(usize, BytesBuf), Self::Error> {
            std::future::pending().await
        }

        async fn read_more_into(&mut self, _: BytesBuf) -> Result<(usize, BytesBuf), Self::Error> {
            std::future::pending().await
        }

        async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
            std::future::pending().await
        }
    }

    #[test]
    fn pending_read_cancelled_on_into_inner() {
        let inner = Pending::new();

        let mut futures_stream = inner.into_futures_stream();

        // We can cancel a pending read. Need to test this directly against the impl,
        // as the `futures::Stream` extension methods are lazy and will not start the read.
        // let mut futures_stream = original.into_futures_stream();

        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(futures_stream.as_mut().poll_next(&mut cx), Poll::Pending));

        // The inner stream is not capable of completing reads, so a bit hard to test.
        // Well, as long as there is no panic or Miri complaint, we can be satisfied.
        let mut inner = futures_stream.into_inner();

        let read_future = pin!(inner.read_any());
        assert!(read_future.poll(&mut cx).is_pending());
    }

    /// Supplies deterministic successful reads without requiring the public test-util API.
    #[derive(Debug)]
    struct SuccessfulRead {
        contents: BytesView,
        max_read_size: usize,
        yield_once: bool,
        memory: TransparentMemory,
    }

    impl SuccessfulRead {
        fn new(contents: &[u8]) -> Self {
            let memory = TransparentMemory::new();
            Self {
                contents: BytesView::copied_from_slice(contents, &memory),
                max_read_size: usize::MAX,
                yield_once: false,
                memory,
            }
        }

        fn max_read_size(mut self, max_read_size: usize) -> Self {
            self.max_read_size = max_read_size;
            self
        }

        fn yielding_once(mut self) -> Self {
            self.yield_once = true;
            self
        }

        async fn yield_once(&mut self) {
            if self.yield_once {
                self.yield_once = false;
                YieldFuture::default().await;
            }
        }
    }

    impl Memory for SuccessfulRead {
        fn reserve(&self, min_bytes: usize) -> BytesBuf {
            self.memory.reserve(min_bytes)
        }
    }

    impl HasMemory for SuccessfulRead {
        fn memory(&self) -> impl MemoryShared {
            self.memory.clone()
        }
    }

    impl Read for SuccessfulRead {
        type Error = Infallible;

        async fn read_at_most_into(&mut self, len: usize, mut into: BytesBuf) -> Result<(usize, BytesBuf), Self::Error> {
            self.yield_once().await;
            let count = len.min(self.contents.len()).min(self.max_read_size);
            into.put_bytes(self.contents.range(..count));
            self.contents.advance(count);
            Ok((count, into))
        }

        async fn read_more_into(&mut self, into: BytesBuf) -> Result<(usize, BytesBuf), Self::Error> {
            self.read_at_most_into(100, into).await
        }

        async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
            Ok(self.read_at_most_into(100, BytesBuf::new()).await?.1)
        }
    }

    #[test]
    fn successful_reads_survive_recovery_rewrapping_and_eof() {
        async_test(async || {
            let inner = SuccessfulRead::new(b"Hello, world").max_read_size(2);
            let mut stream = inner.into_futures_stream();

            let mut first = stream.next().await.unwrap().unwrap();
            assert_eq!(first.get_byte(), b'H');
            assert_eq!(first.get_byte(), b'e');

            let mut inner = stream.into_inner();
            let mut direct = inner.read_exactly(2).await.unwrap();
            assert_eq!(direct.get_byte(), b'l');
            assert_eq!(direct.get_byte(), b'l');

            let mut stream = inner.into_futures_stream();
            let mut remaining = Vec::new();
            while let Some(result) = stream.next().await {
                let mut data = result.unwrap();
                while !data.is_empty() {
                    remaining.push(data.get_byte());
                }
            }
            assert_eq!(remaining, b"o, world");
            assert!(stream.next().await.is_none());
        });
    }

    #[test]
    fn formatting_pending_read_preserves_successful_completion() {
        let inner = SuccessfulRead::new(b"Hello").yielding_once();
        let mut stream = inner.into_futures_stream();
        let mut cx = Context::from_waker(Waker::noop());

        assert!(stream.as_mut().poll_next(&mut cx).is_pending());
        let pending_debug = format!("{stream:?}");
        assert!(pending_debug.contains("active_read.is_some(): true"));
        assert!(!pending_debug.contains("inner:"));

        let Poll::Ready(Some(Ok(mut data))) = stream.as_mut().poll_next(&mut cx) else {
            panic!("the same read must complete after its first yield");
        };
        assert_eq!(data.len(), 5);
        for expected in b"Hello" {
            assert_eq!(data.get_byte(), *expected);
        }
        assert!(format!("{stream:?}").contains("inner:"));
    }

    /// A Read implementation that always returns an error.
    #[derive(Debug)]
    struct ErroringRead {
        memory: TransparentMemory,
    }

    impl Default for ErroringRead {
        fn default() -> Self {
            Self {
                memory: TransparentMemory::new(),
            }
        }
    }

    #[derive(Debug)]
    struct TestError(String);

    impl fmt::Display for TestError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{}", self.0)
        }
    }

    impl std::error::Error for TestError {}

    impl Memory for ErroringRead {
        fn reserve(&self, min_bytes: usize) -> BytesBuf {
            self.memory.reserve(min_bytes)
        }
    }

    impl HasMemory for ErroringRead {
        fn memory(&self) -> impl MemoryShared {
            self.memory.clone()
        }
    }

    impl Read for ErroringRead {
        type Error = TestError;

        fn read_at_most_into(&mut self, _len: usize, _into: BytesBuf) -> impl Future<Output = Result<(usize, BytesBuf), Self::Error>> {
            ready(Err(TestError("read_at_most_into error".to_string())))
        }

        fn read_more_into(&mut self, _into: BytesBuf) -> impl Future<Output = Result<(usize, BytesBuf), Self::Error>> {
            ready(Err(TestError("read_more_into error".to_string())))
        }

        fn read_any(&mut self) -> impl Future<Output = Result<BytesBuf, Self::Error>> {
            ready(Err(TestError("read_any error".to_string())))
        }
    }

    #[test]
    fn passes_through_error_from_inner() {
        async_test(async || {
            let inner = ErroringRead::default();
            let mut futures_stream = inner.into_futures_stream();

            let result = futures_stream.next().await;

            match result {
                Some(Err(TestError(msg))) => {
                    assert_eq!(msg, "read_any error");
                }
                _ => panic!("Expected Some(Err(TestError(_)))"),
            }
        });
    }
}
