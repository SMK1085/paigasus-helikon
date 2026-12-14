//! The root file system of the sandbox: steps 3 to 12 of stage 2.

use std::ffi::{CStr, CString, OsStr};
use std::fs::OpenOptions;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use super::super::channel::os_error;
use super::super::protocol::InitConfig;
use super::super::step::{SandboxStep, StepError};
use super::super::{open_beneath, MAX_TMP_SIZE};

/// `struct mount_attr` of the kernel. `libc` does not have it.
#[repr(C)]
struct MountAttr {
    attr_set: u64,
    attr_clr: u64,
    propagation: u64,
    userns_fd: u64,
}

// `libc` does not have these three. The values are from `linux/mount.h`.
const MOUNT_ATTR_RDONLY: u64 = 0x1;
const MOUNT_ATTR_NOSUID: u64 = 0x2;
const MOUNT_ATTR_NODEV: u64 = 0x4;

/// The device nodes in `/dev`, with the path of the outer node.
const DEVICES: [(&CStr, &CStr); 5] = [
    (c"null", c"/dev/null"),
    (c"zero", c"/dev/zero"),
    (c"random", c"/dev/random"),
    (c"urandom", c"/dev/urandom"),
    (c"tty", c"/dev/tty"),
];

/// The symlinks in `/dev`, with their targets.
const DEV_LINKS: [(&CStr, &CStr); 4] = [
    (c"fd", c"/proc/self/fd"),
    (c"stdin", c"/proc/self/fd/0"),
    (c"stdout", c"/proc/self/fd/1"),
    (c"stderr", c"/proc/self/fd/2"),
];

/// What [`build_root`] learned.
pub(crate) struct RootReport {
    /// The kernel permitted a new `proc` mount.
    pub(crate) proc_available: bool,
}

/// Build the root of the sandbox, make it the root of this process, and detach the old root.
pub(crate) fn build_root(cfg: &InitConfig) -> Result<RootReport, StepError> {
    // step 3
    mount(None, c"/", None, libc::MS_REC | libc::MS_PRIVATE, None)
        .map_err(|e| os_error(SandboxStep::MountPropagation, "make `/` private", &e))?;
    // step 4
    let root = bind_root(&cfg.rootfs_dir)?;
    let root = root.as_fd();
    // Steps 5 to 10. Each one opens its target below `root` without symlinks (step 5).
    // step 6
    bind_workspace(root, &cfg.workspace)?;
    // step 7
    for (src, dst) in &cfg.file_binds {
        bind_file(root, src, dst)?;
    }
    // step 8
    mount_tmp(root, cfg.tmp_size_bytes)?;
    // step 9
    make_dev(root).map_err(|(what, e)| os_error(SandboxStep::Dev, &what, &e))?;
    // step 10. The kernel permits this only while the old `/proc` is visible, so it must come
    // before the pivot.
    let proc_available = mount_proc(root)?;
    // step 11
    check_read_only(root)?;
    // step 12
    pivot(root)?;
    Ok(RootReport { proc_available })
}

/// Bind the directory onto itself, and make it and its own sub-mounts read-only.
fn bind_root(dir: &[u8]) -> Result<OwnedFd, StepError> {
    let step = SandboxStep::RootBind;
    let path = c_string(step, dir)?;
    mount(Some(&path), &path, None, libc::MS_BIND | libc::MS_REC, None)
        .map_err(|e| os_error(step, "bind the root", &e))?;
    // Open it after the bind. An earlier fd refers to the mount below.
    let root = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(OsStr::from_bytes(dir))
        .map_err(|e| os_error(step, "open the root", &e))?;
    let root = OwnedFd::from(root);
    // The writable mounts come later, so this does not change them.
    add_flags(
        root.as_fd(),
        MOUNT_ATTR_RDONLY | MOUNT_ATTR_NOSUID | MOUNT_ATTR_NODEV,
        libc::AT_RECURSIVE,
    )
    .map_err(|e| os_error(SandboxStep::RootReadOnly, "mount_setattr on the root", &e))?;
    Ok(root)
}

