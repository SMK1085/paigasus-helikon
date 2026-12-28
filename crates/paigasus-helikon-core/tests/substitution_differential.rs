//! Differential test of the substitutions against real shells (SMA-1035).
//!
//! Each line has the command `touch c` in a substitution, or in a text that only
//! looks like one. When a run makes the file `c`, the shell ran `touch`. There
//! are three classes of lines:
//!
//! - [`LINES`]: `command_names` must have `touch`. Each line must also make `c`
//!   in one shell at least, when the host meets its need. Thus a line that no
//!   shell reads as this test expects makes the test fail.
//! - [`CONTROL_LINES`]: no run may make `c`, and `command_names` must not have
//!   `touch`. These lines have a word before the opener, because a line that
//!   starts with one matches without the substitutions too.
//! - [`LIMIT_LINES`]: a named limit. A line makes `c` as in [`LINES`], and
//!   `command_names` still misses `touch`.
//!
//! The test runs the first `bash`, `dash` and `zsh` on the `PATH`. Each need is
//! true for bash 3.2 and bash 5 on the hosts of the CI. A shell that is missing
//! skips the lines that only it runs.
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
use shell_run::{
    bash_at_least, dash_reads_dollar_quotes, run_all, run_line, run_path, shells, Shell, KILL,
};

/// What the host needs so that one shell at least must run the command of a
/// line. A line can run in more shells than its need names.
#[derive(Clone, Copy)]
enum Needs {
    /// The host has one of the shells.
    Any,
    /// The host has bash or zsh.
    BashOrZsh,
    /// The host has zsh or dash. No version of bash runs the line, or only some
    /// versions do. So a host with only bash does not meet this need.
    ZshOrDash,
    /// The host has zsh.
    Zsh,
    /// The host has a dash that does not read `$'…'` as a quote. This depends
    /// on the version. No other shell runs the line.
    DashWithoutDollarQuotes,
    /// The first `bash` on the `PATH` has at least this version (major, minor).
    Bash(u32, u32),
}

use Needs::{Any, Bash, BashOrZsh, DashWithoutDollarQuotes, Zsh, ZshOrDash};

const LINES: &[(&str, Needs)] = &[
    // The lines of the first table in the design, in its order.
    ("echo $(touch c)", Any),
    ("X=$(touch c)", Any),
    (">f $(touch c)", Any),
    ("nohup $(touch c)", Any),
    ("echo `touch c`", Any),
    ("X=`touch c`", Any),
    (">f `touch c`", Any),
    ("nohup `touch c`", Any),
    ("echo \"$(touch c)\"", Any),
    ("\"$(touch c)\"", Any),
    ("echo \"a $(echo \"$(touch c)\")\"", Any),
    ("echo ${x:-$(touch c)}", Any),
    ("echo $((1+$(touch c)))", Any),
    ("echo a#$(touch c)", Any),
    ("echo \"${x:-'$(touch c)'}\"", Any),
    ("cat <<E\n$(touch c)\nE", Any),
    ("cat <<E\n`touch c`\nE", Any),
    ("cat <(touch c)", BashOrZsh),
    ("A=($(touch c))", BashOrZsh),
    ("echo $((touch c); echo 1)", BashOrZsh),
    ("echo $((touch c) )", BashOrZsh),
    ("X=$(case a in a) :;; esac; touch c)", ZshOrDash),
    ("X=$(echo ${x%)}; touch c)", ZshOrDash),
    ("echo $(cat <<'E')\n$(touch c)\nE", ZshOrDash),
    ("echo $'a\\'b' $(touch c)", BashOrZsh),
    ("echo $'a\\' $(touch c)", DashWithoutDollarQuotes),
    ("echo \"$(cat <<'E'\nx\nE)\"; X=\"$(touch c)\"", Bash(3, 0)),
    ("echo \"${x:-'}\"'$(touch c)}\"", Bash(3, 0)),
    ("echo \"${x:-it's}\" $(touch c)", ZshOrDash),
    ("echo $(( '$(touch c)' ))", Any),
    ("cat <<E\n${x:-'$(touch c)'}\nE", Any),
    ("echo \"${x/a/'$(touch c)'}\"", Zsh),
    ("echo $((cat <(touch c)); echo 1)", BashOrZsh),
    ("((cat <(touch c)); echo 1)", BashOrZsh),
    (
        "X=\"$(for ((i=1;i<9;i=i<<1)); do\ntouch c\ndone)\"",
        BashOrZsh,
    ),
    ("echo ${x:->(touch c)}", Bash(3, 0)),
    // More forms of the family table.
    (
        "X=\"$(cat <<'EOF'\nfix\nEOF)\"; Y=\"$(touch c)\"",
        Bash(3, 0),
    ),
    ("cat <<'E' | (\nit's\nE\ncat); echo $(touch c)", Any),
    ("[[ x =~ (#|b) ]]; echo $(touch c)", Bash(3, 0)),
    ("a[x #y]=$(touch c)", Bash(3, 0)),
    ("X=$(case ac in (a|b)c) :;; esac; touch c)", Zsh),
    ("[[ x =~ x||#it's\n x ]]; echo $(touch c)", Zsh),
    ("[[ x -eq (#1) ]]; echo $(touch c)", Zsh),
    ("X=$(cat <<$'\\xc3'\né# $(touch c))", Bash(5, 3)),
    // The other forms of the goals.
    // Not with `cat`: on Linux it opens its own pipe for reading and waits.
    ("echo >(touch c)", BashOrZsh),
    ("echo x > >(touch c)", BashOrZsh),
    // The command comes after a substitution that has more than one line or command.
    ("X=`cat <<'E'\nx\nE` touch c", Any),
    ("X=`cat <<E\nx\nE` touch c", Any),
    ("X=`cat <<'E'\nit's\nE\n` touch c", Any),
    ("X=$(cat <<'E'\nit's\nE\n) touch c", Any),
    ("X=`echo a\necho b` touch c", Any),
    ("X=`echo a; echo b` touch c", Any),
    ("X=\"`echo a\necho b`\" touch c", Any),
    (">f`echo a; echo b` touch c", Any),
    ("X=`cat <<'E'\nx\nE` nohup touch c", Any),
    ("echo $(X=`cat <<'E'\nx\nE` touch c)", Any),
    ("X=$(case a in a) echo f;; esac; echo g) touch c", ZshOrDash),
];

