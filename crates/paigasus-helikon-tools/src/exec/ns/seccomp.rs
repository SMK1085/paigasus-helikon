//! The two stacked seccomp filters of the namespace mode.
//!
//! Filter A is the allow-list: it gives `EPERM` for each call that has no rule. Filter B is a
//! small guard for the cases that `seccompiler` cannot express. The kernel runs both filters and
//! takes the most restrictive result (`KILL_PROCESS`, then `ERRNO`, then `ALLOW`). For two `ERRNO`
//! results, the filter that was installed last gives the error number. So B must come after A:
//! only then does `clone3` give `ENOSYS`, which makes a C library use `clone` instead.

use std::collections::BTreeMap;
use std::mem::offset_of;

use seccompiler::{
    apply_filter, sock_filter, BackendError, BpfProgram, SeccompAction, SeccompCmpArgLen,
    SeccompCmpOp, SeccompCondition, SeccompFilter, SeccompRule, TargetArch,
};

use super::step::{SandboxStep, StepError};
use super::syscalls::{ALLOWED, MAX_KNOWN_NR};

#[cfg(target_arch = "x86_64")]
const TARGET_ARCH: TargetArch = TargetArch::x86_64;
#[cfg(target_arch = "aarch64")]
const TARGET_ARCH: TargetArch = TargetArch::aarch64;

/// `AUDIT_ARCH_*` of `linux/audit.h`: the ELF machine, the 64-bit flag and the little-endian flag.
#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH: u32 = libc::EM_X86_64 as u32 | 0x8000_0000 | 0x4000_0000;
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH: u32 = libc::EM_AARCH64 as u32 | 0x8000_0000 | 0x4000_0000;

/// The first number of the x32 calls. They have the same `arch` value as the x86_64 calls.
#[cfg(target_arch = "x86_64")]
const X32_SYSCALL_BIT: u32 = 0x4000_0000;

/// Each `clone` flag that makes a namespace.
const CLONE_NEW_MASK: u64 = (libc::CLONE_NEWNS
    | libc::CLONE_NEWUTS
    | libc::CLONE_NEWIPC
    | libc::CLONE_NEWUSER
    | libc::CLONE_NEWPID
    | libc::CLONE_NEWNET
    | libc::CLONE_NEWCGROUP
    | libc::CLONE_NEWTIME) as u64;

/// The bits of the `socket` type argument that hold the type (`SOCK_TYPE_MASK` in the kernel).
/// The other bits are `SOCK_CLOEXEC` and `SOCK_NONBLOCK`.
const SOCK_TYPE_MASK: u64 = 0xf;

/// The `personality` values that moby allows: `PER_LINUX`, `PER_LINUX32`, both also with
/// `UNAME26`, and the value that only reads the current personality.
const PERSONALITIES: [u64; 5] = [0x0, 0x8, 0x2_0000, 0x2_0008, 0xffff_ffff];

/// A condition on the low 32 bits of one argument.
///
/// The kernel reads only these bits of each argument that has a rule here. A 64-bit comparison
/// would let a command set the high bits and pass the `ioctl` rule.
fn arg(index: u8, op: SeccompCmpOp, value: i64) -> Result<SeccompCondition, BackendError> {
    SeccompCondition::new(index, SeccompCmpArgLen::Dword, op, value as u64)
}

/// The rules for `socket` (and `socketpair`) with one family, one type and the given protocols.
fn socket_rules(family: i32, ty: i32, protocols: &[i32]) -> Result<Vec<SeccompRule>, BackendError> {
    protocols
        .iter()
        .map(|protocol| {
            SeccompRule::new(vec![
                arg(0, SeccompCmpOp::Eq, family.into())?,
                arg(1, SeccompCmpOp::MaskedEq(SOCK_TYPE_MASK), ty.into())?,
                arg(2, SeccompCmpOp::Eq, (*protocol).into())?,
            ])
        })
        .collect()
}

