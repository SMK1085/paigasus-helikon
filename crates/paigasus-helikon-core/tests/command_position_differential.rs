//! Differential test of the command position against real shells (SMA-1034).
//!
//! Each line has the command `touch c` after a keyword, an opener, a `case`
//! pattern or a function head. When a run makes the file `c`, the shell ran
//! `touch`, so `command_names` must have `touch`. Each line with a need must also
//! make `c` in one shell at least, when the host meets its need. Thus a line that
//! no shell reads as this test expects makes the test fail. No run of a control
//! line may make `c`.
//!
//! A second test does the same for a function name that touches a closer, as in
//! `(mk)`.
//!
//! Each file that a line names is relative, so each run writes in its own
//! temporary directory.

#![cfg(unix)]

#[path = "common/shell_run.rs"]
mod shell_run;

use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use paigasus_helikon_core::command_match::command_names;
use shell_run::{bash_at_least, run_all, run_line, run_path, shells, Shell, KILL};

/// What the host needs so that one shell at least must run the command of a
/// line. A line can run in more shells than its need names.
#[derive(Clone, Copy)]
enum Needs {
    /// The host has one of the shells.
    Any,
    /// The host has bash or dash.
    BashOrDash,
    /// The host has bash or zsh.
    BashOrZsh,
    /// The first `bash` on the `PATH` has at least this version (major, minor).
    Bash(u32, u32),
}

use Needs::{Any, Bash, BashOrDash, BashOrZsh};

const LINES: &[(&str, Needs)] = &[
    // The lines of the table in the issue.
    ("! touch c", Any),
    ("{ touch c; }", Any),
    ("(touch c)", Any),
    ("if true; then touch c; fi", Any),
    ("if touch c; then :; fi", Any),
    ("if false; then :; else touch c; fi", Any),
    ("for i in 1; do touch c; done", Any),
    ("while true; do touch c; break; done", Any),
    ("until touch c; do :; done", Any),
    ("case x in x) touch c;; esac", Any),
    ("f() { touch c; }; f", Any),
    ("time touch c", Any),
    ("$(touch c)", Any),
    // More forms of the design.
    ("if false; then :; elif touch c; then :; fi", Any),
    ("set a; for i do touch c; done", Any),
    ("case x in (x) touch c;; esac", Any),
    ("case x in y) :;; a|x) touch c;; esac", Any),
    ("f () { touch c; }; f", Any),
    ("f() (touch c); f", Any),
    ("function f { touch c; }; f", BashOrZsh),
    ("exec touch c", Any),
    ("time -p touch c", BashOrDash),
    ("time -- touch c", Bash(5, 3)),
    ("coproc touch c", Bash(4, 0)),
    ("coproc N { touch c; }", Bash(4, 0)),
    ("!(touch c)", BashOrDash),
    ("if(true) then touch c; fi", BashOrDash),
    ("if (true) then touch c; fi", Any),
    ("while (true) do touch c; break; done", Any),
    ("if { true; } then touch c; fi", Any),
    ("if (false) then :; else touch c; fi", Any),
    ("for ((;;)) do touch c; break; done", BashOrZsh),
    ("case \"x\" in \"x\") touch c;; esac", Any),
    ("case \")\" in \")\") touch c;; esac", Any),
    ("case x in x) (cd .; touch c);; esac", Any),
    ("case x\nin x) touch c;; esac", Any),
    ("f ( ) { touch c; }; f", BashOrDash),
    ("git-x() { touch c; }; git-x", BashOrZsh),
    ("a::b() { touch c; }; a::b", BashOrZsh),
    ("set a; select i do touch c; break; done <<< 1", BashOrZsh),
    ("! <&1 touch c", Any),
    // Forms that the design does not list.
    ("if [[ -d . ]] then touch c; fi", BashOrZsh),
    (
        "case z in x) y=$(case a in a) echo 1;; esac);; z) touch c;; esac",
        Any,
    ),
    ("(cd .; touch c)", Any),
    ("case $(echo x) in x) touch c;; esac", Any),
    ("if true # it is)\nthen\n\ttouch c\nfi", Any),
];

/// Lines in which the word before `touch c` is not a word that the shell skips.
/// No run of them may make the file.
const CONTROL_LINES: &[&str] = &["<&1 ! touch c", "\"if\" touch c", "\\! touch c"];

/// The function of [`CALLS`]. It has no arguments, so its name can touch a
/// closer.
const DEFINITION: &str = "mk() { touch c; }; ";

