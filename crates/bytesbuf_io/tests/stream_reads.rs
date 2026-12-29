// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Stream reads through public APIs.

#![cfg(test)]

mod read_futures {
    use std::alloc::Allocator;
    use std::convert::Infallible;
    use std::fmt;
    use std::future::ready;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use bytesbuf::{BytesBuf, BytesView};
    use bytesbuf_io::Read;
    use bytesbuf_io::ext::ReadExt;
    use futures::{Stream, StreamExt};
    use testing::{YieldFuture, async_test};

    #[derive(Debug)]
    struct Pending;

    impl Pending {
        fn new() -> Self {
            Self
        }
    }

    impl Read for Pending {
        type Error = Infallible;

        async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            _: usize,
            _: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Self::Error> {
            std::future::pending().await
        }

        async fn read(&mut self) -> Result<BytesBuf, Self::Error> {
            std::future::pending().await
        }

        async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, _: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Self::Error> {
            std::future::pending().await
        }
    }

    #[test]
    fn pending_read_cancelled_on_into_inner() {
        let inner = Pending::new();
        let mut futures_stream = inner.into_futures_stream();

        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(futures_stream.as_mut().poll_next(&mut cx), Poll::Pending));

        let mut inner = futures_stream.into_inner();
        let read_future = pin!(inner.read());
        assert!(read_future.poll(&mut cx).is_pending());
    }

    /// Supplies deterministic successful reads without requiring the public test-util API.
    #[derive(Debug)]
    struct SuccessfulRead {
        contents: BytesView,
        max_read_size: usize,
        yield_once: bool,
    }

    impl SuccessfulRead {
        fn new(contents: &[u8]) -> Self {
            Self {
                contents: BytesBuf::from_slice(contents).into_view(),
                max_read_size: usize::MAX,
                yield_once: false,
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

    impl Read for SuccessfulRead {
        type Error = Infallible;

        async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            len: usize,
            mut into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Self::Error> {
            self.yield_once().await;
            let count = len.min(self.contents.len()).min(self.max_read_size);
            into.put_bytes(self.contents.range(..count));
            self.contents.advance(count);
            Ok((count, into))
        }

        async fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Self::Error> {
            self.read_at_most_into(100, into).await
        }

        async fn read(&mut self) -> Result<BytesBuf, Self::Error> {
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
        assert!(!pending_debug.is_empty());

        let Poll::Ready(Some(Ok(mut data))) = stream.as_mut().poll_next(&mut cx) else {
            panic!("the same read must complete after its first yield");
        };
        assert_eq!(data.len(), 5);
        for expected in b"Hello" {
            assert_eq!(data.get_byte(), *expected);
        }
        assert!(!format!("{stream:?}").is_empty());
    }

    #[derive(Debug, Default)]
    struct ErroringRead;

    #[derive(Debug)]
    struct TestError(String);

    impl fmt::Display for TestError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{}", self.0)
        }
    }

    impl std::error::Error for TestError {}

    impl Read for ErroringRead {
        type Error = TestError;

        fn read(&mut self) -> impl Future<Output = Result<BytesBuf, Self::Error>> {
            ready(Err(TestError("read error".to_string())))
        }

        fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            _into: BytesBuf<A>,
        ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Self::Error>> {
            ready(Err(TestError("read_into error".to_string())))
        }

        fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            _len: usize,
            _into: BytesBuf<A>,
        ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Self::Error>> {
            ready(Err(TestError("read_at_most_into error".to_string())))
        }
    }

    #[test]
    fn passes_through_error_from_inner() {
        async_test(async || {
            let inner = ErroringRead;
            let mut futures_stream = inner.into_futures_stream();

            let result = futures_stream.next().await;

            match result {
                Some(Err(TestError(msg))) => {
                    assert_eq!(msg, "read error");
                }
                _ => panic!("Expected Some(Err(TestError(_)))"),
            }
        });
    }

    #[derive(Debug)]
    struct ScriptedRead {
        steps: std::collections::VecDeque<(bool, Result<BytesView, TestError>)>,
    }

    impl Read for ScriptedRead {
        type Error = TestError;

        async fn read(&mut self) -> Result<BytesBuf, Self::Error> {
            let (yield_first, outcome) = self.steps.pop_front().unwrap_or((false, Ok(BytesView::new())));
            if yield_first {
                YieldFuture::default().await;
            }
            outcome.map(|view| {
                let mut buf = BytesBuf::with_capacity(view.len());
                buf.put_bytes(view);
                buf
            })
        }

        async fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Self::Error> {
            Ok((0, into))
        }

        async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            _len: usize,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Self::Error> {
            Ok((0, into))
        }
    }

    #[test]
    fn stream_handles_pending_data_error_and_eof() {
        let reader = ScriptedRead {
            steps: std::collections::VecDeque::from([
                (true, Ok(BytesView::from_static(b"chunk"))),
                (false, Err(TestError("scripted error".to_string()))),
                (false, Ok(BytesView::new())),
            ]),
        };

        let mut stream = reader.into_futures_stream();
        let mut cx = Context::from_waker(Waker::noop());

        assert!(stream.as_mut().poll_next(&mut cx).is_pending());
        let Poll::Ready(Some(Ok(chunk))) = stream.as_mut().poll_next(&mut cx) else {
            panic!("expected pending chunk to resolve");
        };
        assert_eq!(chunk, b"chunk");

        let Poll::Ready(Some(Err(TestError(msg)))) = stream.as_mut().poll_next(&mut cx) else {
            panic!("expected scripted error");
        };
        assert_eq!(msg, "scripted error");

        assert!(matches!(stream.as_mut().poll_next(&mut cx), Poll::Ready(None)));
    }
}
