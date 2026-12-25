//! The checks that the rewritten texts only add names and matches.
//!
//! The checks make lines with the forms that the parser misreads. There are two
//! comparisons for each line. The first one compares the results with the results
//! without the rewritten texts (SMA-1022). The second one compares them with the
//! state before SMA-1031, which had no text with the zsh meaning of `>&-word`.
//! The first comparison cannot show that a match of that state is not lost.

use std::collections::BTreeSet;
use std::thread;

use serde_json::{json, Value};

use super::{
    command_names, readings, resolve_for_allow_on, runs_privilege_escalation, without_dash_word,
    without_rewrite, Platform, HIDING,
};
use crate::permission::GuardRule;

/// Forms that are not in [`HIDING`]: other substitutions, and texts that open a
/// level and do not close it.
const MORE_FORMS: &[&str] = &[
    "$(a b)",
    "\"$(a \"b\")\"",
    "${x}",
    "`a b`",
    "{fd}",
    "a[",
    "$(",
    "# it's",
    "\\",
    "'",
    "\"",
    ">&-ls",
];

const LINES: &[&str] = &[
    "rm -rf /",
    "sudo -u root rm x",
    "env A=b git status",
    "bash -c 'rm -rf /'",
    "echo a | tee /etc/passwd",
    "ls &>f rm x",
    "cat <<E\nrm x\nE",
    "timeout 5 ls",
    "git log; echo x > .env",
    "(cd x; rm -rf /)2>&1",
];

/// The check compares each single form at each position. All pairs take too long
/// for each test run, so at each position it compares one pair out of this number.
/// The number is smaller than the number of positions, so each pair is compared at
/// one position or more. With 1, the check compares all pairs at each position.
const PAIR_STEP: usize = 11;

/// The results that the check compares.
struct Results {
    names: BTreeSet<String>,
    /// The match of each destructive guard, and then of the privilege guard.
    guards: Vec<bool>,
    /// The programs that the allow check gives.
    allowed: Option<Vec<String>>,
}

impl Results {
    fn of(line: &str, args: &Value, destructive: &[GuardRule]) -> Results {
        let guards = destructive.iter().map(|g| g.matches("Bash", args));
        Results {
            names: command_names(line).into_iter().collect(),
            guards: guards.chain([runs_privilege_escalation(line)]).collect(),
            allowed: resolve_for_allow_on(line, Platform::Other)
                .map(|commands| commands.into_iter().map(|c| c.program).collect()),
        }
    }

    /// The program for which an allow rule matches: the one program of all the
    /// entries.
    fn allow_rule(&self) -> Option<&String> {
        let programs = self.allowed.as_ref()?;
        let first = programs.first()?;
        programs.iter().all(|p| p == first).then_some(first)
    }
}

/// What the rewritten texts changed in a wrong way, from `old` to `new`.
fn faults(old: &Results, new: &Results) -> Vec<&'static str> {
    let mut faults = Vec::new();
    if !old.names.is_subset(&new.names) {
        faults.push("a name is lost");
    }
    if old
        .guards
        .iter()
        .zip(&new.guards)
        .any(|(old, new)| *old && !new)
    {
        faults.push("a guard match is lost");
    }
    if old.allowed.is_none() && new.allowed.is_some() {
        faults.push("the allow check reads a line that it refused");
    }
    if let (Some(old), Some(new)) = (&old.allowed, &new.allowed) {
        // An allow list needs each program, so a lost one could permit the line.
        if !old.iter().all(|program| new.contains(program)) {
            faults.push("a program of the allow check is lost");
        }
    }
    // The spec accepts a new match when the old list was empty, as for `>&-ls`.
    let was_empty = old.allowed.as_ref().is_some_and(Vec::is_empty);
    if new.allow_rule().is_some() && !was_empty && old.allow_rule() != new.allow_rule() {
        faults.push("an allow rule starts to match");
    }
    faults
}

/// Each form once, without the blank at its end.
fn forms() -> Vec<&'static str> {
    let mut forms: Vec<&str> = Vec::new();
    for form in HIDING
        .iter()
        .map(|f| f.trim_end())
        .chain(MORE_FORMS.iter().copied())
    {
        if !forms.contains(&form) {
            forms.push(form);
        }
    }
    forms
}

