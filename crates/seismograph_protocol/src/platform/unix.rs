// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod discovery;

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) use discovery::{current_directory, fallback_directory, registry_directories};

use crate::monitor::{MonitorDescriptor, MonitorEndpoint, MonitorOwner};

#[expect(
    clippy::unnecessary_wraps,
    reason = "shared platform API also covers fallible Windows token queries"
)]
pub(crate) fn current_owner() -> io::Result<MonitorOwner> {
    Ok(MonitorOwner::UnixUser(current_user_id()))
}

fn current_user_id() -> u32 {
    // SAFETY: geteuid has no preconditions or Rust memory access.
    unsafe { libc::geteuid() }
}

fn directory_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

pub(crate) fn open_directory(path: &Path, owner: &MonitorOwner) -> io::Result<File> {
    let MonitorOwner::UnixUser(uid) = owner else {
        return Err(denied("a Unix monitor directory requires a Unix user ID"));
    };
    open_directory_with(
        *uid,
        || directory_file(path),
        |file| file.metadata().map(|metadata| (metadata.uid(), metadata.mode())),
    )
}

fn open_directory_with<D>(
    uid: u32,
    open: impl FnOnce() -> io::Result<D>,
    metadata: impl FnOnce(&D) -> io::Result<(u32, u32)>,
) -> io::Result<D> {
    let file = open()?;
    let (owner, mode) = metadata(&file)?;
    if owner != uid || !is_private_mode(mode) {
        return Err(denied("monitor directory must be owned by its user with mode 0700"));
    }
    Ok(file)
}

pub(crate) fn create_directory(path: &Path, owner: &MonitorOwner) -> io::Result<()> {
    let MonitorOwner::UnixUser(uid) = owner else {
        return Err(denied("a Unix monitor directory requires a Unix user ID"));
    };
    create_directory_with(
        |mode| fs::DirBuilder::new().mode(mode).create(path),
        || directory_file(path),
        |file| secure_directory(file, *uid),
        || open_directory(path, owner).map(drop),
    )
}

fn create_directory_with<D>(
    create: impl FnOnce(u32) -> io::Result<()>,
    open: impl FnOnce() -> io::Result<D>,
    secure: impl FnOnce(&D) -> io::Result<()>,
    validate: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    match create(0o700) {
        Ok(()) => {
            let directory = open()?;
            secure(&directory)?;
            validate()
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => validate(),
        Err(error) => Err(error),
    }
}

#[cfg_attr(coverage_nightly, coverage(off))] // A chmod failure after successful fchown requires external privilege or filesystem changes.
fn secure_directory(file: &File, uid: u32) -> io::Result<()> {
    // SAFETY: file owns a valid directory descriptor; -1 leaves the group unchanged.
    if unsafe { libc::fchown(file.as_raw_fd(), uid, !0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    file.set_permissions(fs::Permissions::from_mode(0o700))
}

fn open_relative(directory: &File, path: &Path, flags: libc::c_int) -> io::Result<File> {
    let name = CString::new(
        path.file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "descriptor needs a file name"))?
            .as_bytes(),
    )
    .map_err(|_error| io::Error::new(io::ErrorKind::InvalidInput, "descriptor file name contains a null byte"))?;
    // SAFETY: directory is open, name is terminated, and the flags include exclusive
    // creation or no-follow reading. The resulting descriptor transfers to File.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    own_descriptor(fd, io::Error::last_os_error, |fd| {
        // SAFETY: openat returned a fresh owned descriptor.
        unsafe { File::from_raw_fd(fd) }
    })
}

fn own_descriptor<T>(fd: RawFd, last_error: impl FnOnce() -> io::Error, own: impl FnOnce(RawFd) -> T) -> io::Result<T> {
    if fd < 0 { Err(last_error()) } else { Ok(own(fd)) }
}

pub(crate) fn create_descriptor(path: &Path, owner: &MonitorOwner) -> io::Result<File> {
    let directory = open_directory(descriptor_parent(path)?, owner)?;
    open_relative(&directory, path, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)
}

fn descriptor_parent(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "descriptor needs a directory"))
}

pub(crate) fn read_descriptor(path: &Path) -> io::Result<(File, MonitorOwner)> {
    let directory = directory_file(descriptor_parent(path)?)?;
    read_descriptor_with(
        || directory.metadata().map(|metadata| (metadata.uid(), metadata.mode())),
        // Nonblocking open prevents a FIFO from stalling discovery.
        || open_relative(&directory, path, libc::O_RDONLY | libc::O_NONBLOCK),
        |file| {
            file.metadata()
                .map(|metadata| (metadata.is_file(), metadata.uid(), metadata.mode()))
        },
    )
}

fn read_descriptor_with<F>(
    directory_metadata: impl FnOnce() -> io::Result<(u32, u32)>,
    open: impl FnOnce() -> io::Result<F>,
    file_metadata: impl FnOnce(&F) -> io::Result<(bool, u32, u32)>,
) -> io::Result<(F, MonitorOwner)> {
    let (owner, directory_mode) = directory_metadata()?;
    if !is_private_mode(directory_mode) {
        return Err(denied("monitor descriptor parent has unsafe permissions"));
    }
    let file = open()?;
    let (regular, file_owner, file_mode) = file_metadata(&file)?;
    if !regular || file_owner != owner || !is_private_mode(file_mode) {
        return Err(denied(
            "monitor descriptor is not a private regular file owned by its directory's user",
        ));
    }
    Ok((file, MonitorOwner::UnixUser(owner)))
}

#[expect(clippy::verbose_bit_mask, reason = "the octal mask shows the group and other permission bits")]
const fn is_private_mode(mode: u32) -> bool {
    mode & 0o077 == 0
}

#[derive(Debug)]
pub(crate) struct Listener {
    socket: UnixListener,
    path: PathBuf,
    owner: u32,
    identity: (u64, u64),
    _directory: File,
}

