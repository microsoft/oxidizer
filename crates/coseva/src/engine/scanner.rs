// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Structural block scanning over a parser window.

use crate::search::{StructuralBlock, StructuralBlocks};

pub(super) struct StructuralScanner<'input> {
    inner: StructuralBlocks<'input>,
}

impl<'input> StructuralScanner<'input> {
    pub(super) fn resume(input: &'input [u8], delimiter: u8, quote: u8, record_ending: u8, position: usize) -> Self {
        Self {
            inner: StructuralBlocks::resume(input, delimiter, quote, record_ending, position),
        }
    }
}

impl<'input> Iterator for StructuralScanner<'input> {
    type Item = StructuralBlock<'input>;

    /// Return the next structural block.
    ///
    /// `#[inline]` is measured: without it the scanner isn't inlined into
    /// the record parser, costing `~10%` of parsing instructions.
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }
}

#[cfg(test)]
mod scanner_tests {
    use super::StructuralScanner;

    #[test]
    fn resumed_scanning_progresses_from_the_requested_offset() {
        let input = b"aa,bb\"cc\ndd,ee\n012345678901234567890123456789,tail";
        let mut scanner = StructuralScanner::resume(input, b',', b'"', b'\n', 5);
        let mut matches = Vec::new();

        for mut block in &mut scanner {
            while let Some(found) = block.next_match() {
                matches.push(found);
            }
        }

        assert_eq!(matches, vec![(5, b'"'), (8, b'\n'), (11, b','), (14, b'\n'), (45, b',')]);
    }
}
