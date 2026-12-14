//! The file system that a command sees in the sandbox.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use paigasus_helikon_tools::{OsSandboxBackend, Sandbox, SandboxStep};

use crate::e2e::{build, need_rootfs, ns_backend, run, run_ok, setup_error};
use crate::harden::has_proc;
use crate::runner::{skip_or_fail, Ctx, Outcome};

/// One mount: the mount point, the flags of the mount itself and the propagation fields.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Mount {
    point: String,
    flags: String,
    /// The optional fields, for example `shared:1` or `master:1`. A private mount has none.
    propagation: Vec<String>,
}

impl Mount {
    fn has(&self, flag: &str) -> bool {
        self.flags.split(',').any(|f| f == flag)
    }
}

/// Replace the escapes of the kernel in a path of `mountinfo`. The backslash is the last one, so
/// that its result is not read as an escape.
fn unescape(path: &str) -> String {
    [
        (r"\040", " "),
        (r"\011", "\t"),
        (r"\012", "\n"),
        (r"\043", "#"),
        (r"\134", r"\"),
    ]
    .iter()
    .fold(path.to_owned(), |path, (from, to)| path.replace(from, to))
}

/// Read the text of a `mountinfo` file. The result is sorted and keeps stacked mounts.
fn parse_mountinfo(text: &str) -> Vec<Mount> {
    let mut mounts: Vec<Mount> = text
        .lines()
        .map(|line| {
            let mut fields = line.split(' ').skip(4).map(str::to_owned);
            let mut next = || fields.next().expect("a mountinfo field");
            Mount {
                point: unescape(&next()),
                flags: next(),
                propagation: fields.take_while(|f| f != "-").collect(),
            }
        })
        .collect();
    mounts.sort();
    mounts
}

/// The mount points of the image's own sub-mounts, as sandbox paths.
fn image_submounts(rootfs: &Path) -> Vec<String> {
    let rootfs = rootfs.canonicalize().unwrap();
    let prefix = format!("{}/", rootfs.to_str().unwrap());
    parse_mountinfo(&std::fs::read_to_string("/proc/self/mountinfo").unwrap())
        .iter()
        .filter_map(|m| m.point.strip_prefix(&prefix))
        .map(|rest| format!("/{rest}"))
        .collect()
}

/// A file in a new directory outside the workspace.
fn outer_file(content: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ca.pem");
    std::fs::write(&path, content).unwrap();
    (dir, path)
}

/// The mounts that receive or send mount events of another namespace.
fn not_private(mounts: &[Mount]) -> Vec<&Mount> {
    let linked = |f: &String| f.starts_with("shared:") || f.starts_with("master:");
    let mounts = mounts.iter();
    mounts
        .filter(|m| m.propagation.iter().any(linked))
        .collect()
}

/// The mounts in a sandbox with one bind at `/helper/ca.pem`. `None` means: no `/proc`.
fn sandbox_mounts(ctx: &Ctx) -> Option<Vec<Mount>> {
    let (_dir, pem) = outer_file("pem\n");
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder.bind_ro_file(pem, "/helper/ca.pem"));
    let command = "test -e /proc/self || exit 9; cat /proc/self/mountinfo";
    let out = run(ctx, &backend, command).unwrap_or_else(|e| panic!("run: {e:?}"));
    if out.exit_code == Some(9) {
        return None;
    }
    assert_eq!(out.exit_code, Some(0), "{out:?}");
    Some(parse_mountinfo(&out.stdout))
}

/// Without `umount2` after the pivot, the mounts of the old root are in the list.
pub fn fs_mount_set_is_exact(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let Some(mounts) = sandbox_mounts(ctx) else {
        return skip_or_fail(ctx, "the sandbox has no /proc");
    };
    let image = image_submounts(ctx.rootfs.as_ref().unwrap());
    // The control: the test image has sub-mounts.
    assert!(image.iter().any(|p| p == "/helper/rw"), "{image:?}");
    let mut want = image;
    want.extend(
        [
            "/",
            "/workspace",
            "/tmp",
            "/dev",
            "/dev/null",
            "/dev/zero",
            "/dev/random",
            "/dev/urandom",
            "/dev/tty",
            "/proc",
            "/helper/ca.pem",
        ]
        .map(str::to_owned),
    );
    want.sort();
    let got: Vec<String> = mounts.into_iter().map(|m| m.point).collect();
    assert_eq!(got, want);
    Outcome::Pass
}

