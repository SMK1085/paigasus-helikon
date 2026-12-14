//! The public probe, and the rule that skips the tests on a host without namespaces.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use paigasus_helikon_tools::{
    probe_namespace_mode, NamespaceProbeParams, NamespaceProbeReport, ProbeFailure, SandboxStep,
};

use crate::e2e::{assert_gone, need_rootfs, own_sleep, run_ok, script, wait_for, wait_for_command};
use crate::fs::install_program;
use crate::runner::{skip_or_fail, Ctx, Outcome};

/// The reason why the sandbox tests cannot run here, if there is one.
///
/// The probe runs one time. If it fails at another step, the tests run and show the defect.
pub fn unavailable(ctx: &Ctx) -> Option<String> {
    if ctx.rootfs.is_none() {
        return Some("HELIKON_TEST_ROOTFS is not set".into());
    }
    let report = ctx
        .report
        .get_or_init(|| ctx.rt.block_on(probe_namespace_mode(params(ctx))));
    match &report.outcome {
        Err(e) if is_host_limit(e.step) => Some(format!(
            "this host has no unprivileged namespaces: {e} (errno {:?}: {})",
            e.errno, e.detail
        )),
        Ok(()) if ctx.require => {
            assert!(report.tcp_port_rule, "{report:?}");
            assert!(report.nproc_scoped, "{report:?}");
            None
        }
        _ => None,
    }
}

/// The steps that fail on a host that does not permit unprivileged namespaces.
fn is_host_limit(step: SandboxStep) -> bool {
    matches!(
        step,
        SandboxStep::UserNamespace
            | SandboxStep::IdMap
            | SandboxStep::Hostname
            | SandboxStep::MountPropagation
    )
}

fn params(ctx: &Ctx) -> NamespaceProbeParams {
    NamespaceProbeParams::new(ctx.rootfs.as_ref().expect("a rootfs"))
}

/// The scratch directories of the probes that use the temporary directory of this process.
fn scratch_dirs() -> Vec<PathBuf> {
    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with("helikon-probe-")
        })
        .collect()
}

/// Run `body` in a sub-worker that has its own temporary directory. So no other process can make
/// or delete a scratch directory there.
///
/// `name` is the name of a row in [`BODIES`].
#[track_caller]
fn in_own_tmp(ctx: &Ctx, name: &str) -> Outcome {
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .arg("__worker")
        .arg(ctx.rootfs.as_ref().unwrap())
        .arg(name)
        .env("TMPDIR", tmp.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // The line shows that the body ran.
    assert_eq!(out.stdout, format!("{name} done\n").as_bytes());
    Outcome::Pass
}

/// A test in a sub-worker. It panics to fail.
type Body = fn(&Ctx);

/// The tests that run in a sub-worker.
const BODIES: &[(&str, Body)] = &[
    ("probe_passes", passes),
    ("probe_passes_at_the_last_port", passes_at_the_last_port),
    ("probe_report_lists_down_interfaces", lists_down_interfaces),
    ("probe_rootfs_missing_fails", rootfs_missing_fails),
    (
        "probe_without_a_shell_fails_at_check_exec",
        without_a_shell_fails_at_check_exec,
    ),
    (
        "probe_passes_with_a_file_at_the_test_path",
        passes_with_a_file_at_the_test_path,
    ),
    ("probe_drop_deletes_the_scratch", drop_deletes_the_scratch),
    (
        "probe_deadline_during_the_checks",
        deadline_during_the_checks,
    ),
];

/// The sub-worker of [`in_own_tmp`]. It gives `None` when `name` is not in [`BODIES`].
pub fn worker(rootfs: &str, name: &str) -> Option<i32> {
    let (_, body) = BODIES.iter().find(|(n, _)| *n == name)?;
    let ctx = Ctx::new(Some(rootfs.into()), crate::runner::required());
    assert_eq!(scratch_dirs(), [] as [PathBuf; 0]);
    body(&ctx);
    println!("{name} done");
    Some(0)
}

/// Run the probe. It must delete its scratch directory.
#[track_caller]
fn probe(ctx: &Ctx, params: NamespaceProbeParams) -> NamespaceProbeReport {
    let report = ctx.rt.block_on(probe_namespace_mode(params));
    assert_eq!(scratch_dirs(), [] as [PathBuf; 0], "{report:?}");
    report
}

/// Run the probe. It must fail.
#[track_caller]
fn failure(ctx: &Ctx, params: NamespaceProbeParams) -> (ProbeFailure, NamespaceProbeReport) {
    let report = probe(ctx, params);
    match report.outcome.clone() {
        Err(e) => (e, report),
        Ok(()) => panic!("expected a failure: {report:?}"),
    }
}

/// The mode `--probe-only`, for a host that hides parts of `/proc`. It gives the exit code.
pub fn probe_only() -> i32 {
    let rootfs = std::env::var_os("HELIKON_TEST_ROOTFS").expect("HELIKON_TEST_ROOTFS is not set");
    let ctx = Ctx::new(Some(rootfs.into()), true);
    let report = ctx.rt.block_on(probe_namespace_mode(params(&ctx)));
    println!("{report:#?}");
    i32::from(report.outcome.is_err() || report.proc_available != Some(false))
}

/// The newest Landlock ABI that this kernel has.
fn kernel_landlock_abi() -> i64 {
    // SAFETY: with the flag 1, the call only gives a number, and the pointer must be null.
    unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0usize,
            1u32,
        )
    }
}

