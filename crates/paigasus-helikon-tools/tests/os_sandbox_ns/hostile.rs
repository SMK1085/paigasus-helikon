//! The checks that run as a command inside the sandbox.
//!
//! The tests copy this test binary into the root filesystem. `__hostile <check>` prints one line,
//! and the exit code is 0 when the result is as expected and 1 when it is not.

use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixListener;
use std::time::Duration;

/// Run one check. It gives the exit code.
pub fn main(args: &[String]) -> i32 {
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let result = match arg(0) {
        "uname" => uname(),
        "shmget" => shmget(arg(1)),
        "relay" => relay(arg(1)),
        "fd-flood" => fd_flood(arg(1)),
        "hold-mem" => hold_mem(arg(1)),
        check => restriction(check, arg(1), arg(2))
            .map(|detail| format!("PASS {detail}"))
            .map_err(|why| format!("FAIL {why}")),
    };
    match result {
        Ok(line) => {
            println!("{line}");
            0
        }
        Err(line) => {
            println!("{line}");
            1
        }
    }
}

/// The host name of this UTS namespace.
pub fn nodename() -> String {
    // SAFETY: `utsname` has only character arrays, so all zeros is a valid value.
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: `uts` is a valid buffer for the call.
    assert_eq!(unsafe { libc::uname(&raw mut uts) }, 0);
    // SAFETY: `uname` writes a string with a terminating NUL byte, and `uts` lives long enough.
    let name = unsafe { std::ffi::CStr::from_ptr(uts.nodename.as_ptr()) };
    name.to_string_lossy().into_owned()
}

fn uname() -> Result<String, String> {
    let name = nodename();
    if name == "sandbox" {
        Ok(name)
    } else {
        Err(name)
    }
}

/// A SysV segment of the host must not exist here.
fn shmget(key: &str) -> Result<String, String> {
    let key: libc::key_t = key.parse().map_err(|_| "bad key".to_owned())?;
    // SAFETY: `shmget` has no memory-safety preconditions.
    if unsafe { libc::shmget(key, 0, 0) } >= 0 {
        return Err("shmget found the segment".into());
    }
    let e = io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::ENOENT) => Ok("ENOENT".into()),
        _ => Err(format!("shmget: {e}")),
    }
}

/// Send 16 random bytes to the relay listener, and read them back.
fn relay(port: &str) -> Result<String, String> {
    let port: u16 = port.parse().map_err(|_| "bad port".to_owned())?;
    round_trip(port).map_err(|e| format!("relay: {e}"))
}

fn round_trip(port: u16) -> io::Result<String> {
    let mut sent = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut sent)?;
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.write_all(&sent)?;
    let mut got = [0u8; 16];
    stream.read_exact(&mut got)?;
    if got != sent {
        return Err(io::Error::other("the bytes are different"));
    }
    Ok("relay ok".into())
}

/// Touch a buffer of `mib` MiB, and then sleep for a long time. The memory makes the end of the
/// process slower. The second argument is free: a test puts a marker there.
fn hold_mem(mib: &str) -> Result<String, String> {
    let mib: usize = mib.parse().map_err(|_| "bad size".to_owned())?;
    // A value that is not zero makes the kernel give a page to each part of the buffer.
    let buffer = std::hint::black_box(vec![1u8; mib << 20]);
    std::thread::sleep(Duration::from_secs(1000));
    drop(buffer);
    Ok("slept".into())
}

/// The checks of the restrictions. `main` adds `PASS` or `FAIL` to the result.
fn restriction(check: &str, arg: &str, more: &str) -> Result<String, String> {
    match check {
        "netlink" => netlink(),
        "unshare" => unshare(),
        "clone3" => clone3(),
        "capbset" => capbset(),
        "status" => status(arg, more),
        "fds" => fds(),
        "pid1" => pid1(),
        "special_files" => special_files(),
        "write" => write(),
        "ports" => ports(arg),
        "forks" => forks(),
        "nproc" => nproc(arg),
        "tty" => tty(),
        #[cfg(target_arch = "x86_64")]
        "x32_getpid" => Err(format!("x32 getpid gave {}", x32_getpid())),
        #[cfg(target_arch = "x86_64")]
        "int80_getpid" => Err(format!("int 0x80 getpid gave {}", int80_getpid())),
        other => Err(format!("unknown check `{other}`")),
    }
}

/// The result must be the error `errno`.
fn refused<T>(what: &str, result: io::Result<T>, errno: i32) -> Result<(), String> {
    match result {
        Ok(_) => Err(format!("{what} succeeded")),
        Err(e) if e.raw_os_error() == Some(errno) => Ok(()),
        Err(e) => Err(format!("{what}: {e}")),
    }
}