/// Each mount has the flags that its step gives. The image's own sub-mounts are read-only too.
pub fn fs_mount_flags(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let Some(mounts) = sandbox_mounts(ctx) else {
        return skip_or_fail(ctx, "the sandbox has no /proc");
    };
    let mut missing = Vec::new();
    for mount in &mounts {
        let want: &[&str] = match mount.point.as_str() {
            "/workspace" | "/tmp" => &["rw", "nosuid", "nodev"],
            "/dev" => &["ro", "nosuid", "noexec"],
            "/proc" => &["rw", "nosuid", "nodev", "noexec"],
            // Binds of single device nodes. They keep the flags of the outer `/dev`.
            point if point.starts_with("/dev/") => &[],
            _ => &["ro", "nosuid", "nodev"],
        };
        let absent = want.iter().filter(|flag| !mount.has(flag));
        missing.extend(absent.map(|flag| format!("{}: no `{flag}`", mount.point)));
    }
    assert!(missing.is_empty(), "{missing:?}");
    assert_eq!(not_private(&mounts), Vec::<&Mount>::new());
    Outcome::Pass
}

/// A container can have only private outer mounts. So this test makes shared ones first.
pub fn fs_mounts_are_private_below_shared_ones(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    if !has_proc(ctx) {
        return skip_or_fail(ctx, "the sandbox has no /proc");
    }
    run_worker(ctx, "shared-mounts")
}

/// The sub-worker of [`fs_mounts_are_private_below_shared_ones`].
pub fn shared_mounts_worker(rootfs: &str) -> i32 {
    let ctx = Ctx::new(Some(PathBuf::from(rootfs)), true);
    own_mount_namespace();
    let none = std::ptr::null();
    let flags = libc::MS_REC | libc::MS_SHARED;
    // SAFETY: the target is a valid C string, and this call uses no other string.
    let rc = unsafe { libc::mount(none, c"/".as_ptr(), none, flags, none.cast()) };
    assert_eq!(rc, 0, "make `/` shared: {}", io::Error::last_os_error());
    // The control: the mounts that the sandbox copies are shared.
    let outer = parse_mountinfo(&std::fs::read_to_string("/proc/self/mountinfo").unwrap());
    assert_eq!(not_private(&outer).len(), outer.len(), "{outer:?}");

    let mounts = sandbox_mounts(&ctx).expect("the sandbox has no /proc");
    assert_eq!(not_private(&mounts), Vec::<&Mount>::new());
    0
}

pub fn fs_workspace_write_visible_outside(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, ws) = ns_backend(ctx);
    let out = run(ctx, &build(builder), "echo hi > /workspace/f; pwd").unwrap();
    assert_eq!(out.exit_code, Some(0), "{out:?}");
    assert_eq!(out.stdout, "/workspace\n");
    let file = ws.path().join("f");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hi\n");
    // SAFETY: `getuid` has no preconditions.
    let uid = unsafe { libc::getuid() };
    assert_eq!(file.metadata().unwrap().uid(), uid);
    Outcome::Pass
}

pub fn fs_tmp_fresh_each_command(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder);
    let first = run(ctx, &backend, "echo x > /tmp/x && ls -A /tmp").unwrap();
    assert_eq!(first.stdout, "x\n", "{first:?}");
    let second = run(ctx, &backend, "ls -A /tmp").unwrap();
    assert_eq!(second.exit_code, Some(0), "{second:?}");
    assert_eq!(second.stdout, "", "{second:?}");
    Outcome::Pass
}

pub fn fs_tmp_full_at_size(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder.tmp_size_bytes(1 << 20));
    let out = run(ctx, &backend, "head -c 2097152 /dev/zero > /tmp/big").unwrap();
    assert_ne!(out.exit_code, Some(0), "{out:?}");
    assert!(out.stderr.contains("No space left"), "{out:?}");
    Outcome::Pass
}

