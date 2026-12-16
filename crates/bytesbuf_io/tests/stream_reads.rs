// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Stream reads through public APIs.

#![cfg(test)]

mod read_futures {
    use std::convert::Infallible;
    use std::future::ready;
    use std::pin::pin;
    use std::task::{self, Waker};
    use std::{fmt, task as task_module};

    use bytesbuf::BytesBuf;
    use bytesbuf::mem::testing::TransparentMemory;
    use bytesbuf::mem::{HasMemory, Memory, MemoryShared};
    use bytesbuf_io::{Read, ReadExt};
    use futures::{Stream, StreamExt};
    use testing::async_test;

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

        let mut cx = task_module::Context::from_waker(Waker::noop());
        assert!(matches!(futures_stream.as_mut().poll_next(&mut cx), task::Poll::Pending));

        // The inner stream is not capable of completing reads, so a bit hard to test.
        // Well, as long as there is no panic or Miri complaint, we can be satisfied.
        let mut inner = futures_stream.into_inner();

        let read_future = pin!(inner.read_any());
        assert!(read_future.poll(&mut cx).is_pending());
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
