// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Windows 11 `IoRing` v3 File engine sharing the worker's
//! [`PinnedSlabPool`](crate::slab::PinnedSlabPool) with Winsock RIO for
//! verified Disk (`IoRing`) -> Network (`RIO`) zero-copy transfers.

use std::alloc::Allocator;
use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytesbuf::{BytesBuf, BytesView};
use parking_lot::Mutex;
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS, OPEN_EXISTING,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Threading::INFINITE;

use crate::slab::{PinnedSlabPool, RecvPool, SlabRegistry};

type HioRing = *mut c_void;
type HResult = i32;

const IORING_VERSION_3: u32 = 300;
const IORING_REF_RAW: u32 = 0;
const IORING_REF_REGISTERED: u32 = 1;
const S_OK: HResult = 0;

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingCapabilities {
    max_version: u32,
    max_submission_queue_size: u32,
    max_completion_queue_size: u32,
    feature_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingCreateFlags {
    required: u32,
    advisory: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingBufferInfo {
    address: *mut c_void,
    length: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingRegisteredBuffer {
    buffer_index: u32,
    offset: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union IoRingBufferRefUnion {
    address: *mut c_void,
    index_and_offset: IoRingRegisteredBuffer,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingBufferRef {
    kind: u32,
    buffer: IoRingBufferRefUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
union IoRingHandleRefUnion {
    handle: HANDLE,
    index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingHandleRef {
    kind: u32,
    handle: IoRingHandleRefUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingCqe {
    user_data: usize,
    result_code: HResult,
    information: usize,
}

type FnQueryCapabilities = unsafe extern "system" fn(*mut IoRingCapabilities) -> HResult;
type FnCreateIoRing = unsafe extern "system" fn(u32, IoRingCreateFlags, u32, u32, *mut HioRing) -> HResult;
type FnCloseIoRing = unsafe extern "system" fn(HioRing) -> HResult;
type FnBuildRegisterBuffers = unsafe extern "system" fn(HioRing, u32, *const IoRingBufferInfo, usize) -> HResult;
type FnBuildReadFile = unsafe extern "system" fn(HioRing, IoRingHandleRef, IoRingBufferRef, u32, u64, usize, u32) -> HResult;
type FnBuildWriteFile = unsafe extern "system" fn(HioRing, IoRingHandleRef, IoRingBufferRef, u32, u64, u32, usize, u32) -> HResult;
type FnSubmitIoRing = unsafe extern "system" fn(HioRing, u32, u32, *mut u32) -> HResult;
type FnPopCompletion = unsafe extern "system" fn(HioRing, *mut IoRingCqe) -> HResult;

struct IoRingFns {
    query_capabilities: FnQueryCapabilities,
    create_io_ring: FnCreateIoRing,
    close_io_ring: FnCloseIoRing,
    build_register_buffers: FnBuildRegisterBuffers,
    build_read_file: FnBuildReadFile,
    build_write_file: FnBuildWriteFile,
    submit_io_ring: FnSubmitIoRing,
    pop_completion: FnPopCompletion,
}

fn load_symbol<T>(module: windows_sys::Win32::Foundation::HMODULE, name: &[u8]) -> io::Result<T> {
    // SAFETY: `module` is live `kernelbase.dll` and `name` is NUL-terminated ASCII.
    let ptr = unsafe { GetProcAddress(module, name.as_ptr()) }.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!("missing kernelbase symbol {:?}", std::str::from_utf8(name)),
        )
    })?;
    // SAFETY: Signature matches Windows 11 `ioringapi.h`.
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

fn load_ioring_fns() -> io::Result<IoRingFns> {
    // SAFETY: `kernelbase.dll` is loaded in every Win32 process.
    let module = unsafe { GetModuleHandleA(c"kernelbase.dll".as_ptr().cast()) };
    if module.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(IoRingFns {
        query_capabilities: load_symbol(module, b"QueryIoRingCapabilities\0")?,
        create_io_ring: load_symbol(module, b"CreateIoRing\0")?,
        close_io_ring: load_symbol(module, b"CloseIoRing\0")?,
        build_register_buffers: load_symbol(module, b"BuildIoRingRegisterBuffers\0")?,
        build_read_file: load_symbol(module, b"BuildIoRingReadFile\0")?,
        build_write_file: load_symbol(module, b"BuildIoRingWriteFile\0")?,
        submit_io_ring: load_symbol(module, b"SubmitIoRing\0")?,
        pop_completion: load_symbol(module, b"PopIoRingCompletion\0")?,
    })
}

fn hr_to_io(hr: HResult) -> io::Result<()> {
    if hr >= 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(hr)) }
}

struct RingGuard {
    ring: HioRing,
    fns: IoRingFns,
}

// SAFETY: Access to `HioRing` is serialized under `Mutex<RingGuard>`.
unsafe impl Send for RingGuard {}

impl Drop for RingGuard {
    fn drop(&mut self) {
        if !self.ring.is_null() {
            // SAFETY: Closing owned `HioRing` once on drop.
            unsafe {
                (self.fns.close_io_ring)(self.ring);
            }
        }
    }
}

pub(crate) struct IoRingEngine {
    ring: Mutex<RingGuard>,
    recv_pool: RecvPool,
    registry: SlabRegistry<u32>,
    next_user_data: AtomicUsize,
}

impl std::fmt::Debug for IoRingEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IoRingEngine")
            .field("slot_size", &self.recv_pool.slot_size())
            .field("slot_count", &self.recv_pool.slot_count())
            .finish_non_exhaustive()
    }
}

impl IoRingEngine {
    pub(crate) fn new(slab_pool: PinnedSlabPool) -> io::Result<Self> {
        let fns = load_ioring_fns()?;
        let mut caps = IoRingCapabilities {
            max_version: 0,
            max_submission_queue_size: 0,
            max_completion_queue_size: 0,
            feature_flags: 0,
        };
        // SAFETY: Querying OS `IoRing` capabilities.
        hr_to_io(unsafe { (fns.query_capabilities)(&raw mut caps) })?;
        if caps.max_version < IORING_VERSION_3 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "Windows 11 IoRing v3 (300) required; host supports max_version={}",
                    caps.max_version
                ),
            ));
        }

        let mut ring: HioRing = ptr::null_mut();
        let flags = IoRingCreateFlags { required: 0, advisory: 0 };
        // SAFETY: Creating Windows 11 `IoRing` v3 with 64 SQ / 128 CQ entries.
        hr_to_io(unsafe { (fns.create_io_ring)(IORING_VERSION_3, flags, 64, 128, &raw mut ring) })?;
        let guard = RingGuard { ring, fns };

        let slot_count = slab_pool.slot_count();
        let slot_size = u32::try_from(slab_pool.slot_size()).expect("slot_size fits u32");
        let buf_infos: Vec<IoRingBufferInfo> = (0..slot_count)
            .map(|i| {
                let idx = u32::try_from(i).expect("slot index fits u32");
                IoRingBufferInfo {
                    address: slab_pool.slot_ptr(idx).as_ptr().cast(),
                    length: slot_size,
                }
            })
            .collect();
        let reg_user_data = 1usize;
        // SAFETY: Registering live pinned slots inside `slab_pool`.
        hr_to_io(unsafe {
            (guard.fns.build_register_buffers)(
                guard.ring,
                u32::try_from(buf_infos.len()).expect("slot_count fits u32"),
                buf_infos.as_ptr(),
                reg_user_data,
            )
        })?;
        let mut submitted: u32 = 0;
        // SAFETY: Submitting buffer registration SQE and waiting for its completion.
        hr_to_io(unsafe { (guard.fns.submit_io_ring)(guard.ring, 1, INFINITE, &raw mut submitted) })?;
        let cqe = pop_one_cqe(&guard)?;
        debug_assert_eq!(cqe.user_data, reg_user_data);
        hr_to_io(cqe.result_code)?;

        let registry = SlabRegistry::new();
        let _ = registry
            .register_pool(&slab_pool, 0)
            .ok_or_else(|| io::Error::other("IoRing SlabRegistry full"))?;
        let recv_pool = RecvPool::new(slab_pool);

        Ok(Self {
            ring: Mutex::new(guard),
            recv_pool,
            registry,
            next_user_data: AtomicUsize::new(2),
        })
    }
}