impl Listener {
    pub(crate) fn bind(descriptor: &MonitorDescriptor) -> io::Result<Self> {
        Self::bind_with(
            descriptor,
            |path| fs::symlink_metadata(path).map(|metadata| (metadata.dev(), metadata.ino())),
            |path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)),
        )
    }

    fn bind_with(
        descriptor: &MonitorDescriptor,
        identity: impl FnOnce(&Path) -> io::Result<(u64, u64)>,
        protect: impl FnOnce(&Path, u32) -> io::Result<()>,
    ) -> io::Result<Self> {
        let (MonitorEndpoint::UnixSocket(path), MonitorOwner::UnixUser(owner)) = (&descriptor.endpoint, &descriptor.owner) else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Unix requires a pathname socket"));
        };
        let directory = open_directory(path.parent().ok_or_else(|| denied("socket needs a directory"))?, &descriptor.owner)?;
        let listener = UnixListener::bind(path)?;
        let identity = identity(path)?;
        let bound = Self {
            socket: listener,
            path: path.clone(),
            owner: *owner,
            identity,
            _directory: directory,
        };
        protect(path, 0o600)?;
        Ok(bound)
    }

    pub(crate) fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.socket.set_nonblocking(nonblocking)
    }

    pub(crate) fn accept(&self) -> io::Result<Connection> {
        let (stream, _) = self.socket.accept()?;
        configure_accepted_peer(self.owner, || stream.set_nonblocking(false), || peer_identity(&stream)).map(|()| Connection::new(stream))
    }
}

fn configure_accepted_peer(
    owner: u32,
    set_blocking: impl FnOnce() -> io::Result<()>,
    identity: impl FnOnce() -> io::Result<(u32, Option<u32>)>,
) -> io::Result<()> {
    set_blocking()?;
    let (uid, _) = identity()?;
    if !peer_allowed(owner, uid) {
        return Err(denied("monitor connections require the owning user or root"));
    }
    Ok(())
}

impl Drop for Listener {
    fn drop(&mut self) {
        // #[gamma::skip(call_result.default, reason = "default_after keeps socket cleanup and replaces only unit with unit")]
        cleanup_socket(
            self.identity,
            fs::symlink_metadata(&self.path).map(|metadata| (metadata.dev(), metadata.ino())),
            || fs::remove_file(&self.path),
            |operation, error| eprintln!("seismograph: failed to {operation} monitor socket {}: {error}", self.path.display()),
        );
    }
}

fn cleanup_socket(
    identity: (u64, u64),
    current: io::Result<(u64, u64)>,
    remove: impl FnOnce() -> io::Result<()>,
    report: impl FnOnce(&str, io::Error),
) {
    match current {
        Ok(current) if current == identity => {
            if let Err(error) = remove() {
                report("remove", error);
            }
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => report("inspect", error),
    }
}

const fn peer_allowed(owner: u32, peer: u32) -> bool {
    peer == owner || peer == 0
}

#[derive(Debug)]
pub(crate) struct Connection {
    stream: UnixStream,
    reads: Arc<Reads>,
}

#[derive(Debug, Default)]
struct Reads {
    timeout: Mutex<Option<Duration>>,
    #[cfg(any(test, feature = "test-util"))]
    pending: super::PendingReads,
}

// MSG_DONTWAIT applies only to this receive, not to concurrent writes.
#[derive(Clone, Copy)]
#[repr(i32)]
enum ReadMode {
    Consume = libc::MSG_DONTWAIT,
    Peek = libc::MSG_DONTWAIT | libc::MSG_PEEK,
}

impl Connection {
    fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            reads: Arc::default(),
        }
    }

    pub(crate) fn connect(descriptor: &MonitorDescriptor, timeout: Duration) -> io::Result<Self> {
        let (MonitorEndpoint::UnixSocket(path), MonitorOwner::UnixUser(owner)) = (&descriptor.endpoint, &descriptor.owner) else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Unix requires a pathname socket"));
        };
        let stream = connect_timeout(path, timeout)?;
        verify_server_identity(*owner, descriptor.process_id, || peer_identity(&stream))?;
        Ok(Self::new(stream))
    }

    pub(crate) fn try_clone(&self) -> io::Result<Self> {
        self.stream.try_clone().map(|stream| Self {
            stream,
            reads: Arc::clone(&self.reads),
        })
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn read_is_pending(&self) -> bool {
        self.reads.pending.active()
    }

    pub(crate) fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        if timeout.is_some_and(|timeout| timeout.is_zero() || Instant::now().checked_add(timeout).is_none()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "monitor read timeout must be positive and bounded",
            ));
        }
        // Read and peek use explicit poll deadlines, not socket timeout options.
        // This also permits configuring deadlines after a peer disconnects.
        *self.reads.timeout.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = timeout;
        Ok(())
    }

    pub(crate) fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.stream.set_write_timeout(timeout)
    }

    pub(crate) fn peek(&self, bytes: &mut [u8]) -> io::Result<usize> {
        self.receive(bytes, ReadMode::Peek)
    }

    pub(crate) fn close(&self) -> io::Result<()> {
        self.stream.shutdown(Shutdown::Both)
    }

    #[cfg_attr(coverage_nightly, coverage(off))] // recv/poll interruption, failure, and deadline races cannot be forced reliably on live sockets.
    fn receive(&self, buf: &mut [u8], mode: ReadMode) -> io::Result<usize> {
        let fd = self.stream.as_raw_fd();
        self.reads.receive_with(
            buf,
            mode,
            Instant::now,
            |buf, mode| {
                // SAFETY: the socket is live and buf is writable for its length.
                let count = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), mode as libc::c_int) };
                usize::try_from(count).map_err(|_negative_count| io::Error::last_os_error())
            },
            |timeout| poll_ready(self.stream.as_fd(), libc::POLLIN, timeout),
        )
    }
}

fn verify_server_identity(owner: u32, process_id: u32, identity: impl FnOnce() -> io::Result<(u32, Option<u32>)>) -> io::Result<()> {
    let (uid, pid) = identity()?;
    if uid != owner || pid.is_some_and(|pid| pid != process_id) {
        return Err(denied("connected monitor server has a different OS identity"));
    }
    Ok(())
}

impl Reads {
    fn receive_with(
        &self,
        buf: &mut [u8],
        mode: ReadMode,
        mut now: impl FnMut() -> Instant,
        mut receive: impl FnMut(&mut [u8], ReadMode) -> io::Result<usize>,
        mut wait: impl FnMut(libc::c_int) -> io::Result<bool>,
    ) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let timeout = *self.timeout.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let deadline = timeout
            .map(|timeout| {
                now()
                    .checked_add(timeout)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "monitor read timeout is too large"))
            })
            .transpose()?;
        loop {
            match receive(buf, mode) {
                Ok(count) => return Ok(count),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
            let timeout = match deadline {
                Some(deadline) => {
                    let remaining = deadline
                        .checked_duration_since(now())
                        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "monitor read timed out"))?;
                    poll_timeout(remaining)
                }
                None => -1,
            };
            #[cfg(any(test, feature = "test-util"))]
            let _pending = self.pending.enter();
            match wait(timeout) {
                Ok(true) => {}
                Ok(false) => return Err(io::Error::new(io::ErrorKind::TimedOut, "monitor read timed out")),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Read for Connection {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.receive(buf, ReadMode::Consume)
    }
}

