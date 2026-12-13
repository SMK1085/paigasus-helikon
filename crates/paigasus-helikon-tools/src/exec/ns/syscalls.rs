//! The system call table of the seccomp allow-list.

/// Makes [`ALLOWED`] from `libc::SYS_*` constants and from literal numbers.
///
/// The name of a row comes from its constant, so the name and the number cannot differ.
macro_rules! syscall_table {
    (
        common { $($common:ident),* $(,)? }
        literals { $($common_lit:ident = $common_nr:literal),* $(,)? }
        x86_64 { $($x86:ident),* $(,)? }
        literals { $($x86_lit:ident = $x86_nr:literal),* $(,)? }
        aarch64 { $($arm:ident),* $(,)? }
        literals { $($arm_lit:ident = $arm_nr:literal),* $(,)? }
    ) => {
        &[
            $((stringify!($common).split_at("SYS_".len()).1, libc::$common),)*
            $((stringify!($common_lit), $common_nr),)*
            $(
                #[cfg(target_arch = "x86_64")]
                (stringify!($x86).split_at("SYS_".len()).1, libc::$x86),
            )*
            $(
                #[cfg(target_arch = "x86_64")]
                (stringify!($x86_lit), $x86_nr),
            )*
            $(
                #[cfg(target_arch = "aarch64")]
                (stringify!($arm).split_at("SYS_".len()).1, libc::$arm),
            )*
            $(
                #[cfg(target_arch = "aarch64")]
                (stringify!($arm_lit), $arm_nr),
            )*
        ]
    };
}

