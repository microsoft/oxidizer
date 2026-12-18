// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Raw Linux `io_uring` kernel ABI definitions and syscall wrappers
//! (`SYS_io_uring_setup`, `SYS_io_uring_enter`, `SYS_io_uring_register`).

#![cfg(target_os = "linux")]

use std::ffi::c_void;
use std::io;
use std::ptr;

// Setup flags (`io_uring_params.flags`).
pub(crate) const IORING_SETUP_CQSIZE: u32 = 1 << 3;
pub(crate) const IORING_SETUP_COOP_TASKRUN: u32 = 1 << 8;
pub(crate) const IORING_SETUP_SINGLE_ISSUER: u32 = 1 << 12;
pub(crate) const IORING_SETUP_DEFER_TASKRUN: u32 = 1 << 13;

// Feature flags (`io_uring_params.features`).
pub(crate) const IORING_FEAT_SINGLE_MMAP: u32 = 1 << 0;
pub(crate) const IORING_FEAT_EXT_ARG: u32 = 1 << 8;

// `io_uring_enter` flags.
pub(crate) const IORING_ENTER_GETEVENTS: u32 = 1 << 0;
pub(crate) const IORING_ENTER_EXT_ARG: u32 = 1 << 3;

// `io_uring_register` opcodes.
pub(crate) const IORING_REGISTER_BUFFERS: u32 = 0;
pub(crate) const IORING_UNREGISTER_BUFFERS: u32 = 1;
pub(crate) const IORING_REGISTER_PROBE: u32 = 8;

// `io_uring_probe_op.flags`.
pub(crate) const IO_URING_OP_SUPPORTED: u16 = 1 << 0;

// `mmap` offsets.
pub(crate) const IORING_OFF_SQ_RING: i64 = 0;
pub(crate) const IORING_OFF_CQ_RING: i64 = 0x0800_0000;
pub(crate) const IORING_OFF_SQES: i64 = 0x1000_0000;

