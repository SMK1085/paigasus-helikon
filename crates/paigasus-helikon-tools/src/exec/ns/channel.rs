//! The two ends of the control socket, with fd passing, and the checks on the listener fd.
//!
//! The worker end is async. The init end is blocking. Only the init sends a file descriptor:
//! the relay listener, on the first byte of the `Ready` frame.

use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

use serde::Serialize;
use tokio::io::unix::AsyncFd;

use super::protocol::{decode, encode, frame_len, Hello, InitConfig, InitMsg, GO};
use super::step::{SandboxStep, StepError};

/// The size of a control buffer, in bytes.
const CONTROL_MAX: usize = 64;
/// The most bytes that one read takes.
const READ_CHUNK: usize = 16 * 1024;

/// A control buffer with the alignment that `cmsghdr` needs.
#[repr(align(8))]
struct ControlBuf([u8; CONTROL_MAX]);

/// `CMSG_LEN` for `fds` file descriptors.
const fn cmsg_len(fds: usize) -> usize {
    // SAFETY: `CMSG_LEN` only calculates a number.
    unsafe { libc::CMSG_LEN((fds * size_of::<RawFd>()) as u32) as usize }
}

/// `CMSG_SPACE` for `fds` file descriptors.
const fn cmsg_space(fds: usize) -> usize {
    // SAFETY: `CMSG_SPACE` only calculates a number.
    unsafe { libc::CMSG_SPACE((fds * size_of::<RawFd>()) as u32) as usize }
}

/// Make a [`StepError`] from an OS error.
pub(crate) fn os_error(step: SandboxStep, what: &str, e: &io::Error) -> StepError {
    StepError {
        step,
        errno: e.raw_os_error(),
        detail: format!("{what}: {e}"),
    }
}

/// The error for a failed send or receive in the worker.
///
/// The kernel gives `EPIPE` or `ECONNRESET` when the init process ended.
fn worker_io_error(what: &str, e: &io::Error) -> StepError {
    let step = match e.kind() {
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset => SandboxStep::InitExited,
        _ => SandboxStep::Protocol,
    };
    os_error(step, what, e)
}