/// The largest size that `build()` accepts must still be a limit. Without one, the number of
/// blocks is 0.
pub fn fs_tmp_largest_size_is_a_limit(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder.tmp_size_bytes(i64::MAX as u64));
    let out = run(ctx, &backend, "stat -f -c '%b %s' /tmp").unwrap();
    let (blocks, size) = out.stdout.trim().split_once(' ').expect("two numbers");
    let bytes = blocks.parse::<u64>().unwrap() * size.parse::<u64>().unwrap();
    assert_eq!(bytes, 1 << 63, "{out:?}");
    Outcome::Pass
}

/// Empty files use kernel memory that `size=` does not count.
pub fn fs_tmp_inode_limit(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    for (size, inodes) in [(1 << 20, 1024), (64 << 20, 4096)] {
        let (builder, _ws) = ns_backend(ctx);
        let backend = build(builder.tmp_size_bytes(size));
        let out = run(ctx, &backend, "stat -f -c %c /tmp").unwrap();
        assert_eq!(out.stdout, format!("{inodes}\n"), "{out:?}");
    }
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder.tmp_size_bytes(1 << 20));
    let out = run(ctx, &backend, "cd /tmp && seq 1100 | xargs touch").unwrap();
    assert_ne!(out.exit_code, Some(0), "{out:?}");
    assert!(out.stderr.contains("No space left"), "{out:?}");
    Outcome::Pass
}

pub fn fs_ca_bind_read_only(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (_dir, pem) = outer_file("a certificate\n");
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder.bind_ro_file(&pem, "/helper/ca.pem"));
    let out = run(ctx, &backend, "cat /helper/ca.pem").unwrap();
    assert_eq!(out.stdout, "a certificate\n", "{out:?}");
    // The command owns the file, so only the mount flag can refuse this. Landlock alone gives
    // "Permission denied".
    let out = run(ctx, &backend, "echo x >> /helper/ca.pem").unwrap();
    assert_ne!(out.exit_code, Some(0), "{out:?}");
    assert!(out.stderr.contains("Read-only file system"), "{out:?}");
    assert_eq!(std::fs::read_to_string(&pem).unwrap(), "a certificate\n");
    Outcome::Pass
}

pub fn fs_dev_minimal(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let out = run_ok(ctx, "ls /dev");
    let names: Vec<&str> = out.stdout.lines().collect();
    let want = "fd null random stderr stdin stdout tty urandom zero";
    assert_eq!(names.join(" "), want, "{out:?}");
    let out = run_ok(
        ctx,
        "echo x > /dev/null && head -c 4 /dev/urandom | wc -c && readlink /dev/fd /dev/stdin \
         /dev/stdout /dev/stderr",
    );
    assert_eq!(out.exit_code, Some(0), "{out:?}");
    assert_eq!(
        out.stdout,
        "4\n/proc/self/fd\n/proc/self/fd/0\n/proc/self/fd/1\n/proc/self/fd/2\n"
    );
    // The session has no controlling terminal.
    let out = run_ok(ctx, "cat /dev/tty");
    assert!(out.stderr.contains("No such device or address"), "{out:?}");
    Outcome::Pass
}

/// Copy `program` to the path `target` below `root`, and the libraries that it needs to the same
/// paths below `root`.
pub fn install_program(root: &Path, program: &Path, target: &str) {
    let out = Command::new("ldd").arg(program).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    // The vDSO has no path.
    let libraries = text.split_whitespace().filter(|word| word.starts_with('/'));
    let copies = libraries.map(|path| (Path::new(path), path.strip_prefix('/').unwrap()));
    for (path, target) in copies.chain([(program, target)]) {
        let target = root.join(target);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::copy(path, target).unwrap();
    }
}

