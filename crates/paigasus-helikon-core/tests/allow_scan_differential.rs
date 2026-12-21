//! Differential test of `resolve_for_allow` against real shells (SMA-977).
//!
//! Each line runs in a real shell, in a fresh temporary directory. When the
//! shell makes the canary file `c`, the line ran `touch c`. Then the allow
//! check must not let the line pass with a list that does not show that
//! command.
//!
//! For a seeded line, the parser never reads the `touch c` command, so the
//! check must give `None`. For a generated line, `touch c` can be a plain
//! command that the parser reads. Then a `Some` list that has `touch c` is
//! correct. Any other `Some` is a missed hit.

#![cfg(unix)]

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use paigasus_helikon_core::command_match::{resolve_for_allow, ResolvedCommand};

/// The time limit for one shell run.
const TIMEOUT: Duration = Duration::from_secs(5);

/// The number of generated lines.
const GENERATED_COUNT: usize = 3_000;

/// The seed of the line generator. A fixed seed gives the same lines on each run.
const SEED: u64 = 0x5DEE_CE66_D977_0001;

/// Lines from the spec probe, the spec challenge and the task reviews. Each
/// line runs the canary `touch c` only through a form that the parser does
/// not read.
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
];

/// The tokens of the generated lines.
const TOKENS: &[&str] = &[
    "$", "'", "\"", "\\", "\n", "#", "(", ")", "{", "}", "[", "]", "<", ">", "|", ";", "&", "`",
    " ", "x", "a[x]", "=", "touch c",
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

/// The shells on this host, from the list of the brief. `with_zsh` adds zsh.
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

/// Run `line` in `shell` in a fresh temporary directory. Give whether the
/// shell made the canary file `c`.
fn runs_canary(shell: &[String], line: &str) -> bool {
    let dir = tempfile::tempdir().expect("make a temporary directory");
    let mut child = Command::new(&shell[0])
        .args(&shell[1..])
        .arg(line)
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        // A new process group, so that a timeout stops the children too.
        .process_group(0)
        .spawn()
        .expect("start the shell");
    let start = Instant::now();
    loop {
        match child.try_wait().expect("wait for the shell") {
            Some(_) => break,
            None if start.elapsed() >= TIMEOUT => {
                // Stop the whole process group, then the shell itself.
                let _ = Command::new("/bin/kill")
                    .args(["-KILL", &format!("-{}", child.id())])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    dir.path().join("c").exists()
}

/// Give whether the parser read the canary command `touch c`.
fn reads_canary(cmds: &[ResolvedCommand]) -> bool {
    cmds.iter()
        .any(|c| c.program == "touch" && c.args.iter().any(|a| a == "c"))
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

/// Make the generated corpus: lines of 1 to 12 tokens.
fn generated() -> Vec<String> {
    let mut rng = XorShift(SEED);
    (0..GENERATED_COUNT)
        .map(|_| {
            let len = 1 + rng.below(12);
            (0..len).map(|_| TOKENS[rng.below(TOKENS.len())]).collect()
        })
        .collect()
}

/// One job: a shell, a line, and whether a `Some` with `touch c` is correct.
struct Job<'a> {
    shell: &'a Shell,
    line: &'a str,
    may_read_canary: bool,
}

/// Run all jobs on some threads. Give the failures and, for each job, whether
/// the shell ran the canary.
fn run_jobs(jobs: &[Job<'_>]) -> (Vec<String>, Vec<bool>) {
    let next = AtomicUsize::new(0);
    let fired: Vec<AtomicBool> = jobs.iter().map(|_| AtomicBool::new(false)).collect();
    let failures = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(job) = jobs.get(i) else { break };
                if !runs_canary(&job.shell.argv, job.line) {
                    continue;
                }
                fired[i].store(true, Ordering::Relaxed);
                let passed = match resolve_for_allow(job.line) {
                    None => true,
                    Some(cmds) => job.may_read_canary && reads_canary(&cmds),
                };
                if !passed {
                    failures.lock().unwrap().push(format!(
                        "{} ran the canary but the scan let it pass: {:?}",
                        job.shell.name, job.line
                    ));
                }
            });
        }
    });
    let fired = fired.into_iter().map(AtomicBool::into_inner).collect();
    (failures.into_inner().unwrap(), fired)
}

#[test]
fn allow_scan_matches_real_shells() {
    let start = Instant::now();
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
                may_read_canary: false,
            });
        }
    }
    for shell in &generated_shells {
        for line in &generated {
            jobs.push(Job {
                shell,
                line,
                may_read_canary: true,
            });
        }
    }

    let (failures, fired) = run_jobs(&jobs);
    let seeded_runs = seeded_shells.len() * SEEDED.len();
    let seeded_fired = fired[..seeded_runs].iter().filter(|f| **f).count();
    let generated_fired = fired[seeded_runs..].iter().filter(|f| **f).count();
    // A seeded line that runs the canary in no shell tests nothing here.
    for (n, line) in SEEDED.iter().enumerate() {
        let any = (0..seeded_shells.len()).any(|s| fired[s * SEEDED.len() + n]);
        if !any {
            println!("seeded line ran the canary in no shell: {line:?}");
        }
    }
    let names: Vec<&str> = seeded_shells.iter().map(|s| s.name).collect();
    println!(
        "shells {names:?}; {} seeded and {} generated lines; {} runs; \
         the canary ran in {seeded_fired} seeded and {generated_fired} generated runs; {:.1?}",
        SEEDED.len(),
        generated.len(),
        jobs.len(),
        start.elapsed()
    );
    // The seeded lines must still reach a shell, or the test checks nothing.
    assert!(seeded_fired > 0, "no seeded line ran the canary");
    assert!(
        failures.is_empty(),
        "{} missed hits:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
