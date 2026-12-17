// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Win32 IOCP `IoContext` and `Driver` (`Primary` + `Secondary`) with
//! `FILE_SKIP_COMPLETION_PORT_ON_SUCCESS` and `CancelIoEx` + `MemoryGuard`.

use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::pin::Pin;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, JoinHandle};

use arty::io::ContextHandle;
use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, DriverRole, IoContext};
use bytesbuf::MemoryGuard;
use parking_lot::Mutex;
use thread_aware::{Thread, ThreadAware};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ABANDONED_WAIT_0, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IN_ADDR, IN_ADDR_0, LPFN_ACCEPTEX, LPFN_CONNECTEX, SIO_GET_EXTENSION_FUNCTION_POINTER, SOCKADDR_IN, SOCKET,
    SOCKET_ERROR, WSA_IO_PENDING, WSADATA, WSAIoctl, WSAStartup, WSAID_ACCEPTEX, WSAID_CONNECTEX,
};
use windows_sys::Win32::Storage::FileSystem::SetFileCompletionNotificationModes;
use windows_sys::Win32::System::IO::{
    CancelIoEx, CreateIoCompletionPort, GetQueuedCompletionStatusEx, OVERLAPPED, OVERLAPPED_ENTRY, PostQueuedCompletionStatus,
};
use windows_sys::Win32::System::Threading::INFINITE;

const FILE_SKIP_COMPLETION_PORT_ON_SUCCESS: u8 = 0x1;
const FILE_SKIP_SET_EVENT_ON_HANDLE: u8 = 0x2;

const WAKE_KEY: usize = 1;
const SHUTDOWN_KEY: usize = 2;
const OP_KEY: usize = 3;

static WSA_INIT: Once = Once::new();

pub(crate) fn ensure_wsa() {
    WSA_INIT.call_once(|| {
        let mut data = std::mem::MaybeUninit::<WSADATA>::zeroed();
        // SAFETY: Valid `WSADATA` out-pointer for Winsock 2.2 startup.
        let rc = unsafe { WSAStartup(0x0202, data.as_mut_ptr()) };
        assert_eq!(rc, 0, "WSAStartup failed with {rc}");
    });
}

/// Configuration options for [`IocpContext`].
#[derive(Clone, Copy, Debug, Default)]
pub struct IocpOptions;

#[derive(Clone)]
pub(crate) struct PortHandle(pub(crate) usize);

impl PortHandle {
    #[inline]
    pub(crate) fn as_raw(&self) -> HANDLE {
        ptr::with_exposed_provenance_mut(self.0)
    }
}

pub(crate) struct IocpShared {
    port: PortHandle,
    closed: AtomicBool,
}

impl Drop for IocpShared {
    fn drop(&mut self) {
        let raw = self.port.as_raw();
        if !raw.is_null() && raw != INVALID_HANDLE_VALUE {
            // SAFETY: `IocpShared` owns the IOCP handle and closes it once on final drop.
            unsafe {
                CloseHandle(raw);
            }
        }
    }
}

/// Arty [`IoContext`] providing native Win32 IOCP completion-based I/O.
#[derive(Clone)]
pub struct IocpContext {
    shared: Option<Arc<IocpShared>>,
}

impl fmt::Debug for IocpContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IocpContext")
            .field("attached", &self.shared.is_some())
            .finish()
    }
}

impl ThreadAware for IocpContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl IocpContext {
    /// Retrieves or initializes the [`IocpContext`] for the current Arty task.
    pub fn from_task(cx: &arty::task::Context) -> io::Result<ContextHandle<Self>> {
        cx.io().context::<Self>(|| Ok(IocpOptions)).map_err(io::Error::other)
    }

    pub(crate) fn shared(&self) -> io::Result<&Arc<IocpShared>> {
        self.shared
            .as_ref()
            .ok_or_else(|| io::Error::other("IocpContext is not attached to an Arty worker driver"))
    }