/// Bind the workspace read-write at `/workspace`.
fn bind_workspace(root: BorrowedFd<'_>, workspace: &[u8]) -> Result<(), StepError> {
    let step = SandboxStep::WorkspaceBind;
    let source = c_string(step, workspace)?;
    // Not recursive: an outer mount below the workspace must not come into the sandbox.
    bind(
        root,
        &source,
        Path::new("workspace"),
        MOUNT_ATTR_NOSUID | MOUNT_ATTR_NODEV,
    )
    .map_err(|(what, e)| {
        if what == BIND && e.raw_os_error() == Some(libc::EINVAL) {
            return os_error(step, "bind: the workspace has mounts below it", &e);
        }
        os_error(step, what, &e)
    })
}

/// Bind one file read-only.
fn bind_file(root: BorrowedFd<'_>, src: &[u8], dst: &[u8]) -> Result<(), StepError> {
    let step = SandboxStep::FileBind;
    let dst = Path::new(OsStr::from_bytes(dst));
    bind(
        root,
        &c_string(step, src)?,
        dst,
        MOUNT_ATTR_RDONLY | MOUNT_ATTR_NOSUID | MOUNT_ATTR_NODEV,
    )
    .map_err(|(what, e)| os_error(step, &format!("{what} `{}`", dst.display()), &e))
}

/// The name of the bind call in an error of [`bind`].
const BIND: &str = "bind";

/// Bind `source` onto the path `target` below `root`, and add `flags` to the new mount.
///
/// An error has the name of the call that failed.
fn bind(
    root: BorrowedFd<'_>,
    source: &CStr,
    target: &Path,
    flags: u64,
) -> Result<(), (&'static str, io::Error)> {
    let below = open_beneath(root, target, libc::O_PATH).map_err(|e| ("open", e))?;
    mount_on(&below, Some(source), None, libc::MS_BIND, None).map_err(|e| (BIND, e))?;
    // A bind ignores all other flags, so set them now. `below` refers to the mount below the new
    // one, so open the path again. Do not use a remount: it replaces the flags, and it fails with
    // `EPERM` when it leaves out a locked flag of the source, for example `noexec`.
    let mounted = open_beneath(root, target, libc::O_PATH).map_err(|e| ("open again", e))?;
    add_flags(mounted.as_fd(), flags, 0).map_err(|e| ("mount_setattr", e))
}

/// Mount a new `tmpfs` at `/tmp`.
fn mount_tmp(root: BorrowedFd<'_>, size: u64) -> Result<(), StepError> {
    let step = SandboxStep::Tmp;
    // The kernel reads 0 as "no limit", and a size near `u64::MAX` wraps to 0.
    if !(1..=MAX_TMP_SIZE).contains(&size) {
        return Err(StepError::new(step, "the size is out of range"));
    }
    // Without this limit, empty files use kernel memory that `size` does not count.
    let inodes = (size / (16 << 10)).max(1024);
    let options = format!("size={size},nr_inodes={inodes},mode=1777");
    let options = c_string(step, options.as_bytes())?;
    let flags = libc::MS_NOSUID | libc::MS_NODEV;
    open_beneath(root, Path::new("tmp"), libc::O_PATH)
        .and_then(|target| {
            mount_on(
                &target,
                Some(c"tmpfs"),
                Some(c"tmpfs"),
                flags,
                Some(&options),
            )
        })
        .map_err(|e| os_error(step, "mount `/tmp`", &e))
}

/// Make a `/dev` with five device nodes and four symlinks. `mknod` is not permitted in a user
/// namespace, so each node is a bind of the outer one.
///
/// An error has the name of the call that failed.
fn make_dev(root: BorrowedFd<'_>) -> Result<(), (String, io::Error)> {
    let at = |what: &'static str| move |e| (what.to_owned(), e);
    let path = Path::new("dev");
    let target = open_beneath(root, path, libc::O_PATH).map_err(at("open `/dev`"))?;
    mount_on(
        &target,
        Some(c"tmpfs"),
        Some(c"tmpfs"),
        libc::MS_NOSUID | libc::MS_NOEXEC,
        Some(c"size=64k,mode=0755"),
    )
    .map_err(at("mount `/dev`"))?;
    // `target` refers to the directory below the new mount.
    let dev = open_beneath(root, path, libc::O_PATH | libc::O_DIRECTORY)
        .map_err(at("open the new `/dev`"))?;

    for (name, outer) in DEVICES {
        bind_device(dev.as_fd(), name, outer).map_err(|e| (format!("make {outer:?}"), e))?;
    }
    for (name, link) in DEV_LINKS {
        // SAFETY: both strings are valid C strings, and `dev` is an open directory fd.
        if unsafe { libc::symlinkat(link.as_ptr(), dev.as_raw_fd(), name.as_ptr()) } != 0 {
            return Err((
                format!("make the symlink {name:?}"),
                io::Error::last_os_error(),
            ));
        }
    }
    // Not recursive: the command must be able to write to the device nodes.
    add_flags(dev.as_fd(), MOUNT_ATTR_RDONLY, 0).map_err(at("mount_setattr on `/dev`"))
}