pub fn probe_passes(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    in_own_tmp(ctx, "probe_passes")
}

fn passes(ctx: &Ctx) {
    let report = probe(ctx, params(ctx));
    assert_eq!(report.outcome, Ok(()), "{report:?}");
    assert!(report.proc_available.is_some(), "{report:?}");
    let abi = report.landlock_abi.map(i64::from);
    let kernel = kernel_landlock_abi();
    assert!(abi >= Some(1) && abi <= Some(kernel), "{report:?}");
    // The `landlock` crate knows the ABIs up to 8 at least.
    assert!(abi >= Some(kernel.min(8)), "{report:?}");
    assert_eq!(report.tcp_port_rule, abi >= Some(4), "{report:?}");
    if ctx.require {
        assert_eq!(report.proc_available, Some(true), "{report:?}");
        assert!(report.tcp_port_rule, "{report:?}");
        assert!(report.nproc_scoped, "{report:?}");
    }
}

/// The check of the other port uses the port below this one.
pub fn probe_passes_at_the_last_port(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    in_own_tmp(ctx, "probe_passes_at_the_last_port")
}

fn passes_at_the_last_port(ctx: &Ctx) {
    let mut params = params(ctx);
    params.listener_port = u16::MAX;
    let report = probe(ctx, params);
    assert_eq!(report.outcome, Ok(()), "{report:?}");
}

pub fn probe_report_lists_down_interfaces(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    in_own_tmp(ctx, "probe_report_lists_down_interfaces")
}

fn lists_down_interfaces(ctx: &Ctx) {
    let report = probe(ctx, params(ctx));
    assert_eq!(report.outcome, Ok(()), "{report:?}");
    let mut listed = report.down_interfaces.clone();
    assert!(!listed.iter().any(|name| name == "lo"), "{report:?}");
    if report.proc_available != Some(true) {
        return;
    }
    // Two lines of titles, then one line `name: numbers` for each interface.
    let table = run_ok(ctx, "cat /proc/net/dev").stdout;
    let names = table.lines().skip(2).map(|l| l.split(':').next().unwrap());
    let mut want: Vec<&str> = names.map(str::trim).collect();
    assert!(want.contains(&"lo"), "{table}");
    want.retain(|name| *name != "lo");
    want.sort_unstable();
    listed.sort_unstable();
    assert_eq!(listed, want);
}

/// Bad parameters give a failed setup step, and no panic.
pub fn probe_rootfs_missing_fails(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    in_own_tmp(ctx, "probe_rootfs_missing_fails")
}

fn rootfs_missing_fails(ctx: &Ctx) {
    let (e, report) = failure(ctx, NamespaceProbeParams::new("/nonexistent/rootfs"));
    assert_eq!(e.step, SandboxStep::RootBind, "{e:?}");
    assert!(e.detail.contains("/nonexistent/rootfs"), "{e:?}");
    // Only the detail has the path.
    assert_eq!(e.to_string(), "namespace sandbox probe failed at root_bind");
    assert_eq!(report.proc_available, None);
    assert_eq!(report.landlock_abi, None);

    // The scratch workspace would be in the root.
    let (e, _) = failure(ctx, NamespaceProbeParams::new(std::env::temp_dir()));
    assert_eq!(e.step, SandboxStep::RootBind, "{e:?}");
    assert!(e.detail.contains("contain the workspace"), "{e:?}");

    let mut no_port = params(ctx);
    no_port.listener_port = 0;
    assert_eq!(failure(ctx, no_port).0.step, SandboxStep::Listener);

    let mut no_init = params(ctx);
    no_init.init_program = Some("/nonexistent/init".into());
    assert_eq!(failure(ctx, no_init).0.step, SandboxStep::InitHello);

    // A host that does not call the entry function.
    let mut no_entry = params(ctx);
    no_entry.init_program = Some("/bin/true".into());
    assert_eq!(failure(ctx, no_entry).0.step, SandboxStep::InitHello);
}

