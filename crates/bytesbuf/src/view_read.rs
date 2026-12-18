// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io::{self, BufRead, Read};

use crate::BytesView;

impl Read for BytesView {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // #[gamma::skip(cond.always_false, reason = "For an empty view to_read is zero; copying an empty prefix is a no-op and the same Ok(0) is returned")]
        if self.is_empty() {
            // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "Returning Ok(1) on an empty view causes std::io::Read::read_to_end loops to spin indefinitely.")]
            return Ok(0);
        }

        let to_read = buf.len().min(self.len());
        self.copy_to_slice(&mut buf[..to_read]);
        Ok(to_read)
    }
}

/// Implements [`BufRead`] directly over buffered spans.
///
/// Because [`BytesView`] is already buffered, it needs no intermediate buffer;
/// prefer this over wrapping in [`std::io::BufReader`].
impl BufRead for BytesView {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        Ok(self.first_slice())
    }

    fn consume(&mut self, amount: usize) {
        self.advance(amount);
    }
}
