// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Null io through public APIs.

#![cfg(test)]

#[cfg(feature = "test-util")]
mod testing_null {
    use bytesbuf::{BytesBuf, BytesView};
    use bytesbuf_io::testing::Null;
    use testing_aids::execute_or_terminate_process;

    #[test]
    fn smoke_test() {
        execute_or_terminate_process(|| {
            futures::executor::block_on(async {
                let mut s = Null::new();
                let buffer = BytesBuf::with_capacity(1000);
                let (bytes_read, buffer) = s.read_at_most_into(100, buffer).await.unwrap();
                assert_eq!(bytes_read, 0);
                assert_eq!(buffer.len(), 0);

                let (bytes_read, buffer) = s.read_into(buffer).await.unwrap();
                assert_eq!(bytes_read, 0);
                assert_eq!(buffer.len(), 0);

                let mut buffer = s.read().await.unwrap();
                assert_eq!(buffer.len(), 0);

                s.write(buffer.consume_all()).await.unwrap();
            });
        });
    }

    #[test]
    fn default_returns_working_instance() {
        execute_or_terminate_process(|| {
            futures::executor::block_on(async {
                let mut s = Null;
                let (bytes_read, _) = s.read_at_most_into(10, BytesBuf::new()).await.unwrap();
                assert_eq!(bytes_read, 0);
                s.write(BytesView::default()).await.unwrap();
            });
        });
    }

    #[test]
    fn builder_returns_working_instance() {
        execute_or_terminate_process(|| {
            futures::executor::block_on(async {
                let mut s = Null::builder().build();
                assert!(s.read().await.unwrap().is_empty());
                s.write(BytesView::from_static(b"ignored")).await.unwrap();
            });
        });
    }
}
