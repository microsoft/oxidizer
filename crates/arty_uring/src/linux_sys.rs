// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Raw Linux `io_uring` syscall bindings (`SYS_io_uring_setup`, `enter`, `register`).

#![cfg(target_os = "linux")]
#![allow(dead_code, reason = "Linux syscall ABI constants and structures")]

use std::ffi::c_void;
use std::io;

pub const IORING_SETUP_SQPOLL: u32 = 1 << 1;
pub const IORING_SETUP_COOP_TASKRUN: u32 = 1 << 8;
pub const IORING_SETUP_SINGLE_ISSUER: u32 = 1 << 12;

pub const IORING_ENTER_GETEVENTS: u32 = 1 << 0;
pub const IORING_REGISTER_BUFFERS: u32 = 0;
pub const IORING_UNREGISTER_BUFFERS: u32 = 1;
pub const IORING_REGISTER_PBUF_RING: u32 = 22;
pub const IORING_UNREGISTER_PBUF_RING: u32 = 23;

pub const IOSQE_BUFFER_SELECT: u8 = 1 << 5;

pub const IORING_OP_READV: u8 = 1;
pub const IORING_OP_WRITEV: u8 = 2;
pub const IORING_OP_READ_FIXED: u8 = 4;
pub const IORING_OP_WRITE_FIXED: u8 = 5;
pub const IORING_OP_ASYNC_CANCEL: u8 = 14;
pub const IORING_OP_RECV: u8 = 27;
pub const IORING_OP_SEND_ZC: u8 = 53;

pub const IORING_CQE_F_BUFFER: u32 = 1 << 0;
pub const IORING_CQE_F_MORE: u32 = 1 << 1;
pub const IORING_CQE_F_NOTIF: u32 = 1 << 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IoSqringOffsets {
    pub head: u32,
    pub tail: u32,
    pub ring_mask: u32,
    pub ring_entries: u32,
    pub flags: u32,
    pub dropped: u32,
    pub array: u32,
    pub resv1: u32,
    pub user_addr: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IoCqringOffsets {
    pub head: u32,
    pub tail: u32,
    pub ring_mask: u32,
    pub ring_entries: u32,
    pub overflow: u32,
    pub cqes: u32,
    pub flags: u32,
    pub resv1: u32,
    pub user_addr: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IoUringParams {
    pub sq_entries: u32,
    pub cq_entries: u32,
    pub flags: u32,
    pub sq_thread_cpu: u32,
    pub sq_thread_idle: u32,
    pub features: u32,
    pub wq_fd: u32,
    pub resv: [u32; 3],
    pub sq_off: IoSqringOffsets,
    pub cq_off: IoCqringOffsets,
}

/// Invokes Linux `io_uring_setup(2)`.
pub unsafe fn io_uring_setup(entries: u32, params: &mut IoUringParams) -> io::Result<i32> {
    // SAFETY: Caller passes valid `IoUringParams` out-pointer to `SYS_io_uring_setup`.
    let rc = unsafe { libc::syscall(libc::SYS_io_uring_setup, entries, params as *mut IoUringParams) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc as i32)
    }
}

/// Invokes Linux `io_uring_enter(2)`.
pub unsafe fn io_uring_enter(fd: i32, to_submit: u32, min_complete: u32, flags: u32) -> io::Result<u32> {
    // SAFETY: Standard `SYS_io_uring_enter` syscall on live ring fd.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_io_uring_enter,
            fd,
            to_submit,
            min_complete,
            flags,
            std::ptr::null::<c_void>(),
            0usize,
        )
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc as u32)
    }
}

/// Invokes Linux `io_uring_register(2)`.
pub unsafe fn io_uring_register(fd: i32, opcode: u32, arg: *const c_void, nr_args: u32) -> io::Result<i32> {
    // SAFETY: Caller upholds opcode-specific argument pointer contract for `SYS_io_uring_register`.
    let rc = unsafe { libc::syscall(libc::SYS_io_uring_register, fd, opcode, arg, nr_args) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc as i32)
    }
}
