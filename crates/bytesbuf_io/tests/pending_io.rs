// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pending io through public APIs.

#![cfg(test)]

#[cfg(feature = "test-util")]
mod testing_pending {
    use bytesbuf::{BytesBuf, BytesView};
    use bytesbuf_io::Read;
    use bytesbuf_io::testing::Pending;
    use future_assert::FutureTestExt;

    #[test]
    fn read_at_most_into_returns_pending_on_first_poll() {
        let mut stream = Pending::new();
        let buffer = BytesBuf::new();

        stream.read_at_most_into(100, buffer).unwrap_pending_for(1);
    }

    #[test]
    fn read_into_returns_pending_on_first_poll() {
        let mut stream = Pending;
        let buffer = BytesBuf::new();

        stream.read_into(buffer).unwrap_pending_for(1);
    }

    #[test]
    fn read_returns_pending_on_first_poll() {
        let mut stream = Pending::new();

        Read::read(&mut stream).unwrap_pending_for(1);
    }

    #[test]
    fn write_returns_pending_on_first_poll() {
        let mut stream = Pending::new();
        let data = BytesView::default();

        stream.write(data).unwrap_pending_for(1);
    }

    #[test]
    fn builder_returns_pending_instance() {
        let mut stream = Pending::builder().build();

        Read::read(&mut stream).unwrap_pending_for(1);
    }
}
