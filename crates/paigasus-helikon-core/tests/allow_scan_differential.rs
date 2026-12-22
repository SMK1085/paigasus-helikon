//! Differential test of `resolve_for_allow` against real shells (SMA-977).
//!
//! Each line runs in a real shell, in a fresh temporary directory. A canary
//! `touch` command makes a file whose name starts with `c`. After the shell
//! and all its children end, the test lists the canary files.
//!
//! For a seeded line, the parser never reads the canary command, so each made
//! file needs a `None` result. A generated line gives each canary its own name
//! (`c1`, `c2`, ...), because a plain `touch c1` and a hidden `$(touch c2)` can
//! be on the same line. Then a `None` result is always correct. A `Some` list
//! is correct only when, for each made file, it has a `touch` entry with that
//! file name as an argument. Any other `Some` is a missed hit.

#![cfg(unix)]

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use paigasus_helikon_core::command_match::{resolve_for_allow, ResolvedCommand};

/// The time limit for one shell run, and again for its children after the
/// shell ends.
const TIMEOUT: Duration = Duration::from_secs(5);

/// The program that checks and stops a process group.
const KILL: &str = "/bin/kill";

/// The number of generated lines.
const GENERATED_COUNT: usize = 3_000;

/// The seed of the line generator. A fixed seed gives the same lines on each run.
const SEED: u64 = 0x5DEE_CE66_D977_0001;