/// The system calls that the sandbox allows with every argument: the name and the number.
///
/// The list is the set that the default moby profile allows without a condition, minus
/// [`DENIED`] and minus `ioctl`. `seccomp.rs` adds the calls that have an argument rule: `clone`,
/// `socket`, `socketpair`, `ioctl` and `personality`. `clone3` is not here, because its flags are
/// in memory that a filter cannot read.
///
/// The `literals` are the calls for which `libc` 0.2.191 has no constant on gnu or on musl. Their
/// numbers come from the system call tables of Linux v7.0, and Linux v6.18 has the same numbers:
/// `arch/x86/entry/syscalls/syscall_64.tbl` for x86_64, and `scripts/syscall.tbl` and
/// `include/uapi/asm-generic/unistd.h` for aarch64. The Linux 6.1 headers of Debian bookworm
/// (`asm/unistd.h`) agree for each number that they have. They do not have 335 (`uretprobe`) and
/// the numbers from 451.
pub(crate) const ALLOWED: &[(&str, i64)] = syscall_table! {
    common {
        SYS_accept, SYS_accept4, SYS_adjtimex, SYS_bind, SYS_brk, SYS_capget, SYS_capset,
        SYS_chdir, SYS_clock_adjtime, SYS_clock_getres, SYS_clock_gettime, SYS_clock_nanosleep,
        SYS_close, SYS_close_range, SYS_connect, SYS_copy_file_range, SYS_dup, SYS_dup3,
        SYS_epoll_create1, SYS_epoll_ctl, SYS_epoll_pwait, SYS_epoll_pwait2, SYS_eventfd2,
        SYS_execve, SYS_execveat, SYS_exit, SYS_exit_group, SYS_faccessat, SYS_faccessat2,
        SYS_fadvise64, SYS_fallocate, SYS_fanotify_mark, SYS_fchdir, SYS_fchmod, SYS_fchmodat,
        SYS_fchown, SYS_fchownat, SYS_fcntl, SYS_fdatasync, SYS_fgetxattr, SYS_flistxattr,
        SYS_flock, SYS_fremovexattr, SYS_fsetxattr, SYS_fstat, SYS_fstatfs, SYS_fsync,
        SYS_ftruncate, SYS_futex, SYS_futex_waitv, SYS_get_robust_list, SYS_getcpu, SYS_getcwd,
        SYS_getdents64, SYS_getegid, SYS_geteuid, SYS_getgid, SYS_getgroups, SYS_getitimer,
        SYS_getpeername, SYS_getpgid, SYS_getpid, SYS_getppid, SYS_getpriority, SYS_getrandom,
        SYS_getresgid, SYS_getresuid, SYS_getrusage, SYS_getsid, SYS_getsockname, SYS_getsockopt,
        SYS_gettid, SYS_gettimeofday, SYS_getuid, SYS_getxattr, SYS_inotify_add_watch,
        SYS_inotify_init1, SYS_inotify_rm_watch, SYS_io_cancel, SYS_io_destroy, SYS_io_getevents,
        SYS_io_setup, SYS_io_submit, SYS_ioprio_get, SYS_ioprio_set, SYS_kill,
        SYS_landlock_add_rule, SYS_landlock_create_ruleset, SYS_landlock_restrict_self,
        SYS_lgetxattr, SYS_linkat, SYS_listen, SYS_listxattr, SYS_llistxattr, SYS_lremovexattr,
        SYS_lseek, SYS_lsetxattr, SYS_madvise, SYS_membarrier, SYS_memfd_create, SYS_memfd_secret,
        SYS_mincore, SYS_mkdirat, SYS_mknodat, SYS_mlock, SYS_mlock2, SYS_mlockall, SYS_mmap,
        SYS_mprotect, SYS_mq_getsetattr, SYS_mq_notify, SYS_mq_open, SYS_mq_timedreceive,
        SYS_mq_timedsend, SYS_mq_unlink, SYS_mremap, SYS_mseal, SYS_msgctl, SYS_msgget, SYS_msgrcv,
        SYS_msgsnd, SYS_msync, SYS_munlock, SYS_munlockall, SYS_munmap, SYS_name_to_handle_at,
        SYS_nanosleep, SYS_newfstatat, SYS_openat, SYS_openat2, SYS_pidfd_open,
        SYS_pidfd_send_signal, SYS_pipe2, SYS_pkey_alloc, SYS_pkey_free, SYS_pkey_mprotect,
        SYS_ppoll, SYS_prctl, SYS_pread64, SYS_preadv, SYS_preadv2, SYS_prlimit64,
        SYS_process_mrelease, SYS_pselect6, SYS_pwrite64, SYS_pwritev, SYS_pwritev2, SYS_read,
        SYS_readahead, SYS_readlinkat, SYS_readv, SYS_recvfrom, SYS_recvmmsg, SYS_recvmsg,
        SYS_remap_file_pages, SYS_removexattr, SYS_renameat2, SYS_restart_syscall, SYS_rseq,
        SYS_rt_sigaction, SYS_rt_sigpending, SYS_rt_sigprocmask, SYS_rt_sigqueueinfo,
        SYS_rt_sigreturn, SYS_rt_sigsuspend, SYS_rt_sigtimedwait, SYS_rt_tgsigqueueinfo,
        SYS_sched_get_priority_max, SYS_sched_get_priority_min, SYS_sched_getaffinity,
        SYS_sched_getattr, SYS_sched_getparam, SYS_sched_getscheduler, SYS_sched_rr_get_interval,
        SYS_sched_setaffinity, SYS_sched_setattr, SYS_sched_setparam, SYS_sched_setscheduler,
        SYS_sched_yield, SYS_seccomp, SYS_semctl, SYS_semget, SYS_semop, SYS_semtimedop,
        SYS_sendfile, SYS_sendmmsg, SYS_sendmsg, SYS_sendto, SYS_set_robust_list,
        SYS_set_tid_address, SYS_setfsgid, SYS_setfsuid, SYS_setgid, SYS_setgroups, SYS_setitimer,
        SYS_setpgid, SYS_setpriority, SYS_setregid, SYS_setresgid, SYS_setresuid, SYS_setreuid,
        SYS_setsid, SYS_setsockopt, SYS_setuid, SYS_setxattr, SYS_shmat, SYS_shmctl, SYS_shmdt,
        SYS_shmget, SYS_shutdown, SYS_sigaltstack, SYS_signalfd4, SYS_splice, SYS_statfs,
        SYS_statx, SYS_symlinkat, SYS_sync, SYS_syncfs, SYS_sysinfo, SYS_tee, SYS_tgkill,
        SYS_timer_create, SYS_timer_delete, SYS_timer_getoverrun, SYS_timer_gettime,
        SYS_timer_settime, SYS_timerfd_create, SYS_timerfd_gettime, SYS_timerfd_settime, SYS_times,
        SYS_tkill, SYS_truncate, SYS_umask, SYS_uname, SYS_unlinkat, SYS_utimensat, SYS_vmsplice,
        SYS_wait4, SYS_waitid, SYS_write, SYS_writev,
    } literals {
        cachestat = 451,
        map_shadow_stack = 453,
        futex_wake = 454,
        futex_wait = 455,
        futex_requeue = 456,
        statmount = 457,
        listmount = 458,
        setxattrat = 463,
        getxattrat = 464,
        listxattrat = 465,
        removexattrat = 466,
    }
    x86_64 {
        SYS_access, SYS_alarm, SYS_arch_prctl, SYS_chmod, SYS_chown, SYS_creat, SYS_dup2,
        SYS_epoll_create, SYS_epoll_ctl_old, SYS_epoll_wait, SYS_epoll_wait_old, SYS_eventfd,
        SYS_fchmodat2, SYS_fork, SYS_futimesat, SYS_get_thread_area, SYS_getdents, SYS_getpgrp,
        SYS_getrlimit, SYS_inotify_init, SYS_lchown, SYS_link, SYS_lstat, SYS_mkdir, SYS_mknod,
        SYS_modify_ldt, SYS_open, SYS_pause, SYS_pipe, SYS_poll, SYS_readlink, SYS_rename,
        SYS_renameat, SYS_rmdir, SYS_select, SYS_set_thread_area, SYS_setrlimit, SYS_signalfd,
        SYS_stat, SYS_symlink, SYS_sync_file_range, SYS_time, SYS_unlink, SYS_utime, SYS_utimes,
        SYS_vfork,
    } literals {
        io_pgetevents = 333,
        uretprobe = 335,
    }
    aarch64 {
    } literals {
        renameat = 38,
        sync_file_range = 84,
        getrlimit = 163,
        setrlimit = 164,
        io_pgetevents = 292,
        fchmodat2 = 452,
    }
};

/// The system calls that must never be in [`ALLOWED`].
///
/// The default moby profile allows some of them, but they can weaken the sandbox.
/// Only the tests use this list.
#[cfg(test)]
pub(crate) const DENIED: &[&str] = &[
    "unshare",
    "setns",
    "mount",
    "umount2",
    "pivot_root",
    "chroot",
    "open_tree",
    "move_mount",
    "fsopen",
    "fsconfig",
    "fsmount",
    "fspick",
    "mount_setattr",
    "io_uring_setup",
    "io_uring_enter",
    "io_uring_register",
    "process_vm_readv",
    "process_vm_writev",
    "pidfd_getfd",
    "userfaultfd",
    "keyctl",
    "add_key",
    "request_key",
    "bpf",
    "perf_event_open",
    "ptrace",
    "kexec_load",
    "kexec_file_load",
];

/// The highest number in [`ALLOWED`].
///
/// Filter B gives `ENOSYS` for a higher number, because the call is newer than the table.
pub(crate) const MAX_KNOWN_NR: i64 = {
    let mut max = 0;
    let mut i = 0;
    while i < ALLOWED.len() {
        if ALLOWED[i].1 > max {
            max = ALLOWED[i].1;
        }
        i += 1;
    }
    max
};