fn pop_one_cqe(guard: &RingGuard) -> io::Result<IoRingCqe> {
    let mut cqe = IoRingCqe {
        user_data: 0,
        result_code: 0,
        information: 0,
    };
    // SAFETY: Live `HioRing`; must check `hr == S_OK` (0) because empty returns positive `S_FALSE` (1).
    let hr = unsafe { (guard.fns.pop_completion)(guard.ring, &raw mut cqe) };
    if hr != S_OK {
        return Err(io::Error::other(format!(
            "PopIoRingCompletion returned non-S_OK HRESULT 0x{:08x}",
            hr.cast_unsigned()
        )));
    }
    Ok(cqe)
}

#[derive(Debug)]
pub(crate) struct IoRingFile {
    engine: Arc<IoRingEngine>,
    handle: HANDLE,
}

// SAFETY: `IoRingEngine` serializes ring access under `Mutex` and Win32 overlapped `HANDLE` is `Send + Sync`.
unsafe impl Send for IoRingFile {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for IoRingFile {}

impl Drop for IoRingFile {
    fn drop(&mut self) {
        if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
            // SAFETY: Closing owned Win32 file handle once on drop.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

impl IoRingFile {
    pub(crate) fn open(engine: Arc<IoRingEngine>, path: &Path, opts: crate::fs::OpenOptions) -> io::Result<Self> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut access = 0u32;
        if opts.read {
            access |= GENERIC_READ;
        }
        if opts.write {
            access |= GENERIC_WRITE;
        }
        let disposition = if opts.create && opts.truncate {
            CREATE_ALWAYS
        } else if opts.create {
            OPEN_ALWAYS
        } else {
            OPEN_EXISTING
        };
        // SAFETY: Valid UTF-16 path and Win32 flags.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                disposition,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { engine, handle })
    }

    pub(crate) fn read_into_slab(&self, offset: u64, len: usize) -> io::Result<BytesBuf> {
        let mut buf = self
            .engine
            .recv_pool
            .try_acquire_buf()
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "shared PinnedSlabPool exhausted"))?;
        let want = len.min(buf.remaining_capacity());
        let ptr = buf.first_unfilled_slice().as_ptr().cast::<u8>();
        let m = self
            .engine
            .registry
            .lookup(ptr, want)
            .ok_or_else(|| io::Error::other("RecvPool slot not found in IoRing SlabRegistry"))?;
        let slot_index = u32::try_from(m.first_slot).expect("slot index fits u32");
        let slot_offset = u32::try_from(m.offset - m.first_slot * self.engine.recv_pool.slot_size()).expect("in-slot offset fits u32");