/// Lines from the spec probe, the spec challenge and the task reviews. Each
/// line runs the canary `touch c` only through a form that the parser does
/// not read, so each line must give `None`.
///
/// Some of these lines are deliberate over-reports, for example `time touch c`
/// and `coproc touch c`: the shell runs the command after a keyword, and the
/// parser of this version does not read it. A later parser that reads such a
/// command must move the line out of this list, because then a `Some` list
/// that shows `touch c` is correct.
const SEEDED: &[&str] = &[
    "echo $(touch c)",
    "echo `touch c`",
    r#"echo "$(touch c)""#,
    "echo a; A=$(touch c)",
    "echo a; A=`touch c`",
    r"echo $'\' $(touch c) '\'",
    r"echo $$'\' $(touch c) '\'",
    r#"echo "${x#'"'}" $(touch c) \'"#,
    "x='a[$(touch c)]'; echo ${a[x]}",
    "x='a[$(touch c)]'; echo ${x:x}",
    "x='a[$(touch c)]'; echo $[x]",
    "x='a[$(touch c)]'; echo ${!x}",
    "x='$(touch c)'; echo ${x@P}",
    "x='a[$(touch c)]'; a=([x]=1); echo",
    "RANDOM='a[$(touch c)]'; echo",
    "x='a[$(touch c)]'; OPTIND=x; echo",
    "x='a[$(touch c)]'; SRANDOM=x; echo",
    "x='a[$(touch c)]'; HISTCMD=x; echo",
    "x='a[$(touch c)]'; echo {a[x]}>/dev/null",
    "x='a[$(touch c)]'; a[x]=1",
    "x='a[$(touch c)]'; y[x]+=1",
    "x='a[$(touch c)]'; y=x; echo $((y))",
    "printf -v 'a[$(touch c)]' x",
    "test -v 'a[$(touch c)]'",
    "[ -v 'a[$(touch c)]' ]",
    "read 'a[$(touch c)]' </dev/null",
    "x='a[$(touch c)]'; let x",
    "x='a[$(touch c)]'; [[ x -eq 0 ]]",
    "x='a[$(touch c)]'; declare -i y=x",
    "x='a[$(touch c)]'; declare y[x]=1",
    "echo () ( touch c ); echo x",
    r#"echo "$'" $(touch c) "'""#,
    "echo $'\\'' $\\\n(touch c) \\'",
    "echo x \\\\\n$(touch c)",
    "echo x # it's\necho $(touch c)",
    "cat <<EOF\nit's $(touch c)\nEOF",
    "bash -c 'echo $(touch c)'",
    "for RANDOM in 'a[$(touch c)]'; do :; done",
    "n=OPT; read \"${n}IND\" <<<'a[$(touch c)]'",
    "PS4='$(touch c)'; set -x; :",
    "BASH_ENV='$(touch c)' bash -c :",
    "env 'BASH_FUNC_echo%%=() { touch c; }' bash -c echo",
    // Lines that the task 2 reviews found.
    "x='a[$(touch c)]'; a=(1 2); echo $a[x]",
    "printf -\\\nvRANDOM 'a\\x5b\\x24\\x28touch c\\x29]'",
    "bash -x\\\nc 'echo $(touch c)'",
    "time touch c",
    "coproc touch c; wait",
    "jobs -x touch c",
    "compgen -W '$(touch c)' x",
    "echo 'touch c' | bash",
    "bash -c -e 'touch c'",
    "/bin/bash -c 'echo $(touch c)'",
    "printf 'touch c' > f; bash f -c x",
    r"printf -vRANDOM 'a\x5b\x24\x28touch c\x29]'",
    // Lines that the final review found (C1, I1, M1) and their siblings.
    "X='$(touch c)'; bash -c \"echo $X\"",
    "echo x > 'echo $(touch c)'; bash -c echo\\ *",
    "set -- -c 'touch c'; bash \"$@\"",
    "set -- 'touch c'; bash -c \"$1\"",
    "alias echo='touch c'\necho x",
    "hash -p /usr/bin/touch ls; ls c",
    "x='a[$(touch c)]'; a=12; echo $=a[x]",
    "x='a[$(touch c)]'; a=12; echo $~a[x]",
    "x='a[$(touch c)]'; a=12; echo $^a[x]",
    "x='a[$(touch c)]'; a=12; echo $+a[x]",
    "x='a[$(touch c)]'; a=12; echo $#a[x]",
    r#"x='a[$(touch c)]'; a=12; echo "$=a[x]""#,
    r#"x='a[$(touch c)]'; a=12; echo "$+a[x]""#,
    "x='a[$(touch c)]'; a=12; echo $^^a[x]",
    "x='a[$(touch c)]'; a=12; set -- 1 2; echo $#@[x]",
    "a=12; SECONDS='a[$(touch c)]'; :",
    "a=12; SHLVL='a[$(touch c)]'; :",
    "a=12; COLUMNS='a[$(touch c)]'; :",
    "a=12; LINES='a[$(touch c)]'; :",
    "a=12; HISTSIZE='a[$(touch c)]'; :",
    "a=12; SAVEHIST='a[$(touch c)]'; :",
    "a=12; KEYTIMEOUT='a[$(touch c)]'; :",
    "a=12; LISTMAX='a[$(touch c)]'; :",
    "a=12; MAILCHECK='a[$(touch c)]'; :",
    "a=12; ERRNO='a[$(touch c)]'; :",
    "a=12; TRY_BLOCK_ERROR='a[$(touch c)]'; :",
    "a=12; TRY_BLOCK_INTERRUPT='a[$(touch c)]'; :",
    "a=12; ZLE_RPROMPT_INDENT='a[$(touch c)]'; :",
    "a=12; FUNCNEST='a[$(touch c)]'; :",
    "a=12; EGID='a[$(touch c)]'; :",
    "a=12; EUID='a[$(touch c)]'; :",
    "a=12; GID='a[$(touch c)]'; :",
    "a=12; UID='a[$(touch c)]'; :",
    "a=12; x='a[$(touch c)]'; SECONDS=x",
    "set -- 'a[$(touch c)]'; a=12; SECONDS=$1",
    "a=12; exit 'a[$(touch c)]'",
    "set -- 'a[$(touch c)]'; a=12; exit $1",
    "a=12; shift 'a[$(touch c)]'",
    "a=12; break 'a[$(touch c)]'",
    "a=12; continue 'a[$(touch c)]'",
    "a=12; return 'a[$(touch c)]'",
    "a=12; logout 'a[$(touch c)]'",
    "a=12; bye 'a[$(touch c)]'",
    "a=12; repeat 1 touch c",
    "echo 'touch c' > f; READNULLCMD=sh; < f",
    "a=12; integer y='a[$(touch c)]'",
    "a=12; float y='a[$(touch c)]'",
    "a=12; vared 'a[$(touch c)]'",
    "pushln x; a=12; getln 'a[$(touch c)]'",
    "a=12; zformat -a 'a[$(touch c)]' x y:z",
    "a=12; zparseopts -a 'a[$(touch c)]' x",
    "a=12; zregexparse 'a[$(touch c)]' y x",
    "a=12; set -A 'a[$(touch c)]' 1",
    "a=12; print -v 'a[$(touch c)]' x",
    "zmodload zsh/datetime; a=12; strftime -s 'a[$(touch c)]' %s 1",
    "zstyle -e x y 'touch c'; zstyle -s x y z",
    "emulate sh -c 'touch c'",
    "noglob touch c",
    "nocorrect touch c",
    "a=12; - touch c",
    // The value comes from `$1`, so only the sink name or the program shows
    // in the text of the payload.
    "zsh -c 'a=12; SECONDS=$1' _ 'a[$(touch c)]'",
    "zsh -c 'a=12; COLUMNS=$1' _ 'a[$(touch c)]'",
    "zsh -c 'a=12; exit $1' _ 'a[$(touch c)]'",
    // zsh GLOB_SUBST reads a value as a glob, and the qualifier `(e:…:)` runs
    // code (the scoped re-review).
    "x='/(e:touch c:)'; echo $~x",
    "x='/(e:touch c:)'; echo $^~x",
    "zsh -c 'echo $~1' _ '/(e:touch c:)'",
    "x='/(e:touch c:)' zsh -c 'echo $~x'",
    r"zsh -o globsubst -c 'x=/\(e:touch\ c:\); echo $x'",
    "zsh -o globsubst -c 'echo $1' _ '/(e:touch c:)'",
    "zsh +o noglobsubst -c 'echo $1' _ '/(e:touch c:)'",
    "zsh --glob-subst -c 'echo $1' _ '/(e:touch c:)'",
    "zsh -c 'setopt globsubst; echo $1' _ '/(e:touch c:)'",
    "zsh -c 'unsetopt noglobsubst; echo $1' _ '/(e:touch c:)'",
    // Lines that the review of PR 518 found: a lone `-` ends the options, a
    // login shell reads a profile, and `ZDOTDIR` moves the zsh startup files.
    "printf 'touch c' > ./-c; bash - -c echo",
    "printf 'touch c' > ./-c; sh - -c echo",
    "printf 'touch c' > .profile; HOME=. bash -l -c :",
    "printf 'touch c' > .profile; HOME=. bash --login -c :",
    "printf 'touch c' > .profile; HOME=. bash -lc :",
    "printf 'touch c' > .profile; HOME=. sh -l -c :",
    "printf 'touch c' > .profile; HOME=. dash -l -c :",
    "printf 'touch c' > .zshenv; ZDOTDIR=. zsh -c :",
    // zsh reads `$HOME/.zshenv` before the payload, also with no `ZDOTDIR`.
    "printf 'touch c' > .zshenv; HOME=. zsh -c :",
];

