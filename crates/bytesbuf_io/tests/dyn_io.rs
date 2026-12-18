// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for `dyn Read`, `dyn Write`, `dyn ReadWrite`, and zero-alloc
//! steady-state `DynReader` / `DynWriter` / `DynStream`.

#![cfg(feature = "test-util")]

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::pin::Pin;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::dynamic::{DynRead, DynReadWrite, DynReader, DynStream, DynWrite, DynWriter};
use bytesbuf_io::ext::ReadExt;
use bytesbuf_io::testing::{FakeRead, FakeWrite, Null, Pending};
use bytesbuf_io::{Read, Write};

/// Simple in-memory bidirectional loopback pipe implementing `Read + Write`.
#[derive(Debug, Default)]
struct EchoStream {
    queue: VecDeque<BytesView>,
}

impl Read for EchoStream {
    type Error = Infallible;

    fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> impl Future<Output = Result<(usize, BytesBuf<A>), Infallible>> {
        let Some(mut front) = self.queue.pop_front() else {
            return std::future::ready(Ok((0, into)));
        };
        let take = len.min(front.len());
        let chunk = front.range(0..take);
        front.advance(take);
        if !front.is_empty() {
            self.queue.push_front(front);
        }
        into.put_bytes(chunk);
        std::future::ready(Ok((take, into)))
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_at_most_into(usize::MAX, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Infallible> {
        let (_, buf) = self.read_more_into(BytesBuf::new()).await?;
        Ok(buf)
    }
}

impl Write for EchoStream {
    type Error = Infallible;

    fn write(&mut self, data: BytesView) -> impl Future<Output = Result<(), Infallible>> {
        if !data.is_empty() {
            self.queue.push_back(data);
        }
        std::future::ready(Ok(()))
    }
}

/// Wrapper stream simulating a runtime-selected layer (e.g. TLS or framing) over `EchoStream`.
#[derive(Debug, Default)]
struct XorStream {
    inner: EchoStream,
    key: u8,
}

impl Read for XorStream {
    type Error = Infallible;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        let (n, mut raw) = self.inner.read_at_most_into(len, BytesBuf::new()).await?;
        let view = raw.consume_all();
        for slice in view.slices() {
            for &b in slice {
                into.put_byte(b ^ self.key);
            }
        }
        Ok((n, into))
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_at_most_into(usize::MAX, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Infallible> {
        let (_, buf) = self.read_more_into(BytesBuf::new()).await?;
        Ok(buf)
    }
}

impl Write for XorStream {
    type Error = Infallible;

    async fn write(&mut self, data: BytesView) -> Result<(), Infallible> {
        let mut encoded = BytesBuf::with_capacity(data.len());
        for slice in data.slices() {
            for &b in slice {
                encoded.put_byte(b ^ self.key);
            }
        }
        self.inner.write(encoded.into_view()).await
    }
}

#[derive(Clone, Debug)]
struct TrackingAlloc {
    allocs: Arc<AtomicUsize>,
}

// SAFETY: Delegates directly to `Global`.
unsafe impl Allocator for TrackingAlloc {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocs.fetch_add(1, Ordering::Relaxed);
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: Forwarding to `Global`.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

#[expect(clippy::unwrap_used, reason = "test helper")]
async fn round_trip_generic(stream: &mut (impl Read + Write)) -> BytesView {
    stream.write(BytesView::from_static(b"hello dyn rw")).await.unwrap();
    stream.read_exactly(12).await.unwrap()
}

#[test]
fn heterogeneous_boxed_dyn_read_write_and_trait_upcasting() {
    futures::executor::block_on(async {
        let mut streams: Vec<Box<dyn DynReadWrite>> = vec![
            Box::new(EchoStream::default()),
            Box::new(XorStream {
                inner: EchoStream::default(),
                key: 0x5A,
            }),
        ];

        for stream in &mut streams {
            // Works directly through generic `impl Read + Write`!
            let got = round_trip_generic(stream).await;
            assert_eq!(got, b"hello dyn rw");

            // Trait upcasting: `&mut dyn DynReadWrite` coerces to `&mut dyn DynWrite` and `&mut dyn DynRead`.
            let w: &mut dyn DynWrite = &mut **stream;
            w.write(BytesView::from_static(b"upcast")).await.unwrap();

            let r: &mut dyn DynRead = &mut **stream;
            let back = r.read_exactly(6).await.unwrap();
            assert_eq!(back, b"upcast");
        }
    });
}

#[test]
fn heterogeneous_zero_alloc_dyn_stream_and_custom_allocator_round_trip() {
    futures::executor::block_on(async {
        let mut streams: Vec<DynStream> = vec![
            DynStream::new(EchoStream::default()),
            DynStream::new(XorStream {
                inner: EchoStream::default(),
                key: 0x3C,
            }),
        ];

        let alloc = TrackingAlloc {
            allocs: Arc::new(AtomicUsize::new(0)),
        };

        for stream in &mut streams {
            let got = round_trip_generic(stream).await;
            assert_eq!(got, b"hello dyn rw");

            // Pass a custom-allocator `BytesBuf<TrackingAlloc>` through `DynStream`!
            stream.write(BytesView::from_static(b"custom-alloc")).await.unwrap();
            let buf = BytesBuf::with_capacity_in(64, alloc.clone());
            let (n, returned) = stream.read_at_most_into(12, buf).await.unwrap();
            assert_eq!(n, 12);
            // `returned` kept its `TrackingAlloc` type and pre-allocated block.
            assert_eq!(returned.into_view(), b"custom-alloc");
        }

        assert!(alloc.allocs.load(Ordering::Relaxed) >= 2);
    });
}

#[test]
fn dyn_reader_and_dyn_writer_split_halves() {
    futures::executor::block_on(async {
        let mut reader = DynReader::new(FakeRead::new(BytesView::from_static(b"split-half-data")));
        let mut writer = DynWriter::new(FakeWrite::new());

        let data = reader.read_exactly(15).await.unwrap();
        writer.write(data).await.unwrap();

        let mut null_stream = DynStream::new(Null::new());
        null_stream.write(BytesView::from_static(b"discard")).await.unwrap();
        let buf = null_stream.read_any().await.unwrap();
        assert!(buf.is_empty());
    });
}

#[test]
fn dyn_stream_cancellation_and_reuse_after_drop() {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    let mut pending = DynStream::new(Pending::new());
    {
        let mut fut = pending.read_any();
        // SAFETY: `fut` is stack-pinned for this block and dropped before reuse.
        let pinned = unsafe { Pin::new_unchecked(&mut fut) };
        assert!(matches!(pinned.poll(&mut cx), Poll::Pending));
    }
    // Reusing the same `DynStream` slot after cancellation must work cleanly (Miri-checked!).
    {
        let mut fut = pending.write(BytesView::from_static(b"cancelled-write"));
        // SAFETY: `fut` is stack-pinned for this block.
        let pinned = unsafe { Pin::new_unchecked(&mut fut) };
        assert!(matches!(pinned.poll(&mut cx), Poll::Pending));
    }
}

#[test]
fn non_debug_type_implements_read_write_and_dyn_handles() {
    struct OpaqueStream(EchoStream);

    impl Read for OpaqueStream {
        type Error = Infallible;

        async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            len: usize,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            self.0.read_at_most_into(len, into).await
        }

        async fn read_more_into<A: Allocator + Clone + Send + 'static>(
            &mut self,
            into: BytesBuf<A>,
        ) -> Result<(usize, BytesBuf<A>), Infallible> {
            self.0.read_more_into(into).await
        }

        async fn read_any(&mut self) -> Result<BytesBuf, Infallible> {
            self.0.read_any().await
        }
    }

    impl Write for OpaqueStream {
        type Error = Infallible;

        async fn write(&mut self, data: BytesView) -> Result<(), Infallible> {
            self.0.write(data).await
        }
    }

    futures::executor::block_on(async {
        let mut boxed: Box<dyn DynReadWrite> = Box::new(OpaqueStream(EchoStream::default()));
        assert_eq!(round_trip_generic(&mut boxed).await, b"hello dyn rw");

        let mut handle = DynStream::new(OpaqueStream(EchoStream::default()));
        assert_eq!(round_trip_generic(&mut handle).await, b"hello dyn rw");
        assert!(format!("{handle:?}").contains("DynStream"));
    });
}