    /// Associates a Win32 file or socket handle with this worker's IOCP and
    /// enables `FILE_SKIP_COMPLETION_PORT_ON_SUCCESS`.
    pub(crate) fn associate(&self, handle: HANDLE) -> io::Result<()> {
        let shared = self.shared()?;
        if shared.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "IOCP driver is closed"));
        }
        // SAFETY: Valid handle and IOCP handle; key is `OP_KEY`.
        let port = unsafe { CreateIoCompletionPort(handle, shared.port.as_raw(), OP_KEY, 0) };
        if port.is_null() {
            return Err(io::Error::last_os_error());
        }
        let flags = FILE_SKIP_COMPLETION_PORT_ON_SUCCESS | FILE_SKIP_SET_EVENT_ON_HANDLE;
        // SAFETY: Valid handle associated with IOCP; skips posting IOCP packet on sync success.
        let ok = unsafe { SetFileCompletionNotificationModes(handle, flags) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl IoContext for IocpContext {
    type ContextOptions = IocpOptions;
    type Driver = IocpDriver;

    fn new(_options: Self::ContextOptions) -> Self {
        ensure_wsa();
        Self { shared: None }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        // SAFETY: Creating a fresh unbound I/O completion port with default concurrency.
        let raw = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 0) };
        if raw.is_null() {
            return Err(DriverError::from_source(io::Error::last_os_error()));
        }
        let shared = Arc::new(IocpShared {
            port: PortHandle(raw.expose_provenance()),
            closed: AtomicBool::new(false),
        });
        self.shared = Some(Arc::clone(&shared));

        let secondary_thread = match options.role() {
            DriverRole::Primary => None,
            DriverRole::Secondary => {
                let bg_shared = Arc::clone(&shared);
                let owner_waker = options.owner_waker().clone();
                let handle = thread::Builder::new()
                    .name("arty-iocp-secondary".into())
                    .spawn(move || secondary_waiter_loop(&bg_shared, &owner_waker))
                    .map_err(DriverError::from_source)?;
                Some(handle)
            }
        };

        Ok(IocpDriver {
            shared,
            role: options.role(),
            secondary_thread,
        })
    }
}

struct IocpWaker {
    shared: Arc<IocpShared>,
}

impl Wake for IocpWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if !self.shared.closed.load(Ordering::Acquire) {
            // SAFETY: Valid IOCP handle; posting sentinel `WAKE_KEY` with null OVERLAPPED.
            unsafe {
                PostQueuedCompletionStatus(self.shared.port.as_raw(), 0, WAKE_KEY, ptr::null());
            }
        }
    }
}

/// Worker-local Win32 IOCP [`Driver`].
pub struct IocpDriver {
    shared: Arc<IocpShared>,
    role: DriverRole,
    secondary_thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for IocpDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IocpDriver")
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

impl Driver for IocpDriver {
    fn waker(&self) -> Waker {
        Waker::from(Arc::new(IocpWaker {
            shared: Arc::clone(&self.shared),
        }))
    }

    fn execute_cycle(&mut self, cycle: &mut Cycle) -> Result<(), DriverError> {
        if self.role == DriverRole::Secondary {
            // Secondary waiter thread processes IOCP completions and wakes tasks directly.
            return Ok(());
        }
        let timeout_ms = if cycle.max_wait().is_zero() {
            0
        } else {
            u32::try_from(cycle.max_wait().as_millis()).unwrap_or(u32::MAX - 1)
        };
        drain_iocp(&self.shared, timeout_ms, None).map_err(DriverError::from_source)?;
        Ok(())
    }

