// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Fake write through public APIs.

#![cfg(test)]

#[cfg(feature = "test-util")]
mod testing_fake_write {
    use bytesbuf::BytesBuf;
    use bytesbuf_io::testing::FakeWrite;
    use testing_aids::async_test;

    #[test]
    fn smoke_test() {
        async_test(async || {
            let mut write_stream = FakeWrite::new();

            write_stream.write(BytesBuf::from_slice(&[1, 2, 3]).into_view()).await.unwrap();

            assert_eq!(write_stream.contents().len(), 3);

            let mut contents = write_stream.into_contents();
            assert_eq!(contents.len(), 3);

            assert_eq!(contents.get_byte(), 1);
            assert_eq!(contents.get_byte(), 2);
            assert_eq!(contents.get_byte(), 3);
            assert_eq!(contents.len(), 0);
        });
    }

    #[test]
    fn default_returns_working_instance() {
        async_test(async || {
            let mut write_stream = FakeWrite::default();

            write_stream.write(BytesBuf::from_slice(&[42]).into_view()).await.unwrap();

            assert_eq!(write_stream.contents().len(), 1);

            let mut contents = write_stream.into_contents();
            assert_eq!(contents.get_byte(), 42);
        });
    }

    #[test]
    fn builder_returns_working_instance() {
        async_test(async || {
            let mut write_stream = FakeWrite::builder().build();

            write_stream.write(BytesBuf::from_slice(&[7, 8]).into_view()).await.unwrap();
            assert_eq!(write_stream.into_contents(), &[7, 8]);
        });
    }
}
