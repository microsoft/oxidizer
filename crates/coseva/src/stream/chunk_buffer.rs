// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pooled output chunk buffer backed by
//! [`BytesBuf`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesBuf.html).

use core::num::NonZeroUsize;

use bytesbuf::mem::Memory;
use bytesbuf::{BytesBuf, BytesView};

/// Accumulates committed encoded CSV bytes into pooled memory and slices out
/// `chunk_size`-bounded
/// [`BytesView`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html)
/// blocks.
#[derive(Debug)]
pub(super) struct ChunkBuffer<'m> {
    bytes: BytesBuf,
    memory: &'m (dyn Memory + Sync),
    chunk_size: NonZeroUsize,
}

impl<'m> ChunkBuffer<'m> {
    /// Create an empty chunk buffer backed by `memory` with target `chunk_size`.
    pub(super) fn new(memory: &'m (dyn Memory + Sync), chunk_size: NonZeroUsize) -> Self {
        Self {
            bytes: BytesBuf::new(),
            memory,
            chunk_size,
        }
    }

    /// Number of currently buffered bytes waiting to be drained.
    pub(super) fn buffered_bytes(&self) -> usize {
        self.bytes.len()
    }

    /// Append a slice of committed record bytes into the pooled buffer.
    pub(super) fn put_slice(&mut self, data: &[u8]) {
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "zero bytes never require reserve; BytesBuf::put_slice on an empty slice copies and advances zero bytes without allocating or changing buffer state")]
        if data.is_empty() {
            return;
        }
        if self.bytes.remaining_capacity() < data.len() {
            let additional = data.len().max(self.chunk_size.get());
            self.bytes.reserve(additional, self.memory);
        }
        self.bytes.put_slice(data);
    }

    /// Take one full chunk of exactly `chunk_size` bytes when at least that
    /// many bytes are buffered.
    pub(super) fn take_full_chunk(&mut self) -> Option<BytesView> {
        let size = self.chunk_size.get();
        (self.bytes.len() >= size).then(|| self.bytes.consume(size))
    }

    /// Take all currently buffered bytes, or `None` when empty.
    pub(super) fn take_all(&mut self) -> Option<BytesView> {
        if self.bytes.is_empty() {
            None
        } else {
            let len = self.bytes.len();
            Some(self.bytes.consume(len))
        }
    }
}

#[cfg(test)]
mod tests {
    use bytesbuf::mem::GlobalPool;
    use bytesbuf::mem::testing::TransparentMemory;

    use super::*;
    #[test]
    fn empty_writes_preserve_pending_bytes_without_allocating() {
        let memory = TransparentMemory::new();
        let mut buf = ChunkBuffer::new(&memory, NonZeroUsize::new(4).unwrap());
        buf.put_slice(b"");
        assert_eq!(buf.bytes.remaining_capacity(), 0);
        assert!(buf.take_all().is_none());
        buf.put_slice(b"ab");
        let remaining = buf.bytes.remaining_capacity();
        buf.put_slice(b"");
        assert_eq!(buf.bytes.remaining_capacity(), remaining);
        assert_eq!(buf.take_all().unwrap().to_vec(), b"ab");
    }

    #[cfg(any(test, feature = "std"))]
    #[test]
    fn sufficient_capacity_does_not_reserve_an_additional_chunk_at_or_below_the_boundary() {
        let memory = TransparentMemory::new();
        for additional in [b"b".as_slice(), b"bcd"] {
            let mut buf = ChunkBuffer::new(&memory, NonZeroUsize::new(4).unwrap());
            buf.put_slice(b"a");
            let remaining = buf.bytes.remaining_capacity();
            assert_eq!(remaining, 3);
            buf.put_slice(additional);
            assert_eq!(buf.bytes.remaining_capacity(), remaining - additional.len());
            assert_eq!(buf.take_all().unwrap().to_vec(), [b"a".as_slice(), additional].concat());
        }
    }

    #[cfg(any(test, feature = "std"))]
    #[test]
    fn chunk_buffer_emits_full_chunks_and_flushes_tail() {
        let memory = GlobalPool::new();
        let mut buf = ChunkBuffer::new(&memory, NonZeroUsize::new(4).expect("nonzero"));
        assert!(buf.bytes.is_empty());
        buf.put_slice(b"ab");
        assert_eq!(buf.bytes.len(), 2);
        assert!(buf.take_full_chunk().is_none());

        buf.put_slice(b"cdefg");
        let first = buf.take_full_chunk().expect("first chunk");
        assert_eq!(first.to_vec(), b"abcd");
        assert!(buf.take_full_chunk().is_none());

        let tail = buf.take_all().expect("tail");
        assert_eq!(tail.to_vec(), b"efg");
        assert!(buf.take_all().is_none());
        assert!(buf.bytes.is_empty());
    }
}
