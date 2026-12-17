// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Async positioned file I/O offloaded to Arty's blocking pool.

use std::alloc::Allocator;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::Arc;

use arty::task::{Context, Scheduler};
use bytesbuf::{BytesBuf, BytesView};

use crate::zero_uninit_slice;

/// Async file handle offloading positioned reads/writes to Arty's blocking worker pool.
#[derive(Clone, Debug)]
pub struct MioFile {
    file: Arc<File>,
    scheduler: Scheduler,
}

impl MioFile {
    /// Opens a file with the given [`OpenOptions`].
    pub fn open(cx: &Context, path: impl AsRef<Path>, opts: &OpenOptions) -> io::Result<Self> {
        let file = opts.open(path)?;
        Ok(Self {
            file: Arc::new(file),
            scheduler: cx.scheduler().clone(),
        })
    }

    /// Reads up to `len` bytes starting at `offset` into `into`.
    pub async fn read_at<A: Allocator + Clone + Send + 'static>(
        &self,
        offset: u64,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        let file = Arc::clone(&self.file);
        self.scheduler
            .spawn_blocking(move || {
                if into.remaining_capacity() < len {
                    into.reserve(len);
                }
                let unfilled = into.first_unfilled_slice();
                let cap = unfilled.len().min(len);
                let dst = zero_uninit_slice(&mut unfilled[..cap]);
                let n = read_at_sync(&file, offset, dst)?;
                // SAFETY: `dst[..n]` was filled by `read_at_sync` (and initialized above).
                unsafe {
                    into.advance(n);
                }
                Ok((n, into))
            })
            .await
            .map_err(io::Error::other)?
    }

    /// Writes all slices of `data` starting at `offset`.
    pub async fn write_at(&self, mut offset: u64, data: BytesView) -> io::Result<usize> {
        let file = Arc::clone(&self.file);
        self.scheduler
            .spawn_blocking(move || {
                let mut total = 0;
                for slice in data.slices() {
                    let mut rem = slice;
                    while !rem.is_empty() {
                        let n = write_at_sync(&file, offset, rem)?;
                        if n == 0 {
                            return Err(io::Error::new(io::ErrorKind::WriteZero, "file write_at returned 0"));
                        }
                        offset += n as u64;
                        total += n;
                        rem = &rem[n..];
                    }
                }
                Ok(total)
            })
            .await
            .map_err(io::Error::other)?
    }
}

#[cfg(windows)]
fn read_at_sync(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    use std::os::windows::fs::FileExt as _;
    file.seek_read(buf, offset)
}

#[cfg(unix)]
fn read_at_sync(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    use std::os::unix::fs::FileExt as _;
    file.read_at(buf, offset)
}

#[cfg(windows)]
fn write_at_sync(file: &File, offset: u64, buf: &[u8]) -> io::Result<usize> {
    use std::os::windows::fs::FileExt as _;
    file.seek_write(buf, offset)
}

#[cfg(unix)]
fn write_at_sync(file: &File, offset: u64, buf: &[u8]) -> io::Result<usize> {
    use std::os::unix::fs::FileExt as _;
    file.write_at(buf, offset)
}