/// The result of a system call that gives -1 for an error.
fn result(rc: impl Into<i64>) -> io::Result<i64> {
    match rc.into() {
        -1 => Err(io::Error::last_os_error()),
        value => Ok(value),
    }
}

fn netlink() -> Result<String, String> {
    // The filter refuses `SOCK_RAW` for each family. So only `SOCK_DGRAM` shows the family rule.
    for (name, kind) in [("raw", libc::SOCK_RAW), ("dgram", libc::SOCK_DGRAM)] {
        // SAFETY: `socket` has no memory-safety preconditions.
        let rc = unsafe { libc::socket(libc::AF_NETLINK, kind, libc::NETLINK_ROUTE) };
        refused(&format!("a netlink {name} socket"), result(rc), libc::EPERM)?;
    }
    Ok("EPERM".into())
}

fn unshare() -> Result<String, String> {
    // SAFETY: `unshare` changes only this process.
    let rc = unsafe { libc::unshare(libc::CLONE_NEWUSER) };
    refused("unshare", result(rc), libc::EPERM)?;
    Ok("EPERM".into())
}

fn clone3() -> Result<String, String> {
    // SAFETY: the size 0 is not valid, so the kernel reads nothing and starts no process.
    let rc = unsafe { libc::syscall(libc::SYS_clone3, std::ptr::null::<u8>(), 0) };
    refused("clone3", result(rc), libc::ENOSYS)?;
    Ok("ENOSYS".into())
}

fn capbset() -> Result<String, String> {
    let mut left = Vec::new();
    for cap in 0.. {
        // SAFETY: `PR_CAPBSET_READ` takes only integers.
        match unsafe { libc::prctl(libc::PR_CAPBSET_READ, cap as libc::c_ulong, 0, 0, 0) } {
            0 => {}
            1 => left.push(cap),
            // `CAP_SYS_ADMIN` is 21, so the loop must come further.
            _ if cap > 21 => break,
            _ => {
                return Err(format!(
                    "PR_CAPBSET_READ {cap}: {}",
                    io::Error::last_os_error()
                ))
            }
        }
    }
    if !left.is_empty() {
        return Err(format!("in the bounding set: {left:?}"));
    }
    Ok(String::new())
}

/// The restrictions of one process as the kernel reports them. `filters` is the number of the
/// seccomp filters, with those that the worker had.
fn status(pid: &str, filters: &str) -> Result<String, String> {
    let path = format!("/proc/{pid}/status");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let none = "0000000000000000";
    for (name, want) in [
        ("CapInh", none),
        ("CapPrm", none),
        ("CapEff", none),
        ("CapBnd", none),
        ("CapAmb", none),
        ("NoNewPrivs", "1"),
        ("Seccomp", "2"),
        ("Seccomp_filters", filters),
    ] {
        let line = format!("{name}:\t{want}");
        if !text.lines().any(|l| l == line) {
            let got = text.lines().find(|l| l.starts_with(&format!("{name}:")));
            return Err(format!("{path}: {got:?}, want {line:?}"));
        }
    }
    Ok(String::new())
}

/// The open fds must be exactly 0, 1 and 2.
fn fds() -> Result<String, String> {
    // Without `/proc`, look at the low numbers.
    let candidates: Vec<i32> = match std::fs::read_dir("/proc/self/fd") {
        Ok(dir) => dir
            .map(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_str()
                    .unwrap()
                    .parse()
                    .unwrap()
            })
            .collect(),
        Err(_) => (0..1024).collect(),
    };
    // The fd of the directory is closed now.
    let mut open = candidates;
    // SAFETY: `F_GETFD` has no argument, and it only fails for a number that is not open.
    open.retain(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } >= 0);
    open.sort_unstable();
    if open == [0, 1, 2] {
        Ok(String::new())
    } else {
        Err(format!("the open fds are {open:?}"))
    }
}

/// The command has the uid of PID 1, so only the dumpable flag protects these files.
fn pid1() -> Result<String, String> {
    refused("readlink", std::fs::read_link("/proc/1/exe"), libc::EACCES)?;
    refused("opendir", std::fs::read_dir("/proc/1/fd"), libc::EACCES)?;
    Ok("EACCES".into())
}

