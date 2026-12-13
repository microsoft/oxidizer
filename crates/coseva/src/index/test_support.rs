// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io::{self, Read, Seek, SeekFrom};

pub(super) struct SparseSource {
    length: u64,
    position: u64,
}

impl SparseSource {
    pub(super) const fn new(length: u64) -> Self {
        Self { length, position: 0 }
    }
}

impl Read for SparseSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = usize::try_from(self.length.saturating_sub(self.position)).unwrap_or(usize::MAX);
        let len = remaining.min(buf.len());
        buf[..len].fill(b'x');
        self.position += len as u64;
        Ok(len)
    }
}

impl Seek for SparseSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.position = match pos {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.length.checked_add_signed(delta),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}