pub fn fs_setup_failure_never_runs_command(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let root = tempfile::tempdir().unwrap();
    install_program(root.path(), Path::new("/bin/sh"), "bin/sh");
    for dir in ["workspace", "tmp", "dev", "proc"] {
        std::fs::create_dir(root.path().join(dir)).unwrap();
    }
    let ws = tempfile::tempdir().unwrap();
    let sandbox = Sandbox::open(ws.path()).unwrap();
    let backend = build(
        OsSandboxBackend::namespaced(sandbox, root.path()).connector(std::sync::Arc::new(
            || async { Err(io::Error::other("no connection")) },
        )),
    );
    let command = "echo x > /workspace/ran";
    let marker = ws.path().join("ran");
    // The control: with a complete root, the command runs.
    let out = run(ctx, &backend, command).unwrap_or_else(|e| panic!("run: {e:?}"));
    assert_eq!(out.exit_code, Some(0), "{out:?}");
    std::fs::remove_file(&marker).unwrap();

    std::fs::remove_dir(root.path().join("tmp")).unwrap();
    let result = run(ctx, &backend, command);
    assert!(!marker.exists(), "the command ran: {result:?}");
    let e = setup_error(result);
    assert_eq!(e.step, SandboxStep::Tmp, "{e:?}");
    assert_eq!(e.errno, Some(libc::ENOENT), "{e:?}");
    Outcome::Pass
}

/// A remount that leaves `noexec` out gets `EPERM` here, because the flag is locked.
pub fn fs_noexec_bind_source(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let mut dir = ctx.rootfs.clone().unwrap().into_os_string();
    dir.push("-noexec");
    let path = CString::new(dir.as_bytes()).unwrap();
    // SAFETY: all-zero bytes are a valid `statvfs`.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a valid C string and `stat` is a valid buffer.
    let rc = unsafe { libc::statvfs(path.as_ptr(), &raw mut stat) };
    assert_eq!(rc, 0, "statvfs: {}", io::Error::last_os_error());
    assert_ne!(stat.f_flag & libc::ST_NOEXEC, 0, "no noexec flag");

    let source = tempfile::NamedTempFile::new_in(&dir).unwrap();
    std::fs::write(source.path(), "from noexec\n").unwrap();
    let (builder, _ws) = ns_backend(ctx);
    let backend = build(builder.bind_ro_file(source.path(), "/helper/ca.pem"));
    // The setup error shows the step and the error number.
    let out = run(ctx, &backend, "cat /helper/ca.pem")
        .unwrap_or_else(|e| panic!("run: {:?}", setup_error(Err(e))));
    assert_eq!(out.stdout, "from noexec\n", "{out:?}");
    Outcome::Pass
}

/// An old root that is still mounted is reachable only through `/..`.
pub fn fs_outer_path_hidden(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let (builder, ws) = ns_backend(ctx);
    let canary = tempfile::NamedTempFile::new_in(ws.path().parent().unwrap()).unwrap();
    let path = canary.path().display();
    let backend = build(builder);
    for path in [format!("{path}"), format!("/..{path}")] {
        // The control: the same path exists outside.
        assert!(Path::new(&path).exists(), "{path}");
        let out = run(ctx, &backend, &format!("stat '{path}'")).unwrap();
        assert_ne!(out.exit_code, Some(0), "{path}: {out:?}");
        assert!(out.stderr.contains("No such file or directory"), "{out:?}");
    }
    Outcome::Pass
}

/// A mount below the workspace must not come into the sandbox. The run fails.
pub fn fs_workspace_submount_is_refused(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    run_worker(ctx, "submount")
}

/// The kernel refuses a new `/proc`, and the image has a `proc` mount. The command must not see it.
pub fn fs_proc_mount_of_the_image_is_refused(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    run_worker(ctx, "image-proc")
}