/// A FIFO in the workspace blocks a tool of the worker that opens it.
fn special_files() -> Result<String, String> {
    for dir in ["/workspace", "/tmp"] {
        std::fs::write(format!("{dir}/file"), "x").map_err(|e| format!("{dir}/file: {e}"))?;

        let path = format!("{dir}/fifo");
        let c_path = CString::new(path.as_str()).unwrap();
        // SAFETY: the path is a valid C string.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        refused(&path, result(rc), libc::EACCES)?;

        let path = format!("{dir}/socket");
        refused(&path, UnixListener::bind(&path), libc::EACCES)?;

        // `/dev/null`. This needs a capability too, but that later check gives `EPERM`. So
        // `EACCES` is from Landlock. The device number 0:0 needs no capability, but it is not a
        // check here: Linux after v7.0 permits it with the right to make a file.
        let path = format!("{dir}/char");
        let c_path = CString::new(path.as_str()).unwrap();
        // SAFETY: the path is a valid C string.
        let rc =
            unsafe { libc::mknod(c_path.as_ptr(), libc::S_IFCHR | 0o600, libc::makedev(1, 3)) };
        refused(&path, result(rc), libc::EACCES)?;

        // As for the character device.
        let path = format!("{dir}/block");
        let c_path = CString::new(path.as_str()).unwrap();
        // SAFETY: the path is a valid C string.
        let rc = unsafe { libc::mknod(c_path.as_ptr(), libc::S_IFBLK | 0o600, 0) };
        refused(&path, result(rc), libc::EACCES)?;
    }
    Ok("EACCES".into())
}

fn write() -> Result<String, String> {
    let open = |path: &str| OpenOptions::new().write(true).open(path);
    for path in ["/dev/null", "/dev/zero"] {
        open(path)
            .and_then(|mut f| f.write_all(b"x"))
            .map_err(|e| format!("{path}: {e}"))?;
    }
    for path in ["/dev/random", "/dev/urandom", "/dev/tty", "/proc/self/comm"] {
        if path.starts_with("/proc") && !std::path::Path::new(path).exists() {
            continue;
        }
        refused(path, open(path), libc::EACCES)?;
    }
    Ok("EACCES".into())
}

/// Only `relay` is a permitted port for `connect`.
fn ports(relay: &str) -> Result<String, String> {
    let relay: u16 = relay.parse().map_err(|_| "bad port".to_owned())?;
    // A server in the sandbox, so that one other port accepts connections.
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("bind: {e}"))?;
    let server = server.local_addr().unwrap().port();
    let connect = |port: u16| TcpStream::connect((Ipv4Addr::LOCALHOST, port));
    refused("connect to the server", connect(server), libc::EACCES)?;
    for port in (1..=u16::MAX).filter(|p| *p != relay) {
        refused(
            &format!("connect to port {port}"),
            connect(port),
            libc::EACCES,
        )?;
    }
    connect(relay).map_err(|e| format!("connect to the relay: {e}"))?;
    Ok("EACCES".into())
}

/// Start children until `fork` fails. It gives the number of the children.
fn forks() -> Result<String, String> {
    const MOST: usize = 600;
    let mut ends = [0; 2];
    // SAFETY: `ends` has a place for two fds.
    result(unsafe { libc::pipe(ends.as_mut_ptr()) }).map_err(|e| format!("pipe: {e}"))?;
    // SAFETY: the call made both fds, and nothing else owns them.
    let [read, write] = ends.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    let mut children = Vec::with_capacity(MOST);
    let mut error = None;
    while children.len() < MOST {
        // SAFETY: this process has one thread. The child makes only system calls.
        match unsafe { libc::fork() } {
            -1 => {
                error = Some(io::Error::last_os_error());
                break;
            }
            0 => {
                let mut byte = 0u8;
                // Wait until the parent closes the pipe.
                // SAFETY: the fds are open, and `byte` is a valid buffer of one byte.
                unsafe {
                    libc::close(write.as_raw_fd());
                    libc::read(read.as_raw_fd(), (&raw mut byte).cast(), 1);
                    libc::_exit(0);
                }
            }
            pid => children.push(pid),
        }
    }
    drop(write);
    for pid in &children {
        // SAFETY: the status pointer can be null.
        unsafe { libc::waitpid(*pid, std::ptr::null_mut(), 0) };
    }
    match error {
        Some(e) if e.raw_os_error() == Some(libc::EAGAIN) => Ok(children.len().to_string()),
        Some(e) => Err(format!("fork: {e}")),
        None => Err(format!("{MOST} children")),
    }
}

/// The soft and the hard `RLIMIT_NPROC` must be `want`.
fn nproc(want: &str) -> Result<String, String> {
    let want: libc::rlim_t = want.parse().map_err(|_| "bad limit".to_owned())?;
    // SAFETY: all-zero bytes are a valid `rlimit`.
    let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
    // SAFETY: the pointer is to a valid `rlimit`.
    result(unsafe { libc::getrlimit(libc::RLIMIT_NPROC, &raw mut limit) })
        .map_err(|e| format!("getrlimit: {e}"))?;
    let got = (limit.rlim_cur, limit.rlim_max);
    if got == (want, want) {
        Ok(want.to_string())
    } else {
        Err(format!("RLIMIT_NPROC is {got:?}, want {want}"))
    }
}

