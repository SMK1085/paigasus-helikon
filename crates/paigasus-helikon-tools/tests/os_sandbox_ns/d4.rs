//! D4: measure the order of the user namespace init steps on a real kernel.

use crate::runner::{skip_or_fail, Ctx, Outcome};
use std::io::Write;
use std::process::Command;

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(1)
}

fn write_file(path: &str, data: &str) -> Result<(), i32> {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|mut f| f.write_all(data.as_bytes()))
        .map_err(|e| e.raw_os_error().unwrap_or(1))
}

fn write_maps(uid: u32, gid: u32) -> Result<(), i32> {
    write_file("/proc/self/setgroups", "deny")?;
    write_file("/proc/self/uid_map", &format!("1000 {uid} 1"))?;
    write_file("/proc/self/gid_map", &format!("1000 {gid} 1"))
}

fn set_dumpable_zero() -> Result<(), i32> {
    // SAFETY: `prctl` with `PR_SET_DUMPABLE` reads only its integer arguments.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        return Err(errno());
    }
    Ok(())
}

/// The child side. It returns the exit code.
pub fn child(order: &str) -> i32 {
    // SAFETY: these calls read process ids and have no arguments.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    if uid == 0 {
        return 77;
    }
    // SAFETY: `unshare` with one flag changes only this process.
    if unsafe { libc::unshare(libc::CLONE_NEWUSER) } != 0 {
        return 77;
    }
    let result = match order {
        "maps-then-dumpable" => write_maps(uid, gid).and_then(|()| {
            set_dumpable_zero()?;
            // SAFETY: `PR_GET_DUMPABLE` reads only its integer arguments.
            if unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) } != 0 {
                return Err(libc::EINVAL);
            }
            Ok(())
        }),
        "dumpable-then-maps" => set_dumpable_zero().and_then(|()| write_maps(uid, gid)),
        _ => return 78,
    };
    result.err().unwrap_or(0)
}

/// The exit code of the child. A signal is a failure of the test and not a limit of the host.
fn run_child(order: &str) -> i32 {
    let exe = std::env::current_exe().expect("current_exe");
    let status = Command::new(exe)
        .args(["__d4", order])
        .status()
        .expect("start the d4 child");
    status
        .code()
        .unwrap_or_else(|| panic!("the d4 child `{order}` crashed: {status}"))
}

pub fn d4_init_order(ctx: &Ctx) -> Outcome {
    let new = run_child("maps-then-dumpable");
    if new == 77 {
        return skip_or_fail(ctx, "no unprivileged user namespace, or uid 0");
    }
    // The plain `cargo test` step in CI runs before the AppArmor sysctl. Only the required
    // run may turn a restricted host into a failure.
    if new != 0 && !ctx.require {
        return Outcome::Skip(format!("id map write: errno {new}"));
    }
    assert_eq!(new, 0, "maps, then dumpable 0, must succeed");
    let old = run_child("dumpable-then-maps");
    assert_eq!(
        old,
        libc::EACCES,
        "the revision 1 order (dumpable 0 first) must fail with EACCES"
    );
    Outcome::Pass
}