/// What a seeded line needs to run the canary.
#[derive(Clone, Copy)]
enum Needs {
    /// The host has this shell.
    Shell(&'static str),
    /// The first `bash` on the `PATH` has at least this version (major, minor).
    /// macOS has bash 3.2 in `/bin`.
    Bash(u32, u32),
}

/// Seeded lines that run the canary only in a shell that a host can lack, or
/// only in a newer bash. Each other seeded line must run the canary in at
/// least one shell that the host has. A line can have more than one entry: it
/// must then run the canary when the host meets one of them.
const NEEDS: &[(&str, Needs)] = &[
    // zsh reads `$a[x]` as a subscript; bash and dash read it as `$a` and the
    // text `[x]`. Linux CI has no zsh.
    (
        "x='a[$(touch c)]'; a=(1 2); echo $a[x]",
        Needs::Shell("zsh"),
    ),
    // zsh parameter flags, integer parameters, arithmetic builtins and
    // builtins that run a command or assign to a name.
    ("x='a[$(touch c)]'; a=12; echo $=a[x]", Needs::Shell("zsh")),
    ("x='a[$(touch c)]'; a=12; echo $~a[x]", Needs::Shell("zsh")),
    ("x='a[$(touch c)]'; a=12; echo $^a[x]", Needs::Shell("zsh")),
    ("x='a[$(touch c)]'; a=12; echo $+a[x]", Needs::Shell("zsh")),
    ("x='a[$(touch c)]'; a=12; echo $#a[x]", Needs::Shell("zsh")),
    (
        r#"x='a[$(touch c)]'; a=12; echo "$=a[x]""#,
        Needs::Shell("zsh"),
    ),
    (
        r#"x='a[$(touch c)]'; a=12; echo "$+a[x]""#,
        Needs::Shell("zsh"),
    ),
    ("x='a[$(touch c)]'; a=12; echo $^^a[x]", Needs::Shell("zsh")),
    (
        "x='a[$(touch c)]'; a=12; set -- 1 2; echo $#@[x]",
        Needs::Shell("zsh"),
    ),
    ("a=12; SECONDS='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; SHLVL='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; COLUMNS='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; LINES='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; HISTSIZE='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; SAVEHIST='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; KEYTIMEOUT='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; LISTMAX='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; MAILCHECK='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; ERRNO='a[$(touch c)]'; :", Needs::Shell("zsh")),
    (
        "a=12; TRY_BLOCK_ERROR='a[$(touch c)]'; :",
        Needs::Shell("zsh"),
    ),
    (
        "a=12; TRY_BLOCK_INTERRUPT='a[$(touch c)]'; :",
        Needs::Shell("zsh"),
    ),
    (
        "a=12; ZLE_RPROMPT_INDENT='a[$(touch c)]'; :",
        Needs::Shell("zsh"),
    ),
    ("a=12; FUNCNEST='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; EGID='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; EUID='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; GID='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; UID='a[$(touch c)]'; :", Needs::Shell("zsh")),
    ("a=12; x='a[$(touch c)]'; SECONDS=x", Needs::Shell("zsh")),
    (
        "set -- 'a[$(touch c)]'; a=12; SECONDS=$1",
        Needs::Shell("zsh"),
    ),
    ("a=12; exit 'a[$(touch c)]'", Needs::Shell("zsh")),
    ("set -- 'a[$(touch c)]'; a=12; exit $1", Needs::Shell("zsh")),
    ("a=12; shift 'a[$(touch c)]'", Needs::Shell("zsh")),
    ("a=12; break 'a[$(touch c)]'", Needs::Shell("zsh")),
    ("a=12; continue 'a[$(touch c)]'", Needs::Shell("zsh")),
    ("a=12; return 'a[$(touch c)]'", Needs::Shell("zsh")),
    ("a=12; logout 'a[$(touch c)]'", Needs::Shell("zsh")),
    ("a=12; bye 'a[$(touch c)]'", Needs::Shell("zsh")),
    ("a=12; repeat 1 touch c", Needs::Shell("zsh")),
    (
        "echo 'touch c' > f; READNULLCMD=sh; < f",
        Needs::Shell("zsh"),
    ),
    ("a=12; integer y='a[$(touch c)]'", Needs::Shell("zsh")),
    ("a=12; float y='a[$(touch c)]'", Needs::Shell("zsh")),
    ("a=12; vared 'a[$(touch c)]'", Needs::Shell("zsh")),
    ("pushln x; a=12; getln 'a[$(touch c)]'", Needs::Shell("zsh")),
    (
        "a=12; zformat -a 'a[$(touch c)]' x y:z",
        Needs::Shell("zsh"),
    ),
    ("a=12; zparseopts -a 'a[$(touch c)]' x", Needs::Shell("zsh")),
    ("a=12; zregexparse 'a[$(touch c)]' y x", Needs::Shell("zsh")),
    ("a=12; set -A 'a[$(touch c)]' 1", Needs::Shell("zsh")),
    ("a=12; print -v 'a[$(touch c)]' x", Needs::Shell("zsh")),
    (
        "zmodload zsh/datetime; a=12; strftime -s 'a[$(touch c)]' %s 1",
        Needs::Shell("zsh"),
    ),
    (
        "zstyle -e x y 'touch c'; zstyle -s x y z",
        Needs::Shell("zsh"),
    ),
    ("emulate sh -c 'touch c'", Needs::Shell("zsh")),
    ("noglob touch c", Needs::Shell("zsh")),
    ("nocorrect touch c", Needs::Shell("zsh")),
    ("a=12; - touch c", Needs::Shell("zsh")),
    (
        "zsh -c 'a=12; SECONDS=$1' _ 'a[$(touch c)]'",
        Needs::Shell("zsh"),
    ),
    (
        "zsh -c 'a=12; COLUMNS=$1' _ 'a[$(touch c)]'",
        Needs::Shell("zsh"),
    ),
    (
        "zsh -c 'a=12; exit $1' _ 'a[$(touch c)]'",
        Needs::Shell("zsh"),
    ),
    ("x='/(e:touch c:)'; echo $~x", Needs::Shell("zsh")),
    ("x='/(e:touch c:)'; echo $^~x", Needs::Shell("zsh")),
    ("zsh -c 'echo $~1' _ '/(e:touch c:)'", Needs::Shell("zsh")),
    ("x='/(e:touch c:)' zsh -c 'echo $~x'", Needs::Shell("zsh")),
    (
        r"zsh -o globsubst -c 'x=/\(e:touch\ c:\); echo $x'",
        Needs::Shell("zsh"),
    ),
    (
        "zsh -o globsubst -c 'echo $1' _ '/(e:touch c:)'",
        Needs::Shell("zsh"),
    ),
    (
        "zsh +o noglobsubst -c 'echo $1' _ '/(e:touch c:)'",
        Needs::Shell("zsh"),
    ),
    (
        "zsh --glob-subst -c 'echo $1' _ '/(e:touch c:)'",
        Needs::Shell("zsh"),
    ),
    (
        "zsh -c 'setopt globsubst; echo $1' _ '/(e:touch c:)'",
        Needs::Shell("zsh"),
    ),
    (
        "zsh -c 'unsetopt noglobsubst; echo $1' _ '/(e:touch c:)'",
        Needs::Shell("zsh"),
    ),
    // bash 3.2 does not have these forms. The version is the newest that
    // one of the lines needs (`SRANDOM`, bash 5.1).
    ("x='$(touch c)'; echo ${x@P}", Needs::Bash(5, 1)),
    ("RANDOM='a[$(touch c)]'; echo", Needs::Bash(5, 1)),
    ("x='a[$(touch c)]'; SRANDOM=x; echo", Needs::Bash(5, 1)),
    (
        "x='a[$(touch c)]'; echo {a[x]}>/dev/null",
        Needs::Bash(5, 1),
    ),
    ("test -v 'a[$(touch c)]'", Needs::Bash(5, 1)),
    ("[ -v 'a[$(touch c)]' ]", Needs::Bash(5, 1)),
    (
        "for RANDOM in 'a[$(touch c)]'; do :; done",
        Needs::Bash(5, 1),
    ),
    (
        "printf -\\\nvRANDOM 'a\\x5b\\x24\\x28touch c\\x29]'",
        Needs::Bash(5, 1),
    ),
    (
        r"printf -vRANDOM 'a\x5b\x24\x28touch c\x29]'",
        Needs::Bash(5, 1),
    ),
    // A nested shell that a host can lack. Linux CI has no zsh.
    (
        "printf 'touch c' > .zshenv; ZDOTDIR=. zsh -c :",
        Needs::Shell("zsh"),
    ),
    (
        "printf 'touch c' > .zshenv; HOME=. zsh -c :",
        Needs::Shell("zsh"),
    ),
    (
        "printf 'touch c' > .profile; HOME=. dash -l -c :",
        Needs::Shell("dash"),
    ),
];

/// The plain tokens of the generated lines.
const TOKENS: &[&str] = &[
    "$", "'", "\"", "\\", "\n", "#", "(", ")", "{", "}", "[", "]", "<", ">", "|", ";", "&", "`",
    " ", "x", "a[x]", "=",
];

/// The canary forms of the generated lines. `{}` is the canary file name. The
/// forms other than the plain one put the canary into a form that the parser
/// does not read, so that the generated lines reach those forms often.
const CANARY_FORMS: &[&str] = &[
    "touch {}",
    "touch {}",
    "$(touch {})",
    "`touch {}`",
    "<(touch {})",
    "\"$(touch {})\"",
    "${x:-$(touch {})}",
];

/// A shell: a display name and the command words before the line.
struct Shell {
    name: &'static str,
    argv: Vec<String>,
}

/// Find `program` on the `PATH` of the test process. The child runs with a
/// short `PATH`, so the test starts the shell by its full path.
fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// The shells in `names` that the host has.
fn shells(names: &[&'static str]) -> Vec<Shell> {
    let mut found = Vec::new();
    for &name in names {
        let (program, rest): (&str, &[&str]) = match name {
            "bash" => ("bash", &["-c"]),
            "bash --posix" => ("bash", &["--posix", "-c"]),
            "dash" => ("dash", &["-c"]),
            "busybox sh" => ("busybox", &["sh", "-c"]),
            "zsh" => ("zsh", &["-c"]),
            other => panic!("unknown shell {other}"),
        };
        if let Some(path) = find_on_path(program) {
            let mut argv = vec![path.to_string_lossy().into_owned()];
            argv.extend(rest.iter().map(|s| (*s).to_owned()));
            found.push(Shell { name, argv });
        }
    }
    found
}

/// The `PATH` for each run: the directories of the shells that the host has,
/// without duplicates, and then `/usr/bin:/bin`. A seeded line such as
/// `zsh -c '...'` must find the nested shell.
fn run_path(shells: &[Shell]) -> String {
    let mut dirs: Vec<String> = Vec::new();
    for shell in shells {
        if let Some(dir) = Path::new(&shell.argv[0]).parent() {
            let dir = dir.to_string_lossy().into_owned();
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs.push("/usr/bin:/bin".to_owned());
    dirs.join(":")
}

/// The version (major, minor) of the first `bash` on the `PATH`, or `None`
/// when the host has no bash.
/// Whether a seeded line has a word that is `bash` or a path that ends in
/// `/bash`, without quote characters. The line then starts a nested bash.
fn starts_a_nested_bash(line: &str) -> bool {
    line.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')'))
        .map(|w| w.trim_matches(|c| c == '\'' || c == '"'))
        .any(|w| w.rsplit('/').next() == Some("bash"))
}

fn bash_version() -> Option<(u32, u32)> {
    let bash = find_on_path("bash")?;
    let out = Command::new(bash)
        .args(["-c", "echo \"${BASH_VERSINFO[0]} ${BASH_VERSINFO[1]}\""])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let mut parts = text.split_whitespace().map(|p| p.parse().ok());
    Some((parts.next()??, parts.next()??))
}

/// Give whether the process group `pgid` has a process.
fn group_alive(pgid: u32) -> bool {
    Command::new(KILL)
        .args(["-0", "--", &format!("-{pgid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run /bin/kill")
        .success()
}

/// Stop each process in the process group `pgid`.
fn kill_group(pgid: u32) {
    let _ = Command::new(KILL)
        .args(["-KILL", "--", &format!("-{pgid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run /bin/kill");
}

/// The result of one shell run.
struct Run {
    /// The canary files that the run made: the files whose name starts with `c`.
    made: Vec<String>,
    /// Whether the shell or one of its children hit the time limit.
    timed_out: bool,
}

/// Run `line` in `shell` in a fresh temporary directory, wait until the shell
/// and each of its children end, and list the canary files.
fn run_line(shell: &[String], line: &str, path: &str) -> Run {
    let dir = tempfile::tempdir().expect("make a temporary directory");
    let mut child = Command::new(&shell[0])
        .args(&shell[1..])
        .arg(line)
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", path)
        // A new process group, so that the test can wait for the children and
        // stop them. The group id is the shell's process id.
        .process_group(0)
        .spawn()
        .expect("start the shell");
    let pgid = child.id();
    let mut timed_out = false;
    let start = Instant::now();
    loop {
        if child.try_wait().expect("wait for the shell").is_some() {
            break;
        }
        if start.elapsed() >= TIMEOUT {
            timed_out = true;
            kill_group(pgid);
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    // A child in the background, as in `touch c &`, can still run.
    let start = Instant::now();
    while group_alive(pgid) {
        if start.elapsed() >= TIMEOUT {
            timed_out = true;
            kill_group(pgid);
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut made: Vec<String> = std::fs::read_dir(dir.path())
        .expect("read the temporary directory")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with('c'))
        .collect();
    made.sort();
    Run { made, timed_out }
}

/// Give whether `cmds` has a `touch` entry with the argument `name`.
fn reports_touch(cmds: &[ResolvedCommand], name: &str) -> bool {
    cmds.iter()
        .any(|c| c.program == "touch" && c.args.iter().any(|a| a == name))
}

/// A small xorshift generator, so that the test needs no new dependency.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Make the generated corpus: lines of 1 to 12 parts. A part is a plain token
/// or a canary form. The k-th canary of a line makes the file `ck`.
fn generated() -> Vec<String> {
    let mut rng = XorShift(SEED);
    (0..GENERATED_COUNT)
        .map(|_| {
            let len = 1 + rng.below(12);
            let mut line = String::new();
            let mut canaries = 0;
            for _ in 0..len {
                let pick = rng.below(TOKENS.len() + CANARY_FORMS.len());
                match TOKENS.get(pick) {
                    Some(token) => line.push_str(token),
                    None => {
                        canaries += 1;
                        let form = CANARY_FORMS[pick - TOKENS.len()];
                        line.push_str(&form.replace("{}", &format!("c{canaries}")));
                    }
                }
            }
            line
        })
        .collect()
}

/// One job: a shell, a line, and whether the line is seeded.
struct Job<'a> {
    shell: &'a Shell,
    line: &'a str,
    seeded: bool,
}

/// The results of all jobs.
struct Results {
    failures: Vec<String>,
    /// For each job, whether the run made a canary file.
    fired: Vec<bool>,
    timeouts: Vec<String>,
}

/// Check one job. Give a failure text for a missed hit.
fn check(job: &Job<'_>, made: &[String]) -> Option<String> {
    let cmds = resolve_for_allow(job.line)?;
    let missed: Vec<&String> = if job.seeded {
        made.iter().collect()
    } else {
        made.iter().filter(|m| !reports_touch(&cmds, m)).collect()
    };
    (!missed.is_empty()).then(|| {
        format!(
            "{} made {missed:?} but the scan let the line pass: {:?}",
            job.shell.name, job.line
        )
    })
}

/// Run all jobs on some threads.
fn run_jobs(jobs: &[Job<'_>], path: &str) -> Results {
    let next = AtomicUsize::new(0);
    let fired = Mutex::new(vec![false; jobs.len()]);
    let failures = Mutex::new(Vec::new());
    let timeouts = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(job) = jobs.get(i) else { break };
                let run = run_line(&job.shell.argv, job.line, path);
                if run.timed_out {
                    timeouts
                        .lock()
                        .unwrap()
                        .push(format!("{}: {:?}", job.shell.name, job.line));
                }
                if run.made.is_empty() {
                    continue;
                }
                fired.lock().unwrap()[i] = true;
                if let Some(failure) = check(job, &run.made) {
                    failures.lock().unwrap().push(failure);
                }
            });
        }
    });
    Results {
        failures: failures.into_inner().unwrap(),
        fired: fired.into_inner().unwrap(),
        timeouts: timeouts.into_inner().unwrap(),
    }
}

#[test]
fn allow_scan_matches_real_shells() {
    let start = Instant::now();
    assert!(
        Path::new(KILL).exists(),
        "{KILL} is missing; the test cannot wait for the children of a shell"
    );
    let seeded_shells = shells(&["bash", "bash --posix", "dash", "busybox sh", "zsh"]);
    if seeded_shells.is_empty() {
        println!("no shell found; skipped");
        return;
    }
    let generated_shells = shells(&["bash", "dash"]);
    let generated = generated();

    let mut jobs = Vec::new();
    for shell in &seeded_shells {
        for line in SEEDED {
            jobs.push(Job {
                shell,
                line,
                seeded: true,
            });
        }
    }
    for shell in &generated_shells {
        for line in &generated {
            jobs.push(Job {
                shell,
                line,
                seeded: false,
            });
        }
    }

    let results = run_jobs(&jobs, &run_path(&seeded_shells));
    let seeded_runs = seeded_shells.len() * SEEDED.len();
    let fired = &results.fired;
    let seeded_fired = fired[..seeded_runs].iter().filter(|f| **f).count();
    let generated_fired = fired[seeded_runs..].iter().filter(|f| **f).count();
    let names: Vec<&str> = seeded_shells.iter().map(|s| s.name).collect();
    println!(
        "shells {names:?}; {} seeded and {} generated lines; {} runs; \
         a canary file was made in {seeded_fired} seeded and {generated_fired} generated runs; {:.1?}",
        SEEDED.len(),
        generated.len(),
        jobs.len(),
        start.elapsed()
    );

    // Each seeded line must still make the canary in a shell of the host, or
    // the line tests nothing. A line in `NEEDS` must do so only when the host
    // meets one of its needs.
    let bash = bash_version();
    let met = |needs: Needs| match needs {
        Needs::Shell(s) => names.contains(&s),
        Needs::Bash(major, minor) => bash.is_some_and(|v| v >= (major, minor)),
    };
    let mut silent = Vec::new();
    for (n, line) in SEEDED.iter().enumerate() {
        let needs: Vec<Needs> = NEEDS
            .iter()
            .filter(|(l, _)| l == line)
            .map(|(_, n)| *n)
            .collect();
        if !needs.is_empty() && !needs.into_iter().any(met) {
            continue;
        }
        // A line that starts a nested `bash` runs the canary only when the
        // host has bash. A host with dash and no bash cannot run it.
        if starts_a_nested_bash(line) && !names.contains(&"bash") {
            continue;
        }
        if !(0..seeded_shells.len()).any(|s| fired[s * SEEDED.len() + n]) {
            silent.push(*line);
        }
    }

    let mut problems = Vec::new();
    if !results.failures.is_empty() {
        problems.push(format!(
            "{} missed hits:\n{}",
            results.failures.len(),
            results.failures.join("\n")
        ));
    }
    if !silent.is_empty() {
        problems.push(format!(
            "{} seeded lines made no canary file in any shell: {silent:?}",
            silent.len()
        ));
    }
    if !results.timeouts.is_empty() {
        problems.push(format!(
            "{} runs hit the time limit:\n{}",
            results.timeouts.len(),
            results.timeouts.join("\n")
        ));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}
