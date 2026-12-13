//! The checks that run as a command inside the sandbox.
//!
//! The tests copy this test binary into the root filesystem. `__hostile <check>` prints one line,
//! and the exit code is 0 when the result is as expected and 1 when it is not.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// Run one check. It gives the exit code.
pub fn main(args: &[String]) -> i32 {
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let result = match arg(0) {
        "uname" => uname(),
        "shmget" => shmget(arg(1)),
        "relay" => relay(arg(1)),
        other => Err(format!("unknown check `{other}`")),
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