/// The session of the command has no terminal, and no ioctl can put input into one.
fn tty() -> Result<String, String> {
    // Read-only, because Landlock refuses a write before the kernel looks for the terminal.
    refused("open /dev/tty", File::open("/dev/tty"), libc::ENXIO)?;
    let byte = b'x';
    for request in [libc::TIOCSTI, libc::TIOCLINUX] {
        // SAFETY: both requests read at most one byte from the pointer here.
        let rc = unsafe { libc::ioctl(0, request, &raw const byte) };
        // Fd 0 is `/dev/null`. Without the filter, it gives `ENOTTY`.
        refused(&format!("ioctl {request:#x}"), result(rc), libc::EPERM)?;
    }
    Ok("ENXIO EPERM".into())
}

/// `getpid` with the x32 bit in the number. The filter must kill this process.
#[cfg(target_arch = "x86_64")]
fn x32_getpid() -> i64 {
    let mut ret = 0x4000_0000 | libc::SYS_getpid;
    // SAFETY: `getpid` uses no memory. The kernel changes only rax, rcx and r11.
    unsafe {
        std::arch::asm!(
            "syscall",
            inlateout("rax") ret,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

/// `getpid` of the 32-bit table. The filter must kill this process.
#[cfg(target_arch = "x86_64")]
fn int80_getpid() -> i32 {
    // The number of `getpid` on i386.
    let mut ret = 20;
    // SAFETY: `getpid` uses no memory. Some kernels clear r8 to r11 here.
    unsafe {
        std::arch::asm!(
            "int 0x80",
            inlateout("eax") ret,
            lateout("r8") _,
            lateout("r9") _,
            lateout("r10") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

/// The most fds that one `SCM_RIGHTS` message holds (`SCM_MAX_FD` in the kernel).
const MOST_FDS_PER_MESSAGE: usize = 253;

/// Fill the in-flight fd count of this uid, then keep it full until a signal kills this process.
///
/// The kernel refuses an `SCM_RIGHTS` message with `ETOOMANYREFS` when the sender of the message
/// has more fds in flight than its soft `RLIMIT_NOFILE`. It counts the fds of the uid, so the limit
/// of the sender is the only difference between two processes. The check prints `FLOOD <count>`,
/// and then creates the file `ready_file`.
fn fd_flood(ready_file: &str) -> Result<String, String> {
    let null = File::open("/dev/null").map_err(|e| format!("FAIL open: {e}"))?;
    let fds = [null.as_raw_fd(); MOST_FDS_PER_MESSAGE];
    let payload = std::mem::size_of_val(&fds);
    // SAFETY: `CMSG_SPACE` is a pure calculation.
    let space = unsafe { libc::CMSG_SPACE(payload as u32) } as usize;
    // A `u64` array has the alignment that a `cmsghdr` needs.
    let mut control = vec![0u64; space.div_ceil(8)];
    let mut data = 0u8;
    let mut iov = libc::iovec {
        iov_base: (&raw mut data).cast(),
        iov_len: 1,
    };
    // SAFETY: all-zero bytes are a valid `msghdr`.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    // SAFETY: `msg_control` has room for one header and `payload` bytes, as `CMSG_SPACE` gives.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&raw const msg);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(payload as u32) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), libc::CMSG_DATA(header), payload);
    }
    // The pairs stay open, because a message that nobody reads keeps its fds in flight.
    let mut pairs: Vec<OwnedFd> = Vec::new();
    let mut sent = 0usize;
    'pairs: loop {
        let mut ends = [0; 2];
        // SAFETY: `ends` has a place for two fds.
        result(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, ends.as_mut_ptr()) })
            .map_err(|e| format!("FAIL socketpair: {e}"))?;
        // SAFETY: the call made both fds, and nothing else owns them.
        let [ours, theirs] = ends.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
        loop {
            // SAFETY: `msg` and the buffers that it points to are valid for the call.
            let rc = unsafe { libc::sendmsg(ours.as_raw_fd(), &raw const msg, libc::MSG_DONTWAIT) };
            if rc >= 0 {
                sent += MOST_FDS_PER_MESSAGE;
                continue;
            }
            let e = io::Error::last_os_error();
            let errno = e.raw_os_error();
            if !matches!(errno, Some(libc::ETOOMANYREFS | libc::EAGAIN)) {
                return Err(format!("FAIL {e}"));
            }
            // Keep the sockets: the fds stay in flight only while they are open.
            pairs.push(ours);
            pairs.push(theirs);
            if errno == Some(libc::ETOOMANYREFS) {
                break 'pairs;
            }
            // This socket is full. Use a new one.
            continue 'pairs;
        }
    }
    println!("FLOOD {sent}");
    File::create(ready_file).map_err(|e| format!("FAIL ready file: {e}"))?;
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
