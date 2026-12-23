//! Differential test of the shell command text against real shells (SMA-1005).
//!
//! Each line starts a shell with generated option words and then the word
//! `'touch c'`. When the run makes the file `c`, the shell read that word as its
//! command text, so `command_names` must have `touch`.

#![cfg(unix)]

#[path = "common/shell_run.rs"]
mod shell_run;

use std::path::Path;
use std::sync::Mutex;

use paigasus_helikon_core::command_match::command_names;
use shell_run::{run_all, run_line, run_path, shells, XorShift, KILL, SLOW_TIMEOUT, TIMEOUT};

/// The seed for `shell`. It comes from the name only (FNV-1a), so that a missing
/// shell does not change the lines of another shell. The lines are the same on
/// each run.
fn seed(shell: &str) -> u64 {
    shell.bytes().fold(0xCBF2_9CE4_8422_2325, |hash, b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3)
    })
}

/// The number of lines for each shell.
const LINES: usize = 800;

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

/// More option words for zsh. It has no long names with one dash, so these are
/// clusters with a `c`.
const ZSH_OPTIONS: &[&str] = &["-rcfile", "-restricted"];

/// More option words for ksh. See `ZSH_OPTIONS`.
const KSH_OPTIONS: &[&str] = &["-rcfile"];

/// Whether an interactive `shell` can stop itself with these option words, when
/// the test has a controlling terminal. `-rcfile`, `-posix` and `-restricted`
/// have an `i` as clusters. In bash they are clusters only after a short option.
/// ksh runs these lines to the end.
fn stops_at_a_terminal(shell: &str, words: &[&str]) -> bool {
    let is_name = |w: &&str| {
        ["-rcfile", "-posix", "-restricted"]
            .iter()
            .any(|n| w.starts_with(n))
    };
    let is_short = |w: &&str| w.len() > 1 && !w.starts_with("--") && *w != "-norc" && !is_name(w);
    let clusters = match shell {
        "zsh" => words,
        "bash" => match words.iter().position(is_short) {
            Some(k) => &words[k..],
            None => &[],
        },
        _ => &[],
    };
    clusters.iter().any(is_name)
}

/// Make the lines for `shell`: 0 to 4 option words and then the command text.
///
/// `has_terminal` tells that the test has a controlling terminal. Then an
/// interactive shell in a new process group stops itself, and the run hits the
/// time limit. So the generator makes another line in the place of such a line. A
/// host without a controlling terminal runs these lines too.
fn lines(shell: &str, has_terminal: bool) -> Vec<String> {
    let more = match shell {
        "bash" => BASH_OPTIONS,
        "zsh" => ZSH_OPTIONS,
        "ksh" => KSH_OPTIONS,
        _ => &[],
    };
    let options: Vec<&str> = OPTIONS.iter().chain(more).copied().collect();
    let mut rng = XorShift(seed(shell));
    let mut lines = Vec::new();
    while lines.len() < LINES {
        let words: Vec<&str> = (0..rng.below(5))
            .map(|_| options[rng.below(options.len())])
            .collect();
        if has_terminal && stops_at_a_terminal(shell, &words) {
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
    let jobs: Vec<(&str, String)> = tested
        .iter()
        .flat_map(|s| lines(s.name, has_terminal).into_iter().map(|l| (s.name, l)))
        .collect();

    let ran = Mutex::new(Vec::new());
    let problems = Mutex::new(Vec::new());
    let timeouts = run_all(jobs.len(), |i, limit| {
        let (name, line) = &jobs[i];
        let run = run_line(&outer.argv, line, &path, limit);
        if run.timed_out {
            return true;
        }
        if !run.made.is_empty() {
            ran.lock().unwrap().push(*name);
            let names = command_names(line);
            if !names.iter().any(|n| n == "touch") {
                let text = format!("the shell ran touch: {line}, names {names:?}");
                problems.lock().unwrap().push(text);
            }
        }
        false
    });

    let ran = ran.into_inner().unwrap();
    let mut problems = problems.into_inner().unwrap();
    problems.extend(
        timeouts
            .into_iter()
            .map(|i| format!("the run hit the time limit: {}", jobs[i].1)),
    );
    for shell in &tested {
        let n = ran.iter().filter(|name| **name == shell.name).count();
        println!("{}: {n} of {LINES} lines ran the command text", shell.name);
        if n < MIN_RUNS {
            problems.push(format!("{}: only {n} lines ran touch", shell.name));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn a_slow_run_gets_one_second_run() {
    // Job 1 is slow once. Job 2 always hits the limit.
    let runs = Mutex::new(Vec::new());
    let late = run_all(4, |i, limit| {
        runs.lock().unwrap().push((i, limit));
        i == 2 || (i == 1 && limit == TIMEOUT)
    });
    assert_eq!(late, [2]);
    let runs = runs.into_inner().unwrap();
    assert_eq!(runs.len(), 6, "{runs:?}");
    assert_eq!(runs[4..], [(1, SLOW_TIMEOUT), (2, SLOW_TIMEOUT)]);
}