        let handle_ref = IoRingHandleRef {
            kind: IORING_REF_RAW,
            handle: IoRingHandleRefUnion { handle: self.handle },
        };
        let buf_ref = IoRingBufferRef {
            kind: IORING_REF_REGISTERED,
            buffer: IoRingBufferRefUnion {
                index_and_offset: IoRingRegisteredBuffer {
                    buffer_index: slot_index,
                    offset: slot_offset,
                },
            },
        };
        let user_data = self.engine.next_user_data.fetch_add(1, Ordering::Relaxed);
        let bytes_read = {
            let guard = self.engine.ring.lock();
            // SAFETY: Registered buffer slot is exclusively owned by `buf` until completion returns.
            hr_to_io(unsafe {
                (guard.fns.build_read_file)(
                    guard.ring,
                    handle_ref,
                    buf_ref,
                    u32::try_from(want).expect("want fits u32"),
                    offset,
                    user_data,
                    0,
                )
            })?;
            let mut submitted: u32 = 0;
            // SAFETY: Submitting SQE and waiting for 1 completion.
            hr_to_io(unsafe { (guard.fns.submit_io_ring)(guard.ring, 1, INFINITE, &raw mut submitted) })?;
            let cqe = pop_one_cqe(&guard)?;
            debug_assert_eq!(cqe.user_data, user_data);
            if cqe.result_code.cast_unsigned() == 0x8007_0026 {
                0
            } else {
                hr_to_io(cqe.result_code)?;
                cqe.information
            }
        };
        // SAFETY: `IoRing` wrote `bytes_read` bytes into `buf`'s registered slab slot.
        unsafe {
            buf.advance(bytes_read);
        }
        Ok(buf)
    }