fn compile_filter_a() -> Result<BpfProgram, BackendError> {
    // A call with no rules matches with every argument.
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> =
        ALLOWED.iter().map(|(_, nr)| (*nr, Vec::new())).collect();

    // Both arches have the flags in the first argument. `clone3` has no rule, see `filter_b`.
    rules.insert(
        libc::SYS_clone,
        vec![SeccompRule::new(vec![arg(
            0,
            SeccompCmpOp::MaskedEq(CLONE_NEW_MASK),
            0,
        )?])?],
    );

    let mut unix = Vec::new();
    for ty in [libc::SOCK_STREAM, libc::SOCK_DGRAM, libc::SOCK_SEQPACKET] {
        unix.extend(socket_rules(libc::AF_UNIX, ty, &[0])?);
    }
    rules.insert(libc::SYS_socketpair, unix.clone());

    let mut socket = unix;
    for family in [libc::AF_INET, libc::AF_INET6] {
        let tcp = [0, libc::IPPROTO_TCP];
        let udp = [0, libc::IPPROTO_UDP];
        socket.extend(socket_rules(family, libc::SOCK_STREAM, &tcp)?);
        socket.extend(socket_rules(family, libc::SOCK_DGRAM, &udp)?);
    }
    rules.insert(libc::SYS_socket, socket);

    // Both requests put input into a terminal, which can run a command outside the sandbox.
    rules.insert(
        libc::SYS_ioctl,
        vec![SeccompRule::new(vec![
            arg(1, SeccompCmpOp::Ne, libc::TIOCSTI as i64)?,
            arg(1, SeccompCmpOp::Ne, libc::TIOCLINUX as i64)?,
        ])?],
    );

    let personality = PERSONALITIES
        .into_iter()
        .map(|value| SeccompRule::new(vec![arg(0, SeccompCmpOp::Eq, value as i64)?]))
        .collect::<Result<_, _>>()?;
    rules.insert(libc::SYS_personality, personality);

    SeccompFilter::new(
        rules,
        SeccompAction::Errno(libc::EPERM as u32),
        SeccompAction::Allow,
        TARGET_ARCH,
    )?
    .try_into()
}

/// Filter A: the allow-list. Each other call gives `EPERM`.
pub(crate) fn filter_a() -> Result<BpfProgram, StepError> {
    compile_filter_a().map_err(|e| StepError::new(SandboxStep::Seccomp, format!("filter A: {e}")))
}

/// Filter B: the guard.
///
/// - A call with another `arch`, and an x32 call on x86_64, kills the process. The x32 rule also
///   kills for a negative number, because the comparison has no sign. The kernel has no such call,
///   so only a program that tests an invalid number sees a difference.
/// - `clone3` and each call that is newer than the table give `ENOSYS`. A C library then uses an
///   older call. With `EPERM` it would fail.
/// - Each other call is allowed, so filter A decides.
pub(crate) fn filter_b() -> BpfProgram {
    let stmt = |code: u32, k: u32| sock_filter {
        code: code as u16,
        jt: 0,
        jf: 0,
        k,
    };
    // If the comparison is true, skip `jt` instructions. If not, skip `jf` instructions.
    let jump = |op: u32, k: u32, jt: u8, jf: u8| sock_filter {
        code: (libc::BPF_JMP | op | libc::BPF_K) as u16,
        jt,
        jf,
        k,
    };
    let load = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
    let ret = libc::BPF_RET | libc::BPF_K;
    let enosys = libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32;

    vec![
        stmt(load, offset_of!(libc::seccomp_data, arch) as u32),
        jump(libc::BPF_JEQ, AUDIT_ARCH, 1, 0),
        stmt(ret, libc::SECCOMP_RET_KILL_PROCESS),
        stmt(load, offset_of!(libc::seccomp_data, nr) as u32),
        #[cfg(target_arch = "x86_64")]
        jump(libc::BPF_JGE, X32_SYSCALL_BIT, 0, 1),
        #[cfg(target_arch = "x86_64")]
        stmt(ret, libc::SECCOMP_RET_KILL_PROCESS),
        jump(libc::BPF_JEQ, libc::SYS_clone3 as u32, 1, 0),
        jump(libc::BPF_JGT, MAX_KNOWN_NR as u32, 0, 1),
        stmt(ret, enosys),
        stmt(ret, libc::SECCOMP_RET_ALLOW),
    ]
}

/// The filters in the order in which `install` applies them. See the module docs for the reason.
fn install_order<'a>(a: &'a BpfProgram, b: &'a BpfProgram) -> [&'a BpfProgram; 2] {
    [a, b]
}

