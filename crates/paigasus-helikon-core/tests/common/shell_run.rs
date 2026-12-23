//! Helpers for the tests that run a line in a real shell. Compiled once for
//! each test binary via `#[path = "common/shell_run.rs"] mod shell_run;`.

#![allow(dead_code)]

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The time limit for one shell run, and again for its children after the
/// shell ends.
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// The program that checks and stops a process group.
pub const KILL: &str = "/bin/kill";

/// A shell: a display name and the command words before the line.
pub struct Shell {
    pub name: &'static str,
    pub argv: Vec<String>,
}

/// Find `program` on the `PATH` of the test process. The child runs with a
/// short `PATH`, so the test starts the shell by its full path. The child also
/// runs in another directory, so a relative entry of `PATH` is joined to the
/// working directory of the test.
pub fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let here = std::env::current_dir().ok()?;
    std::env::split_paths(&path)
        .map(|dir| here.join(dir).join(program))
        .find(|candidate| is_executable(candidate))
}

pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// The shells in `names` that the host has.
pub fn shells(names: &[&'static str]) -> Vec<Shell> {
    let mut found = Vec::new();
    for &name in names {
        let (program, rest): (&str, &[&str]) = match name {
            "bash" => ("bash", &["-c"]),
            "bash --posix" => ("bash", &["--posix", "-c"]),
            "dash" => ("dash", &["-c"]),
            "busybox sh" => ("busybox", &["sh", "-c"]),
            "zsh" => ("zsh", &["-c"]),
            "ksh" => ("ksh", &["-c"]),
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
pub fn run_path(shells: &[Shell]) -> String {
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
pub struct Run {
    /// The canary files that the run made: the files whose name starts with `c`.
    pub made: Vec<String>,
    /// Whether the shell or one of its children hit the time limit.
    pub timed_out: bool,
}

/// Run `line` in `shell` in a fresh temporary directory, wait until the shell
/// and each of its children end, and list the canary files.
pub fn run_line(shell: &[String], line: &str, path: &str) -> Run {
    run_line_with_stdin(shell, line, path, Stdio::null())
}

/// [`run_line`] with another stdin for the shell.
pub fn run_line_with_stdin(shell: &[String], line: &str, path: &str, stdin: Stdio) -> Run {
    let dir = tempfile::tempdir().expect("make a temporary directory");
    let mut child = Command::new(&shell[0])
        .args(&shell[1..])
        .arg(line)
        .current_dir(dir.path())
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", path)
        // A login shell must not read the startup files of the developer.
        .env("HOME", dir.path())
        // `git` must not read a configuration of the host.
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // So that a seeded line can make a commit without a configuration.
        .env("GIT_AUTHOR_NAME", "canary")
        .env("GIT_AUTHOR_EMAIL", "canary@example.invalid")
        .env("GIT_COMMITTER_NAME", "canary")
        .env("GIT_COMMITTER_EMAIL", "canary@example.invalid")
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

/// A small xorshift generator, so that the test needs no new dependency.
pub struct XorShift(pub u64);

impl XorShift {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}
