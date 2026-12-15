//! Harness-free runner for the Linux namespace sandbox tests (SMA-920).
//!
//! The test binary is its own helper. Some tests start `current_exe()` with a special first
//! argument. That dispatch must run before anything else, so this target has no libtest.

#[cfg(not(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn main() {
    // A host `main` needs no `cfg` for this call.
    paigasus_helikon_tools::run_sandbox_init_if_requested();
    println!("SKIP: os_sandbox_ns is Linux-only");
}

#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod d4;
#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod e2e;
#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod fs;
#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod harden;
#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod hostile;
#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod probe;

#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod runner {
    use std::cell::OnceCell;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::path::PathBuf;

    use paigasus_helikon_tools::NamespaceProbeReport;

    /// The shared state of every test.
    pub struct Ctx {
        /// The test root filesystem, from `HELIKON_TEST_ROOTFS`.
        pub rootfs: Option<PathBuf>,
        /// `true` when `HELIKON_REQUIRE_NAMESPACES` is `1`. A skip then becomes a failure.
        pub require: bool,
        /// A current-thread runtime. It is built after the dispatch.
        pub rt: tokio::runtime::Runtime,
        /// The report of the probe. `probe::unavailable` sets it.
        pub report: OnceCell<NamespaceProbeReport>,
    }

    impl Ctx {
        /// Make the state and its runtime.
        pub fn new(rootfs: Option<PathBuf>, require: bool) -> Self {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build the tokio runtime");
            Self {
                rootfs,
                require,
                rt,
                report: OnceCell::new(),
            }
        }
    }

    /// The result of a test that did not panic.
    pub enum Outcome {
        /// The test passed.
        Pass,
        /// The test did not run, for the given reason.
        Skip(String),
    }

    /// Skip, unless the run requires namespaces. Then panic with the reason.
    pub fn skip_or_fail(ctx: &Ctx, reason: &str) -> Outcome {
        if ctx.require {
            panic!("{reason} (HELIKON_REQUIRE_NAMESPACES=1)");
        }
        Outcome::Skip(reason.to_string())
    }

    /// The type of a test function. A test panics to fail.
    pub type TestFn = fn(&Ctx) -> Outcome;

    /// Every test. Later tasks add rows here.
    pub const TESTS: &[(&str, TestFn)] = &[
        ("d4_init_order", crate::d4::d4_init_order),
        ("probe_passes", crate::probe::probe_passes),
        (
            "probe_passes_at_the_last_port",
            crate::probe::probe_passes_at_the_last_port,
        ),
        (
            "probe_report_lists_down_interfaces",
            crate::probe::probe_report_lists_down_interfaces,
        ),
        (
            "probe_rootfs_missing_fails",
            crate::probe::probe_rootfs_missing_fails,
        ),
        (
            "probe_without_a_shell_fails_at_check_exec",
            crate::probe::probe_without_a_shell_fails_at_check_exec,
        ),
        (
            "probe_passes_with_a_file_at_the_test_path",
            crate::probe::probe_passes_with_a_file_at_the_test_path,
        ),
        (
            "probe_drop_deletes_the_scratch",
            crate::probe::probe_drop_deletes_the_scratch,
        ),
        (
            "probe_deadline_during_the_checks",
            crate::probe::probe_deadline_during_the_checks,
        ),
        (
            "e2e_exit_code_and_output",
            crate::e2e::e2e_exit_code_and_output,
        ),
        (
            "e2e_signal_death_has_no_exit_code",
            crate::e2e::e2e_signal_death_has_no_exit_code,
        ),
        (
            "e2e_timeout_kills_setsid_background",
            crate::e2e::e2e_timeout_kills_setsid_background,
        ),
        (
            "e2e_timeout_returns_after_the_last_process",
            crate::e2e::e2e_timeout_returns_after_the_last_process,
        ),
        (
            "e2e_future_drop_kills_sandbox",
            crate::e2e::e2e_future_drop_kills_sandbox,
        ),
        ("e2e_id_is_1000", crate::e2e::e2e_id_is_1000),
        ("e2e_uts_hostname", crate::e2e::e2e_uts_hostname),
        ("e2e_ipc_isolated", crate::e2e::e2e_ipc_isolated),
        ("e2e_pid_isolated", crate::e2e::e2e_pid_isolated),
        ("e2e_fixed_env_exact", crate::e2e::e2e_fixed_env_exact),
        (
            "e2e_fixed_env_non_utf8_passes",
            crate::e2e::e2e_fixed_env_non_utf8_passes,
        ),
        ("e2e_relay_round_trip", crate::e2e::e2e_relay_round_trip),
        (
            "e2e_missing_entry_fails_at_init_hello",
            crate::e2e::e2e_missing_entry_fails_at_init_hello,
        ),
        (
            "e2e_missing_entry_makes_no_chain",
            crate::e2e::e2e_missing_entry_makes_no_chain,
        ),
        (
            "e2e_hanging_init_fails_at_init_hello",
            crate::e2e::e2e_hanging_init_fails_at_init_hello,
        ),
        (
            "e2e_failed_spawn_is_a_setup_error",
            crate::e2e::e2e_failed_spawn_is_a_setup_error,
        ),
        (
            "e2e_bad_command_is_refused_before_spawn",
            crate::e2e::e2e_bad_command_is_refused_before_spawn,
        ),
        (
            "e2e_entry_refuses_a_direct_start",
            crate::e2e::e2e_entry_refuses_a_direct_start,
        ),
        (
            "e2e_thread_before_entry_reports_user_namespace",
            crate::e2e::e2e_thread_before_entry_reports_user_namespace,
        ),
        (
            "e2e_concurrent_runs_share_one_permit",
            crate::e2e::e2e_concurrent_runs_share_one_permit,
        ),
        (
            "e2e_worker_death_kills_sandbox",
            crate::e2e::e2e_worker_death_kills_sandbox,
        ),
        (
            "e2e_command_cannot_signal_stage1",
            crate::e2e::e2e_command_cannot_signal_stage1,
        ),
        (
            "e2e_group_signals_do_not_stop_the_cleanup",
            crate::e2e::e2e_group_signals_do_not_stop_the_cleanup,
        ),
        (
            "e2e_stage1_death_kills_sandbox",
            crate::e2e::e2e_stage1_death_kills_sandbox,
        ),
        (
            "e2e_background_job_does_not_hold_run",
            crate::e2e::e2e_background_job_does_not_hold_run,
        ),
        (
            "e2e_command_gets_three_fds",
            crate::e2e::e2e_command_gets_three_fds,
        ),
        ("fs_mount_set_is_exact", crate::fs::fs_mount_set_is_exact),
        ("fs_mount_flags", crate::fs::fs_mount_flags),
        (
            "fs_mounts_are_private_below_shared_ones",
            crate::fs::fs_mounts_are_private_below_shared_ones,
        ),
        (
            "fs_workspace_write_visible_outside",
            crate::fs::fs_workspace_write_visible_outside,
        ),
        (
            "fs_tmp_fresh_each_command",
            crate::fs::fs_tmp_fresh_each_command,
        ),
        ("fs_tmp_full_at_size", crate::fs::fs_tmp_full_at_size),
        (
            "fs_tmp_largest_size_is_a_limit",
            crate::fs::fs_tmp_largest_size_is_a_limit,
        ),
        ("fs_tmp_inode_limit", crate::fs::fs_tmp_inode_limit),
        ("fs_ca_bind_read_only", crate::fs::fs_ca_bind_read_only),
        ("fs_dev_minimal", crate::fs::fs_dev_minimal),
        (
            "fs_setup_failure_never_runs_command",
            crate::fs::fs_setup_failure_never_runs_command,
        ),
        ("fs_noexec_bind_source", crate::fs::fs_noexec_bind_source),
        ("fs_outer_path_hidden", crate::fs::fs_outer_path_hidden),
        (
            "fs_workspace_submount_is_refused",
            crate::fs::fs_workspace_submount_is_refused,
        ),
        (
            "fs_proc_mount_of_the_image_is_refused",
            crate::fs::fs_proc_mount_of_the_image_is_refused,
        ),
        (
            "harden_netlink_socket_denied",
            crate::harden::harden_netlink_socket_denied,
        ),
        (
            "harden_both_filters_are_active",
            crate::harden::harden_both_filters_are_active,
        ),
        ("harden_capbset_empty", crate::harden::harden_capbset_empty),
        (
            "harden_status_of_command_and_pid1",
            crate::harden::harden_status_of_command_and_pid1,
        ),
        ("harden_fd_set_exact", crate::harden::harden_fd_set_exact),
        (
            "harden_pid1_not_dumpable",
            crate::harden::harden_pid1_not_dumpable,
        ),
        (
            "harden_no_fifo_or_socket",
            crate::harden::harden_no_fifo_or_socket,
        ),
        ("harden_landlock_fs", crate::harden::harden_landlock_fs),
        (
            "harden_connect_only_to_the_relay",
            crate::harden::harden_connect_only_to_the_relay,
        ),
        (
            "harden_rlimits_reach_command",
            crate::harden::harden_rlimits_reach_command,
        ),
        ("harden_nproc_cap", crate::harden::harden_nproc_cap),
        (
            "harden_smallest_nproc_for_a_child",
            crate::harden::harden_smallest_nproc_for_a_child,
        ),
        (
            "harden_lower_nproc_limit_of_the_worker",
            crate::harden::harden_lower_nproc_limit_of_the_worker,
        ),
        (
            "harden_fd_flood_does_not_stop_another_start",
            crate::harden::harden_fd_flood_does_not_stop_another_start,
        ),
        (
            "harden_pty_ioctl_and_tty",
            crate::harden::harden_pty_ioctl_and_tty,
        ),
        ("harden_x32_killed", crate::harden::harden_x32_killed),
        ("harden_int80_killed", crate::harden::harden_int80_killed),
    ];

    /// Find the filter in the arguments. Ignore flags, and ignore `--skip` with its value.
    pub fn parse_filter(args: &[String]) -> Option<String> {
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if a == "--skip" {
                it.next();
            } else if a.starts_with('-') {
                continue;
            } else {
                return Some(a.clone());
            }
        }
        None
    }

    /// Whether this run requires namespaces.
    pub fn required() -> bool {
        std::env::var("HELIKON_REQUIRE_NAMESPACES").is_ok_and(|v| v == "1")
    }

    pub fn run_all(filter: Option<String>) -> i32 {
        let rootfs = std::env::var_os("HELIKON_TEST_ROOTFS").map(PathBuf::from);
        let ctx = Ctx::new(rootfs, required());
        let mut matched = 0;
        let mut failed = 0;
        for (name, test) in TESTS {
            if filter.as_deref().is_some_and(|f| !name.contains(f)) {
                continue;
            }
            matched += 1;
            match catch_unwind(AssertUnwindSafe(|| test(&ctx))) {
                Ok(Outcome::Pass) => println!("test {name} ... ok"),
                Ok(Outcome::Skip(reason)) => println!("test {name} ... SKIP: {reason}"),
                Err(_) => {
                    println!("test {name} ... FAILED");
                    failed += 1;
                }
            }
        }
        if matched == 0 {
            println!("0 tests matched");
            // A required run must not be green without a test.
            return i32::from(ctx.require);
        }
        i32::from(failed > 0)
    }
}

#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    // A host that starts a thread too early. The sandbox init must refuse this.
    if arg(1) == "--thread-first" {
        std::thread::spawn(|| loop {
            std::thread::park();
        });
    }
    // A host without the entry call. It is a copy of this binary with another name.
    if let Some(code) = e2e::no_entry_main() {
        std::process::exit(code);
    }
    // The dispatch comes first. A child must not build a runtime or read the environment.
    paigasus_helikon_tools::run_sandbox_init_if_requested();
    match arg(0) {
        "__d4" => std::process::exit(d4::child(arg(1))),
        "__hostile" => std::process::exit(hostile::main(&args[1..])),
        "__pty_inner" => std::process::exit(harden::pty_inner()),
        "--probe-only" => std::process::exit(probe::probe_only()),
        "__worker" => std::process::exit(e2e::worker_main(arg(1), arg(2))),
        _ => {}
    }
    std::process::exit(runner::run_all(runner::parse_filter(&args)));
}
