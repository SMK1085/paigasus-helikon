//! Differential test of `resolve_for_allow` against `cmd.exe` (SMA-1003).
//!
//! The Windows host backend runs `cmd /C` with the line as one argument. Each
//! line of the corpus makes `cmd.exe` write the canary file, also a line in
//! which sh sees no such command. So the allow check must refuse each of them.
#![cfg(windows)]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use paigasus_helikon_core::command_match::resolve_for_allow;

/// The lines. Each of them must make the file `c`.
const CORPUS: &[&str] = &[
    "echo ' & echo x>c & '",
    "echo ' | echo x>c '",
    "echo ' && echo x>c '",
    "echo ' >c '",
    "nosuchprogram ' || echo x>c '",
    "echo '^' & echo x>c & '",
    r"echo C:\& echo x>c",
    // A redirect after a `&`, with a `,` after its target. The line makes `c`
    // also if `cmd.exe` does not end the target at the `,`. So it does not prove
    // that rule.
    "echo a & >f,echo x>c",
    // `cmd.exe` ends a command name at `=`, so this line runs `CI.bat`.
    "CI=1 echo y",
];

/// The time limit for one run of `cmd.exe`.
const LIMIT: Duration = Duration::from_secs(30);

/// Run `line` as the host backend does, in a new directory that has `CI.bat`.
/// Give `true` when the run made the file `c`.
fn makes_the_canary(line: &str) -> bool {
    let dir = tempfile::tempdir().expect("a temporary directory");
    std::fs::write(dir.path().join("CI.bat"), "@echo x>c\r\n").expect("CI.bat");
    let mut child = Command::new("cmd")
        .arg("/C")
        .arg(line)
        .current_dir(dir.path())
        // With this variable, `cmd.exe` does not look for `CI.bat` here.
        .env_remove("NoDefaultCurrentDirectoryInExePath")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("cmd.exe starts");
    let end = Instant::now() + LIMIT;
    // The exit status does not matter: some lines have a command that fails.
    while child.try_wait().expect("the state of cmd.exe").is_none() {
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("cmd.exe did not stop after {LIMIT:?}: {line:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    dir.path().join("c").exists()
}

#[test]
fn the_allow_check_refuses_each_line_that_cmd_exe_reads_in_another_way() {
    let mut failures = Vec::new();
    for line in CORPUS {
        if !makes_the_canary(line) {
            failures.push(format!(
                "{line:?}: cmd.exe did not make the file, so the line tests nothing"
            ));
        }
        if let Some(commands) = resolve_for_allow(line) {
            let programs: Vec<&str> = commands.iter().map(|c| c.program.as_str()).collect();
            failures.push(format!(
                "{line:?}: the allow check gives the programs {programs:?}, not `None`"
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
