//! Differential test of the shell command text against real shells (SMA-1005).
//!
//! Each line starts a shell with generated option words and then the word
//! `'touch c'`. When the run makes the file `c`, the shell read that word as its
//! command text, so `command_names` must have `touch`.

#![cfg(unix)]

#[path = "common/shell_run.rs"]
mod shell_run;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use paigasus_helikon_core::command_match::command_names;
use shell_run::{run_line, run_path, shells, XorShift, KILL};

/// The seed of the line generator. A fixed seed gives the same lines on each run.
const SEED: u64 = 0x5DEE_CE66_1005_0002;

/// The number of lines for each shell.
const LINES: usize = 400;

/// The number of lines that must run the command text, for each shell.
const MIN_RUNS: usize = 100;

/// The option words for each shell.
const OPTIONS: &[&str] = &[
    "-c",
    "+c",
    "-e",
    "-u",
    "-ec",
    "-lc",
    "-co noglob",
    "-oc noglob",
    "-o noglob",
    "+o noglob",
    "-onoglob",
    "-",
    "--",
];

/// More option words for bash.
const BASH_OPTIONS: &[&str] = &[
    "-O extglob",
    "--norc",
    "-norc",
    "-posix",
    "--rcfile f",
    "-rcfile f",
    // After a short option, these are clusters: `-rcfile` has a `c`, and the
    // `o` of `-posix` takes the next word.
    "-rcfile",
    "-posix noglob",
];

/// Whether bash is interactive with these option words. After a short option,
/// `-rcfile` and `-posix` are clusters, and they have an `i`.
fn makes_bash_interactive(words: &[&str]) -> bool {
    let is_long_name = |w: &str| w.starts_with("-rcfile") || w.starts_with("-posix");
    let is_short =
        |w: &str| w.len() > 1 && !w.starts_with("--") && w != "-norc" && !is_long_name(w);
    words
        .iter()
        .position(|w| is_short(w))
        .is_some_and(|k| words[k..].iter().any(|w| is_long_name(w)))
}

/// Make the lines for `shell`: 0 to 4 option words and then the command text.
///
/// `has_terminal` tells that the test has a controlling terminal. Then an
/// interactive bash in a new process group stops itself, and the run hits the
/// time limit. So the generator makes another line in its place. A CI job has no
/// controlling terminal and runs these lines too.
fn lines(shell: &str, has_terminal: bool, rng: &mut XorShift) -> Vec<String> {
    let more = if shell == "bash" { BASH_OPTIONS } else { &[] };
    let options: Vec<&str> = OPTIONS.iter().chain(more).copied().collect();
    let mut lines = Vec::new();
    while lines.len() < LINES {
        let words: Vec<&str> = (0..rng.below(5))
            .map(|_| options[rng.below(options.len())])
            .collect();
        if has_terminal && shell == "bash" && makes_bash_interactive(&words) {
            continue;
        }
        let mut line = shell.to_owned();
        for word in words {
            line.push(' ');
            line.push_str(word);
        }
        line.push_str(" 'touch c'");
        lines.push(line);
    }
    lines
}

#[test]
fn shell_options_match_real_shells() {
    assert!(
        Path::new(KILL).exists(),
        "{KILL} is missing; the test cannot wait for the children of a shell"
    );
    let tested = shells(&["bash", "dash", "zsh", "ksh"]);
    let outer = shells(&["dash", "bash"]);
    let Some(outer) = outer.first() else {
        println!("no outer shell found; skipped");
        return;
    };
    let path = run_path(&tested);
    let has_terminal = std::fs::File::open("/dev/tty").is_ok();
    let mut rng = XorShift(SEED);
    let jobs: Vec<(&str, String)> = tested
        .iter()
        .flat_map(|s| {
            lines(s.name, has_terminal, &mut rng)
                .into_iter()
                .map(|l| (s.name, l))
        })
        .collect();

    let next = AtomicUsize::new(0);
    let ran = Mutex::new(Vec::new());
    let problems = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some((name, line)) = jobs.get(i) else {
                    break;
                };
                let run = run_line(&outer.argv, line, &path);
                if run.timed_out {
                    let text = format!("the run hit the time limit: {line}");
                    problems.lock().unwrap().push(text);
                }
                if run.made.is_empty() {
                    continue;
                }
                ran.lock().unwrap().push(*name);
                let names = command_names(line);
                if !names.iter().any(|n| n == "touch") {
                    let text = format!("the shell ran touch: {line}, names {names:?}");
                    problems.lock().unwrap().push(text);
                }
            });
        }
    });

    let ran = ran.into_inner().unwrap();
    let mut problems = problems.into_inner().unwrap();
    for shell in &tested {
        let n = ran.iter().filter(|name| **name == shell.name).count();
        println!("{}: {n} of {LINES} lines ran the command text", shell.name);
        if n < MIN_RUNS {
            problems.push(format!("{}: only {n} lines ran touch", shell.name));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