impl Write for Connection {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }

    // #[gamma::skip(fn_value.ok, reason = "UnixStream::flush already returns Ok(()) without I/O and Connection has no output buffer")]
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

#[cfg(target_os = "linux")]
#[cfg_attr(coverage_nightly, coverage(off))] // SO_PEERCRED failures and invalid kernel credentials cannot be injected on a valid connected socket.
fn peer_identity(stream: &UnixStream) -> io::Result<(u32, Option<u32>)> {
    peer_identity_with(
        |credentials, length| {
            // SAFETY: the live socket and output pointers are valid for their stated sizes.
            unsafe {
                libc::getsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    std::ptr::from_mut(credentials).cast(),
                    length,
                )
            }
        },
        io::Error::last_os_error,
    )
}

#[cfg(target_os = "linux")]
fn peer_identity_with(
    credentials: impl FnOnce(&mut libc::ucred, &mut libc::socklen_t) -> libc::c_int,
    last_error: impl FnOnce() -> io::Error,
) -> io::Result<(u32, Option<u32>)> {
    // SAFETY: ucred is a C POD initialized before use by the kernel.
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = libc::socklen_t::try_from(std::mem::size_of_val(&peer)).expect("fixed Unix credentials fit socklen_t");
    if credentials(&mut peer, &mut length) != 0 {
        return Err(last_error());
    }
    let pid = u32::try_from(peer.pid).map_err(|_error| denied("invalid monitor peer process ID"))?;
    Ok((peer.uid, Some(pid)))
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
#[cfg_attr(coverage_nightly, coverage(off))] // getpeereid failures cannot be injected on a valid connected socket.
fn peer_identity(stream: &UnixStream) -> io::Result<(u32, Option<u32>)> {
    let mut uid = 0;
    let mut gid = 0;
    // SAFETY: connected socket and writable UID/GID pointers are valid.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut uid, &raw mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((uid, None))
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
#[cfg_attr(coverage_nightly, coverage(off))] // This fallback is compiled out on every supported native IPC target.
fn peer_identity(_stream: &UnixStream) -> io::Result<(u32, Option<u32>)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "monitor peer credentials are unavailable on this Unix platform",
    ))
}

fn connect_timeout(path: &Path, timeout: Duration) -> io::Result<UnixStream> {
    connect_timeout_with(path, timeout, std::thread::sleep)
}

fn connect_timeout_with(path: &Path, timeout: Duration, mut wait: impl FnMut(Duration)) -> io::Result<UnixStream> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .filter(|_| !timeout.is_zero())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "connection timeout must be positive and bounded"))?;
    let (address, length) = socket_address(path)?;
    connect_stream(
        || connecting_socket().map(UnixStream::from),
        |stream| connect_socket(stream, &address, length, deadline, &mut wait),
        |stream| stream.set_nonblocking(false),
    )
}

fn connect_stream<S>(
    open: impl FnOnce() -> io::Result<S>,
    connect: impl FnOnce(&S) -> io::Result<()>,
    set_blocking: impl FnOnce(&S) -> io::Result<()>,
) -> io::Result<S> {
    let stream = open()?;
    connect(&stream)?;
    set_blocking(&stream)?;
    Ok(stream)
}

fn socket_address(path: &Path) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    // SAFETY: sockaddr_un is C POD; fields are initialized below.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).expect("AF_UNIX fits the native address-family field");
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unix monitor socket path is too long or contains a null byte",
        ));
    }
    for (target, byte) in address.sun_path.iter_mut().zip(bytes) {
        *target = libc::c_char::from_ne_bytes([*byte]);
    }
    let length = libc::socklen_t::try_from(std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1)
        .expect("the pathname was bounded above by sockaddr_un's fixed buffer");
    Ok((address, length))
}

#[cfg_attr(coverage_nightly, coverage(off))] // Pending-connect and signal-interruption outcomes depend on kernel scheduling.
fn connect_socket(
    stream: &UnixStream,
    address: &libc::sockaddr_un,
    length: libc::socklen_t,
    deadline: Instant,
    wait: &mut impl FnMut(Duration),
) -> io::Result<()> {
    connect_socket_with(
        deadline,
        Instant::now,
        || {
            // SAFETY: address is initialized and length describes its populated bytes.
            if unsafe { libc::connect(stream.as_raw_fd(), std::ptr::from_ref(address).cast(), length) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        },
        || wait_connected(stream, deadline),
        wait,
    )
}

fn connect_socket_with(
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut connect: impl FnMut() -> io::Result<()>,
    wait_connected: impl FnOnce() -> io::Result<()>,
    mut wait: impl FnMut(Duration),
) -> io::Result<()> {
    loop {
        let Err(error) = connect() else {
            return Ok(());
        };
        match error.raw_os_error() {
            Some(libc::EINPROGRESS) => return wait_connected(),
            Some(libc::EAGAIN | libc::EINTR) => {
                let remaining = deadline.saturating_duration_since(now());
                if remaining.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "monitor connection timed out"));
                }
                wait(remaining.min(Duration::from_millis(2)));
            }
            _ => return Err(error),
        }
    }
}

#[cfg_attr(coverage_nightly, coverage(off))] // Socket/fcntl failures require exhausting or invalidating process-owned descriptors.
fn connecting_socket() -> io::Result<OwnedFd> {
    // SAFETY: creating a stream socket has no pointer preconditions. Supported
    // kernels install close-on-exec atomically, before another thread can fork.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | SOCKET_CLOEXEC,
            // #[gamma::skip(literal.int_increment, reason = "Linux accepts both the default protocol 0 and PF_UNIX (1) for AF_UNIX sockets")]
            0,
        )
    };
    own_descriptor(fd, io::Error::last_os_error, |fd| {
        // SAFETY: socket returned a fresh owned descriptor.
        unsafe { OwnedFd::from_raw_fd(fd) }
    })
    .and_then(configure_connecting_socket)
}

cfg_select! {
    any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ) => {
        const SOCKET_CLOEXEC: libc::c_int = libc::SOCK_CLOEXEC;
        use self::set_socket_nonblocking as configure_connecting_socket;
    }
    _ => {
        const SOCKET_CLOEXEC: libc::c_int = 0;

        #[cfg_attr(coverage_nightly, coverage(off))] // fcntl failure requires invalidating the fresh descriptor.
        fn configure_connecting_socket(fd: OwnedFd) -> io::Result<OwnedFd> {
            // Apple and other kernels without SOCK_CLOEXEC require this non-atomic fallback.
            // SAFETY: fd is valid and fcntl uses integer close-on-exec flags.
            if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                return Err(io::Error::last_os_error());
            }
            set_socket_nonblocking(fd)
        }
    }
}

