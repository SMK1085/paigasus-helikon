//! The public probe, and the rule that skips the tests on a host without namespaces.

use std::collections::BTreeSet;

use std::path::PathBuf;

use paigasus_helikon_tools::{
    probe_namespace_mode, NamespaceProbeParams, NamespaceProbeReport, ProbeFailure, SandboxStep,
};

use crate::e2e::{assert_gone, need_rootfs, run_ok, script, wait_for};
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
        SandboxStep::UserNamespace | SandboxStep::IdMap | SandboxStep::MountPropagation
    )
}

fn params(ctx: &Ctx) -> NamespaceProbeParams {
    NamespaceProbeParams::new(ctx.rootfs.as_ref().expect("a rootfs"))
}

/// The scratch directories of all probes on this host.
fn scratch_dirs() -> BTreeSet<PathBuf> {
    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with("helikon-probe-")
        })
        .collect()
}

/// Run the probe. It must delete its scratch directory.
#[track_caller]
fn probe(ctx: &Ctx, params: NamespaceProbeParams) -> NamespaceProbeReport {
    let before = scratch_dirs();
    let report = ctx.rt.block_on(probe_namespace_mode(params));
    assert_eq!(scratch_dirs(), before, "{report:?}");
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
    let report = probe(&ctx, params(&ctx));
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
    Outcome::Pass
}

/// The check of the other port uses the port below this one.
pub fn probe_passes_at_the_last_port(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let mut params = params(ctx);
    params.listener_port = u16::MAX;
    let report = probe(ctx, params);
    assert_eq!(report.outcome, Ok(()), "{report:?}");
    Outcome::Pass
}

pub fn probe_report_lists_down_interfaces(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let report = probe(ctx, params(ctx));
    assert_eq!(report.outcome, Ok(()), "{report:?}");
    let mut listed = report.down_interfaces.clone();
    assert!(!listed.iter().any(|name| name == "lo"), "{report:?}");
    if report.proc_available != Some(true) {
        return Outcome::Pass;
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
    Outcome::Pass
}

/// Bad parameters give a failed setup step, and no panic.
pub fn probe_rootfs_missing_fails(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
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
    Outcome::Pass
}

/// Only the last check needs the files of the image. All others pass before it.
pub fn probe_without_a_shell_fails_at_check_exec(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let root = tempfile::tempdir().unwrap();
    for dir in ["workspace", "tmp", "dev", "proc"] {
        std::fs::create_dir(root.path().join(dir)).unwrap();
    }
    let (e, report) = failure(ctx, NamespaceProbeParams::new(root.path()));
    assert_eq!(e.step, SandboxStep::CheckExec, "{e:?}");
    assert!(e.detail.contains("127"), "{e:?}");
    // The line of the command child.
    assert!(e.detail.contains("execve"), "{e:?}");
    // The setup was complete, so the report has its facts.
    assert!(report.landlock_abi.is_some(), "{report:?}");
    assert!(report.proc_available.is_some(), "{report:?}");
    Outcome::Pass
}

/// A dropped future kills the init and deletes the scratch directory.
pub fn probe_drop_deletes_the_scratch(ctx: &Ctx) -> Outcome {
    need_rootfs!(ctx);
    let dir = tempfile::tempdir().unwrap();
    let mut params = params(ctx);
    params.init_program = Some(script(&dir, "sleep 1700"));
    let before = scratch_dirs();
    ctx.rt.block_on(async {
        tokio::select! {
            report = probe_namespace_mode(params) => panic!("the probe ended: {report:?}"),
            () = async {
                wait_for("sleep 1700", |_, line| line.trim_end() == "sleep 1700").await;
                // The control: the scratch exists now, with the workspace and the canary.
                let new: Vec<_> = scratch_dirs().difference(&before).cloned().collect();
                assert_eq!(new.len(), 1, "{new:?}");
                assert!(new[0].join("workspace").is_dir());
                assert!(new[0].join("canary").is_file());
            } => {}
        }
    });
    assert_eq!(scratch_dirs(), before);
    assert_gone("sleep 1700");
    Outcome::Pass
}
