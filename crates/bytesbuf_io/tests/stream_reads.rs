// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Stream reads through public APIs.

#![cfg(test)]

#[cfg(feature = "futures-stream")]
mod read_fixture;

#[cfg(feature = "futures-stream")]
mod read_futures {
    use std::alloc::Allocator;
    use std::convert::Infallible;
    use std::future::ready;
    use std::pin::{Pin, pin};
    use std::task::Waker;
    use std::{fmt, task};

    use bytesbuf::{BytesBuf, BytesView};
    use bytesbuf_io::Read;
    use bytesbuf_io::ext::ReadExt;
    use bytesbuf_io::futures::ReadAsFuturesStream;
    use futures::{Stream, StreamExt};
    use new_zealand::nz;
    use testing_aids::{YieldFuture, async_test};

    use crate::read_fixture::FakeRead;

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
    fn smoke_test() {
        async_test(async || {
            let contents = BytesBuf::from_slice(b"Hello, w").into_view();
            let inner = FakeRead::builder().contents(contents).max_read_size(nz!(2)).build();

            let mut futures_stream = inner.into_futures_stream();

            let mut payload1 = futures_stream.next().await.unwrap().unwrap();
            assert_eq!(payload1.len(), 2);
            assert_eq!(payload1.get_byte(), b'H');
            assert_eq!(payload1.get_byte(), b'e');

            let mut payload2 = futures_stream.next().await.unwrap().unwrap();
            assert_eq!(payload2.len(), 2);
            assert_eq!(payload2.get_byte(), b'l');
            assert_eq!(payload2.get_byte(), b'l');

            let mut original = futures_stream.into_inner();

            let mut payload3 = original.read_exactly(2).await.unwrap();
            assert_eq!(payload3.len(), 2);
            assert_eq!(payload3.get_byte(), b'o');
            assert_eq!(payload3.get_byte(), b',');

            let mut futures_stream = original.into_futures_stream();

            let mut payload4 = futures_stream.next().await.unwrap().unwrap();
            assert_eq!(payload4.len(), 2);
            assert_eq!(payload4.get_byte(), b' ');
            assert_eq!(payload4.get_byte(), b'w');

            assert!(futures_stream.next().await.is_none());
        });
    }

    #[test]
    fn pending_read_cancelled_on_into_inner() {
        let inner = Pending::new();
        let mut futures_stream = inner.into_futures_stream();
        let mut cx = task::Context::from_waker(Waker::noop());
        assert!(matches!(futures_stream.as_mut().poll_next(&mut cx), task::Poll::Pending));

        let mut inner = futures_stream.into_inner();
        let read_future = pin!(inner.read());
        assert!(read_future.poll(&mut cx).is_pending());
    }

    #[derive(Debug)]
    struct YieldThenRead {
        inner: FakeRead,
    }

    impl bytesbuf_io::Read for YieldThenRead {
        type Error = Infallible;

        async fn read(&mut self) -> Result<BytesBuf, Self::Error> {
            YieldFuture::default().await;
            self.inner.read().await
        }

        async fn read_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Self::Error> {
            YieldFuture::default().await;
            self.inner.read_into(into).await
        }

        async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            len: usize,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Self::Error> {
            YieldFuture::default().await;
            self.inner.read_at_most_into(len, into).await
        }
    }

    #[test]
    fn formatting_pending_read_preserves_the_active_borrow() {
        let contents = BytesBuf::from_slice(b"Hello").into_view();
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
            let contents = BytesBuf::from_slice(b"Hello").into_view();
            let inner = YieldThenRead {
                inner: FakeRead::builder().contents(contents).build(),
            };

            let mut futures_stream = inner.into_futures_stream();
            let waker = Waker::noop();
            let mut cx = task::Context::from_waker(waker);
            assert!(matches!(futures_stream.as_mut().poll_next(&mut cx), task::Poll::Pending));

            let poll_result = futures_stream.as_mut().poll_next(&mut cx);
            if let task::Poll::Ready(Some(Ok(data))) = poll_result {
                assert_eq!(data, b"Hello");
            } else {
                panic!("Expected Ready(Some(Ok(_)))");
            }
        });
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

    impl bytesbuf_io::Read for ErroringRead {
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

    #[test]
    fn stream_is_send_when_source_is_send() {
        const fn assert_send<T: Send>() {}
        assert_send::<Pin<Box<ReadAsFuturesStream<FakeRead>>>>();
    }

    #[derive(Debug)]
    struct ScriptedRead {
        steps: std::collections::VecDeque<(bool, Result<BytesView, TestError>)>,
    }

    impl bytesbuf_io::Read for ScriptedRead {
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
        let mut cx = task::Context::from_waker(Waker::noop());

        assert!(stream.as_mut().poll_next(&mut cx).is_pending());
        let task::Poll::Ready(Some(Ok(chunk))) = stream.as_mut().poll_next(&mut cx) else {
            panic!("expected pending chunk to resolve");
        };
        assert_eq!(chunk, b"chunk");

        let task::Poll::Ready(Some(Err(TestError(msg)))) = stream.as_mut().poll_next(&mut cx) else {
            panic!("expected scripted error");
        };
        assert_eq!(msg, "scripted error");

        assert!(matches!(stream.as_mut().poll_next(&mut cx), task::Poll::Ready(None)));
    }
}