#[cfg_attr(coverage_nightly, coverage(off))] // fcntl failure requires invalidating the fresh descriptor.
fn set_socket_nonblocking(fd: OwnedFd) -> io::Result<OwnedFd> {
    // SAFETY: fd is valid and fcntl uses integer socket status flags.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

fn wait_connected(stream: &UnixStream, deadline: Instant) -> io::Result<()> {
    wait_connected_with(
        deadline,
        Instant::now,
        |timeout| poll_ready(stream.as_fd(), libc::POLLOUT, timeout),
        || stream.take_error(),
    )
}

fn wait_connected_with(
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut wait: impl FnMut(libc::c_int) -> io::Result<bool>,
    socket_error: impl FnOnce() -> io::Result<Option<io::Error>>,
) -> io::Result<()> {
    loop {
        let remaining = deadline
            .checked_duration_since(now())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "monitor connection timed out"))?;
        match wait(poll_timeout(remaining)) {
            Ok(true) => return socket_error()?.map_or(Ok(()), Err),
            Ok(false) => return Err(io::Error::new(io::ErrorKind::TimedOut, "monitor connection timed out")),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn poll_timeout(remaining: Duration) -> libc::c_int {
    i32::try_from(remaining.as_millis().saturating_add(1)).unwrap_or(i32::MAX)
}

#[cfg_attr(coverage_nightly, coverage(off))] // Native poll errors require signals or invalid native arguments.
fn poll_ready(fd: BorrowedFd<'_>, events: libc::c_short, timeout: libc::c_int) -> io::Result<bool> {
    let mut descriptors = [libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        // #[gamma::skip(literal.int_increment, reason = "poll writes revents as output and this caller only reads the return value")]
        revents: 0,
    }];
    let len = libc::nfds_t::try_from(descriptors.len()).expect("one descriptor fits the native poll count");
    // SAFETY: descriptors contains len initialized pollfd values.
    let ready = unsafe { libc::poll(descriptors.as_mut_ptr(), len, timeout) };
    poll_result(ready, io::Error::last_os_error)
}

fn poll_result(ready: libc::c_int, last_error: impl FnOnce() -> io::Error) -> io::Result<bool> {
    match ready {
        value if value < 0 => Err(last_error()),
        value => Ok(value != 0),
    }
}

fn denied(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn private_modes_reject_every_group_or_other_permission() {
        assert!(is_private_mode(0o40700));
        assert!(is_private_mode(0o100_600));
        for exposed_permission in [0o001, 0o002, 0o004, 0o010, 0o020, 0o040] {
            assert!(!is_private_mode(0o40700 | exposed_permission));
            assert!(!is_private_mode(0o100_600 | exposed_permission));
        }
    }

    #[test]
    fn monitor_descriptor_requires_private_metadata_for_both_directory_and_file() {
        let open = || Ok("descriptor");
        let private_directory = || Ok((1001, 0o700));
        let error = read_descriptor_with(
            || Err(io::ErrorKind::Interrupted.into()),
            || -> io::Result<()> { panic!("failed directory metadata cannot open a descriptor") },
            |()| panic!("failed directory metadata cannot inspect a descriptor"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        let error = read_descriptor_with(
            || Ok((1001, 0o755)),
            || -> io::Result<()> { panic!("an unprotected directory cannot open a descriptor") },
            |()| panic!("an unprotected directory cannot inspect a descriptor"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "monitor descriptor parent has unsafe permissions");
        let error = read_descriptor_with(private_directory, open, |_| Err(io::ErrorKind::Interrupted.into())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        for metadata in [(false, 1001, 0o600), (true, 1002, 0o600), (true, 1001, 0o644)] {
            let error = read_descriptor_with(private_directory, open, |_| Ok(metadata)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(
                error.to_string(),
                "monitor descriptor is not a private regular file owned by its directory's user"
            );
        }
        assert_eq!(
            read_descriptor_with(private_directory, open, |_| Ok((true, 1001, 0o600))).unwrap(),
            ("descriptor", MonitorOwner::UnixUser(1001))
        );
    }

    #[test]
    fn monitor_server_identity_matches_owner_and_any_available_process_id() {
        for pid in [None, Some(42)] {
            verify_server_identity(1001, 42, || Ok((1001, pid))).unwrap();
        }
        for identity in [(1002, None), (1001, Some(43))] {
            let error = verify_server_identity(1001, 42, || Ok(identity)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(error.to_string(), "connected monitor server has a different OS identity");
        }
        let error = verify_server_identity(1001, 42, || Err(io::ErrorKind::Interrupted.into())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn directory_open_preserves_metadata_failures() {
        let error = open_directory_with(
            1001,
            || Ok("opened directory"),
            |directory| {
                assert_eq!(*directory, "opened directory");
                Err(io::Error::from_raw_os_error(libc::EIO))
            },
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
    }

    #[test]
    fn new_directories_are_created_private_and_setup_failures_stop_validation() {
        use io::ErrorKind;

        for (create, open, secure, expected, steps) in [
            (Ok(()), Ok(42), Ok(()), Ok(()), &["create", "open", "secure", "validate"][..]),
            (Err(ErrorKind::AlreadyExists), Ok(42), Ok(()), Ok(()), &["create", "validate"][..]),
            (
                Err(ErrorKind::PermissionDenied),
                Ok(42),
                Ok(()),
                Err(ErrorKind::PermissionDenied),
                &["create"][..],
            ),
            (
                Ok(()),
                Err(ErrorKind::NotFound),
                Ok(()),
                Err(ErrorKind::NotFound),
                &["create", "open"][..],
            ),
            (
                Ok(()),
                Ok(42),
                Err(ErrorKind::PermissionDenied),
                Err(ErrorKind::PermissionDenied),
                &["create", "open", "secure"][..],
            ),
        ] {
            let observed = std::cell::RefCell::new(Vec::new());
            let result = create_directory_with(
                |mode| {
                    observed.borrow_mut().push("create");
                    assert_eq!(mode, 0o700);
                    create.map_err(io::Error::from)
                },
                || {
                    observed.borrow_mut().push("open");
                    open.map_err(io::Error::from)
                },
                |directory| {
                    observed.borrow_mut().push("secure");
                    assert_eq!(*directory, 42);
                    secure.map_err(io::Error::from)
                },
                || {
                    observed.borrow_mut().push("validate");
                    Ok(())
                },
            );
            assert_eq!(result.map_err(|error| error.kind()), expected);
            assert_eq!(observed.into_inner(), steps);
        }
    }

    #[test]
    fn ownership_accepts_descriptor_zero_and_preserves_a_failed_open() {
        assert_eq!(
            own_descriptor(0, || panic!("a successful open cannot read errno"), Some).unwrap(),
            Some(0)
        );
        let error = own_descriptor(
            -1,
            || io::Error::from_raw_os_error(libc::EMFILE),
            |_| panic!("a failed open cannot transfer descriptor ownership"),
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EMFILE));
    }

    #[test]
    fn socket_address_includes_the_terminator_and_checks_the_native_capacity() {
        let (address, length) = socket_address(Path::new("a")).unwrap();
        let pathname_offset = std::mem::offset_of!(libc::sockaddr_un, sun_path);
        assert_eq!(usize::try_from(length).unwrap(), pathname_offset + b"a\0".len());
        assert_eq!(libc::c_int::from(address.sun_family), libc::AF_UNIX);
        assert_eq!(
            address.sun_path[..2].iter().map(|byte| byte.to_ne_bytes()[0]).collect::<Vec<_>>(),
            b"a\0"
        );

        let capacity = address.sun_path.len();
        let longest = "x".repeat(capacity - 1);
        let (address, length) = socket_address(Path::new(&longest)).unwrap();
        assert_eq!(usize::try_from(length).unwrap(), pathname_offset + capacity);
        assert_eq!(address.sun_path[capacity - 1], 0);

        let too_long = "x".repeat(capacity);
        for path in [Path::new(&too_long), Path::new("bad\0socket")] {
            let Err(error) = socket_address(path) else {
                panic!("an invalid path cannot be encoded as a socket address");
            };
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), "Unix monitor socket path is too long or contains a null byte");
        }
    }

    #[test]
    fn connection_preserves_open_connect_and_blocking_configuration_errors() {
        let error = connect_stream(
            || -> io::Result<()> { Err(io::Error::from_raw_os_error(libc::EMFILE)) },
            |()| panic!("a failed open cannot connect"),
            |()| panic!("a failed open cannot set blocking mode"),
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EMFILE));
        let error = connect_stream(
            || Ok("socket"),
            |_| Err(io::ErrorKind::ConnectionRefused.into()),
            |_| panic!("a failed connection cannot set blocking mode"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
        let error = connect_stream(|| Ok("socket"), |_| Ok(()), |_| Err(io::ErrorKind::Interrupted.into())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn accepted_peer_requires_blocking_mode_and_an_authorized_identity() {
        let error = configure_accepted_peer(
            1001,
            || Err(io::Error::other("cannot configure accepted socket")),
            || panic!("a failed configuration cannot inspect peer identity"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "cannot configure accepted socket");

        let error = configure_accepted_peer(1001, || Ok(()), || Err(io::Error::other("cannot query peer identity"))).unwrap_err();
        assert_eq!(error.to_string(), "cannot query peer identity");

        let blocking = std::cell::Cell::new(false);
        for uid in [1001, 0, 1002] {
            blocking.set(false);
            let result = configure_accepted_peer(
                1001,
                || {
                    blocking.set(true);
                    Ok(())
                },
                || {
                    assert!(blocking.get());
                    Ok((uid, Some(42)))
                },
            );
            if uid == 1002 {
                let error = result.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                assert_eq!(error.to_string(), "monitor connections require the owning user or root");
            } else {
                result.unwrap();
            }
        }
    }

    #[test]
    fn socket_cleanup_reports_io_failures_but_ignores_a_missing_path() {
        let identity = (11, 42);
        cleanup_socket(
            identity,
            Err(io::ErrorKind::NotFound.into()),
            || panic!("a missing socket cannot be removed"),
            |_, _| panic!("a missing socket does not need a diagnostic"),
        );
        let mut failure = None;
        cleanup_socket(
            identity,
            Err(io::ErrorKind::PermissionDenied.into()),
            || panic!("a socket whose identity is unknown cannot be removed"),
            |operation, error| failure = Some((operation.to_owned(), error.kind())),
        );
        assert_eq!(failure.take(), Some(("inspect".to_owned(), io::ErrorKind::PermissionDenied)));
        cleanup_socket(
            identity,
            Ok(identity),
            || Err(io::ErrorKind::PermissionDenied.into()),
            |operation, error| failure = Some((operation.to_owned(), error.kind())),
        );
        assert_eq!(failure, Some(("remove".to_owned(), io::ErrorKind::PermissionDenied)));
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[cfg_attr(miri, ignore = "native directory permissions are exercised natively")]
    fn securing_a_directory_sets_private_permissions_and_propagates_ownership_errors() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        let directory = directory_file(path).unwrap();
        let uid = directory.metadata().unwrap().uid();
        secure_directory(&directory, uid).unwrap();
        assert_eq!(directory.metadata().unwrap().mode() & 0o777, 0o700);

        let path_only = OpenOptions::new().read(true).custom_flags(libc::O_PATH).open(path).unwrap();
        assert_eq!(secure_directory(&path_only, uid).unwrap_err().raw_os_error(), Some(libc::EBADF));
    }

    #[test]
    fn receive_ignores_interruptions_and_retries_after_readiness() {
        let reads = Reads::default();
        let mut read_calls = 0;
        let mut wait_calls = 0;
        let mut buf = [0];
        let result = reads.receive_with(
            &mut buf,
            ReadMode::Peek,
            || panic!("a read without a timeout does not need a clock"),
            |buf, mode| {
                assert!(matches!(mode, ReadMode::Peek));
                read_calls += 1;
                match read_calls {
                    1 => Err(io::ErrorKind::Interrupted.into()),
                    2 | 3 => Err(io::ErrorKind::WouldBlock.into()),
                    4 => {
                        buf[0] = 37;
                        Ok(1)
                    }
                    _ => panic!("a successful read must not retry"),
                }
            },
            |timeout| {
                assert_eq!(timeout, -1);
                assert!(reads.pending.active());
                wait_calls += 1;
                match wait_calls {
                    1 => Err(io::ErrorKind::Interrupted.into()),
                    2 => Ok(true),
                    _ => panic!("expected two readiness waits"),
                }
            },
        );
        assert_eq!((result.unwrap(), buf, read_calls, wait_calls), (1, [37], 4, 2));
        assert!(!reads.pending.active());
    }

    #[test]
    fn receive_preserves_io_errors_and_does_not_wait_after_expiry() {
        let start = Instant::now();
        let reads = Reads {
            timeout: Mutex::new(Some(Duration::from_secs(1))),
            ..Reads::default()
        };
        let mut buf = [0];
        let mut instants = [start, start + Duration::from_secs(2)].into_iter();
        let timeout = reads
            .receive_with(
                &mut buf,
                ReadMode::Consume,
                || instants.next().unwrap(),
                |_, _| Err(io::ErrorKind::WouldBlock.into()),
                |_| panic!("an expired deadline cannot wait"),
            )
            .unwrap_err();
        assert_eq!(timeout.kind(), io::ErrorKind::TimedOut);
        assert!(timeout.to_string().contains("monitor read"));

        for (result, kind) in [
            (Ok(false), io::ErrorKind::TimedOut),
            (Err(io::ErrorKind::InvalidData), io::ErrorKind::InvalidData),
        ] {
            let mut result = Some(result);
            let error = reads
                .receive_with(
                    &mut buf,
                    ReadMode::Consume,
                    || start,
                    |_, _| Err(io::ErrorKind::WouldBlock.into()),
                    |timeout| {
                        assert_eq!(timeout, 1001);
                        result.take().unwrap().map_err(io::Error::from)
                    },
                )
                .unwrap_err();
            assert_eq!(error.kind(), kind);
            if kind == io::ErrorKind::TimedOut {
                assert!(error.to_string().contains("monitor read"));
            }
        }

        let mut result = Some(Err(io::ErrorKind::ConnectionReset.into()));
        let error = reads
            .receive_with(
                &mut buf,
                ReadMode::Consume,
                || start,
                |_, _| result.take().unwrap(),
                |_| panic!("a terminal receive error cannot wait"),
            )
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    }

    #[test]
    fn empty_buffer_does_not_receive_and_overflowing_read_deadline_is_rejected() {
        let reads = Reads {
            timeout: Mutex::new(Some(Duration::MAX)),
            ..Reads::default()
        };
        assert_eq!(
            reads
                .receive_with(
                    &mut [],
                    ReadMode::Consume,
                    || panic!("an empty read cannot need a deadline"),
                    |_, _| panic!("an empty read cannot receive"),
                    |_| panic!("an empty read cannot wait"),
                )
                .unwrap(),
            0
        );
        let error = reads
            .receive_with(
                &mut [0],
                ReadMode::Consume,
                Instant::now,
                |_, _| panic!("an unrepresentable deadline cannot receive"),
                |_| panic!("an unrepresentable deadline cannot wait"),
            )
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "monitor read timeout is too large");
    }

    #[test]
    #[cfg_attr(miri, ignore = "native directory/socket input validation and peer credentials")]
    fn native_inputs_and_server_identity_are_checked_before_use() {
        let directory = crate::testing::Directory::new();
        let descriptor = directory.descriptor();
        let other_platform = MonitorOwner::WindowsSid("S-1-5-18".into());
        for error in [
            open_directory(directory.path(), &other_platform).unwrap_err(),
            create_directory(directory.path(), &other_platform).unwrap_err(),
        ] {
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(error.to_string(), "a Unix monitor directory requires a Unix user ID");
        }
        create_directory(directory.path(), &descriptor.owner).unwrap();
        assert_eq!(
            create_directory(&directory.path().join("missing/child"), &descriptor.owner)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        for error in [
            create_descriptor(Path::new("/"), &descriptor.owner).unwrap_err(),
            read_descriptor(Path::new("/")).unwrap_err(),
        ] {
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), "descriptor needs a directory");
        }
        let directory_file = directory_file(directory.path()).unwrap();
        for (path, message) in [
            (Path::new("/"), "descriptor needs a file name"),
            (Path::new("bad\0descriptor"), "descriptor file name contains a null byte"),
        ] {
            let error = open_relative(&directory_file, path, libc::O_RDONLY).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), message);
        }
        let mut unsupported = descriptor.clone();
        unsupported.endpoint = MonitorEndpoint::NamedPipe("unsupported".into());
        for error in [
            Listener::bind(&unsupported).unwrap_err(),
            Connection::connect(&unsupported, Duration::from_secs(1)).unwrap_err(),
        ] {
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
            assert_eq!(error.to_string(), "Unix requires a pathname socket");
        }
        let listener = Listener::bind(&descriptor).unwrap();
        let mut wrong = descriptor.clone();
        wrong.owner = MonitorOwner::UnixUser(!0);
        assert_eq!(
            Connection::connect(&wrong, Duration::from_secs(1)).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        #[cfg(target_os = "linux")]
        {
            let mut wrong_pid = descriptor.clone();
            wrong_pid.process_id = descriptor.process_id.wrapping_add(1);
            assert_eq!(
                Connection::connect(&wrong_pid, Duration::from_secs(1)).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        drop(listener);
        let listener = Listener::bind(&descriptor).unwrap();
        let mut connection = Connection::connect(&descriptor, Duration::from_secs(1)).unwrap();
        let mut server = listener.accept().unwrap();
        for stream in [&connection.stream, &server.stream] {
            // SAFETY: the connected socket owns the descriptor and F_GETFL takes no pointer.
            let flags = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_GETFL) };
            assert!(flags >= 0);
            assert_eq!(flags & libc::O_NONBLOCK, 0);
        }
        server.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(connection.write(b"ok").unwrap(), 2);
        let mut bytes = [0; 2];
        assert_eq!(server.peek(&mut bytes).unwrap(), 2);
        assert_eq!(&bytes, b"ok");
        assert_eq!(server.read(&mut bytes).unwrap(), 2);
        assert_eq!(&bytes, b"ok");
        assert_eq!(
            connection.set_write_timeout(Some(Duration::ZERO)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        for timeout in [Duration::ZERO, Duration::MAX] {
            let error = connection.set_read_timeout(Some(timeout)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), "monitor read timeout must be positive and bounded");
            let error = connect_timeout(descriptor.endpoint.path(), timeout).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), "connection timeout must be positive and bounded");
        }
        for path in [PathBuf::from("/".repeat(200)), PathBuf::from("bad\0socket")] {
            assert_eq!(
                connect_timeout(&path, Duration::from_secs(1)).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "native socket readiness and socket status are exercised natively")]
    fn connection_wait_returns_when_a_native_socket_is_ready() {
        let (ready, _peer) = UnixStream::pair().unwrap();
        wait_connected(&ready, Instant::now() + Duration::from_secs(1)).unwrap();
        assert!(!poll_ready(ready.as_fd(), libc::POLLIN, 0).unwrap());
        let expired = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        assert_eq!(wait_connected(&ready, expired).unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn poll_distinguishes_ready_timeout_and_os_error() {
        assert!(poll_result(1, || panic!("a ready descriptor cannot have a poll error")).unwrap());
        assert!(!poll_result(0, || panic!("a poll timeout cannot have a poll error")).unwrap());
        let error = poll_result(-1, || io::Error::from_raw_os_error(libc::EINTR)).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EINTR));
    }

    #[test]
    fn connection_wait_retries_interruptions_with_only_the_remaining_budget() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        let mut instants = [start, deadline].into_iter();
        let mut polls = [(1001, Err(io::ErrorKind::Interrupted)), (1, Ok(true))].into_iter();
        wait_connected_with(
            deadline,
            || instants.next().unwrap(),
            |timeout| {
                let (expected, result) = polls.next().unwrap();
                assert_eq!(timeout, expected);
                result.map_err(io::Error::from)
            },
            || Ok(None),
        )
        .unwrap();
        assert!(polls.next().is_none());
    }

    #[test]
    fn connection_wait_preserves_expiry_poll_and_socket_errors() {
        let start = Instant::now();
        for (now, result) in [
            (start + Duration::from_secs(2), None),
            (start, Some(Ok(false))),
            (start, Some(Err(io::ErrorKind::InvalidData))),
        ] {
            let error = wait_connected_with(
                start + Duration::from_secs(1),
                || now,
                {
                    let mut result = result;
                    move |_| result.take().unwrap().map_err(io::Error::from)
                },
                || panic!("socket error is only queried after readiness"),
            )
            .unwrap_err();
            if matches!(result, Some(Err(_))) {
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            } else {
                assert_eq!(error.kind(), io::ErrorKind::TimedOut);
                assert_eq!(error.to_string(), "monitor connection timed out");
            }
        }
        for (error, kind) in [
            (Ok(Some(io::ErrorKind::ConnectionRefused.into())), io::ErrorKind::ConnectionRefused),
            (Err(io::ErrorKind::NotConnected.into()), io::ErrorKind::NotConnected),
        ] {
            let actual = wait_connected_with(start + Duration::from_secs(1), || start, |_| Ok(true), || error).unwrap_err();
            assert_eq!(actual.kind(), kind);
        }
    }

    #[test]
    fn long_connection_budget_is_clamped_to_a_finite_native_wait() {
        let start = Instant::now();
        wait_connected_with(
            start + Duration::from_millis(u64::from(u32::MAX)),
            || start,
            |timeout| {
                assert_eq!(timeout, i32::MAX);
                Ok(true)
            },
            || Ok(None),
        )
        .unwrap();
    }

    #[test]
    fn connect_retries_transient_errors_only_while_budget_remains() {
        let start = Instant::now();
        let deadline = start + Duration::from_millis(8);
        let mut instants = [start, start + Duration::from_millis(7), deadline].into_iter();
        let mut errors = [libc::EAGAIN, libc::EINTR, libc::EAGAIN].into_iter();
        let mut waits = Vec::new();
        let error = connect_socket_with(
            deadline,
            || instants.next().unwrap(),
            || Err(io::Error::from_raw_os_error(errors.next().unwrap())),
            || panic!("a full backlog is not a pending connect"),
            |delay| waits.push(delay),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "monitor connection timed out");
        assert_eq!(waits, [Duration::from_millis(2), Duration::from_millis(1)]);
    }

    #[test]
    fn connect_distinguishes_immediate_pending_and_failed_connections() {
        let start = Instant::now();
        for (error, expected) in [
            (None, None),
            (Some(libc::EINPROGRESS), Some(libc::ECONNRESET)),
            (Some(libc::ENOENT), Some(libc::ENOENT)),
        ] {
            let result = connect_socket_with(
                start,
                || panic!("a connection without a retry does not need the retry clock"),
                || error.map_or(Ok(()), |code| Err(io::Error::from_raw_os_error(code))),
                || Err(io::Error::from_raw_os_error(libc::ECONNRESET)),
                |_| panic!("a connection without a retry does not sleep"),
            );
            assert_eq!(result.err().and_then(|error| error.raw_os_error()), expected);
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[cfg_attr(miri, ignore = "native backlog behavior is exercised by native and careful tests")]
    fn saturated_backlog_waits_without_busy_spinning() {
        let temporary = tempfile::tempdir_in("/tmp").unwrap();
        let path = temporary.path().join("saturated.sock");
        let listener = UnixListener::bind(&path).unwrap();
        // SAFETY: the bound listener is live; reducing the backlog needs no pointers.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let _queued = UnixStream::connect(&path).unwrap();
        let mut waits = Vec::new();
        let error = connect_timeout_with(&path, Duration::from_millis(40), |delay| {
            waits.push(delay);
            std::thread::sleep(delay);
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(!waits.is_empty(), "full-backlog retries must wait instead of spinning");
        assert!(waits.iter().all(|wait| *wait <= Duration::from_millis(2)));
        assert!(waits.into_iter().sum::<Duration>() > Duration::ZERO);
    }

    #[test]
    fn peer_policy_allows_only_owner_and_root() {
        assert_eq!(
            [
                peer_allowed(1001, 1001),
                peer_allowed(1001, 0),
                peer_allowed(1001, 1002),
                peer_allowed(0, 1001)
            ],
            [true, true, false, false]
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn peer_identity_propagates_query_failure_and_rejects_an_invalid_process_id() {
        assert_eq!(
            peer_identity_with(|_, _| -1, || io::Error::from_raw_os_error(libc::ENOTSOCK),)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ENOTSOCK)
        );
        for pid in [-1, 42] {
            let result = peer_identity_with(
                |peer, length| {
                    assert_eq!(usize::try_from(*length).unwrap(), std::mem::size_of::<libc::ucred>());
                    peer.pid = pid;
                    peer.uid = 1001;
                    0
                },
                || panic!("a successful query must not inspect errno"),
            );
            if pid < 0 {
                let error = result.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                assert_eq!(error.to_string(), "invalid monitor peer process ID");
            } else {
                assert_eq!(result.unwrap(), (1001, Some(42)));
            }
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "native listener flags are exercised by native and careful tests")]
    fn listener_nonblocking_mode_is_applied_and_can_be_cleared() {
        let directory = crate::testing::Directory::new();
        let listener = Listener::bind(&directory.descriptor()).unwrap();
        listener.set_nonblocking(true).unwrap();
        // SAFETY: the listener owns a live socket; F_GETFL has no pointer argument.
        let flags = unsafe { libc::fcntl(listener.socket.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0);
        assert_ne!(flags & libc::O_NONBLOCK, 0);
        assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        listener.set_nonblocking(false).unwrap();
        // SAFETY: the listener still owns the socket; F_GETFL has no pointer argument.
        let flags = unsafe { libc::fcntl(listener.socket.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(flags & libc::O_NONBLOCK, 0);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native and careful suites cover OS directory and socket permissions")]
    fn native_directory_and_socket_permissions_are_private() {
        let socket = connecting_socket().unwrap();
        // SAFETY: the fresh socket is live and F_GETFD takes no pointer argument.
        let descriptor_flags = unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_GETFD) };
        // SAFETY: the fresh socket is live and F_GETFL takes no pointer argument.
        let status_flags = unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_GETFL) };
        assert!(descriptor_flags >= 0 && status_flags >= 0);
        assert_eq!(descriptor_flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
        assert_ne!(status_flags & libc::O_NONBLOCK, 0);
        let listener = crate::testing::listener();
        let descriptor = listener.descriptor();
        let socket = descriptor.endpoint.path();
        let directory = socket.parent().unwrap();
        assert_eq!(fs::metadata(socket).unwrap().mode() & 0o777, 0o600);
        for path in [directory, directory.parent().unwrap()] {
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o700);
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "native pathname socket ownership and file metadata")]
    fn dropping_the_listener_does_not_remove_a_replacement_at_its_path() {
        let directory = crate::testing::Directory::new();
        let descriptor = directory.descriptor();
        let path = descriptor.endpoint.path();
        let original = Listener::bind(&descriptor).unwrap();
        let moved = directory.path().join("original.sock");
        fs::rename(path, &moved).unwrap();
        let replacement = Listener::bind(&descriptor).unwrap();

        drop(original);
        assert!(path.exists());
        drop(replacement);
        assert!(!path.exists());
    }

    #[test]
    #[cfg_attr(miri, ignore = "native pathname socket ownership and file metadata")]
    fn dropping_the_listener_preserves_sockets_when_its_parent_is_replaced() {
        let directory = crate::testing::Directory::new();
        let descriptor = directory.descriptor();
        let path = descriptor.endpoint.path();
        let listener = Listener::bind(&descriptor).unwrap();
        let parent = directory.path();
        let moved = parent.with_extension("moved");
        fs::rename(parent, &moved).unwrap();
        let _replacement = UnixListener::bind(parent).unwrap();
        assert_eq!(fs::symlink_metadata(path).unwrap_err().kind(), io::ErrorKind::NotADirectory);

        drop(listener);
        assert!(parent.exists());
        assert!(moved.join(path.file_name().unwrap()).exists());
    }

    #[test]
    #[cfg_attr(miri, ignore = "native descriptor errors and Unix socket binding")]
    fn descriptor_and_socket_setup_return_the_cause_of_bad_paths() {
        let directory = crate::testing::Directory::new();
        let descriptor = directory.descriptor();
        let missing = directory.path().join("missing");
        let path = missing.join("monitor");
        assert_eq!(
            create_descriptor(&path, &descriptor.owner).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(read_descriptor(&path).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(
            open_directory(directory.path(), &MonitorOwner::UnixUser(!0))
                .unwrap_err()
                .to_string(),
            "monitor directory must be owned by its user with mode 0700"
        );
        let mut bad = descriptor.clone();
        bad.endpoint = MonitorEndpoint::UnixSocket(PathBuf::from("/"));
        assert_eq!(Listener::bind(&bad).unwrap_err().to_string(), "socket needs a directory");
        bad.endpoint = MonitorEndpoint::UnixSocket(path);
        assert_eq!(Listener::bind(&bad).unwrap_err().kind(), io::ErrorKind::NotFound);
        let listener = Listener::bind(&descriptor).unwrap();
        assert_eq!(Listener::bind(&descriptor).unwrap_err().kind(), io::ErrorKind::AddrInUse);
        drop(listener);
        assert_eq!(
            Connection::connect(&descriptor, Duration::from_secs(1)).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "native pathname socket setup and cleanup")]
    fn binding_propagates_identity_and_permission_errors() {
        let directory = crate::testing::Directory::new();
        let descriptor = directory.descriptor();
        let error = Listener::bind_with(
            &descriptor,
            |path| {
                assert_eq!(path, descriptor.endpoint.path());
                Err(io::ErrorKind::NotFound.into())
            },
            |_, _| panic!("a socket with unknown identity cannot be protected"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);

        let descriptor = directory.descriptor();
        let error = Listener::bind_with(
            &descriptor,
            |path| fs::symlink_metadata(path).map(|metadata| (metadata.dev(), metadata.ino())),
            |path, mode| {
                assert_eq!(path, descriptor.endpoint.path());
                assert_eq!(mode, 0o600);
                Err(io::ErrorKind::PermissionDenied.into())
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(!descriptor.endpoint.path().exists());
    }

    #[test]
    #[cfg_attr(miri, ignore = "native directory types, symlinks, and descriptor inheritance flags")]
    fn directory_opens_reject_symlinks_and_regular_files() {
        let directory = crate::testing::Directory::new();
        let owner = current_owner().unwrap();
        let parent = directory.path().parent().unwrap();
        let link = parent.join("directory-link");
        std::os::unix::fs::symlink(directory.path(), &link).unwrap();
        open_directory(&link, &owner).unwrap_err();
        let file = parent.join("file");
        fs::write(&file, []).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        open_directory(&file, &owner).unwrap_err();
        let file = create_descriptor(&directory.path().join("flags.monitor"), &owner).unwrap();
        // SAFETY: the created file is live and F_GETFD has no pointer argument.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0);
        assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native and careful suites cover descriptor redirection")]
    fn descriptor_symlinks_and_fifos_are_rejected_without_blocking() {
        let directory = crate::testing::Directory::new();
        let target = directory.path().join("target");
        fs::write(&target, []).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        read_descriptor(&target).unwrap();
        let link = directory.path().join("link.monitor");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        read_descriptor(&link).unwrap_err();
        let fifo = directory.path().join("fifo.monitor");
        let name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: name is a valid terminated pathname in the test fixture.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (completed, completion) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || completed.send(read_descriptor(&fifo)).unwrap());
        assert_eq!(
            completion.recv_timeout(Duration::from_secs(5)).unwrap().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        worker.join().unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read_descriptor(&target).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(read_descriptor(&target).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