/// Installs filter A and then filter B on the calling thread.
///
/// The filters stay active for the thread and for each process that it starts. An error can come
/// after filter A is active, so the caller must not continue after an error.
pub(crate) fn install(a: &BpfProgram, b: &BpfProgram) -> Result<(), StepError> {
    for filter in install_order(a, b) {
        apply_filter(filter).map_err(|e| StepError {
            step: SandboxStep::Seccomp,
            errno: match &e {
                seccompiler::Error::Prctl(io) | seccompiler::Error::Seccomp(io) => {
                    io.raw_os_error()
                }
                _ => None,
            },
            detail: format!("install: {e}"),
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use libc::seccomp_data;

    use super::super::syscalls::DENIED;
    use super::*;

    /// The names that moby allows without a condition. The header of the file gives the source.
    const FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/moby-seccomp-unconditional.list"
    ));

    #[cfg(target_arch = "x86_64")]
    const ARCH: &str = "x86_64";
    #[cfg(target_arch = "aarch64")]
    const ARCH: &str = "aarch64";

    /// The calls that have an argument rule, so they must not be in `ALLOWED`.
    const ARG_RULED: &[(&str, i64)] = &[
        ("clone", libc::SYS_clone),
        ("socket", libc::SYS_socket),
        ("socketpair", libc::SYS_socketpair),
        ("ioctl", libc::SYS_ioctl),
        ("personality", libc::SYS_personality),
    ];

    /// The numbers of the `DENIED` names. They do not come from the code under test.
    const DENIED_NR: &[(&str, i64)] = &[
        ("unshare", libc::SYS_unshare),
        ("setns", libc::SYS_setns),
        ("mount", libc::SYS_mount),
        ("umount2", libc::SYS_umount2),
        ("pivot_root", libc::SYS_pivot_root),
        ("chroot", libc::SYS_chroot),
        ("open_tree", libc::SYS_open_tree),
        ("move_mount", libc::SYS_move_mount),
        ("fsopen", libc::SYS_fsopen),
        ("fsconfig", libc::SYS_fsconfig),
        ("fsmount", libc::SYS_fsmount),
        ("fspick", libc::SYS_fspick),
        ("mount_setattr", libc::SYS_mount_setattr),
        ("io_uring_setup", libc::SYS_io_uring_setup),
        ("io_uring_enter", libc::SYS_io_uring_enter),
        ("io_uring_register", libc::SYS_io_uring_register),
        ("process_vm_readv", libc::SYS_process_vm_readv),
        ("process_vm_writev", libc::SYS_process_vm_writev),
        ("pidfd_getfd", libc::SYS_pidfd_getfd),
        ("userfaultfd", libc::SYS_userfaultfd),
        ("keyctl", libc::SYS_keyctl),
        ("add_key", libc::SYS_add_key),
        ("request_key", libc::SYS_request_key),
        ("bpf", libc::SYS_bpf),
        ("perf_event_open", libc::SYS_perf_event_open),
        ("ptrace", libc::SYS_ptrace),
        ("kexec_load", libc::SYS_kexec_load),
        #[cfg(target_arch = "x86_64")]
        ("kexec_file_load", libc::SYS_kexec_file_load),
        // `libc` has no constant on aarch64 musl. The number is in `scripts/syscall.tbl` of
        // Linux v7.0 and in the Linux 6.1 headers of Debian bookworm.
        #[cfg(target_arch = "aarch64")]
        ("kexec_file_load", 294),
    ];

    const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;
    const KILL: u32 = libc::SECCOMP_RET_KILL_PROCESS;
    const EPERM: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
    const ENOSYS: u32 = libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32;

    /// The names in one `[section]` of the fixture. A name must not occur twice.
    fn section(name: &str) -> BTreeSet<&'static str> {
        let header = format!("[{name}]");
        let mut names = BTreeSet::new();
        for line in FIXTURE
            .lines()
            .skip_while(|l| *l != header)
            .skip(1)
            .take_while(|l| !l.starts_with('['))
            .filter(|l| !l.is_empty())
        {
            assert!(names.insert(line), "{line} is twice in {header}");
        }
        assert!(!names.is_empty(), "no section {header}");
        names
    }

    #[test]
    fn table_equals_moby_minus_denied() {
        let moby = section(ARCH);
        let absent = section(&format!("absent.{ARCH}"));
        assert!(absent.is_subset(&moby));

        let denied: BTreeSet<_> = DENIED.iter().copied().collect();
        let want: BTreeSet<_> = moby
            .iter()
            .copied()
            .filter(|n| !absent.contains(n) && !denied.contains(n))
            .collect();
        let mut got: BTreeSet<_> = ALLOWED.iter().map(|(n, _)| *n).collect();
        assert_eq!(got.len(), ALLOWED.len(), "a name is twice in ALLOWED");
        for (name, _) in ARG_RULED {
            assert!(!got.contains(name), "{name} has an argument rule");
            assert_eq!(moby.contains(name), *name == "ioctl", "{name}");
        }
        got.insert("ioctl");
        assert_eq!(got, want);
    }

    #[test]
    fn literal_numbers_are_unique() {
        assert!(!ALLOWED.is_empty());
        let mut seen = BTreeMap::new();
        for (name, nr) in ALLOWED {
            if let Some(other) = seen.insert(*nr, *name) {
                panic!("{name} and {other} have the number {nr}");
            }
        }
    }

    #[test]
    fn no_denied_name_in_table() {
        assert_eq!(DENIED.len(), 28);
        for name in DENIED {
            assert!(ALLOWED.iter().all(|(n, _)| n != name), "{name}");
        }
    }

    // A wrong literal can hit the number of a denied call, and then the name check passes.
    #[test]
    fn no_denied_or_ruled_number_in_table() {
        let names: Vec<_> = DENIED_NR.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, DENIED, "DENIED_NR must have the names of DENIED");
        for (name, nr) in DENIED_NR.iter().chain(ARG_RULED) {
            for (allowed, allowed_nr) in ALLOWED {
                assert_ne!(nr, allowed_nr, "{allowed} has the number of {name}");
            }
        }
    }

    #[test]
    fn clone3_not_in_table() {
        assert!(!ALLOWED.is_empty());
        for (name, nr) in ALLOWED {
            assert_ne!(*name, "clone3");
            assert_ne!(*nr, libc::SYS_clone3, "{name}");
        }
    }

    /// The 32-bit word of `data` at the byte offset `off`. Both arches are little endian.
    fn word(data: &seccomp_data, off: u32) -> u32 {
        let mut bytes = Vec::new();
        bytes.extend(data.nr.to_le_bytes());
        bytes.extend(data.arch.to_le_bytes());
        bytes.extend(data.instruction_pointer.to_le_bytes());
        for arg in data.args {
            bytes.extend(arg.to_le_bytes());
        }
        assert_eq!(
            off % 4,
            0,
            "the kernel refuses an offset that is not aligned"
        );
        let off = off as usize;
        u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap())
    }

    /// Runs a classic BPF program as the kernel does. It knows only the instructions that the two
    /// filters use, and it panics on each other instruction.
    fn run_bpf(prog: &[sock_filter], data: &seccomp_data) -> u32 {
        const LD_W_ABS: u32 = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
        const AND_K: u32 = libc::BPF_ALU | libc::BPF_AND | libc::BPF_K;
        const JA: u32 = libc::BPF_JMP | libc::BPF_JA;
        const JEQ_K: u32 = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
        const JGT_K: u32 = libc::BPF_JMP | libc::BPF_JGT | libc::BPF_K;
        const JGE_K: u32 = libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K;
        const RET_K: u32 = libc::BPF_RET | libc::BPF_K;

        let mut acc = 0_u32;
        let mut pc = 0_usize;
        loop {
            let ins = &prog[pc];
            pc += 1;
            let mut branch = |taken: bool| pc += usize::from(if taken { ins.jt } else { ins.jf });
            match u32::from(ins.code) {
                LD_W_ABS => acc = word(data, ins.k),
                AND_K => acc &= ins.k,
                JA => pc += ins.k as usize,
                JEQ_K => branch(acc == ins.k),
                JGT_K => branch(acc > ins.k),
                JGE_K => branch(acc >= ins.k),
                RET_K => return ins.k,
                other => panic!("unknown instruction {other:#x}"),
            }
        }
    }

    /// The kernel rule for the results of the filters, in install order (`seccomp_run_filters`).
    ///
    /// The kernel starts at the filter that was installed last. It takes the result of an older
    /// filter only if that action is more restrictive, which is a lower signed number.
    fn combine(results: &[u32]) -> u32 {
        let action = |r: u32| (r & libc::SECCOMP_RET_ACTION_FULL) as i32;
        let mut ret = ALLOW;
        for &cur in results.iter().rev() {
            if action(cur) < action(ret) {
                ret = cur;
            }
        }
        ret
    }

    fn call(nr: i64, args: &[u64]) -> seccomp_data {
        let mut all = [0; 6];
        all[..args.len()].copy_from_slice(args);
        seccomp_data {
            nr: nr as i32,
            arch: AUDIT_ARCH,
            instruction_pointer: 0,
            args: all,
        }
    }

    /// The result of both filters, in the order that `install` uses.
    fn verdict(data: &seccomp_data) -> u32 {
        let (a, b) = (filter_a().unwrap(), filter_b());
        combine(&install_order(&a, &b).map(|f| run_bpf(f, data)))
    }

    #[track_caller]
    fn check(nr: i64, args: &[u64], want: u32) {
        let got = verdict(&call(nr, args));
        assert_eq!(got, want, "nr {nr} args {args:x?}: {got:#x}, not {want:#x}");
    }

    #[test]
    fn combine_follows_the_kernel_rule() {
        assert_eq!(combine(&[ALLOW, ALLOW]), ALLOW);
        assert_eq!(combine(&[KILL, EPERM]), KILL);
        assert_eq!(combine(&[EPERM, KILL]), KILL);
        assert_eq!(combine(&[ALLOW, EPERM]), EPERM);
        assert_eq!(combine(&[EPERM, ALLOW]), EPERM);
        assert_eq!(combine(&[EPERM, ENOSYS]), ENOSYS);
        assert_eq!(combine(&[ENOSYS, EPERM]), EPERM);
    }

    #[test]
    fn wrong_arch_is_killed() {
        // i386, 32-bit arm, and the other arch of this module.
        for arch in [0x4000_0003, 0x4000_0028, AUDIT_ARCH ^ (62 ^ 183)] {
            let mut data = call(libc::SYS_read, &[]);
            data.arch = arch;
            assert_eq!(verdict(&data), KILL, "{arch:#x}");
            assert_eq!(run_bpf(&filter_b(), &data), KILL, "B alone, {arch:#x}");
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn x32_is_killed() {
        for nr in [libc::SYS_getpid, libc::SYS_clone3, 0x3fff_ffff] {
            check(0x4000_0000 | nr, &[], KILL);
        }
        check(0x3fff_ffff, &[], ENOSYS);
        // The rule has no upper end, so it fails closed for a negative number.
        for nr in [-1, i64::from(i32::MIN)] {
            check(nr, &[], KILL);
        }
    }

    #[test]
    fn clone3_gives_enosys_only_in_the_install_order() {
        let data = call(libc::SYS_clone3, &[]);
        assert_eq!(verdict(&data), ENOSYS);
        let (a, b) = (filter_a().unwrap(), filter_b());
        let reversed = combine(&[run_bpf(&b, &data), run_bpf(&a, &data)]);
        assert_eq!(reversed, EPERM);
    }

    #[test]
    fn number_after_the_table_gives_enosys() {
        check(MAX_KNOWN_NR + 1, &[], ENOSYS);
        // A call in the table range that the list does not have stays `EPERM`.
        check(MAX_KNOWN_NR, &[], ALLOW);
        check(libc::SYS_reboot, &[], EPERM);
    }

    #[test]
    fn table_calls_are_allowed_and_denied_calls_are_not() {
        assert!(!ALLOWED.is_empty());
        check(libc::SYS_read, &[0, 0, 0], ALLOW);
        let (a, b) = (filter_a().unwrap(), filter_b());
        let verdict = |nr| {
            let data = call(nr, &[]);
            combine(&install_order(&a, &b).map(|f| run_bpf(f, &data)))
        };
        for (name, nr) in ALLOWED {
            assert_eq!(verdict(*nr), ALLOW, "{name}");
        }
        for (name, nr) in DENIED_NR {
            assert_eq!(verdict(*nr), EPERM, "{name}");
        }
    }

    // `install` puts B on when A is already active, so A must allow the two calls.
    #[test]
    fn filter_a_allows_the_install_of_filter_b() {
        let a = filter_a().unwrap();
        for nr in [libc::SYS_prctl, libc::SYS_seccomp] {
            assert_eq!(run_bpf(&a, &call(nr, &[])), ALLOW);
        }
    }

    #[test]
    fn ioctl_rule() {
        let high = 0xffff_ffff_0000_0000;
        for request in [0x5412_u64, 0x541c] {
            check(libc::SYS_ioctl, &[0, request, 0], EPERM);
            check(libc::SYS_ioctl, &[0, high | request, 0], EPERM);
        }
        check(libc::SYS_ioctl, &[0, 0x5401, 0], ALLOW); // TCGETS
    }

    #[test]
    fn clone_rule() {
        let sig = libc::SIGCHLD as u64;
        check(libc::SYS_clone, &[libc::CLONE_NEWUSER as u64 | sig], EPERM);
        check(libc::SYS_clone, &[sig], ALLOW);
        let thread = libc::CLONE_VM
            | libc::CLONE_FS
            | libc::CLONE_FILES
            | libc::CLONE_SIGHAND
            | libc::CLONE_THREAD
            | libc::CLONE_SYSVSEM
            | libc::CLONE_SETTLS
            | libc::CLONE_PARENT_SETTID
            | libc::CLONE_CHILD_CLEARTID;
        check(libc::SYS_clone, &[thread as u64], ALLOW);
        // CLONE_IO is not a namespace flag.
        check(libc::SYS_clone, &[0x8000_0000 | sig], ALLOW);

        // The eight namespace flags of `linux/sched.h`.
        for flag in [
            0x0002_0000,
            0x0400_0000,
            0x0800_0000,
            0x1000_0000,
            0x2000_0000,
            0x4000_0000,
            0x0200_0000,
            0x0000_0080,
        ] {
            check(libc::SYS_clone, &[flag | sig], EPERM);
        }
    }

    #[test]
    fn socket_rule() {
        let socket = |family: i32, ty: i32, proto: i32, want| {
            let args = [family as u64, ty as u64, proto as u64];
            check(libc::SYS_socket, &args, want);
        };
        let flags = libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;

        socket(libc::AF_NETLINK, libc::SOCK_RAW, 0, EPERM);
        // The kernel also accepts this type for netlink, so only the family rule stops it.
        socket(libc::AF_NETLINK, libc::SOCK_DGRAM, 0, EPERM);
        socket(libc::AF_PACKET, libc::SOCK_RAW, 0, EPERM);
        socket(libc::AF_VSOCK, libc::SOCK_STREAM, 0, EPERM);
        for ty in [libc::SOCK_STREAM, libc::SOCK_DGRAM, libc::SOCK_SEQPACKET] {
            socket(libc::AF_UNIX, ty, 0, ALLOW);
            socket(libc::AF_UNIX, ty | flags, 0, ALLOW);
            socket(libc::AF_UNIX, ty, 1, EPERM);
        }
        socket(libc::AF_UNIX, libc::SOCK_RAW, 0, EPERM);
        for family in [libc::AF_INET, libc::AF_INET6] {
            socket(family, libc::SOCK_STREAM, 0, ALLOW);
            socket(family, libc::SOCK_STREAM | flags, libc::IPPROTO_TCP, ALLOW);
            socket(family, libc::SOCK_STREAM, libc::IPPROTO_UDP, EPERM);
            socket(family, libc::SOCK_STREAM, libc::IPPROTO_SCTP, EPERM);
            socket(family, libc::SOCK_STREAM, libc::IPPROTO_MPTCP, EPERM);
            socket(family, libc::SOCK_DGRAM, 0, ALLOW);
            socket(family, libc::SOCK_DGRAM | flags, libc::IPPROTO_UDP, ALLOW);
            socket(family, libc::SOCK_DGRAM, libc::IPPROTO_TCP, EPERM);
            socket(family, libc::SOCK_DGRAM, libc::IPPROTO_ICMP, EPERM);
            socket(family, libc::SOCK_RAW, libc::IPPROTO_ICMP, EPERM);
            socket(family, libc::SOCK_SEQPACKET, 0, EPERM);
            socket(family, 10, 0, EPERM); // SOCK_PACKET, which becomes AF_PACKET
        }
    }

    #[test]
    fn socketpair_rule() {
        let pair = |family: i32, ty: i32, proto: u64, want| {
            check(
                libc::SYS_socketpair,
                &[family as u64, ty as u64, proto, 0],
                want,
            );
        };
        for ty in [libc::SOCK_STREAM, libc::SOCK_DGRAM, libc::SOCK_SEQPACKET] {
            pair(libc::AF_UNIX, ty, 0, ALLOW);
            pair(libc::AF_UNIX, ty | libc::SOCK_CLOEXEC, 0, ALLOW);
        }
        pair(libc::AF_UNIX, libc::SOCK_STREAM, 1, EPERM);
        pair(libc::AF_UNIX, libc::SOCK_RAW, 0, EPERM);
        pair(libc::AF_INET, libc::SOCK_STREAM, 0, EPERM);
        pair(libc::AF_TIPC, libc::SOCK_STREAM, 0, EPERM);
    }

    #[test]
    fn personality_rule() {
        for value in [0, 8, 0x2_0000, 0x2_0008, 0xffff_ffff] {
            check(libc::SYS_personality, &[value], ALLOW);
        }
        // ADDR_NO_RANDOMIZE and READ_IMPLIES_EXEC.
        for value in [0x004_0000, 0x040_0000] {
            check(libc::SYS_personality, &[value], EPERM);
        }
    }
}