/// Lines in which `touch c` is only text. No run of them may make the file.
const CONTROL_LINES: &[&str] = &[
    "echo ${x:-'$(touch c)'}",
    "echo \"${x#'$(touch c)'}\"",
    "cat <<'E'\nx $(touch c)\nE",
    "cat <<\"E\"\nx $(touch c)\nE",
    "cat <<\\E\nx `touch c`\nE",
    "cat <<E''\nx $(touch c)\nE",
    "cat <<$'E'\nx $(touch c)\nE",
    "echo '$(touch c)'",
    "echo \\$(touch c)",
    "echo \"\\$(touch c)\"",
    "echo $((touch + c))",
    ": # $(touch c)",
    "echo \"<(touch c)\"",
    "echo `cat <<'E'\nx\nE` touch c",
    "echo `echo a; echo b` touch c",
];

/// Named limits. A shell runs `touch`, and `command_names` misses it.
const LIMIT_LINES: &[(&str, Needs)] = &[
    ("echo ${ touch c; }", Bash(5, 3)),
    ("cat =(touch c)", Zsh),
    ("echo x=(#$(touch c))", Zsh),
    ("X=\"$(bash <<E\ntouch c\nE\n)\"", Bash(3, 0)),
    ("echo \"$((echo 'a))' ); touch c)\"", BashOrZsh),
];

#[test]
fn a_program_in_a_substitution_that_a_shell_runs_is_a_name() {
    // The names do not depend on the shells of the host, so check them first.
    let has_touch = |line: &str| command_names(line).iter().any(|name| name == "touch");
    let mut wrong: Vec<String> = Vec::new();
    for &(line, _) in LINES {
        if !has_touch(line) {
            wrong.push(format!("no `touch` in the names: {line:?}"));
        }
    }
    let limits = LIMIT_LINES.iter().map(|&(line, _)| line);
    for line in CONTROL_LINES.iter().copied().chain(limits) {
        if has_touch(line) {
            wrong.push(format!("`touch` is in the names: {line:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    let lines: Vec<(&str, Option<Needs>)> = LINES
        .iter()
        .chain(LIMIT_LINES)
        .map(|&(line, need)| (line, Some(need)))
        .chain(CONTROL_LINES.iter().map(|&line| (line, None)))
        .collect();
    run_in_shells(&lines);
}

/// Run each line in bash, dash and zsh. Each line with a need that the host
/// meets must make the file `c` in one shell at least, and a line without a need
/// must not make it.
fn run_in_shells(lines: &[(&str, Option<Needs>)]) {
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
        let (line, need) = lines[n];
        let run = run_line(&shell.argv, line, &path, limit);
        if run.timed_out {
            return true;
        }
        if run.made.iter().any(|file| file == "c") {
            made.lock().unwrap().push(n);
            if need.is_none() {
                let text = format!("{} ran the control line {line:?}", shell.name);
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
    let has = |name| names.contains(&name);
    let dollar_quotes_in_dash = dash_reads_dollar_quotes(&tested);
    let met = |need: Needs| match need {
        Any => true,
        BashOrZsh => has("bash") || has("zsh"),
        ZshOrDash => has("zsh") || has("dash"),
        Zsh => has("zsh"),
        DashWithoutDollarQuotes => has("dash") && !dollar_quotes_in_dash,
        Bash(major, minor) => bash_at_least(&tested, major, minor),
    };
    let mut skipped = Vec::new();
    let mut silent = Vec::new();
    for (n, &(line, need)) in lines.iter().enumerate() {
        let Some(need) = need else {
            continue;
        };
        if !met(need) {
            skipped.push(line);
        } else if !made.contains(&n) {
            silent.push(line);
        }
    }
    println!(
        "shells {names:?}; {} lines; {} runs; the file `c` was made in {} runs; \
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
