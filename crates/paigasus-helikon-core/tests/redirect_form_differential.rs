//! Differential test of the redirect, assignment and substitution forms against
//! real shells (SMA-1022, SMA-1031).
//!
//! Each line puts one form before the command `touch c`. More lines put `>&-ls`
//! directly before or after the form, because zsh writes to the file `-ls` there
//! and runs the next word (SMA-1031). When the run makes the file `c`, the shell
//! ran `touch`, so `command_names` must have `touch`. Each line with a need must
//! also make `c` in one shell at least, when the host meets its need. With the
//! need `ZSH`, zsh itself must make `c`, because another shell does not show the
//! zsh meaning. Thus a form that no shell reads as its comment says makes the
//! test fail.
//!
//! Each file that a line names is relative, so each run writes in its own
//! temporary directory.

#![cfg(unix)]

#[path = "common/shell_run.rs"]
mod shell_run;

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Instant;

use paigasus_helikon_core::command_match::command_names;
use shell_run::{find_on_path, run_all, run_line, run_path, shells, Shell, KILL};

/// What the host needs so that one shell at least must run the command of a
/// form. With `ZSH`, zsh itself must run it. A form can run in more shells than
/// its need names.
#[derive(Clone, Copy)]
enum Needs {
    /// The host has one of the shells.
    Any,
    /// The host has this shell.
    Shell(&'static str),
    /// The host has bash or zsh.
    BashOrZsh,
    /// The first `bash` on the `PATH` has at least this version (major, minor).
    Bash(u32, u32),
    /// The host has this program.
    Program(&'static str),
}

use Needs::{Any, Bash, BashOrZsh, Program};

const BASH: Needs = Needs::Shell("bash");
const ZSH: Needs = Needs::Shell("zsh");

/// The forms that hide the command after them from a parser. This list and
/// `HIDING` in `src/command_match/redirect_rewrite.rs` must have the same forms.
/// An integration test cannot see `HIDING`, so this is a copy with needs.
///
/// Two forms do not hide the command: `<"$(echo "f")" ` and `X=$((1 << 2)) `. The
/// parser always found the command after them. They are regression cases.
///
/// One form is not the same text. `HIDING` has `env $(a)$(b) `, which starts the
/// programs `a` and `b` of the host. Here the two substitutions use `echo`.
const FORMS: &[(&str, Needs)] = &[
    ("<&1 ", Any),
    ("<& 1 ", Any),
    ("0<&0 ", Any),
    ("<&$fd ", Any),
    ("<&- ", Any),
    ("<&-", BASH),
    ("<& -", BASH),
    (">&-", BASH),
    ("2>&-", BASH),
    (">& -", BASH),
    ("{fd}<f ", Bash(4, 1)),
    ("{fd}>f ", Bash(4, 1)),
    ("{fd}<&0 ", Bash(4, 1)),
    ("{fd}<<<x ", Bash(4, 1)),
    ("{a[0]}<f ", Bash(4, 3)),
    ("<$(echo f) ", Any),
    ("<`echo f` ", Any),
    ("<\"$(echo \"f\")\" ", Any),
    (">\"$(echo \"a b\")\" ", Any),
    ("<&$((0 + 0)) ", Any),
    ("< <(echo a b) ", BashOrZsh),
    ("<<<$(echo a b) ", BashOrZsh),
    ("<${x:-f } ", BASH),
    ("X=$(echo a b) ", Any),
    ("X=\"$(echo \"a b\")\" ", Any),
    ("X=$((1 + 2)) ", Any),
    ("X=$((1 << 2)) ", Any),
    ("X=$[1 + 2] ", BashOrZsh),
    ("X=<(echo a b) ", BashOrZsh),
    ("X=(a b) ", BashOrZsh),
    ("timeout $(echo 5) ", Program("timeout")),
    ("env $(echo A=b) ", Any),
    ("env $(echo A=b)$(echo c) ", Any),
    ("X+=1 ", BashOrZsh),
    ("a[1]=x ", BashOrZsh),
    ("a[1 + 1]=x ", BASH),
    ("a[(1 + 1)]=x ", BASH),
    ("<<- E ", Any),
    (">! f ", ZSH),
    (">>! f ", ZSH),
    ("&>! f ", ZSH),
    (">&|f ", ZSH),
    (">>& f ", ZSH),
    (">>&! f ", ZSH),
    (">>&| f ", ZSH),
    ("< =(echo a b) ", ZSH),
];

/// The whole line for `form`, with `before` and `after` around it. The file `f`
/// exists for the forms that read it.
fn line(form: &str, before: &str, after: &str) -> String {
    let (setup, end) = match form {
        "<&$fd " => ("fd=0; ", ""),
        "<<- E " => ("", "\nE"),
        _ => ("", ""),
    };
    format!(": > f; {setup}{before}{form}{after}touch c{end}")
}

/// Lines that are not a form before a command. Each line needs one of the shells
/// that its need names.
const MORE_LINES: &[(&str, Needs)] = &[
    // A here-document in a quoted substitution, and then a form.
    ("echo \"$(cat <<'E'\nfine\nE\n)\"; <&0 touch c", Any),
    // In bash and dash, the `!` is the file. In zsh, `touch` is the file.
    (": > f; <&0 >! touch c", Any),
    // The variable gives an assignment.
    ("VARS=A=b; env $VARS touch c", Any),
    // Another form makes the source text wrong, so only a rewritten text can give
    // the zsh meaning of `>&-ls`.
    ("<&1 >&-ls touch c", ZSH),
    ("X=$(echo a b) >&-ls touch c", ZSH),
    (">! ls >&-ls touch c", ZSH),
];

/// Each line, with the needs that the host must all meet so that the line must
/// make the file. When one of the needs is `ZSH`, zsh must make it. A line without
/// needs does not have to make it.
fn all_lines() -> Vec<(String, Option<[Needs; 2]>)> {
    let mut lines = Vec::new();
    for &(form, need) in FORMS {
        lines.push((line(form, "", ""), Some([need, Any])));
    }
    for &(form, need) in FORMS {
        // Only zsh runs `touch` with `>&-ls`. It does not read the forms of bash.
        let pair_need = (!matches!(need, Needs::Shell("bash") | Bash(..))).then_some([need, ZSH]);
        lines.push((line(form, "", ">&-ls "), pair_need));
        lines.push((line(form, ">&-ls ", ""), pair_need));
    }
    for &(more, need) in MORE_LINES {
        lines.push((more.to_owned(), Some([need, Any])));
    }
    lines
}

/// Whether the first `bash` on the `PATH` has at least version `major.minor`.
fn bash_at_least(tested: &[Shell], major: u32, minor: u32) -> bool {
    let test = format!(
        "(( BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= {} ))",
        major * 100 + minor
    );
    tested
        .iter()
        .find(|s| s.name == "bash")
        .is_some_and(|bash| {
            Command::new(&bash.argv[0])
                .args(["-c", &test])
                .stdin(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
}

#[test]
fn a_program_that_a_shell_runs_is_a_name() {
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
    let mut path = run_path(&tested);
    // `timeout` can be in a directory without a shell.
    if let Some(timeout) = find_on_path("timeout") {
        if let Some(dir) = timeout.parent() {
            path = format!("{path}:{}", dir.display());
        }
    }

    let lines = all_lines();
    let jobs: Vec<(usize, &Shell)> = (0..lines.len())
        .flat_map(|n| tested.iter().map(move |shell| (n, shell)))
        .collect();

    let made = Mutex::new(Vec::new());
    let problems = Mutex::new(Vec::new());
    let timeouts = run_all(jobs.len(), |i, limit| {
        let (n, shell) = jobs[i];
        let line = &lines[n].0;
        let run = run_line(&shell.argv, line, &path, limit);
        if run.timed_out {
            return true;
        }
        if run.made.iter().any(|name| name == "c") {
            made.lock().unwrap().push((n, shell.name));
            let names = command_names(line);
            if !names.iter().any(|name| name == "touch") {
                let text = format!("{} ran touch: {line:?}, names {names:?}", shell.name);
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
        Needs::Shell(shell) => names.contains(&shell),
        BashOrZsh => names.contains(&"bash") || names.contains(&"zsh"),
        Bash(major, minor) => bash_at_least(&tested, major, minor),
        Program(program) => find_on_path(program).is_some(),
    };
    let mut skipped = Vec::new();
    let mut silent = Vec::new();
    for (n, (line, needs)) in lines.iter().enumerate() {
        let Some(needs) = needs else {
            continue;
        };
        if !needs.iter().all(|&need| met(need)) {
            skipped.push(line.as_str());
            continue;
        }
        let needs_zsh = needs.iter().any(|need| matches!(need, Needs::Shell("zsh")));
        if !made
            .iter()
            .any(|&(m, shell)| m == n && (!needs_zsh || shell == "zsh"))
        {
            silent.push(line.as_str());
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