/// A root file system with only the mount points.
fn empty_image() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for dir in ["workspace", "tmp", "dev", "proc"] {
        std::fs::create_dir(root.path().join(dir)).unwrap();
    }
    root
}

/// Only the last check needs the files of the image. All others pass before it.
pub fn probe_without_a_shell_fails_at_check_exec(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    in_own_tmp(ctx, "probe_without_a_shell_fails_at_check_exec")
}

fn without_a_shell_fails_at_check_exec(ctx: &Ctx) {
    let root = empty_image();
    let (e, report) = failure(ctx, NamespaceProbeParams::new(root.path()));
    assert_eq!(e.step, SandboxStep::CheckExec, "{e:?}");
    assert!(e.detail.contains("127"), "{e:?}");
    // The line of the command child.
    assert!(e.detail.contains("execve"), "{e:?}");
    // The setup was complete, so the report has its facts.
    assert!(report.landlock_abi.is_some(), "{report:?}");
    assert!(report.proc_available.is_some(), "{report:?}");
}

/// The probe also tries `/helper/rw` of the test image. Another image can have a file there.
pub fn probe_passes_with_a_file_at_the_test_path(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    in_own_tmp(ctx, "probe_passes_with_a_file_at_the_test_path")
}

fn passes_with_a_file_at_the_test_path(ctx: &Ctx) {
    for file in ["helper/rw", "helper"] {
        let root = empty_image();
        install_program(root.path(), Path::new("/bin/sh"), "bin/sh");
        let path = root.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
        let report = probe(ctx, NamespaceProbeParams::new(root.path()));
        assert_eq!(report.outcome, Ok(()), "{file}: {report:?}");
    }
}

/// A dropped future kills the init and deletes the scratch directory.
pub fn probe_drop_deletes_the_scratch(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    in_own_tmp(ctx, "probe_drop_deletes_the_scratch")
}

fn drop_deletes_the_scratch(ctx: &Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let mut params = params(ctx);
    let sleep = own_sleep(1700);
    params.init_program = Some(script(&dir, &sleep));
    ctx.rt.block_on(async {
        tokio::select! {
            report = probe_namespace_mode(params) => panic!("the probe ended: {report:?}"),
            () = async {
                wait_for(&sleep, |_, line| line.trim_end() == sleep).await;
                // The control: the scratch exists now, with the workspace and the canary.
                let new = scratch_dirs();
                assert_eq!(new.len(), 1, "{new:?}");
                assert!(new[0].join("workspace").is_dir());
                assert!(new[0].join("canary").is_file());
            } => {}
        }
    });
    assert_eq!(scratch_dirs(), [] as [PathBuf; 0]);
    assert_gone(&sleep);
}

/// The shell of the image hangs in the last check. The deadline must end the probe.
pub fn probe_deadline_during_the_checks(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    in_own_tmp(ctx, "probe_deadline_during_the_checks")
}

fn deadline_during_the_checks(ctx: &Ctx) {
    let root = empty_image();
    install_program(root.path(), Path::new("/bin/sh"), "bin/real-sh");
    install_program(root.path(), Path::new("/bin/sleep"), "bin/sleep");
    let shell = root.path().join("bin/sh");
    let sleep = format!("/bin/{}", own_sleep(1900));
    std::fs::write(&shell, format!("#!/bin/real-sh\nexec {sleep}\n")).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&shell, mode).unwrap();

    let start = Instant::now();
    let (report, ()) = ctx.rt.block_on(async {
        tokio::join!(
            probe_namespace_mode(NamespaceProbeParams::new(root.path())),
            async {
                wait_for_command(&sleep).await;
                assert_eq!(scratch_dirs().len(), 1);
                // The limit is 30 s and not a setting. So move the clock of the runtime.
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(31)).await;
                tokio::time::resume();
            }
        )
    });
    let e = report.outcome.clone().unwrap_err();
    assert_eq!(e.step, SandboxStep::InitExited, "{e:?}");
    assert!(
        e.detail.contains("deadline passed during the checks"),
        "{e:?}"
    );
    // The setup was complete.
    assert!(report.landlock_abi.is_some(), "{report:?}");
    assert!(start.elapsed() < Duration::from_secs(20));
    assert_eq!(scratch_dirs(), [] as [PathBuf; 0]);
    assert_gone(&sleep);
}