    fn shutdown(mut self) -> Result<(), DriverError> {
        self.shared.closed.store(true, Ordering::Release);
        // SAFETY: Valid IOCP handle; wakes secondary waiter thread to exit cleanly.
        unsafe {
            PostQueuedCompletionStatus(self.shared.port.as_raw(), 0, SHUTDOWN_KEY, ptr::null());
        }
        if let Some(handle) = self.secondary_thread.take() {
            let _ = handle.join();
        }
        Ok(())
    }
}

fn secondary_waiter_loop(shared: &Arc<IocpShared>, owner_waker: &Waker) {
    while !shared.closed.load(Ordering::Acquire) {
        match drain_iocp(shared, INFINITE, Some(owner_waker)) {
            Ok(false) => {}
            Ok(true) | Err(_) => break,
        }
    }
}

/// Drains up to 64 IOCP completion entries. Returns `Ok(true)` if `SHUTDOWN_KEY` was received.
fn drain_iocp(shared: &Arc<IocpShared>, timeout_ms: u32, owner_waker: Option<&Waker>) -> io::Result<bool> {
    let mut entries: [OVERLAPPED_ENTRY; 64] = std::array::from_fn(|_| OVERLAPPED_ENTRY {
        lpCompletionKey: 0,
        lpOverlapped: ptr::null_mut(),
        Internal: 0,
        dwNumberOfBytesTransferred: 0,
    });
    let mut count: u32 = 0;
    // SAFETY: `entries` is valid for 64 `OVERLAPPED_ENTRY` outputs on a live IOCP handle.
    let ok = unsafe {
        GetQueuedCompletionStatusEx(
            shared.port.as_raw(),
            entries.as_mut_ptr(),
            64,
            &raw mut count,
            timeout_ms,
            0,
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        let code = err.raw_os_error().unwrap_or(0);
        // WAIT_TIMEOUT (258) or ERROR_ABANDONED_WAIT_0 on shutdown are normal non-fatal returns.
        if code == 258 {
            return Ok(false);
        }
        if code == ERROR_ABANDONED_WAIT_0.cast_signed() {
            return Ok(true);
        }
        return Err(err);
    }

    let mut shutdown = false;
    let mut woke_any = false;
    for entry in entries.iter().take(count as usize) {
        match entry.lpCompletionKey {
            SHUTDOWN_KEY => {
                shutdown = true;
            }
            OP_KEY if !entry.lpOverlapped.is_null() => {
                // SAFETY: Every `OP_KEY` submission converted `Arc<OpState>` via `Arc::into_raw`,
                // and `OpState` is `#[repr(C)]` with `OVERLAPPED` at offset 0.
                let op = unsafe { Arc::from_raw(entry.lpOverlapped.cast::<OpState>()) };
                #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap, reason = "Win32 NTSTATUS occupies low 32 bits of OVERLAPPED.Internal")]
                let nt_status = entry.Internal as i32;
                let result = if nt_status >= 0 {
                    Ok(entry.dwNumberOfBytesTransferred)
                } else {
                    Err(ntstatus_to_io_error(nt_status))
                };
                op.complete(result);
                woke_any = true;
            }
            _ => {}
        }
    }
    if woke_any && let Some(owner) = owner_waker {
        owner.wake_by_ref();
    }
    Ok(shutdown)
}

#[inline]
fn ntstatus_to_io_error(nt_status: i32) -> io::Error {
    // Common NTSTATUS mappings for TCP/UDP/File IOCP completions.
    let status = nt_status.cast_unsigned();
    match status {
        0xC000_0120 => io::Error::from_raw_os_error(ERROR_OPERATION_ABORTED.cast_signed()), // STATUS_CANCELLED
        0xC000_0011 => io::Error::new(io::ErrorKind::UnexpectedEof, "STATUS_END_OF_FILE"),
        0xC000_020D => io::Error::new(io::ErrorKind::ConnectionReset, "STATUS_CONNECTION_RESET"),
        0xC000_0236 => io::Error::new(io::ErrorKind::ConnectionRefused, "STATUS_CONNECTION_REFUSED"),
        0xC000_0241 => io::Error::new(io::ErrorKind::ConnectionAborted, "STATUS_CONNECTION_ABORTED"),
        0xC000_013C | 0xC000_014B => io::Error::new(io::ErrorKind::BrokenPipe, "STATUS_PIPE_BROKEN"),
        _ => io::Error::from_raw_os_error(nt_status),
    }
}

struct OpInner {
    result: Option<io::Result<u32>>,
    waker: Option<Waker>,
    /// Keeps any `BytesBuf`/`BytesView` backing blocks alive until the kernel completes.
    guard: Option<MemoryGuard>,
}

/// Pinned overlapped operation state.
///
/// `overlapped` MUST remain the first field (`#[repr(C)]`) so IOCP completion
/// packets carrying `LPOVERLAPPED` map back directly to `Arc<OpState>`.
#[repr(C)]
pub(crate) struct OpState {
    overlapped: OVERLAPPED,
    inner: Mutex<OpInner>,
}

// SAFETY: `overlapped` is accessed exclusively by the kernel between submit and
// IOCP completion; `inner` is synchronized by `Mutex`.
unsafe impl Send for OpState {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for OpState {}

impl OpState {
    pub(crate) fn new(offset: u64, guard: Option<MemoryGuard>) -> Arc<Self> {
        // SAFETY: `OVERLAPPED` is a plain Win32 POD struct valid when zeroed.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        #[expect(clippy::cast_possible_truncation, reason = "low 32 bits of 64-bit Win32 file offset")]
        {
            overlapped.Anonymous.Anonymous.Offset = offset as u32;
            overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        }
        Arc::new(Self {
            overlapped,
            inner: Mutex::new(OpInner {
                result: None,
                waker: None,
                guard,
            }),
        })
    }

    #[inline]
    pub(crate) fn overlapped_ptr(self: &Arc<Self>) -> *mut OVERLAPPED {
        Arc::as_ptr(self).cast::<OVERLAPPED>().cast_mut()
    }

    pub(crate) fn complete(&self, result: io::Result<u32>) {
        let waker = {
            let mut inner = self.inner.lock();
            inner.result = Some(result);
            // Release the `MemoryGuard` now that the kernel no longer touches DMA memory.
            inner.guard = None;
            inner.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }
}

/// Cancellation-safe Future awaiting one pending overlapped IOCP operation.
///
/// Dropping this future before completion issues `CancelIoEx(handle, overlapped)`
/// while the kernel's `Arc<OpState>` reference retains the [`MemoryGuard`] until
/// the final IOCP completion packet arrives.
pub(crate) struct IocpOpFuture {
    handle: usize,
    op: Option<Arc<OpState>>,
    completed: bool,
}

impl IocpOpFuture {
    /// Constructs a future for an operation that already completed synchronously
    /// (with `FILE_SKIP_COMPLETION_PORT_ON_SUCCESS`).
    #[inline]
    pub(crate) fn ready(result: io::Result<u32>) -> Self {
        let op = OpState::new(0, None);
        op.complete(result);
        Self {
            handle: 0,
            op: Some(op),
            completed: true,
        }
    }

    /// Constructs a future for an operation that returned `ERROR_IO_PENDING` /
    /// `WSA_IO_PENDING` and therefore has an in-flight kernel `Arc<OpState>` reference.
    #[inline]
    pub(crate) fn pending(handle: HANDLE, op: Arc<OpState>) -> Self {
        Self {
            handle: handle.expose_provenance(),
            op: Some(op),
            completed: false,
        }
    }
}

impl Future for IocpOpFuture {
    type Output = io::Result<u32>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let op = self.op.as_ref().expect("IocpOpFuture must not be polled after completion");
        let mut inner = op.inner.lock();
        if let Some(res) = inner.result.take() {
            drop(inner);
            self.completed = true;
            self.op = None;
            Poll::Ready(res)
        } else {
            inner.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

impl Drop for IocpOpFuture {
    fn drop(&mut self) {
        if !self.completed && let Some(op) = self.op.take() {
            let handle: HANDLE = ptr::with_exposed_provenance_mut(self.handle);
            // SAFETY: `op` is kept alive by the kernel's `Arc::into_raw` reference
            // until IOCP delivers the terminal completion packet.
            unsafe {
                CancelIoEx(handle, op.overlapped_ptr());
            }
        }
    }
}

/// Checks a Win32/Winsock return code after submitting an overlapped op whose
/// `Arc<OpState>` was leaked with `Arc::into_raw`.
pub(crate) fn finish_submit(
    handle: HANDLE,
    op: Arc<OpState>,
    sync_ok: bool,
    sync_bytes: u32,
    err_code: i32,
) -> IocpOpFuture {
    if sync_ok {
        // SAFETY: `FILE_SKIP_COMPLETION_PORT_ON_SUCCESS` is enabled on `handle`,
        // so synchronous completion posts NO packet to the IOCP; reclaim kernel ref.
        let _reclaimed = unsafe { Arc::from_raw(Arc::as_ptr(&op)) };
        return IocpOpFuture::ready(Ok(sync_bytes));
    }
    if err_code == ERROR_IO_PENDING.cast_signed() || err_code == WSA_IO_PENDING {
        return IocpOpFuture::pending(handle, op);
    }
    // Submission failed synchronously; reclaim kernel ref.
    // SAFETY: Kernel rejected the op and will never post an IOCP packet for it.
    let _reclaimed = unsafe { Arc::from_raw(Arc::as_ptr(&op)) };
    IocpOpFuture::ready(Err(io::Error::from_raw_os_error(err_code)))
}

pub(crate) fn load_accept_ex(socket: SOCKET) -> io::Result<LPFN_ACCEPTEX> {
    let mut guid = WSAID_ACCEPTEX;
    let mut func: LPFN_ACCEPTEX = None;
    let mut bytes: u32 = 0;
    // SAFETY: Standard Winsock `WSAIoctl` query for `AcceptEx` function pointer.
    let rc = unsafe {
        WSAIoctl(
            socket,
            SIO_GET_EXTENSION_FUNCTION_POINTER,
            (&raw mut guid).cast(),
            u32::try_from(size_of_val(&guid)).expect("GUID size fits u32"),
            (&raw mut func).cast(),
            u32::try_from(size_of_val(&func)).expect("fn ptr size fits u32"),
            &raw mut bytes,
            ptr::null_mut(),
            None,
        )
    };
    if rc == SOCKET_ERROR || func.is_none() {
        return Err(io::Error::last_os_error());
    }
    Ok(func)
}

pub(crate) fn load_connect_ex(socket: SOCKET) -> io::Result<LPFN_CONNECTEX> {
    let mut guid = WSAID_CONNECTEX;
    let mut func: LPFN_CONNECTEX = None;
    let mut bytes: u32 = 0;
    // SAFETY: Standard Winsock `WSAIoctl` query for `ConnectEx` function pointer.
    let rc = unsafe {
        WSAIoctl(
            socket,
            SIO_GET_EXTENSION_FUNCTION_POINTER,
            (&raw mut guid).cast(),
            u32::try_from(size_of_val(&guid)).expect("GUID size fits u32"),
            (&raw mut func).cast(),
            u32::try_from(size_of_val(&func)).expect("fn ptr size fits u32"),
            &raw mut bytes,
            ptr::null_mut(),
            None,
        )
    };
    if rc == SOCKET_ERROR || func.is_none() {
        return Err(io::Error::last_os_error());
    }
    Ok(func)
}

pub(crate) fn to_sockaddr_in(addr: SocketAddr) -> io::Result<SOCKADDR_IN> {
    match addr {
        SocketAddr::V4(v4) => Ok(SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: v4.port().to_be(),
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes(v4.ip().octets()),
                },
            },
            sin_zero: [0; 8],
        }),
        SocketAddr::V6(_) => Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "IPv6 not configured in benchmark helper",
        )),
    }
}

pub(crate) fn from_sockaddr_in(raw: &SOCKADDR_IN) -> SocketAddr {
    // SAFETY: Reading the 4-byte IPv4 address union field from a valid `SOCKADDR_IN`.
    let octets = unsafe { raw.sin_addr.S_un.S_addr }.to_ne_bytes();
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(octets), u16::from_be(raw.sin_port)))
}