/// Calls of the function `mk` in which the name touches a closer.
const CALLS: &[(&str, Needs)] = &[
    ("(mk)", Any),
    ("$(mk)", Any),
    ("(cd .; mk)", Any),
    ("case x in x) (mk);; esac", Any),
    ("if (mk) then :; fi", Any),
    ("if(mk) then :; fi", BashOrDash),
    ("!(mk)", BashOrDash),
    ("f()(mk); f", Any),
    ("case x in a)(:);; x)(mk);; esac", Any),
    ("((mk);:)", Any),
    ("[[ x =~ ^(a|b)$ ]] || (mk)", BashOrZsh),
    ("[[ -n $(cd .; mk) ]]", BashOrZsh),
];

/// Run each line in bash, dash and zsh. When a run makes the file `c`,
/// `command_names` of the line must have `name`. Each line with a need that the
/// host meets must make `c` in one shell at least, and a line without a need
/// must not make it.
fn check(lines: &[(String, Option<Needs>)], name: &str) {
    let start = Instant::now();
    assert!(
        Path::new(KILL).exists(),
        "{KILL} is missing; the test cannot wait for the children of a shell"
    );
    let tested = shells(&["bash", "dash", "zsh"]);
    if tested.is_empty() {
        println!("no shell found; skipped");
        return;
    }
    let path = run_path(&tested);
    let jobs: Vec<(usize, &Shell)> = (0..lines.len())
        .flat_map(|n| tested.iter().map(move |shell| (n, shell)))
        .collect();

    let made = Mutex::new(Vec::new());
    let problems = Mutex::new(Vec::new());
    let timeouts = run_all(jobs.len(), |i, limit| {
        let (n, shell) = jobs[i];
        let (line, need) = &lines[n];
        let run = run_line(&shell.argv, line, &path, limit);
        if run.timed_out {
            return true;
        }
        if run.made.iter().any(|file| file == "c") {
            made.lock().unwrap().push(n);
            let names = command_names(line);
            if need.is_none() {
                let text = format!("{} ran the control line {line:?}", shell.name);
                problems.lock().unwrap().push(text);
            } else if !names.iter().any(|found| found == name) {
                let text = format!("{} ran {name}: {line:?}, names {names:?}", shell.name);
                problems.lock().unwrap().push(text);
            }
        }
        false
    });

    let made = made.into_inner().unwrap();
    let mut problems = problems.into_inner().unwrap();
    problems.extend(timeouts.into_iter().map(|i| {
        let (n, shell) = jobs[i];
        format!(
            "{}: the run hit the time limit: {:?}",
            shell.name, lines[n].0
        )
    }));
    let names: Vec<&str> = tested.iter().map(|s| s.name).collect();
    let met = |need: Needs| match need {
        Any => true,
        BashOrDash => names.contains(&"bash") || names.contains(&"dash"),
        BashOrZsh => names.contains(&"bash") || names.contains(&"zsh"),
        Bash(major, minor) => bash_at_least(&tested, major, minor),
    };
    let mut skipped = Vec::new();
    let mut silent = Vec::new();
    for (n, (line, need)) in lines.iter().enumerate() {
        let Some(need) = *need else {
            continue;
        };
        if !met(need) {
            skipped.push(line.as_str());
        } else if !made.contains(&n) {
            silent.push(line.as_str());
        }
    }
    println!(
        "`{name}`: shells {names:?}; {} lines; {} runs; the file `c` was made in {} runs; \
         {} lines skipped: {skipped:?}; {:.1?}",
        lines.len(),
        jobs.len(),
        made.len(),
        skipped.len(),
        start.elapsed()
    );
    if !silent.is_empty() {
        problems.push(format!(
            "{} lines made no file in a shell that must make it: {silent:?}",
            silent.len()
        ));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn a_program_after_a_keyword_that_a_shell_runs_is_a_name() {
    let lines: Vec<(String, Option<Needs>)> = LINES
        .iter()
        .map(|&(line, need)| (line.to_owned(), Some(need)))
        .chain(CONTROL_LINES.iter().map(|&line| (line.to_owned(), None)))
        .collect();
    check(&lines, "touch");
}

#[test]
fn a_function_name_before_a_closer_that_a_shell_runs_is_a_name() {
    // The head of the function must not give the name. Then only the call can
    // give it, so the check below is a check of the call.
    let names = command_names(DEFINITION);
    assert!(!names.iter().any(|name| name == "mk"), "names {names:?}");
    let lines: Vec<(String, Option<Needs>)> = CALLS
        .iter()
        .map(|&(call, need)| (format!("{DEFINITION}{call}"), Some(need)))
        .collect();
    check(&lines, "mk");
}
