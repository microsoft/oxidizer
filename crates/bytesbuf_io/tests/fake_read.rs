// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Fake read through public APIs.

#![cfg(test)]

#[cfg(feature = "test-util")]
mod testing_fake_read {
    use bytesbuf::{BytesBuf, BytesView};
    use bytesbuf_io::Read;
    use bytesbuf_io::ext::ReadExt;
    use bytesbuf_io::testing::FakeRead;
    use new_zealand::nz;
    use testing_aids::async_test;

    #[test]
    fn smoke_test() {
        async_test(async || {
            let mut buf = BytesBuf::with_capacity(100);
            buf.put_byte(1);
            buf.put_byte(2);
            buf.put_byte(3);

            let contents = buf.consume_all();

            let mut read_stream = FakeRead::new(contents);

            let mut payload = read_stream.read_exactly(3).await.unwrap();
            assert_eq!(payload.len(), 3);

            assert_eq!(payload.get_byte(), 1);
            assert_eq!(payload.get_byte(), 2);
            assert_eq!(payload.get_byte(), 3);

            let final_read = read_stream.read_any().await.unwrap();
            assert_eq!(final_read.len(), 0);
        });
    }

    #[test]
    fn with_max_read_size() {
        async_test(async || {
            let test_data = BytesView::copied_from_slice(b"Hello, world!");
            let mut read_stream = FakeRead::builder().contents(test_data).max_read_size(nz!(2)).build();

            let mut payload = Read::read_any(&mut read_stream).await.unwrap().consume_all();
            assert_eq!(payload.len(), 2);
            assert_eq!(payload.get_byte(), b'H');
            assert_eq!(payload.get_byte(), b'e');

            payload = read_stream.read_any().await.unwrap().consume_all();
            assert_eq!(payload, b"ll");
            payload = read_stream.read_any().await.unwrap().consume_all();
            assert_eq!(payload, b"o,");
            payload = read_stream.read_any().await.unwrap().consume_all();
            assert_eq!(payload, b" w");
            payload = read_stream.read_any().await.unwrap().consume_all();
            assert_eq!(payload, b"or");
            payload = read_stream.read_any().await.unwrap().consume_all();
            assert_eq!(payload, b"ld");
            payload = read_stream.read_any().await.unwrap().consume_all();
            assert_eq!(payload, b"!");
        });
    }

    #[test]
    fn read_more() {
        async_test(async || {
            let test_data = BytesView::copied_from_slice(b"Hello, world!");
            let mut read_stream = FakeRead::builder().contents(test_data.clone()).max_read_size(nz!(2)).build();

            let mut payload_buffer = BytesBuf::with_capacity(100);

            loop {
                let previous_len = payload_buffer.len();
                let (bytes_read, new_payload_buffer) = read_stream.read_more_into(payload_buffer).await.unwrap();
                payload_buffer = new_payload_buffer;
                assert_eq!(previous_len + bytes_read, payload_buffer.len());
                if bytes_read == 0 {
                    break;
                }
            }

            assert_eq!(payload_buffer.into_view(), b"Hello, world!");
        });
    }
}