/// Make the empty file `name` in `dev`, and bind the device node `outer` onto it.
fn bind_device(dev: BorrowedFd<'_>, name: &CStr, outer: &CStr) -> io::Result<()> {
    let flags = libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY;
    // SAFETY: `name` is a valid C string, and `dev` is an open directory fd.
    let fd = unsafe {
        libc::openat(
            dev.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call gave a new fd that nothing else owns.
    let file = unsafe { OwnedFd::from_raw_fd(fd) };
    mount_on(&file, Some(outer), None, libc::MS_BIND, None)
}

/// Mount a new `proc` at `/proc`. It gives `false` when the kernel does not permit the mount.
///
/// Then the image must have no mount at `proc`. The bind of the root is recursive, so the command
/// would see that mount, and an outer `proc` shows the processes of the host.
fn mount_proc(root: BorrowedFd<'_>) -> Result<bool, StepError> {
    let step = SandboxStep::Proc;
    let target = open_beneath(root, Path::new("proc"), libc::O_PATH)
        .map_err(|e| os_error(step, "open `/proc`", &e))?;
    let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    match mount_on(&target, Some(c"proc"), Some(c"proc"), flags, None) {
        Ok(()) => Ok(true),
        // A container runtime hides parts of `/proc`, and the kernel then refuses a new one.
        // The sandbox works without it. Never bind the outer `/proc` here.
        Err(e) if matches!(e.raw_os_error(), Some(libc::EPERM | libc::EACCES)) => {
            if is_mount(&target).map_err(|e| os_error(step, "statx on `/proc`", &e))? {
                let detail = "the kernel refused a new `/proc`, and `rootfs_dir` has a mount at \
                              `proc` that the command would see; remove that mount";
                return Err(os_error(step, detail, &e));
            }
            Ok(false)
        }
        Err(e) => Err(os_error(step, "mount `/proc`", &e)),
    }
}

/// Whether `fd` is the root of a mount, of any type.
fn is_mount(fd: &OwnedFd) -> io::Result<bool> {
    const MOUNT_ROOT: u64 = libc::STATX_ATTR_MOUNT_ROOT as u64;
    // SAFETY: all-zero bytes are a valid `statx`.
    let mut stat: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open, the path is a valid C string, and `stat` is a valid buffer.
    let rc = unsafe {
        libc::statx(
            fd.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            0,
            &raw mut stat,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // Without an answer of the kernel, assume a mount.
    let known = stat.stx_attributes_mask & MOUNT_ROOT != 0;
    Ok(!known || stat.stx_attributes & MOUNT_ROOT != 0)
}

/// Check that the root is read-only. This also catches a kernel that ignored the attribute.
fn check_read_only(root: BorrowedFd<'_>) -> Result<(), StepError> {
    let step = SandboxStep::RootReadOnly;
    // SAFETY: all-zero bytes are a valid `statvfs`.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `root` is an open fd, and `stat` is a valid buffer.
    if unsafe { libc::fstatvfs(root.as_raw_fd(), &raw mut stat) } != 0 {
        return Err(StepError::os(step, "fstatvfs on the root"));
    }
    if stat.f_flag & libc::ST_RDONLY == 0 {
        return Err(StepError::new(step, "the root is still writable"));
    }
    Ok(())
}

/// Make `root` the root of this process, and detach the old root.
fn pivot(root: BorrowedFd<'_>) -> Result<(), StepError> {
    let step = SandboxStep::PivotRoot;
    // SAFETY: `fchdir` has no memory-safety preconditions.
    if unsafe { libc::fchdir(root.as_raw_fd()) } != 0 {
        return Err(StepError::os(step, "fchdir to the root"));
    }
    // With two equal paths, the kernel puts the old root on top of the new one. So the read-only
    // image needs no directory for the old root.
    // SAFETY: both arguments are valid C strings.
    if unsafe { libc::syscall(libc::SYS_pivot_root, c".".as_ptr(), c".".as_ptr()) } != 0 {
        return Err(StepError::os(step, "pivot_root"));
    }
    // `.` is now the old root. Without this, the old root stays reachable through `/..`.
    // SAFETY: the argument is a valid C string.
    if unsafe { libc::umount2(c".".as_ptr(), libc::MNT_DETACH) } != 0 {
        return Err(StepError::os(SandboxStep::DetachOldRoot, "umount2"));
    }
    std::env::set_current_dir("/").map_err(|e| os_error(step, "chdir to the new root", &e))
}

/// A C string for a path or an option of `step`.
fn c_string(step: SandboxStep, bytes: &[u8]) -> Result<CString, StepError> {
    CString::new(bytes).map_err(|_| StepError::new(step, "a mount string has a NUL byte"))
}

/// Mount onto the file or directory that `target` refers to.
fn mount_on(
    target: &OwnedFd,
    source: Option<&CStr>,
    fs_type: Option<&CStr>,
    flags: libc::c_ulong,
    options: Option<&CStr>,
) -> io::Result<()> {
    // `mount` takes only a path. This one is the old `/proc`, and it resolves no path of the image.
    let path = CString::new(format!("/proc/self/fd/{}", target.as_raw_fd()))?;
    mount(source, &path, fs_type, flags, options)
}

fn mount(
    source: Option<&CStr>,
    target: &CStr,
    fs_type: Option<&CStr>,
    flags: libc::c_ulong,
    options: Option<&CStr>,
) -> io::Result<()> {
    let pointer = |s: Option<&CStr>| s.map_or(std::ptr::null(), CStr::as_ptr);
    // SAFETY: each pointer is null or a valid C string that lives during the call. The kernel
    // permits null for an argument that the flags do not use.
    let rc = unsafe {
        libc::mount(
            pointer(source),
            target.as_ptr(),
            pointer(fs_type),
            flags,
            pointer(options).cast(),
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Add the `MOUNT_ATTR_*` flags `set` to the mount of `fd`. The other flags stay.
///
/// `fd` must be the root of the mount. `at_flags` is 0 or `AT_RECURSIVE`.
fn add_flags(fd: BorrowedFd<'_>, set: u64, at_flags: libc::c_int) -> io::Result<()> {
    let attr = MountAttr {
        attr_set: set,
        attr_clr: 0,
        propagation: 0,
        userns_fd: 0,
    };
    // SAFETY: `fd` is open, the path is a valid C string, and the pointer and the size describe
    // `attr`. All of them live during the call.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            fd.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH | at_flags,
            &raw const attr,
            size_of::<MountAttr>(),
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(path: &Path) -> OwnedFd {
        let flags = libc::O_PATH;
        let mut options = OpenOptions::new();
        let file = options.read(true).custom_flags(flags).open(path).unwrap();
        file.into()
    }

    /// The directory has no `tmp`, so a size that passes the check gives `ENOENT`.
    #[test]
    fn a_tmp_size_without_a_limit_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = open(dir.path());
        for size in [0, MAX_TMP_SIZE + 1, u64::MAX] {
            let e = mount_tmp(root.as_fd(), size).unwrap_err();
            assert_eq!((e.step, e.errno), (SandboxStep::Tmp, None), "{size}");
        }
        for size in [1, MAX_TMP_SIZE] {
            let e = mount_tmp(root.as_fd(), size).unwrap_err();
            assert_eq!(e.errno, Some(libc::ENOENT), "{size}");
        }
    }

    #[test]
    fn only_the_root_of_a_mount_is_a_mount() {
        assert!(is_mount(&open(Path::new("/proc"))).unwrap());
        assert!(!is_mount(&open(Path::new("/proc/self"))).unwrap());
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_mount(&open(dir.path())).unwrap());
    }
}
