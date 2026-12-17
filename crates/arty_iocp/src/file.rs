// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Win32 IOCP overlapped File I/O supporting BOTH buffered overlapped I/O
//! and `FILE_FLAG_NO_BUFFERING` 4 KiB direct DMA (`(ptr & 4095) == 0`) with
//! automatic aligned bounce fallback.

use std::alloc::Allocator;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::ptr;
use std::sync::Arc;

use arty::io::ContextHandle;
use arty::task::Context;
use bytesbuf::{BytesBuf, BytesView};
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_ALWAYS, OPEN_EXISTING, ReadFile, WriteFile,
};

use crate::driver::{IocpContext, OpState, finish_submit};

/// Required sector alignment for `FILE_FLAG_NO_BUFFERING` unbuffered DMA.
pub(crate) const DMA_ALIGN: usize = 4096;

/// Native Win32 IOCP overlapped async file.
#[derive(Debug)]
pub struct IocpFile {
    handle: HANDLE,
    no_buffering: bool,
    _context: ContextHandle<IocpContext>,
}

// SAFETY: Win32 file `HANDLE` with `FILE_FLAG_OVERLAPPED` and explicit byte
// offsets in each `OVERLAPPED` is safe to send and share across threads.
unsafe impl Send for IocpFile {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for IocpFile {}

impl Drop for IocpFile {
    fn drop(&mut self) {
        if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
            // SAFETY: Owned file handle closed once on drop.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

impl IocpFile {
    /// Opens or creates an overlapped file associated with Arty's IOCP driver.
    ///
    /// When `no_buffering` is `true`, passes `FILE_FLAG_NO_BUFFERING` for 4 KiB
    /// zero-copy DMA bypassing the Windows page cache.
    pub fn open(cx: &Context, path: impl AsRef<Path>, create: bool, truncate: bool, no_buffering: bool) -> io::Result<Self> {
        let context = IocpContext::from_task(cx)?;
        let wide: Vec<u16> = path.as_ref().as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let disposition = if create && truncate {
            CREATE_ALWAYS
        } else if create {
            OPEN_ALWAYS
        } else {
            OPEN_EXISTING
        };
        let mut flags = FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED;
        if no_buffering {
            flags |= FILE_FLAG_NO_BUFFERING;
        }
        // SAFETY: Valid null-terminated UTF-16 path and Win32 creation flags.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                disposition,
                flags,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        if let Err(err) = context.associate(handle) {
            // SAFETY: Cleaning up unassociated file handle.
            unsafe { CloseHandle(handle) };
            return Err(err);
        }
        Ok(Self {
            handle,
            no_buffering,
            _context: context,
        })
    }

    /// Reads up to `len` bytes at `offset` into `into`.
    ///
    /// Under `FILE_FLAG_NO_BUFFERING`, if `into`'s first unfilled slice is 4 KiB
    /// aligned and `offset`/`len` are 4 KiB multiples, performs **zero-copy DMA**
    /// directly into `into`; otherwise falls back transparently to a 4 KiB-aligned
    /// bounce buffer and copies into `into` slice-by-slice.
    pub async fn read_at<A: Allocator + Clone + Send + 'static>(
        &self,
        offset: u64,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        if len == 0 {
            return Ok((0, into));
        }
        if into.remaining_capacity() < len {
            if self.no_buffering {
                into.reserve_aligned(len, DMA_ALIGN);
            } else {
                into.reserve(len);
            }
        }
        let (ptr_addr, cap) = {
            let unfilled = into.first_unfilled_slice();
            (unfilled.as_mut_ptr().addr(), unfilled.len().min(len))
        };

        let aligned_ok = !self.no_buffering
            || ((ptr_addr & (DMA_ALIGN - 1)) == 0
                && (cap & (DMA_ALIGN - 1)) == 0
                && (offset & ((DMA_ALIGN - 1) as u64)) == 0);

        if aligned_ok {
            let fut = {
                let ptr = into.first_unfilled_slice().as_mut_ptr().cast::<u8>();
                let guard = into.extend_lifetime();
                self.submit_read_raw(offset, ptr, cap, Some(guard))
            };
            let n = match fut.await {
                Ok(n) => n as usize,
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => 0,
                Err(e) => return Err(e),
            };
            // SAFETY: `ReadFile` initialized `n` bytes in `into`'s first unfilled slice.
            unsafe {
                into.advance(n);
            }
            return Ok((n, into));
        }

        // Unaligned NO_BUFFERING fallback: read into 4 KiB-aligned bounce buffer,
        // then copy the requested sub-range into caller's `into`.
        let aligned_offset = offset & !((DMA_ALIGN - 1) as u64);
        let head_skip = usize::try_from(offset - aligned_offset).expect("< 4096");
        let aligned_len = (head_skip + len).next_multiple_of(DMA_ALIGN);
        let mut bounce = BytesBuf::with_capacity_aligned(aligned_len, DMA_ALIGN);
        let fut = {
            let bounce_ptr = bounce.first_unfilled_slice().as_mut_ptr().cast::<u8>();
            debug_assert_eq!(bounce_ptr.addr() & (DMA_ALIGN - 1), 0);
            let guard = bounce.extend_lifetime();
            self.submit_read_raw(aligned_offset, bounce_ptr, aligned_len, Some(guard))
        };
        let raw_read = match fut.await {
            Ok(n) => n as usize,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => 0,
            Err(e) => return Err(e),
        };
        // SAFETY: `ReadFile` initialized `raw_read` bytes in `bounce`.
        unsafe {
            bounce.advance(raw_read);
        }
        let view = bounce.into_view();
        if raw_read <= head_skip {
            return Ok((0, into));
        }
        let copy_len = (raw_read - head_skip).min(len);
        let sub = view.range(head_skip..head_skip + copy_len);
        for s in sub.slices() {
            into.put_slice(s);
        }
        Ok((copy_len, into))
    }

    /// Writes all bytes of `data` starting at `offset`.
    ///
    /// Under `FILE_FLAG_NO_BUFFERING`, writes slices that are 4 KiB aligned and
    /// 4 KiB-sized directly via zero-copy DMA; unaligned slices are staged into
    /// a 4 KiB-aligned bounce buffer via `put_slice` (never zero-copy `put_bytes`).
    pub async fn write_at(&self, mut offset: u64, mut data: BytesView) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let all_dma_aligned = !self.no_buffering
            || ((offset & ((DMA_ALIGN - 1) as u64)) == 0
                && data.slices().all(|s| {
                    s.is_empty() || ((s.as_ptr().addr() & (DMA_ALIGN - 1)) == 0 && (s.len() & (DMA_ALIGN - 1)) == 0)
                }));

        if all_dma_aligned {
            let mut total = 0;
            while !data.is_empty() {
                let fut = {
                    let slice = data.first_slice();
                    let guard = data.extend_lifetime();
                    self.submit_write_raw(offset, slice.as_ptr(), slice.len(), Some(guard))
                };
                let n = fut.await? as usize;
                offset += n as u64;
                total += n;
                data.advance(n);
            }
            return Ok(total);
        }

        // Unaligned NO_BUFFERING bounce fallback: copy slice-by-slice into 4 KiB-aligned buffer.
        if (offset & ((DMA_ALIGN - 1) as u64)) != 0 || (data.len() & (DMA_ALIGN - 1)) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "FILE_FLAG_NO_BUFFERING write requires 4 KiB-aligned offset and length",
            ));
        }
        let mut bounce = BytesBuf::with_capacity_aligned(data.len(), DMA_ALIGN);
        for s in data.slices() {
            bounce.put_slice(s);
        }
        let bounce_view = bounce.into_view();
        let fut = {
            let slice = bounce_view.first_slice();
            debug_assert_eq!(slice.as_ptr().addr() & (DMA_ALIGN - 1), 0);
            let guard = bounce_view.extend_lifetime();
            self.submit_write_raw(offset, slice.as_ptr(), slice.len(), Some(guard))
        };
        Ok(fut.await? as usize)
    }

    fn submit_read_raw(
        &self,
        offset: u64,
        ptr: *mut u8,
        len: usize,
        guard: Option<bytesbuf::MemoryGuard>,
    ) -> crate::driver::IocpOpFuture {
        let op = OpState::new(offset, guard);
        let ov = Arc::into_raw(Arc::clone(&op))
            .cast::<windows_sys::Win32::System::IO::OVERLAPPED>()
            .cast_mut();
        let mut read: u32 = 0;
        // SAFETY: `ptr` is valid for `len` writable bytes pinned by `guard` inside `OpState`.
        let ok = unsafe {
            ReadFile(
                self.handle,
                ptr.cast(),
                u32::try_from(len).unwrap_or(u32::MAX),
                &raw mut read,
                ov,
            )
        };
        let err = if ok != 0 {
            0
        } else {
            io::Error::last_os_error().raw_os_error().unwrap_or(0)
        };
        if ok == 0 && err == 38 {
            // SAFETY: Sync `ERROR_HANDLE_EOF`; reclaim kernel Arc.
            let _reclaimed = unsafe { Arc::from_raw(Arc::as_ptr(&op)) };
            return crate::driver::IocpOpFuture::ready(Ok(0));
        }
        finish_submit(self.handle, op, ok != 0, read, err)
    }

    fn submit_write_raw(
        &self,
        offset: u64,
        ptr: *const u8,
        len: usize,
        guard: Option<bytesbuf::MemoryGuard>,
    ) -> crate::driver::IocpOpFuture {
        let op = OpState::new(offset, guard);
        let ov = Arc::into_raw(Arc::clone(&op))
            .cast::<windows_sys::Win32::System::IO::OVERLAPPED>()
            .cast_mut();
        let mut written: u32 = 0;
        // SAFETY: `ptr` is valid for `len` readable bytes pinned by `guard` inside `OpState`.
        let ok = unsafe {
            WriteFile(
                self.handle,
                ptr.cast(),
                u32::try_from(len).unwrap_or(u32::MAX),
                &raw mut written,
                ov,
            )
        };
        let err = if ok != 0 {
            0
        } else {
            io::Error::last_os_error().raw_os_error().unwrap_or(0)
        };
        finish_submit(self.handle, op, ok != 0, written, err)
    }
}
