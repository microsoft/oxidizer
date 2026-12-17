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
    fn read_more_into_returns_pending_on_first_poll() {
        let mut stream = Pending;
        let buffer = BytesBuf::new();

        stream.read_more_into(buffer).unwrap_pending_for(1);
    }

    #[test]
    fn read_any_returns_pending_on_first_poll() {
        let mut stream = Pending::new();

        Read::read_any(&mut stream).unwrap_pending_for(1);
    }

    #[test]
    fn write_returns_pending_on_first_poll() {
        let mut stream = Pending::new();
        let data = BytesView::default();

        stream.write(data).unwrap_pending_for(1);
    }
}