/// The sub-worker of [`fs_proc_mount_of_the_image_is_refused`].
pub fn image_proc_worker(rootfs: &str) -> i32 {
    let ctx = Ctx::new(Some(PathBuf::from(rootfs)), true);
    own_mount_namespace();
    let bind = |source: &str, target: &str, flags| {
        let [from, to] = [source, target].map(|path| CString::new(path).unwrap());
        let none = std::ptr::null();
        // SAFETY: the paths are valid C strings, and a bind uses no other string.
        let rc = unsafe { libc::mount(from.as_ptr(), to.as_ptr(), none, flags, none.cast()) };
        assert_eq!(rc, 0, "{source}: {}", io::Error::last_os_error());
    };
    // Hide a file of `/proc`, as a container runtime does. The kernel then refuses a new one.
    bind("/dev/null", "/proc/version", libc::MS_BIND);
    // The control: without a mount in the image, a command runs, and it has no `/proc`.
    let command = "echo ran; ls -A /proc";
    let out = run_ok(&ctx, command);
    assert_eq!((out.exit_code, &*out.stdout), (Some(0), "ran\n"), "{out:?}");

    // Recursive, so that the copy is hidden in part too. The kernel permits a new `/proc` if it
    // finds a complete one.
    bind(
        "/proc",
        &format!("{rootfs}/proc"),
        libc::MS_BIND | libc::MS_REC,
    );
    let (builder, _ws) = ns_backend(&ctx);
    let e = setup_error(run(&ctx, &build(builder), command));
    assert_eq!((e.step, e.errno), (SandboxStep::Proc, Some(libc::EPERM)));
    assert!(e.detail.contains("has a mount at `proc`"), "{e:?}");
    0
}

/// Run a sub-worker. It must exit with 0.
#[track_caller]
pub fn run_worker(ctx: &Ctx, key: &str) -> Outcome {
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "__worker".as_ref(),
            ctx.rootfs.as_ref().unwrap().as_os_str(),
        ])
        .arg(key)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    Outcome::Pass
}

/// Give this process its own user and mount namespace, because a test has no right to mount
/// outside. The process must have one thread.
fn own_mount_namespace() {
    // SAFETY: `getuid`, `getgid` and `unshare` have no memory-safety preconditions.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    // SAFETY: as above.
    let rc = unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) };
    assert_eq!(rc, 0, "unshare: {}", io::Error::last_os_error());
    std::fs::write("/proc/self/setgroups", "deny").unwrap();
    std::fs::write("/proc/self/uid_map", format!("{uid} {uid} 1")).unwrap();
    std::fs::write("/proc/self/gid_map", format!("{gid} {gid} 1")).unwrap();
}

/// A mount that a drop removes. While it is active, nothing can delete its directory.
struct Mounted(CString);

impl Drop for Mounted {
    fn drop(&mut self) {
        // SAFETY: the path is a valid C string.
        let rc = unsafe { libc::umount2(self.0.as_ptr(), 0) };
        if !std::thread::panicking() {
            assert_eq!(rc, 0, "umount2: {}", io::Error::last_os_error());
        }
    }
}

/// The sub-worker of [`fs_workspace_submount_is_refused`].
pub fn submount_worker(rootfs: &str) -> i32 {
    // The runtime has no thread of its own, so `unshare` works after this.
    let ctx = Ctx::new(Some(PathBuf::from(rootfs)), true);
    let (builder, ws) = ns_backend(&ctx);
    own_mount_namespace();
    let backend = build(builder);
    // The control: without the sub-mount, a sandbox works here.
    let out = run(&ctx, &backend, "echo ok").unwrap_or_else(|e| panic!("run: {e:?}"));
    assert_eq!(out.stdout, "ok\n", "{out:?}");

    let sub = ws.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let target = CString::new(sub.as_os_str().as_bytes()).unwrap();
    let fs = c"tmpfs".as_ptr();
    // SAFETY: the strings are valid C strings, and `tmpfs` permits no data.
    let rc = unsafe { libc::mount(fs, target.as_ptr(), fs, 0, std::ptr::null()) };
    assert_eq!(rc, 0, "mount: {}", io::Error::last_os_error());
    // It drops before `ws`, also after a panic.
    let _mounted = Mounted(target);
    let e = setup_error(run(&ctx, &backend, "ls /workspace"));
    assert_eq!(e.step, SandboxStep::WorkspaceBind, "{e:?}");
    assert_eq!(e.errno, Some(libc::EINVAL), "{e:?}");
    assert!(e.detail.contains("mounts below it"), "{e:?}");
    0
}