// SQE opcodes.
pub(crate) const IORING_OP_READ_FIXED: u8 = 4;
pub(crate) const IORING_OP_WRITE_FIXED: u8 = 5;
pub(crate) const IORING_OP_POLL_ADD: u8 = 6;
pub(crate) const IORING_OP_SENDMSG: u8 = 9;
pub(crate) const IORING_OP_RECVMSG: u8 = 10;
pub(crate) const IORING_OP_TIMEOUT: u8 = 11;
pub(crate) const IORING_OP_ACCEPT: u8 = 13;
pub(crate) const IORING_OP_ASYNC_CANCEL: u8 = 14;
pub(crate) const IORING_OP_CONNECT: u8 = 16;
pub(crate) const IORING_OP_READ: u8 = 22;
pub(crate) const IORING_OP_WRITE: u8 = 23;
pub(crate) const IORING_OP_SEND: u8 = 26;
pub(crate) const IORING_OP_RECV: u8 = 27;
pub(crate) const IORING_OP_SHUTDOWN: u8 = 34;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct IoSqringOffsets {
    pub(crate) head: u32,
    pub(crate) tail: u32,
    pub(crate) ring_mask: u32,
    pub(crate) ring_entries: u32,
    pub(crate) flags: u32,
    pub(crate) dropped: u32,
    pub(crate) array: u32,
    pub(crate) resv1: u32,
    pub(crate) user_addr: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct IoCqringOffsets {
    pub(crate) head: u32,
    pub(crate) tail: u32,
    pub(crate) ring_mask: u32,
    pub(crate) ring_entries: u32,
    pub(crate) overflow: u32,
    pub(crate) cqes: u32,
    pub(crate) flags: u32,
    pub(crate) resv1: u32,
    pub(crate) user_addr: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct IoUringParams {
    pub(crate) sq_entries: u32,
    pub(crate) cq_entries: u32,
    pub(crate) flags: u32,
    pub(crate) sq_thread_cpu: u32,
    pub(crate) sq_thread_idle: u32,
    pub(crate) features: u32,
    pub(crate) wq_fd: u32,
    pub(crate) resv: [u32; 3],
    pub(crate) sq_off: IoSqringOffsets,
    pub(crate) cq_off: IoCqringOffsets,
}

/// 64-byte Linux `struct io_uring_sqe`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct IoUringSqe {
    pub(crate) opcode: u8,
    pub(crate) flags: u8,
    pub(crate) ioprio: u16,
    pub(crate) fd: i32,
    /// `off` / `addr2` / `cmd_op`.
    pub(crate) off: u64,
    /// `addr` / `splice_off_in`.
    pub(crate) addr: u64,
    pub(crate) len: u32,
    /// Opcode-specific flags (`rw_flags`, `msg_flags`, `accept_flags`, `poll32_events`, etc.).
    pub(crate) op_flags: u32,
    pub(crate) user_data: u64,
    /// `buf_index` / `buf_group`.
    pub(crate) buf_index: u16,
    pub(crate) personality: u16,
    pub(crate) splice_fd_in: i32,
    pub(crate) addr3: u64,
    pub(crate) pad2: u64,
}

/// 16-byte Linux `struct io_uring_cqe`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct IoUringCqe {
    pub(crate) user_data: u64,
    pub(crate) res: i32,
    pub(crate) flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct IoUringProbeOp {
    pub(crate) op: u8,
    pub(crate) resv: u8,
    pub(crate) flags: u16,
    pub(crate) resv2: u32,
}

pub(crate) const PROBE_OPS_LEN: usize = 64;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct IoUringProbe {
    pub(crate) last_op: u8,
    pub(crate) ops_len: u8,
    pub(crate) resv: u16,
    pub(crate) resv2: [u32; 3],
    pub(crate) ops: [IoUringProbeOp; PROBE_OPS_LEN],
}

impl Default for IoUringProbe {
    fn default() -> Self {
        Self {
            last_op: 0,
            ops_len: 0,
            resv: 0,
            resv2: [0; 3],
            ops: [IoUringProbeOp::default(); PROBE_OPS_LEN],
        }
    }
}

impl IoUringProbe {
    #[inline]
    pub(crate) fn is_supported(&self, op: u8) -> bool {
        let idx = usize::from(op);
        idx <= usize::from(self.last_op)
            && idx < usize::from(self.ops_len)
            && idx < PROBE_OPS_LEN
            && (self.ops[idx].flags & IO_URING_OP_SUPPORTED) != 0
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct KernelTimespec {
    pub(crate) tv_sec: i64,
    pub(crate) tv_nsec: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct IoUringGetEventsArg {
    pub(crate) sigmask: u64,
    pub(crate) sigmask_sz: u32,
    pub(crate) pad: u32,
    pub(crate) ts: u64,
}

const _: () = {
    assert!(size_of::<IoUringSqe>() == 64);
    assert!(size_of::<IoUringCqe>() == 16);
    assert!(size_of::<IoUringGetEventsArg>() == 24);
};

/// Invokes Linux `io_uring_setup(2)`.
///
/// # Safety
///
/// Caller passes a valid mutable [`IoUringParams`] pointer; the returned fd must be closed by caller.
pub(crate) unsafe fn io_uring_setup(entries: u32, params: &mut IoUringParams) -> io::Result<i32> {
    // SAFETY: Standard `SYS_io_uring_setup` syscall with valid out-pointer.
    let rc = unsafe { libc::syscall(libc::SYS_io_uring_setup, entries, ptr::from_mut(params)) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        #[expect(clippy::cast_possible_truncation, reason = "Linux file descriptors fit i32")]
        Ok(rc as i32)
    }
}

/// Invokes Linux `io_uring_enter(2)` without extended arguments.
///
/// # Safety
///
/// `fd` must be a live `io_uring` file descriptor.
pub(crate) unsafe fn io_uring_enter(fd: i32, to_submit: u32, min_complete: u32, flags: u32) -> io::Result<u32> {
    // SAFETY: Standard `SYS_io_uring_enter` syscall on live ring fd.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_io_uring_enter,
            fd,
            to_submit,
            min_complete,
            flags,
            ptr::null::<c_void>(),
            0usize,
        )
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "non-negative submitted count fits u32"
        )]
        Ok(rc as u32)
    }
}

/// Invokes Linux `io_uring_enter(2)` with `IORING_ENTER_EXT_ARG` for timeout-bounded waiting.
///
/// # Safety
///
/// `fd` must be a live `io_uring` file descriptor supporting `IORING_FEAT_EXT_ARG` and `arg` must stay valid during the syscall.
pub(crate) unsafe fn io_uring_enter_ext(
    fd: i32,
    to_submit: u32,
    min_complete: u32,
    flags: u32,
    arg: &IoUringGetEventsArg,
) -> io::Result<u32> {
    // SAFETY: `IORING_ENTER_EXT_ARG` takes a pointer to `IoUringGetEventsArg` and its byte size.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_io_uring_enter,
            fd,
            to_submit,
            min_complete,
            flags | IORING_ENTER_EXT_ARG,
            ptr::from_ref(arg).cast::<c_void>(),
            size_of::<IoUringGetEventsArg>(),
        )
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "non-negative submitted count fits u32"
        )]
        Ok(rc as u32)
    }
}

/// Invokes Linux `io_uring_register(2)`.
///
/// # Safety
///
/// `fd` must be a live `io_uring` fd and `(arg, nr_args)` must satisfy the opcode's ABI contract.
pub(crate) unsafe fn io_uring_register(fd: i32, opcode: u32, arg: *const c_void, nr_args: u32) -> io::Result<i32> {
    // SAFETY: Standard `SYS_io_uring_register` syscall.
    let rc = unsafe { libc::syscall(libc::SYS_io_uring_register, fd, opcode, arg, nr_args) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        #[expect(clippy::cast_possible_truncation, reason = "io_uring_register return fits i32")]
        Ok(rc as i32)
    }
}
