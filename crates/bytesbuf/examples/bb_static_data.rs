// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Showcases zero-allocation, zero-atomic `'static` data views via `BytesView::from_static`.

use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use bytesbuf::{BytesBuf, BytesView};

const HEADER_PREFIX: &[u8] = b"Unix-Milliseconds: ";
const TWO_NEWLINES: &[u8] = b"\r\n\r\n";

fn main() {
    let header_prefix = BytesView::from_static(HEADER_PREFIX);
    let two_newlines = BytesView::from_static(TWO_NEWLINES);

    for _ in 0..10 {
        let mut response_buf = BytesBuf::with_capacity(TIMESTAMP_MAX_LEN);
        response_buf.put_bytes(header_prefix.clone());

        let mut stringification_buffer = [0u8; TIMESTAMP_MAX_LEN];
        let timestamp_bytes = serialize_timestamp(&mut stringification_buffer);
        response_buf.put_slice(timestamp_bytes);

        response_buf.put_bytes(two_newlines.clone());
        send(response_buf.into_view());
    }
}

const TIMESTAMP_MAX_LEN: usize = 39;

fn serialize_timestamp(buffer: &mut [u8; TIMESTAMP_MAX_LEN]) -> &[u8] {
    let unix_millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("impossible for time to be before unix epoch")
        .as_millis();

    let mut cursor = buffer.as_mut_slice();
    write!(cursor, "{unix_millis}").expect("u128 always fits in 39 decimal digits");
    let bytes_written = TIMESTAMP_MAX_LEN - cursor.len();
    &buffer[..bytes_written]
}

fn send(mut message: BytesView) {
    print!("Sent message: ");
    while !message.is_empty() {
        let slice = message.first_slice();
        print!("{}", String::from_utf8_lossy(slice));
        message.advance(slice.len());
    }
    println!();
}
