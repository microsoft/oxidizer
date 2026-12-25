// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Basics of working with `BytesBuf` and `BytesView`.
//!
//! 1. We creates a `BytesBuf` with some memory capacity.
//! 2. We encode a message into this buffer and create a `BytesView` over the message.
//! 3. We receive the message in another function and write a status report to the terminal.

use bytesbuf::{BytesBuf, BytesView};

fn main() {
    let message = produce_message();
    consume_message(message);
}

fn produce_message() -> BytesView {
    const MESSAGE_LEN_WORDS: usize = 123_456;
    const MESSAGE_LEN_BYTES: usize = MESSAGE_LEN_WORDS * size_of::<u64>();

    let mut buf = BytesBuf::with_capacity(MESSAGE_LEN_BYTES);

    println!(
        "Requested {MESSAGE_LEN_BYTES} bytes of memory capacity, got {} bytes.",
        buf.capacity()
    );

    (0..MESSAGE_LEN_WORDS).for_each(|word| {
        buf.put_u64_le(word as u64);
    });

    buf.into_view()
}

fn consume_message(mut message: BytesView) {
    // We read the message and calculate the sum of all the words in it.
    let mut sum: u64 = 0;

    while !message.is_empty() {
        let word = message.get_u64_le();
        sum = sum.saturating_add(word);
    }

    println!("Message received. The sum of all words in the message is {sum}.");
}
