// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Dynamic-dispatch integration tests exercising the public `bytesbuf_io::testing` fixtures.

use std::pin::pin;
use std::task::{Context, Poll, Waker};

use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::dynamic::{DynReader, DynStream, DynWriter};
use bytesbuf_io::ext::ReadExt as _;
use bytesbuf_io::testing::{FakeRead, FakeWrite, Null};
use bytesbuf_io::{Read, Write};

fn block_on_noop<F: Future>(fut: F) -> F::Output {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut fut = pin!(fut);
    loop {
        if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
            return out;
        }
    }
}

#[test]
fn dyn_reader_and_dyn_writer_split_halves() {
    futures::executor::block_on(async {
        let mut reader = DynReader::new(FakeRead::new(BytesView::from_static(b"split-half-data")));
        let mut writer = DynWriter::new(FakeWrite::new());

        let data = reader.read_exactly(15).await.unwrap();
        writer.write(data).await.unwrap();

        let null = Null::new();
        assert!(null.tx_allocator().is_global());

        let mut null_stream = DynStream::new(null);
        null_stream.write(BytesView::from_static(b"discard")).await.unwrap();
        let buf = null_stream.read().await.unwrap();
        assert!(buf.is_empty());
    });
}

#[test]
fn fake_read_trait_read_at_most_into_respects_exact_len() {
    let mut reader = FakeRead::new(BytesView::from_static(b"abcdef"));
    let (n, buf) = block_on_noop(Read::read_at_most_into(&mut reader, 3, BytesBuf::new())).unwrap();
    assert_eq!(n, 3);
    assert_eq!(buf.into_view(), b"abc");
}
