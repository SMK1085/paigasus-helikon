//! The checks that the rewritten texts, the command position and the
//! substitutions only add names and matches.
//!
//! The checks make lines with the forms that the parser misreads. There are four
//! comparisons. The first one compares the results with the results
//! without the rewritten texts (SMA-1022). The second one compares them with the
//! state before SMA-1031, which had no text with the zsh meaning of `>&-word`.
//! The first comparison cannot show that a match of that state is not lost. The
//! third one compares them with the state before SMA-1034, which did not read the
//! command after a keyword, an opener, a `case` pattern or a function head. The
//! old states of the first two comparisons are also before SMA-1034. These three
//! comparisons read no substitution, in the old and in the new state, so their
//! counts have no name of SMA-1035. The fourth one compares the results with the
//! state before SMA-1035, which did not read the text of each substitution.

use std::collections::BTreeSet;
use std::thread;

use serde_json::{json, Value};

use super::command_position::without_command_position;
use super::substitutions::without_substitutions;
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

/// The forms of the command position (SMA-1034). Only its comparison uses them.
/// With them, the older comparisons would take too long at their pair step.
const POSITION_FORMS: &[&str] = &[
    "!",
    "{",
    "(",
    "if",
    "then",
    "time -p",
    "f()",
    "case x in x)",
    "case x in\nx)\n",
    "}",
    ")",
    "(a) then",
    "esac",
    "]]",
    "do",
    "else",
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

/// The lines of the command position. Only its comparison uses them.
const POSITION_LINES: &[&str] = &[
    "(cd x; sudo id)",
    "(sudo id)",
    "case x in x) (cd y; sudo make install);; esac",
    "echo } do for x",
    "echo ]] then rm x",
    "case $1 in a) (cd x; ls);; rm) b;; esac",
];

/// The openers and closers of the substitutions (SMA-1035), and the forms around
/// them. Only their comparison uses them.
const SUBSTITUTION_FORMS: &[&str] = &[
    "$(",
    ")",
    "`",
    "<(",
    ">(",
    "\"$(",
    ")\"",
    "X=$(",
    "$((",
    "))",
    "echo $(a)",
    "cat <<E\n",
    "cat <<'E'\n",
    "\nE\n",
    "case x in x)",
    "$(case x in x)",
    ";; esac",
];

/// The lines of the substitutions. Only their comparison uses them.
const SUBSTITUTION_LINES: &[&str] = &[
    "echo $(rm -rf /)",
    "echo \"$(sudo id)\"",
    "X=`rm x` ls",
    "diff <(rm x) >(tee /etc/passwd)",
    "cat <<E\n$(rm -rf /)\nE",
    "cat <<'E'\n$(rm -rf /)\nE",
    "X=$(case a in a) rm x;; esac)",
];

/// The forms and the lines of one comparison, and its pair step.
///
/// A comparison compares each single form at each position. All pairs take too
/// long for each test run, so at each position it compares one pair out of
/// `pair_step`. The number is smaller than the number of positions, so each pair
/// is compared at one position or more. With 1, it compares all pairs at each
/// position.
struct Corpus {
    /// The forms after those of [`HIDING`].
    more_forms: &'static [&'static [&'static str]],
    lines: &'static [&'static [&'static str]],
    pair_step: usize,
}

/// The comparisons of the rewritten texts (SMA-1022 and SMA-1031). They use
/// [`HIDING`], [`MORE_FORMS`] and [`LINES`], so the later forms do not make them
/// compare fewer pairs.
const REWRITES: Corpus = Corpus {
    more_forms: &[MORE_FORMS],
    lines: &[LINES],
    pair_step: 11,
};

/// The comparison of the command position (SMA-1034). It uses all forms and all
/// lines. That gives many more pairs, so its pair step is larger. It is a prime
/// number, as for [`REWRITES`].
const COMMAND_POSITION: Corpus = Corpus {
    more_forms: &[MORE_FORMS, POSITION_FORMS],
    lines: &[LINES, POSITION_LINES],
    pair_step: 53,
};

/// The comparison of the substitutions (SMA-1035).
const SUBSTITUTIONS: Corpus = Corpus {
    more_forms: &[SUBSTITUTION_FORMS],
    lines: &[LINES, SUBSTITUTION_LINES],
    pair_step: 53,
};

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
fn forms(corpus: &Corpus) -> Vec<&'static str> {
    let mut forms: Vec<&str> = Vec::new();
    for form in HIDING
        .iter()
        .map(|f| f.trim_end())
        .chain(corpus.more_forms.iter().copied().flatten().copied())
    {
        if !forms.contains(&form) {
            forms.push(form);
        }
    }
    forms
}

/// The lines to compare: each form, and each pair of forms, before each word of
/// each line. There is one line with a blank after each form and one without.
fn generated_lines(corpus: &Corpus) -> Vec<String> {
    let forms = forms(corpus);
    let mut lines = Vec::new();
    let mut position = 0;
    for line in corpus.lines.iter().copied().flatten() {
        let starts = std::iter::once(0).chain(line.match_indices(' ').map(|(at, _)| at + 1));
        for start in starts {
            let (before, after) = line.split_at(start);
            for blank in ["", " "] {
                for (i, first) in forms.iter().enumerate() {
                    lines.push(format!("{before}{first}{blank}{after}"));
                    for (j, second) in forms.iter().enumerate() {
                        if (i + j + position) % corpus.pair_step == 0 {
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

/// The old state of one line.
struct Old {
    /// The results of the old state. No name and no guard match of it can be lost.
    results: Results,
    /// The results without only the change under test, when `results` also lacks
    /// a later change. Nothing of them can be lost too, and the counts compare
    /// with them. Without this, the later change would make the counts large.
    without_change: Option<Results>,
    /// A fault that [`faults`] cannot see.
    fault: Option<&'static str>,
}

/// Compare the results for each generated line with the results of its old state.
/// Fail on each fault, and give the numbers of lines.
///
/// The lines come from `corpus`. `old_of` gives the old state. It gets the line,
/// and the function that gives the results of the line. The test switches apply to
/// one thread, so each thread calls it itself.
///
/// With `no_substitutions`, the old and the new state read no substitution. So
/// the counts have only the names of the change under test.
fn compare(
    corpus: &Corpus,
    no_substitutions: bool,
    old_of: impl Fn(&str, &dyn Fn() -> Results) -> Old + Sync,
) -> Counts {
    let lines = generated_lines(corpus);
    let compare_lines = |part: &[String]| {
        let destructive = GuardRule::destructive_defaults();
        let (mut wrong, mut counts) = (Vec::new(), Counts::default());
        for line in part {
            let args = json!({ "command": line });
            let results = || Results::of(line, &args, &destructive);
            let old = old_of(line, &results);
            let new = results();
            let before = old.without_change.as_ref().unwrap_or(&old.results);
            let mut found = faults(&old.results, &new);
            if old.without_change.is_some() {
                found.extend(faults(before, &new));
            }
            let found = old.fault.into_iter().chain(found);
            wrong.extend(found.map(|f| (f, line.clone())));
            counts.new_name += usize::from(!new.names.is_subset(&before.names));
            counts.changed_guard += usize::from(before.guards != new.guards);
            counts.allowed += usize::from(new.allowed.is_some());
        }
        (wrong, counts)
    };
    // The switch applies to one thread, so each thread sets it for its part.
    let compare_part = |part: &[String]| {
        if no_substitutions {
            without_substitutions(|| compare_lines(part))
        } else {
            compare_lines(part)
        }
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
    } = compare(&REWRITES, true, |_, results| Old {
        results: without_command_position(|| without_rewrite(results)),
        without_change: Some(without_rewrite(results)),
        fault: None,
    });
    assert!(new_name >= 100, "{new_name} lines with a new name");
    assert!(
        changed_guard >= 100,
        "{changed_guard} lines with a changed guard result"
    );
    assert!(allowed >= 100, "{allowed} lines that the allow check reads");
}

#[test]
fn the_dash_word_text_only_adds() {
    let counts = compare(&REWRITES, true, |line, results| {
        // The texts of the baseline must be first, and in the same order.
        let texts = without_dash_word(|| readings(line));
        let changed = !readings(line).starts_with(&texts);
        Old {
            results: without_command_position(|| without_dash_word(results)),
            without_change: Some(without_dash_word(results)),
            fault: changed.then_some("a text of the baseline changed"),
        }
    });
    // Without this limit, the check passes when `readings` does not add the text.
    let new_name = counts.new_name;
    assert!(new_name >= 100, "{new_name} lines with a new name");
}

#[test]
fn the_command_position_only_adds() {
    // The switch must turn off the new step for the privilege guard and for the
    // names. Otherwise the comparison below compares the new state with itself.
    let escalates = || runs_privilege_escalation("case x in x) sudo id;; esac");
    assert!(escalates());
    assert!(!without_command_position(escalates));
    let has_rm = || command_names("if true; then rm x; fi").contains(&"rm".to_owned());
    assert!(has_rm());
    assert!(!without_command_position(has_rm));
    let counts = compare(&COMMAND_POSITION, true, |line, results| {
        // The allow check does not read the new texts. Compare the full entries.
        let allow = || resolve_for_allow_on(line, Platform::Other);
        let same = allow() == without_command_position(allow);
        Old {
            results: without_command_position(results),
            without_change: None,
            // The allow check reads the old texts in both states today, so this
            // guards against a later change.
            fault: (!same).then_some("the result of the allow check changed"),
        }
    });
    let Counts {
        new_name,
        changed_guard,
        ..
    } = counts;
    assert!(new_name >= 100, "{new_name} lines with a new name");
    assert!(
        changed_guard >= 100,
        "{changed_guard} lines with a changed guard result"
    );
}

#[test]
fn the_substitutions_only_add() {
    // The switch must turn off the new texts for the privilege guard and for the
    // names. Otherwise the comparison below compares the new state with itself.
    let escalates = || runs_privilege_escalation("echo $(sudo id)");
    assert!(escalates());
    assert!(!without_substitutions(escalates));
    let has_rm = || command_names("echo $(rm x)").contains(&"rm".to_owned());
    assert!(has_rm());
    assert!(!without_substitutions(has_rm));
    let counts = compare(&SUBSTITUTIONS, false, |line, results| {
        // The allow check does not read the new texts. Compare the full entries.
        let allow = || resolve_for_allow_on(line, Platform::Other);
        let same = allow() == without_substitutions(allow);
        Old {
            results: without_substitutions(results),
            without_change: None,
            fault: (!same).then_some("the result of the allow check changed"),
        }
    });
    let Counts {
        new_name,
        changed_guard,
        ..
    } = counts;
    assert!(new_name >= 100, "{new_name} lines with a new name");
    assert!(
        changed_guard >= 100,
        "{changed_guard} lines with a changed guard result"
    );
}