/// The lines to compare: each form, and each pair of forms, before each word of
/// each line. There is one line with a blank after each form and one without.
fn generated_lines() -> Vec<String> {
    let forms = forms();
    let mut lines = Vec::new();
    let mut position = 0;
    for line in LINES {
        let starts = std::iter::once(0).chain(line.match_indices(' ').map(|(at, _)| at + 1));
        for start in starts {
            let (before, after) = line.split_at(start);
            for blank in ["", " "] {
                for (i, first) in forms.iter().enumerate() {
                    lines.push(format!("{before}{first}{blank}{after}"));
                    for (j, second) in forms.iter().enumerate() {
                        if (i + j + position) % PAIR_STEP == 0 {
                            lines.push(format!("{before}{first}{blank}{second}{blank}{after}"));
                        }
                    }
                }
            }
            position += 1;
        }
    }
    lines
}

/// The numbers of lines that show that the check does work.
#[derive(Default)]
struct Counts {
    /// The lines with a new name.
    new_name: usize,
    /// The lines for which the result of a guard changes.
    changed_guard: usize,
    /// The lines that the allow check reads with all texts.
    allowed: usize,
}

/// Compare the results for each generated line with the results of its old state.
/// Fail on each fault, and give the numbers of lines.
///
/// `old_of` gives the results of the old state, and a fault that [`faults`] cannot
/// see. It gets the line, and the function that gives the results of the line. The
/// test switches apply to one thread, so each thread calls it itself.
fn compare(
    old_of: impl Fn(&str, &dyn Fn() -> Results) -> (Results, Option<&'static str>) + Sync,
) -> Counts {
    let lines = generated_lines();
    let compare_part = |part: &[String]| {
        let destructive = GuardRule::destructive_defaults();
        let (mut wrong, mut counts) = (Vec::new(), Counts::default());
        for line in part {
            let args = json!({ "command": line });
            let results = || Results::of(line, &args, &destructive);
            let (old, fault) = old_of(line, &results);
            let new = results();
            let found = fault.into_iter().chain(faults(&old, &new));
            wrong.extend(found.map(|f| (f, line.clone())));
            counts.new_name += usize::from(!new.names.is_subset(&old.names));
            counts.changed_guard += usize::from(old.guards != new.guards);
            counts.allowed += usize::from(new.allowed.is_some());
        }
        (wrong, counts)
    };
    let threads = thread::available_parallelism().map_or(1, usize::from);
    let (mut wrong, mut total) = (Vec::new(), Counts::default());
    thread::scope(|scope| {
        let parts: Vec<_> = lines
            .chunks(lines.len().div_ceil(threads))
            .map(|part| scope.spawn(|| compare_part(part)))
            .collect();
        for part in parts {
            let (faults, counts) = part.join().unwrap();
            wrong.extend(faults);
            total.new_name += counts.new_name;
            total.changed_guard += counts.changed_guard;
            total.allowed += counts.allowed;
        }
    });
    println!(
        "{} lines, {} with a new name, {} with a changed guard result, \
         {} that the allow check reads",
        lines.len(),
        total.new_name,
        total.changed_guard,
        total.allowed
    );
    assert!(
        wrong.is_empty(),
        "{} faults, the first are: {:#?}",
        wrong.len(),
        &wrong[..wrong.len().min(20)]
    );
    assert!(lines.len() > 1_000, "{} lines", lines.len());
    total
}

#[test]
fn the_rewrite_only_adds() {
    let Counts {
        new_name,
        changed_guard,
        allowed,
    } = compare(|_, results| (without_rewrite(results), None));
    assert!(new_name >= 100, "{new_name} lines with a new name");
    assert!(
        changed_guard >= 100,
        "{changed_guard} lines with a changed guard result"
    );
    assert!(allowed >= 100, "{allowed} lines that the allow check reads");
}

#[test]
fn the_dash_word_text_only_adds() {
    let counts = compare(|line, results| {
        // The texts of the baseline must be first, and in the same order.
        let texts = without_dash_word(|| readings(line));
        let changed = !readings(line).starts_with(&texts);
        let fault = changed.then_some("a text of the baseline changed");
        (without_dash_word(results), fault)
    });
    // Without this limit, the check passes when `readings` does not add the text.
    let new_name = counts.new_name;
    assert!(new_name >= 100, "{new_name} lines with a new name");
}