/// Call `sendmsg` one time, with `fds` on the first byte. Give the number of bytes sent.
///
/// `MSG_NOSIGNAL` makes a dead peer give `EPIPE` and not `SIGPIPE`.
fn send_once(sock: BorrowedFd<'_>, bytes: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<usize> {
    let mut control = ControlBuf([0; CONTROL_MAX]);
    let mut iov = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: all-zero bytes are a valid `msghdr`.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    if !fds.is_empty() {
        assert!(cmsg_space(fds.len()) <= CONTROL_MAX, "too many fds");
        msg.msg_control = control.0.as_mut_ptr().cast();
        msg.msg_controllen = cmsg_space(fds.len()) as _;
        // SAFETY: the control buffer is aligned and has room for one header and all of `fds`
        // (the assert above), so the header pointer and each data pointer are in the buffer.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&raw const msg);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = cmsg_len(fds.len()) as _;
            let data = libc::CMSG_DATA(header).cast::<RawFd>();
            for (i, fd) in fds.iter().enumerate() {
                data.add(i).write_unaligned(fd.as_raw_fd());
            }
        }
    }
    loop {
        // SAFETY: `msg` points to `iov` and `control`, which live until the end of the call.
        // `sendmsg` does not write to the bytes.
        let n = unsafe { libc::sendmsg(sock.as_raw_fd(), &raw const msg, libc::MSG_NOSIGNAL) };
        if n >= 0 {
            return Ok(n as usize);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// The result of one `recvmsg` call. It owns every fd that the kernel delivered.
struct Received {
    bytes: Vec<u8>,
    fds: Vec<OwnedFd>,
    /// The number of control messages.
    headers: usize,
    /// All control messages are `SOL_SOCKET` and `SCM_RIGHTS`.
    only_rights: bool,
    /// All control messages have the length for one fd.
    one_fd_len: bool,
    /// The kernel set `MSG_CTRUNC`.
    truncated: bool,
}

impl Received {
    fn has_control(&self) -> bool {
        self.headers != 0 || self.truncated
    }

    /// Do the control message checks, and take the one fd. An error closes every fd.
    fn into_one_fd(mut self) -> Result<OwnedFd, StepError> {
        let refuse = |detail: String| Err(StepError::new(SandboxStep::FdHandoff, detail));
        if self.truncated {
            return refuse("MSG_CTRUNC is set".into());
        }
        if self.headers != 1 {
            return refuse(format!("{} control messages, not 1", self.headers));
        }
        if !self.only_rights {
            return Err(StepError::new(
                SandboxStep::Protocol,
                "the control message is not SCM_RIGHTS",
            ));
        }
        if !self.one_fd_len {
            return refuse("cmsg_len is not the length for one fd".into());
        }
        match self.fds.pop() {
            Some(fd) => Ok(fd),
            None => refuse("the control message has no fd".into()),
        }
    }
}

/// Call `recvmsg` one time for at most `want` bytes.
///
/// Every received fd is close-on-exec, and the result owns it.
fn recv_once(sock: BorrowedFd<'_>, want: usize, control_len: usize) -> io::Result<Received> {
    assert!(
        control_len <= CONTROL_MAX,
        "the control buffer is too small"
    );
    let mut bytes = vec![0u8; want.min(READ_CHUNK)];
    let mut control = ControlBuf([0; CONTROL_MAX]);
    let mut iov = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: all-zero bytes are a valid `msghdr`.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.0.as_mut_ptr().cast();
    msg.msg_controllen = control_len as _;
    let n = loop {
        // SAFETY: `msg` points to `iov` and `control`, which live until the end of the function,
        // and the lengths are not larger than the buffers.
        let n = unsafe { libc::recvmsg(sock.as_raw_fd(), &raw mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n >= 0 {
            break n as usize;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    };
    bytes.truncate(n);

    let mut got = Received {
        bytes,
        fds: Vec::new(),
        headers: 0,
        only_rights: true,
        one_fd_len: true,
        truncated: msg.msg_flags & libc::MSG_CTRUNC != 0,
    };
    // SAFETY: the kernel wrote `msg_controllen` bytes of control messages. The `CMSG_*` helpers
    // give only headers in that range, and `cmsg_len` is the length that the kernel delivered.
    // Each fd in an `SCM_RIGHTS` message is new in this process, and nothing else owns it.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&raw const msg);
        while !header.is_null() {
            got.headers += 1;
            let len = (*header).cmsg_len as usize;
            got.one_fd_len &= len == cmsg_len(1);
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(header).cast::<RawFd>();
                for i in 0..len.saturating_sub(cmsg_len(0)) / size_of::<RawFd>() {
                    got.fds
                        .push(OwnedFd::from_raw_fd(data.add(i).read_unaligned()));
                }
            } else {
                got.only_rights = false;
            }
            header = libc::CMSG_NXTHDR(&raw const msg, header);
        }
    }
    Ok(got)
}

/// A frame that is not complete yet, with the fd from its first byte.
#[derive(Default)]
struct Partial {
    bytes: Vec<u8>,
    fd: Option<OwnedFd>,
}

impl Partial {
    /// The number of bytes for the next read. `None` means that the frame is complete.
    ///
    /// The first byte is a read of its own. So an fd in that read belongs to the first byte,
    /// and an fd in a later read does not. `too_large` is the step for a length above the limit.
    fn want(&self, too_large: SandboxStep) -> Result<Option<usize>, StepError> {
        let have = self.bytes.len();
        if have == 0 {
            return Ok(Some(1));
        }
        let Some(header) = self.bytes.first_chunk::<4>() else {
            return Ok(Some(4 - have));
        };
        let body = frame_len(*header).map_err(|e| StepError::new(too_large, e.to_string()))?;
        let left = 4 + body - have;
        Ok((left > 0).then_some(left))
    }
}

/// The worker end of the control socket.
pub(crate) struct WorkerChannel {
    sock: AsyncFd<OwnedFd>,
    partial: Partial,
    /// The room for control messages in each read. Only a test changes it.
    control_len: usize,
}

impl WorkerChannel {
    /// Make the socket non-blocking and register it with the current tokio runtime.
    pub(crate) fn new(sock: OwnedFd) -> Result<Self, StepError> {
        let what = "cannot prepare the control socket";
        let raw = sock.as_raw_fd();
        // SAFETY: `raw` is open, and `F_GETFL` has no argument.
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        if flags < 0 {
            return Err(StepError::os(SandboxStep::Protocol, what));
        }
        // SAFETY: `raw` is open, and `F_SETFL` takes an integer.
        if unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(StepError::os(SandboxStep::Protocol, what));
        }
        // `AsyncFd::register` replaces `new`, but only the newest tokio releases have it, and the
        // workspace permits each tokio 1.x. `new` is sound here: `OwnedFd` owns one open fd, and
        // nothing replaces it.
        #[allow(deprecated)]
        let sock = AsyncFd::new(sock).map_err(|e| os_error(SandboxStep::Protocol, what, &e))?;
        Ok(Self {
            sock,
            partial: Partial::default(),
            control_len: cmsg_space(1),
        })
    }

    /// Receive the `Hello` frame and check it.
    ///
    /// An EOF or a frame that is not a valid `Hello` gives the step `init_hello`. The detail of an
    /// EOF names a possible cause, because only the init program knows the real one.
    pub(crate) async fn recv_hello(&mut self) -> Result<Hello, StepError> {
        let bad = |detail: String| StepError::new(SandboxStep::InitHello, detail);
        let frame = self.recv_frame(SandboxStep::InitHello).await;
        let frame = frame.map_err(|mut e| {
            if e.step == SandboxStep::InitExited {
                e.step = SandboxStep::InitHello;
                e.detail.push_str(
                    " before its hello; a possible cause is a missing call of \
                     `run_sandbox_init_if_requested()` at the start of `main`",
                );
            }
            e
        })?;
        if frame.fd.is_some() {
            return Err(unexpected_control());
        }
        let hello: Hello = decode(&frame.bytes[4..]).map_err(|e| bad(e.to_string()))?;
        hello.check().map_err(|e| bad(e.to_string()))?;
        Ok(hello)
    }

    /// Send the configuration frame.
    ///
    /// After a cancelled send, do not use the channel again: a part of the frame can be sent.
    pub(crate) async fn send_config(&mut self, config: &InitConfig) -> Result<(), StepError> {
        let frame =
            encode(config).map_err(|e| StepError::new(SandboxStep::Protocol, e.to_string()))?;
        self.send_all(&frame, "cannot send the configuration").await
    }

    /// Receive `Ready` with the listener fd, or `Failed` without an fd.
    ///
    /// An EOF gives the step `init_exited`. Every error closes every received fd.
    pub(crate) async fn recv_init_msg(&mut self) -> Result<(InitMsg, Option<OwnedFd>), StepError> {
        let Partial { bytes, fd } = self.recv_frame(SandboxStep::Protocol).await?;
        let msg: InitMsg = decode(&bytes[4..])
            .map_err(|e| StepError::new(SandboxStep::Protocol, e.to_string()))?;
        match (&msg, &fd) {
            (InitMsg::Ready(_), Some(_)) | (InitMsg::Failed(_), None) => Ok((msg, fd)),
            (InitMsg::Ready(_), None) => Err(StepError::new(
                SandboxStep::FdHandoff,
                "the Ready frame has no fd",
            )),
            (InitMsg::Failed(_), Some(_)) => Err(unexpected_control()),
        }
    }

    /// Send the one-byte `Go` frame.
    pub(crate) async fn send_go(&mut self) -> Result<(), StepError> {
        self.send_all(&[GO], "cannot send the Go byte").await
    }

    async fn send_all(&mut self, mut bytes: &[u8], what: &str) -> Result<(), StepError> {
        while !bytes.is_empty() {
            let n = async {
                loop {
                    let mut guard = self.sock.writable().await?;
                    if let Ok(done) = guard.try_io(|s| send_once(s.as_fd(), bytes, &[])) {
                        return done;
                    }
                }
            }
            .await
            .map_err(|e| worker_io_error(what, &e))?;
            bytes = &bytes[n..];
        }
        Ok(())
    }

    /// Receive one frame: the header, the body, and the fd from the first byte.
    ///
    /// The partial frame lives in `self`. So a new call continues after a cancelled one, and a
    /// drop of the channel closes the fd. An error drops the partial frame and closes its fd.
    /// `too_large` is the step for a length above the limit.
    async fn recv_frame(&mut self, too_large: SandboxStep) -> Result<Partial, StepError> {
        let done = self.fill_partial(too_large).await;
        let frame = std::mem::take(&mut self.partial);
        done.map(|()| frame)
    }

    async fn fill_partial(&mut self, too_large: SandboxStep) -> Result<(), StepError> {
        while let Some(want) = self.partial.want(too_large)? {
            let got = self
                .recv_some(want)
                .await
                .map_err(|e| worker_io_error("cannot read the control socket", &e))?;
            // There is no await between the read and the end of this loop body, so a
            // cancelled call loses no byte and no fd.
            if got.bytes.is_empty() {
                return Err(StepError::new(
                    SandboxStep::InitExited,
                    "the init process closed the control socket",
                ));
            }
            let first = self.partial.bytes.is_empty();
            self.partial.bytes.extend_from_slice(&got.bytes);
            if got.has_control() {
                if !first {
                    return Err(unexpected_control());
                }
                self.partial.fd = Some(got.into_one_fd()?);
            }
        }
        Ok(())
    }

    async fn recv_some(&self, want: usize) -> io::Result<Received> {
        loop {
            let mut guard = self.sock.readable().await?;
            if let Ok(done) = guard.try_io(|s| recv_once(s.as_fd(), want, self.control_len)) {
                return done;
            }
        }
    }
}

fn unexpected_control() -> StepError {
    StepError::new(
        SandboxStep::Protocol,
        "a control message is not on the first byte of a Ready frame",
    )
}

/// The init end of the control socket. All calls block.
pub(crate) struct InitChannel {
    sock: OwnedFd,
}

impl InitChannel {
    /// Use `sock`, which must be a blocking socket (fd 3 in the init process).
    pub(crate) fn new(sock: OwnedFd) -> Self {
        Self { sock }
    }

    /// Send one frame. `fd` goes with the first byte.
    pub(crate) fn send<T: Serialize>(
        &mut self,
        msg: &T,
        fd: Option<BorrowedFd<'_>>,
    ) -> Result<(), StepError> {
        let step = match fd {
            Some(_) => SandboxStep::FdHandoff,
            None => SandboxStep::Protocol,
        };
        let frame = encode(msg).map_err(|e| StepError::new(step, e.to_string()))?;
        let mut left = &frame[..];
        let mut fds = fd.as_slice();
        while !left.is_empty() {
            let n = send_once(self.sock.as_fd(), left, fds)
                .map_err(|e| os_error(step, "cannot send a frame", &e))?;
            left = &left[n..];
            fds = &[];
        }
        Ok(())
    }

    /// Receive the configuration frame and check its protocol version.
    pub(crate) fn recv_config(&mut self) -> Result<InitConfig, StepError> {
        let bad = |detail: String| StepError::new(SandboxStep::Protocol, detail);
        let mut header = [0u8; 4];
        self.recv_exact(&mut header, SandboxStep::Protocol)?;
        let len = frame_len(header).map_err(|e| bad(e.to_string()))?;
        let mut body = vec![0u8; len];
        self.recv_exact(&mut body, SandboxStep::Protocol)?;
        let config: InitConfig = decode(&body).map_err(|e| bad(e.to_string()))?;
        config.check().map_err(|e| bad(e.to_string()))?;
        Ok(config)
    }

    /// Wait for the `Go` byte. An EOF or another byte is an error.
    pub(crate) fn recv_go(&mut self) -> Result<(), StepError> {
        let mut byte = [0u8; 1];
        self.recv_exact(&mut byte, SandboxStep::Go)?;
        if byte[0] != GO {
            return Err(StepError::new(
                SandboxStep::Go,
                format!("the byte is {:#04x}, not Go", byte[0]),
            ));
        }
        Ok(())
    }

    /// Fill `buf`. The call has no control buffer, so the kernel closes an fd that arrives.
    fn recv_exact(&self, buf: &mut [u8], step: SandboxStep) -> Result<(), StepError> {
        let mut have = 0;
        while have < buf.len() {
            let left = &mut buf[have..];
            // SAFETY: the pointer and the length describe `left`.
            let n = unsafe {
                libc::recv(
                    self.sock.as_raw_fd(),
                    left.as_mut_ptr().cast(),
                    left.len(),
                    0,
                )
            };
            if n == 0 {
                return Err(StepError::new(step, "the worker closed the control socket"));
            }
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(os_error(step, "cannot read the control socket", &e));
            }
            have += n as usize;
        }
        Ok(())
    }
}

/// Read an integer socket option of level `SOL_SOCKET`.
pub(crate) fn socket_option(fd: BorrowedFd<'_>, option: libc::c_int) -> io::Result<libc::c_int> {
    let mut value: libc::c_int = 0;
    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: the pointers are to `value` and `len`, and `len` is the size of `value`.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            option,
            (&raw mut value).cast(),
            &raw mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

/// The local address of an `AF_INET` socket. `None` means another address family.
fn local_addr_v4(fd: &OwnedFd) -> io::Result<Option<SocketAddrV4>> {
    // SAFETY: all-zero bytes are a valid `sockaddr_in`.
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: the pointers are to `addr` and `len`, and `len` is the size of `addr`. The kernel
    // cuts a longer address.
    let rc = unsafe { libc::getsockname(fd.as_raw_fd(), (&raw mut addr).cast(), &raw mut len) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if i32::from(addr.sin_family) != libc::AF_INET {
        return Ok(None);
    }
    let ip = Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr));
    Ok(Some(SocketAddrV4::new(ip, u16::from_be(addr.sin_port))))
}

/// Check that `fd` is a listening TCP socket on `127.0.0.1:<port>` without `SO_REUSEPORT`.
///
/// The detail of the error names every check that failed. The caller keeps the fd and must drop
/// it after an error.
pub(crate) fn check_listener_fd(fd: &OwnedFd, port: u16) -> Result<(), StepError> {
    let step = SandboxStep::FdHandoff;
    let options = [
        ("SO_DOMAIN", libc::SO_DOMAIN, libc::AF_INET),
        ("SO_TYPE", libc::SO_TYPE, libc::SOCK_STREAM),
        ("SO_PROTOCOL", libc::SO_PROTOCOL, libc::IPPROTO_TCP),
        ("SO_ACCEPTCONN", libc::SO_ACCEPTCONN, 1),
        ("SO_REUSEPORT", libc::SO_REUSEPORT, 0),
    ];
    let mut faults = Vec::new();
    for (name, option, want) in options {
        let got = socket_option(fd.as_fd(), option).map_err(|e| os_error(step, name, &e))?;
        if got != want {
            faults.push(format!("{name} is {got}, not {want}"));
        }
    }
    let want = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let got = local_addr_v4(fd).map_err(|e| os_error(step, "getsockname", &e))?;
    if got != Some(want) {
        faults.push(format!("getsockname gives {got:?}, not {want}"));
    }
    if faults.is_empty() {
        Ok(())
    } else {
        Err(StepError::new(step, faults.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    use super::super::protocol::{Failed, Ready, RlimitsWire, PROTOCOL};
    use super::*;

    fn pair() -> (WorkerChannel, InitChannel) {
        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the two descriptors.
        let rc = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        };
        assert_eq!(rc, 0);
        // SAFETY: `socketpair` gave both descriptors, and nothing else owns them.
        let (a, b) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        (WorkerChannel::new(a).unwrap(), InitChannel::new(b))
    }

    fn ready() -> InitMsg {
        InitMsg::Ready(Ready {
            proc_available: true,
            landlock_abi: 6,
            tcp_port_rule: true,
            nproc_scoped: true,
        })
    }

    fn failed() -> InitMsg {
        InitMsg::Failed(Failed {
            step: SandboxStep::Tmp,
            errno: Some(28),
            detail: "no space".into(),
        })
    }

    fn config(command_len: usize) -> InitConfig {
        InitConfig {
            protocol: PROTOCOL,
            command: vec![b'a'; command_len],
            fixed_env: vec![],
            rootfs_dir: b"/rootfs".to_vec(),
            workspace: b"/work".to_vec(),
            file_binds: vec![],
            tmp_size_bytes: 1 << 20,
            listener_port: 3128,
            max_relay_connections: 64,
            max_processes: 512,
            max_open_files: 1024,
            rlimits: RlimitsWire::default(),
            outer_uid: 1001,
            outer_gid: 1001,
            probe: None,
        }
    }

    /// Send all bytes in one call, with the descriptors on the first byte.
    fn send_raw(init: &InitChannel, bytes: &[u8], fds: &[BorrowedFd<'_>]) {
        assert_eq!(
            send_once(init.sock.as_fd(), bytes, fds).unwrap(),
            bytes.len()
        );
    }

    /// Wait up to 5 s. A child that another test forks can hold a copy of an fd until its `execve`.
    fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < end, "not in 5 s: {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The read end of a pipe. It shows if a copy of the write end is open.
    struct Witness(std::io::PipeReader);

    impl Witness {
        fn pipe() -> (Self, OwnedFd) {
            let (r, w) = std::io::pipe().unwrap();
            let fd = r.as_raw_fd();
            // SAFETY: `fd` is open, and `F_SETFL` takes an integer.
            assert_eq!(
                unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) },
                0
            );
            (Self(r), w.into())
        }

        fn is_eof(&mut self) -> bool {
            match self.0.read(&mut [0u8; 1]) {
                Ok(0) => true,
                Ok(_) => panic!("nothing writes to the pipe"),
                Err(e) => {
                    assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
                    false
                }
            }
        }

        fn assert_open(&mut self) {
            assert!(!self.is_eof(), "the fd must be open here");
        }

        fn assert_closed(&mut self) {
            eventually("EOF on the pipe", || self.is_eof());
        }
    }

    fn connect_refused(port: u16) -> bool {
        match TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
            Ok(_) => false,
            Err(e) => e.kind() == io::ErrorKind::ConnectionRefused,
        }
    }

    /// Make an `AF_INET` socket that is bound to `addr` and a free port.
    fn inet_socket(kind: i32, proto: i32, addr: Ipv4Addr, reuseport: bool) -> io::Result<OwnedFd> {
        // SAFETY: `socket` takes integers only.
        let raw = unsafe { libc::socket(libc::AF_INET, kind | libc::SOCK_CLOEXEC, proto) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `socket` gave this descriptor, and nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        if reuseport {
            let one: libc::c_int = 1;
            // SAFETY: the pointer and the length describe `one`.
            let rc = unsafe {
                libc::setsockopt(
                    raw,
                    libc::SOL_SOCKET,
                    libc::SO_REUSEPORT,
                    (&raw const one).cast(),
                    size_of::<libc::c_int>() as libc::socklen_t,
                )
            };
            assert_eq!(rc, 0);
        }
        bind(&fd, addr, 0)?;
        Ok(fd)
    }

    fn bind(fd: &OwnedFd, addr: Ipv4Addr, port: u16) -> io::Result<()> {
        // SAFETY: all-zero bytes are a valid `sockaddr_in`.
        let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        sa.sin_family = libc::AF_INET as libc::sa_family_t;
        sa.sin_port = port.to_be();
        sa.sin_addr.s_addr = u32::from(addr).to_be();
        // SAFETY: the pointer and the length describe `sa`.
        let rc = unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&raw const sa).cast(),
                size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn listen(fd: &OwnedFd) {
        // SAFETY: `listen` takes integers only.
        assert_eq!(unsafe { libc::listen(fd.as_raw_fd(), 8) }, 0);
    }

    fn port_of(fd: &OwnedFd) -> u16 {
        // `local_addr` works for each socket type. The clone closes at the end.
        let sock = std::net::UdpSocket::from(fd.try_clone().unwrap());
        sock.local_addr().unwrap().port()
    }

    /// Pass `sock` over the channel, as the init does. Then check it, as the worker does.
    ///
    /// `is_open` must be true while the worker holds the fd, and false after the refusal.
    async fn refuse(sock: OwnedFd, port: u16, checks: &[&str], is_open: impl Fn() -> bool) {
        let (mut worker, mut init) = pair();
        init.send(&ready(), Some(sock.as_fd())).unwrap();
        drop(sock);
        let (msg, fd) = worker.recv_init_msg().await.unwrap();
        assert_eq!(msg, ready());
        let fd = fd.unwrap();
        let err = check_listener_fd(&fd, port).unwrap_err();
        assert_eq!(err.step, SandboxStep::FdHandoff);
        for check in checks {
            assert!(err.detail.contains(check), "{check}: {}", err.detail);
        }
        assert!(is_open(), "the received fd must be open before the drop");
        drop(fd);
        eventually("the received fd is closed", || !is_open());
    }

    // ---- The listener fd checks ----

    #[tokio::test]
    async fn listener_fd_passes() {
        let (mut worker, mut init) = pair();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        init.send(&ready(), Some(listener.as_fd())).unwrap();
        drop(listener);

        let (msg, fd) = worker.recv_init_msg().await.unwrap();
        assert_eq!(msg, ready());
        let fd = fd.unwrap();
        check_listener_fd(&fd, port).unwrap();
        // SAFETY: `fd` is open, and `F_GETFD` has no argument.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
        assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);

        let client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let (_, peer) = TcpListener::from(fd).accept().unwrap();
        assert_eq!(peer, client.local_addr().unwrap());
    }

    #[tokio::test]
    async fn udp_fd_refused() {
        let sock = inet_socket(libc::SOCK_DGRAM, 0, Ipv4Addr::LOCALHOST, false).unwrap();
        let port = port_of(&sock);
        // The detail names every check that fails. No other test covers `SO_PROTOCOL`.
        refuse(sock, port, &["SO_TYPE", "SO_PROTOCOL"], || {
            std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_err()
        })
        .await;
    }

    #[tokio::test]
    async fn non_listening_tcp_refused() {
        let sock = inet_socket(libc::SOCK_STREAM, 0, Ipv4Addr::LOCALHOST, false).unwrap();
        let port = port_of(&sock);
        refuse(sock, port, &["SO_ACCEPTCONN"], || {
            TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err()
        })
        .await;
    }

    #[tokio::test]
    async fn inet6_listener_refused() {
        // The v4-mapped address also works on a host that has no IPv6 address.
        let addr = Ipv4Addr::LOCALHOST.to_ipv6_mapped();
        // SAFETY: `socket` has no memory-safety preconditions.
        let fd = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            let e = io::Error::last_os_error();
            // The kernel has no IPv6, for example with `ipv6.disable=1`.
            assert_eq!(e.raw_os_error(), Some(libc::EAFNOSUPPORT), "socket: {e}");
            if std::env::var("HELIKON_REQUIRE_SANDBOX").as_deref() == Ok("1") {
                panic!("HELIKON_REQUIRE_SANDBOX=1, but this kernel has no IPv6: {e}");
            }
            eprintln!("SKIP: this kernel has no IPv6: {e}");
            return;
        }
        // SAFETY: the call gave a new fd that nothing else owns.
        let sock = unsafe { OwnedFd::from_raw_fd(fd) };
        // With `net.ipv6.bindv6only=1`, the bind of a v4-mapped address fails without this.
        let off: libc::c_int = 0;
        // SAFETY: the pointer and the length describe `off`.
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_IPV6,
                libc::IPV6_V6ONLY,
                (&raw const off).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        assert_eq!(rc, 0, "IPV6_V6ONLY: {}", io::Error::last_os_error());
        // SAFETY: all-zero bytes are a valid `sockaddr_in6`.
        let mut sa: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
        sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
        sa.sin6_addr.s6_addr = addr.octets();
        let len = size_of::<libc::sockaddr_in6>() as libc::socklen_t;
        // SAFETY: the pointer and the length describe `sa`.
        let rc = unsafe { libc::bind(fd, (&raw const sa).cast(), len) };
        assert_eq!(rc, 0, "bind: {}", io::Error::last_os_error());
        listen(&sock);
        let port = port_of(&sock);
        refuse(sock, port, &["SO_DOMAIN"], || !connect_refused(port)).await;
    }

    #[tokio::test]
    async fn reuseport_listener_refused() {
        let sock = inet_socket(libc::SOCK_STREAM, 0, Ipv4Addr::LOCALHOST, true).unwrap();
        listen(&sock);
        let port = port_of(&sock);
        refuse(sock, port, &["SO_REUSEPORT"], || !connect_refused(port)).await;
    }

    #[tokio::test]
    async fn wrong_port_refused() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        refuse(listener.into(), port ^ 1, &["getsockname"], || {
            !connect_refused(port)
        })
        .await;
    }

    #[tokio::test]
    async fn wrong_address_refused() {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        refuse(listener.into(), port, &["getsockname"], || {
            !connect_refused(port)
        })
        .await;
    }

    #[test]
    fn fd_that_is_not_a_socket_refused() {
        let (_r, w) = Witness::pipe();
        let err = check_listener_fd(&w, 3128).unwrap_err();
        assert_eq!(err.step, SandboxStep::FdHandoff);
        assert_eq!(err.errno, Some(libc::ENOTSOCK));
    }

    // ---- The control message checks ----

    /// Send `Ready` with `n` pipe write ends. The receive must fail and close all of them.
    async fn refuse_ready_with_pipes(
        worker: &mut WorkerChannel,
        init: &InitChannel,
        n: usize,
        step: SandboxStep,
        check: &str,
    ) {
        let (mut witnesses, ends): (Vec<_>, Vec<_>) = (0..n).map(|_| Witness::pipe()).unzip();
        let fds: Vec<_> = ends.iter().map(AsFd::as_fd).collect();
        send_raw(init, &encode(&ready()).unwrap(), &fds);
        drop(ends);
        // The copies in the socket queue keep the pipes open.
        witnesses.iter_mut().for_each(Witness::assert_open);
        let err = worker.recv_init_msg().await.unwrap_err();
        assert_eq!(err.step, step, "{}", err.detail);
        assert!(err.detail.contains(check), "{check}: {}", err.detail);
        witnesses.iter_mut().for_each(Witness::assert_closed);
    }

    #[tokio::test]
    async fn two_fds_refused() {
        // The alignment of the control buffer leaves room for a second fd, so the kernel
        // delivers both and does not set `MSG_CTRUNC`.
        let (mut worker, init) = pair();
        let step = SandboxStep::FdHandoff;
        refuse_ready_with_pipes(&mut worker, &init, 2, step, "cmsg_len").await;
    }

    #[tokio::test]
    async fn truncated_cmsg_refused() {
        // With no room for the second fd, the kernel delivers one fd with a correct `cmsg_len`.
        // Only `MSG_CTRUNC` shows the fault.
        let (mut worker, init) = pair();
        worker.control_len = cmsg_len(1);
        let step = SandboxStep::FdHandoff;
        refuse_ready_with_pipes(&mut worker, &init, 2, step, "MSG_CTRUNC").await;

        // With the normal buffer, the kernel delivers two of three fds.
        let (mut worker, init) = pair();
        refuse_ready_with_pipes(&mut worker, &init, 3, step, "MSG_CTRUNC").await;
    }

    fn pass_credentials(worker: &mut WorkerChannel) {
        let one: libc::c_int = 1;
        // SAFETY: the pointer and the length describe `one`.
        let rc = unsafe {
            libc::setsockopt(
                worker.sock.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&raw const one).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        assert_eq!(rc, 0);
        worker.control_len = CONTROL_MAX;
    }

    #[tokio::test]
    async fn two_cmsgs_refused() {
        // `SO_PASSCRED` adds a credentials message before the fd message.
        let (mut worker, init) = pair();
        pass_credentials(&mut worker);
        let step = SandboxStep::FdHandoff;
        refuse_ready_with_pipes(&mut worker, &init, 1, step, "2 control messages").await;
    }

    #[tokio::test]
    async fn other_cmsg_type_refused() {
        let (mut worker, init) = pair();
        pass_credentials(&mut worker);
        let step = SandboxStep::Protocol;
        refuse_ready_with_pipes(&mut worker, &init, 0, step, "SCM_RIGHTS").await;
    }

    #[tokio::test]
    async fn ready_without_fd_refused() {
        let (mut worker, mut init) = pair();
        init.send(&ready(), None).unwrap();
        let err = worker.recv_init_msg().await.unwrap_err();
        assert_eq!(err.step, SandboxStep::FdHandoff);
    }

    #[tokio::test]
    async fn fd_on_other_frame_refused() {
        let (mut worker, mut init) = pair();
        let (mut witness, w) = Witness::pipe();
        init.send(&failed(), Some(w.as_fd())).unwrap();
        drop(w);
        witness.assert_open();
        let err = worker.recv_init_msg().await.unwrap_err();
        assert_eq!(err.step, SandboxStep::Protocol);
        witness.assert_closed();

        let (mut worker, mut init) = pair();
        let (mut witness, w) = Witness::pipe();
        init.send(&Hello::current(), Some(w.as_fd())).unwrap();
        drop(w);
        witness.assert_open();
        let err = worker.recv_hello().await.unwrap_err();
        assert_eq!(err.step, SandboxStep::Protocol);
        witness.assert_closed();
    }

    #[tokio::test]
    async fn fd_on_later_byte_refused() {
        let frame = encode(&ready()).unwrap();
        // Byte 1 is in the header. Byte 4 is the first byte of the body.
        for at in [1, 4, frame.len() - 1] {
            let (mut worker, init) = pair();
            let (mut first, w1) = Witness::pipe();
            let (mut later, w2) = Witness::pipe();
            send_raw(&init, &frame[..at], &[w1.as_fd()]);
            send_raw(&init, &frame[at..], &[w2.as_fd()]);
            drop((w1, w2));
            first.assert_open();
            later.assert_open();
            let err = worker.recv_init_msg().await.unwrap_err();
            assert_eq!(err.step, SandboxStep::Protocol, "byte {at}");
            first.assert_closed();
            later.assert_closed();

            // The same without an fd on the first byte.
            let (mut worker, init) = pair();
            let (mut later, w) = Witness::pipe();
            send_raw(&init, &frame[..at], &[]);
            send_raw(&init, &frame[at..], &[w.as_fd()]);
            drop(w);
            let err = worker.recv_init_msg().await.unwrap_err();
            assert_eq!(err.step, SandboxStep::Protocol, "byte {at}");
            later.assert_closed();
        }
    }

    #[tokio::test]
    async fn bad_frame_after_fd_closes_it() {
        let too_large = ((super::super::protocol::MAX_FRAME + 1) as u32).to_be_bytes();
        let cases: [(&[u8], SandboxStep); 3] = [
            (&too_large, SandboxStep::Protocol),
            (b"\0\0\0\x02{]", SandboxStep::Protocol),
            (b"\0\0\0\x02{", SandboxStep::InitExited),
        ];
        for (bytes, step) in cases {
            let (mut worker, init) = pair();
            let (mut witness, w) = Witness::pipe();
            send_raw(&init, bytes, &[w.as_fd()]);
            drop((w, init));
            witness.assert_open();
            let err = worker.recv_init_msg().await.unwrap_err();
            assert_eq!(err.step, step, "{}", err.detail);
            witness.assert_closed();
        }
    }

    // ---- Partial reads, cancellation and EOF ----

    #[tokio::test]
    async fn cancelled_receive_continues() {
        let (mut worker, init) = pair();
        let (mut witness, w) = Witness::pipe();
        let frame = encode(&ready()).unwrap();
        let short = Duration::from_millis(20);
        // The frame arrives in four parts, and a timeout cancels the receive after each one.
        for (i, part) in [&frame[..1], &frame[1..3], &frame[3..9]].iter().enumerate() {
            let fds = [w.as_fd()];
            send_raw(&init, part, if i == 0 { &fds } else { &[] });
            let got = tokio::time::timeout(short, worker.recv_init_msg()).await;
            assert!(got.is_err(), "part {i}");
        }
        send_raw(&init, &frame[9..], &[]);
        drop(w);
        let (msg, fd) = worker.recv_init_msg().await.unwrap();
        assert_eq!(msg, ready());
        witness.assert_open();
        drop(fd.unwrap());
        witness.assert_closed();
    }

    #[tokio::test]
    async fn dropped_channel_closes_the_fd_of_a_partial_frame() {
        let (mut worker, init) = pair();
        let (mut witness, w) = Witness::pipe();
        send_raw(&init, &encode(&ready()).unwrap()[..9], &[w.as_fd()]);
        drop(w);
        let short = Duration::from_millis(20);
        let got = tokio::time::timeout(short, worker.recv_init_msg()).await;
        assert!(got.is_err());
        witness.assert_open();
        drop(worker);
        witness.assert_closed();
    }

    #[tokio::test]
    async fn two_frames_in_one_write_stay_separate() {
        let (mut worker, init) = pair();
        let mut bytes = encode(&Hello::current()).unwrap();
        bytes.extend(encode(&failed()).unwrap());
        send_raw(&init, &bytes, &[]);
        assert_eq!(worker.recv_hello().await.unwrap(), Hello::current());
        let (msg, fd) = worker.recv_init_msg().await.unwrap();
        assert_eq!(msg, failed());
        assert!(fd.is_none());
    }

    #[tokio::test]
    async fn full_exchange_with_a_large_config() {
        let (mut worker, mut init) = pair();
        // The JSON is about 3 MiB. It does not fit in the socket buffer.
        let cfg = config(1_000_000);
        let want = cfg.clone();
        let peer = std::thread::spawn(move || {
            init.send(&Hello::current(), None).unwrap();
            assert_eq!(init.recv_config().unwrap(), want);
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            init.send(&ready(), Some(listener.as_fd())).unwrap();
            init.recv_go().unwrap();
        });
        worker.recv_hello().await.unwrap();
        worker.send_config(&cfg).await.unwrap();
        let (_, fd) = worker.recv_init_msg().await.unwrap();
        assert!(fd.is_some());
        worker.send_go().await.unwrap();
        peer.join().unwrap();
    }

    #[tokio::test]
    async fn bad_hello_and_eof_steps() {
        let (mut worker, init) = pair();
        drop(init);
        let err = worker.recv_hello().await.unwrap_err();
        assert_eq!(err.step, SandboxStep::InitHello);
        let cause = "a possible cause is a missing call of `run_sandbox_init_if_requested()`";
        assert!(err.detail.contains(cause), "{err:?}");
        // After the hello, the cause is not possible.
        let err = worker.recv_init_msg().await.unwrap_err();
        assert_eq!(err.step, SandboxStep::InitExited);
        assert!(!err.detail.contains("possible cause"), "{err:?}");

        let (mut worker, mut init) = pair();
        let mut hello = Hello::current();
        hello.magic = "other".into();
        init.send(&hello, None).unwrap();
        let err = worker.recv_hello().await.unwrap_err();
        assert_eq!(err.step, SandboxStep::InitHello);

        // The length of the first frame is too large, for example because it is text.
        let (mut worker, init) = pair();
        send_raw(&init, b"HTTP", &[]);
        let err = worker.recv_hello().await.unwrap_err();
        assert_eq!(err.step, SandboxStep::InitHello, "{err:?}");
        // Of a later frame, this is an error of the protocol.
        let (mut worker, init) = pair();
        send_raw(&init, b"HTTP", &[]);
        let err = worker.recv_init_msg().await.unwrap_err();
        assert_eq!(err.step, SandboxStep::Protocol, "{err:?}");
    }

    #[tokio::test]
    async fn peer_that_ends_with_unread_bytes_is_init_exited() {
        // The kernel gives `ECONNRESET` here and not EOF.
        let (mut worker, init) = pair();
        worker.send_config(&config(1)).await.unwrap();
        drop(init);
        let err = worker.recv_init_msg().await.unwrap_err();
        assert_eq!(err.step, SandboxStep::InitExited);
    }

    #[test]
    fn config_with_other_version_refused() {
        let (worker, mut init) = pair_in_runtime();
        let mut cfg = config(1);
        cfg.protocol = PROTOCOL + 1;
        let frame = encode(&cfg).unwrap();
        let sent = send_once(worker.0.sock.as_fd(), &frame, &[]).unwrap();
        assert_eq!(sent, frame.len());
        let err = init.recv_config().unwrap_err();
        assert_eq!(err.step, SandboxStep::Protocol);
        drop(worker);
        let err = init.recv_config().unwrap_err();
        assert_eq!(err.step, SandboxStep::Protocol);
    }

    #[test]
    fn go_needs_the_go_byte() {
        let (worker, mut init) = pair_in_runtime();
        for (byte, ok) in [(GO, true), (0, false), (b'1', false)] {
            send_once(worker.0.sock.as_fd(), &[byte], &[]).unwrap();
            let got = init.recv_go();
            assert_eq!(got.is_ok(), ok, "byte {byte}");
            if let Err(err) = got {
                assert_eq!(err.step, SandboxStep::Go);
            }
        }
        drop(worker);
        assert_eq!(init.recv_go().unwrap_err().step, SandboxStep::Go);
    }

    /// A pair for the tests of the blocking end. The runtime is dropped after the channel.
    fn pair_in_runtime() -> ((WorkerChannel, tokio::runtime::Runtime), InitChannel) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (worker, init) = {
            let _guard = rt.enter();
            pair()
        };
        ((worker, rt), init)
    }

    /// Run `f` and tell if it made a `SIGPIPE` for this thread.
    ///
    /// The Rust runtime ignores `SIGPIPE`. A blocked signal stays pending also when it is ignored.
    async fn makes_sigpipe(f: impl std::future::Future<Output = ()>) -> bool {
        // SAFETY: all-zero bytes are a valid `sigset_t`, and each pointer is to a local set.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGPIPE);
            let rc = libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
            assert_eq!(rc, 0);
            f.await;
            let mut pending: libc::sigset_t = std::mem::zeroed();
            assert_eq!(libc::sigpending(&mut pending), 0);
            let hit = libc::sigismember(&pending, libc::SIGPIPE) == 1;
            let rc = libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
            assert_eq!(rc, 0);
            hit
        }
    }

    #[tokio::test]
    async fn send_to_dead_peer_gives_an_error_and_no_sigpipe() {
        let hit = makes_sigpipe(async {
            let (mut worker, init) = pair();
            drop(init);
            let err = worker.send_config(&config(1)).await.unwrap_err();
            assert_eq!(err.step, SandboxStep::InitExited);
            assert_eq!(err.errno, Some(libc::EPIPE));
            let err = worker.send_go().await.unwrap_err();
            assert_eq!(err.step, SandboxStep::InitExited);

            let (worker, mut init) = pair();
            drop(worker);
            let err = init.send(&failed(), None).unwrap_err();
            assert_eq!(err.step, SandboxStep::Protocol);
            assert_eq!(err.errno, Some(libc::EPIPE));
        })
        .await;
        assert!(!hit, "a send made a SIGPIPE");
    }
}