    pub(crate) fn read_at<A: Allocator + Clone + Send + 'static>(
        &self,
        offset: u64,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        if len == 0 {
            return Ok((0, into));
        }
        if into.remaining_capacity() == 0 {
            into.reserve_in(len.min(self.engine.recv_pool.slot_size()), self.engine.recv_pool.pool());
        }
        let (ptr, cap) = {
            let unfilled = into.first_unfilled_slice();
            (unfilled.as_mut_ptr().cast::<u8>(), unfilled.len().min(len))
        };
        let buf_ref = if let Some(m) = self.engine.registry.lookup(ptr, cap)
            && m.first_slot == m.last_slot
        {
            let slot_index = u32::try_from(m.first_slot).expect("slot index fits u32");
            let slot_offset = u32::try_from(m.offset - m.first_slot * self.engine.recv_pool.slot_size()).expect("in-slot offset fits u32");
            IoRingBufferRef {
                kind: IORING_REF_REGISTERED,
                buffer: IoRingBufferRefUnion {
                    index_and_offset: IoRingRegisteredBuffer {
                        buffer_index: slot_index,
                        offset: slot_offset,
                    },
                },
            }
        } else {
            IoRingBufferRef {
                kind: IORING_REF_RAW,
                buffer: IoRingBufferRefUnion { address: ptr.cast() },
            }
        };
        let handle_ref = IoRingHandleRef {
            kind: IORING_REF_RAW,
            handle: IoRingHandleRefUnion { handle: self.handle },
        };
        let user_data = self.engine.next_user_data.fetch_add(1, Ordering::Relaxed);
        let bytes_read = {
            let guard = self.engine.ring.lock();
            // SAFETY: `ptr` is valid for `cap` writable bytes until completion returns.
            hr_to_io(unsafe {
                (guard.fns.build_read_file)(
                    guard.ring,
                    handle_ref,
                    buf_ref,
                    u32::try_from(cap).expect("cap fits u32"),
                    offset,
                    user_data,
                    0,
                )
            })?;
            let mut submitted: u32 = 0;
            // SAFETY: Submitting SQE and waiting for 1 completion.
            hr_to_io(unsafe { (guard.fns.submit_io_ring)(guard.ring, 1, INFINITE, &raw mut submitted) })?;
            let cqe = pop_one_cqe(&guard)?;
            debug_assert_eq!(cqe.user_data, user_data);
            if cqe.result_code.cast_unsigned() == 0x8007_0026 {
                0
            } else {
                hr_to_io(cqe.result_code)?;
                cqe.information
            }
        };
        // SAFETY: `IoRing` initialized `bytes_read` bytes in `into`.
        unsafe {
            into.advance(bytes_read);
        }
        Ok((bytes_read, into))
    }

    pub(crate) fn write_at(&self, mut offset: u64, data: &BytesView) -> io::Result<usize> {
        let mut total = 0usize;
        for slice in data.slices() {
            if slice.is_empty() {
                continue;
            }
            let handle_ref = IoRingHandleRef {
                kind: IORING_REF_RAW,
                handle: IoRingHandleRefUnion { handle: self.handle },
            };
            let buf_ref = if let Some(m) = self.engine.registry.lookup(slice.as_ptr(), slice.len())
                && m.first_slot == m.last_slot
            {
                let slot_index = u32::try_from(m.first_slot).expect("slot index fits u32");
                let slot_offset =
                    u32::try_from(m.offset - m.first_slot * self.engine.recv_pool.slot_size()).expect("in-slot offset fits u32");
                IoRingBufferRef {
                    kind: IORING_REF_REGISTERED,
                    buffer: IoRingBufferRefUnion {
                        index_and_offset: IoRingRegisteredBuffer {
                            buffer_index: slot_index,
                            offset: slot_offset,
                        },
                    },
                }
            } else {
                IoRingBufferRef {
                    kind: IORING_REF_RAW,
                    buffer: IoRingBufferRefUnion {
                        address: slice.as_ptr().cast_mut().cast(),
                    },
                }
            };
            let user_data = self.engine.next_user_data.fetch_add(1, Ordering::Relaxed);
            let written = {
                let guard = self.engine.ring.lock();
                // SAFETY: `slice` stays borrowed and immutable until completion returns.
                hr_to_io(unsafe {
                    (guard.fns.build_write_file)(
                        guard.ring,
                        handle_ref,
                        buf_ref,
                        u32::try_from(slice.len()).expect("slice fits u32"),
                        offset,
                        0,
                        user_data,
                        0,
                    )
                })?;
                let mut submitted: u32 = 0;
                // SAFETY: Submitting write SQE and waiting for 1 completion.
                hr_to_io(unsafe { (guard.fns.submit_io_ring)(guard.ring, 1, INFINITE, &raw mut submitted) })?;
                let cqe = pop_one_cqe(&guard)?;
                debug_assert_eq!(cqe.user_data, user_data);
                hr_to_io(cqe.result_code)?;
                cqe.information
            };
            offset += written as u64;
            total += written;
        }
        Ok(total)
    }
}
