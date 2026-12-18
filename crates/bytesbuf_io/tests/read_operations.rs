// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Read operations through public APIs.

#![cfg(test)]

mod read_fixture;

mod read_ext {
    use bytesbuf::BytesBuf;
    use bytesbuf_io::ext::ReadExt;
    use new_zealand::nz;
    use testing_aids::async_test;

    use crate::read_fixture::FakeRead;

    const TEST_DATA: &[u8] = b"Hello, world!";

    #[test]
    fn read_exactly_fully_satisfied() {
        async_test(async || {
            let contents = BytesBuf::from_slice(TEST_DATA).into_view();
            let mut stream = FakeRead::new(contents);

            let data = stream.read_exactly(5).await.unwrap();
            assert_eq!(data, b"Hello");
        });
    }

    #[test]
    fn read_exactly_across_multiple_short_reads() {
        async_test(async || {
            let contents = BytesBuf::from_slice(TEST_DATA).into_view();
            let mut stream = FakeRead::builder().contents(contents).max_read_size(nz!(2)).build();

            let data = stream.read_exactly(7).await.unwrap();
            assert_eq!(data, b"Hello, ");
        });
    }

    #[test]
    fn read_exactly_eof_is_error() {
        async_test(async || {
            let contents = BytesBuf::from_slice(TEST_DATA).into_view();
            let mut stream = FakeRead::new(contents);

            stream.read_exactly(100).await.unwrap_err();
        });
    }
}
