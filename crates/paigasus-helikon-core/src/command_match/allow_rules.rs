//! The rules of the allow check that read the words of a segment.
//!
//! [`super::unread_scan`] reads the bytes of a text. It does not know the
//! position of a word. The rules here read the segments that the parser makes,
//! in each reading of the text. One rule, for the network paths of bash, reads
//! the text of each command without its quotes. A rule can only refuse a line.
//! A false hit only makes a line ask.

use std::collections::HashSet;

use super::cmd_exe::is_git_dir;
use super::{
    c_payload, is_env_assignment, segment_readings, without_quote_chars, Platform, SegmentReading,
    MAX_REENTRY_DEPTH,
};

/// The variables that a line can set. They do not change which program runs and
/// they do not make a program run another one.
const SAFE_NAMES: &[&str] = &[
    "LANG",
    "LC_ALL",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
    "TZ",
    "NO_COLOR",
    "FORCE_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "COLORTERM",
    "CARGO_TERM_COLOR",
    "CI",
    "RUST_BACKTRACE",
    "RUST_LOG",
    "SOURCE_DATE_EPOCH",
    "PYTHONUNBUFFERED",
    "PYTHONDONTWRITEBYTECODE",
];

/// The programs that run a command from their arguments (SMA-1004), and each
/// shell except `bash`, `sh` and `dash`.
const RUNNERS: &[&str] = &[
    "xargs",
    "parallel",
    "watch",
    "entr",
    "script",
    "expect",
    "flock",
    "setsid",
    "chroot",
    "unshare",
    "nsenter",
    "ionice",
    "taskset",
    "chrt",
    "setarch",
    "strace",
    "ltrace",
    "caffeinate",
    "systemd-run",
    "start-stop-daemon",
    "at",
    "batch",
    "crontab",
    "ssh",
    "gxargs",
    // Homebrew installs the GNU tools with a `g` before the name.
    "gtimeout",
    "gnice",
    "genv",
    "gnohup",
    "gstdbuf",
    "gchroot",
    "gtime",
    "sg",
    "arch",
    "prlimit",
    "setpriv",
    "numactl",
    "tmux",
    "screen",
    "fakeroot",
    "su",
    "pkexec",
    "run0",
    "runuser",
    "busybox",
    "toybox",
    "zsh",
    "ksh",
    "mksh",
    "ash",
    "rbash",
    "csh",
    "tcsh",
    "fish",
    "pwsh",
    "powershell",
];

/// The programs that are a hit when one of them is a program of the line
/// (SMA-1015). As a wrapper, as in `sudo rm x`, `sudo` is no hit.
///
/// `sudo` or `doas` as a program has no command that the check can read, as in
/// `sudo -s`: the shell that it starts reads stdin or a startup file. `unset`
/// can remove `SHLVL`, and then `bash -c` can read a startup file.
const REFUSED_PROGRAMS: &[&str] = &["sudo", "doas", "unset"];

/// The global options of `git` that have no value. `--bare` is not here, because
/// a bare repository has its configuration and its hooks outside `.git`.
const GIT_FLAGS: &[&str] = &[
    "-p",
    "-P",
    "--paginate",
    "--no-pager",
    "--literal-pathspecs",
    "--no-optional-locks",
    "--version",
    "--help",
];

/// The global options of `git` that have a value in the next word.
/// `--git-dir` and `--work-tree` are not here. Each of them selects the work
/// tree, so `git` can then write into `.git/hooks`.
const GIT_VALUE_OPTIONS: &[&str] = &["-C", "--namespace"];

/// The subcommands of `git` that the allow check permits. Each other word, such
/// as `config`, `bisect`, `submodule` or an alias, is a hit.
const GIT_SUBCOMMANDS: &[&str] = &[
    "add",
    "am",
    "apply",
    "blame",
    "branch",
    "cat-file",
    "checkout",
    "cherry-pick",
    "clean",
    "clone",
    "commit",
    "describe",
    "diff",
    "fetch",
    "grep",
    "init",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "merge",
    "merge-base",
    "mv",
    "name-rev",
    "pull",
    "push",
    "rebase",
    "reflog",
    "remote",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "shortlog",
    "show",
    "show-ref",
    "stash",
    "status",
    "switch",
    "tag",
    "worktree",
];

/// The long options of `git` that name a program or a file that can name one,
/// or that write a file, such as `.git/config`. `git` also reads each prefix of
/// such a name.
const GIT_RUNNER_OPTIONS: &[&str] = &[
    "--exec",
    "--config",
    "--template",
    "--upload-pack",
    "--receive-pack",
    "--open-files-in-pager",
    "--output",
];

/// One item of [`GIT_SHORT_RULES`].
type ShortRule = (&'static str, &'static [char], Option<&'static [char]>);

/// The `git` subcommands that have a rule for their short options: the name,
/// the letters that are a hit, and, when `-s` gives a merge strategy, the other
/// letters that have a value. For `cherry-pick`, `revert`, `commit` and `am`,
/// `-s` is the sign-off. `-m` has a value for `merge` and none for `rebase`.
const GIT_SHORT_RULES: &[ShortRule] = &[
    ("rebase", &['x'], Some(&['X', 'S'])),
    ("grep", &['O'], None),
    ("clone", &['c', 'u'], None),
    ("merge", &[], Some(&['X', 'S', 'm', 'F'])),
    ("pull", &[], Some(&['X', 'S'])),
];

/// The merge strategies of `git`. For another name, `git` runs the program
/// `git-merge-<name>`, and the name can be a path.
const GIT_STRATEGIES: &[&str] = &["ort", "recursive", "resolve", "octopus", "ours", "subtree"];

/// True when a rule of the allow check refuses `text`.
///
/// The function also reads the command text of each shell that the parser
/// follows. It refuses a text that is nested deeper than [`MAX_REENTRY_DEPTH`],
/// because the parser does not read it.
pub(super) fn refuses(text: &str, platform: Platform) -> bool {
    refuses_at(text, platform, 0, &mut HashSet::new())
}

/// `followed` has each command text that the check found. Each of them is read
/// once, so the work stays linear.
fn refuses_at(
    text: &str,
    platform: Platform,
    depth: usize,
    followed: &mut HashSet<String>,
) -> bool {
    if depth > MAX_REENTRY_DEPTH || names_a_network_path(text) {
        return true;
    }
    let mut hit = false;
    let mut texts = Vec::new();
    segment_readings(text, &mut |segment| {
        hit = hit
            || sets_an_unsafe_variable(segment)
            // `cmd.exe` ends a command name at `=`, so each assignment word
            // can name a program there, as in `CI=1 echo y`.
            || (platform == Platform::Windows && !segment.assignments.is_empty())
            // The shell can make the program of the wrapper from such a word.
            || segment.wrapper_words.iter().any(|w| can_make_an_option(w))
            || has_number_glob(segment.text, segment.program_end)
            || writes_into_git_dir(segment, platform)
            || has_a_refused_program(segment, platform)
            || runs_its_arguments(segment, platform);
        if hit {
            return;
        }
        for entry in &segment.entries {
            // The shell texts do not have the text of a `-c` after a script word.
            let payload = super::SHELLS
                .contains(&entry.command.program.as_str())
                .then(|| c_payload(&entry.command.args))
                .flatten();
            let shell_texts = entry.shell_texts.iter().map(String::as_str);
            for text in payload.into_iter().chain(shell_texts) {
                if followed.insert(text.to_owned()) {
                    texts.push(text.to_owned());
                }
            }
        }
    });
    // [`super::resolve_for_allow_at`] also follows each payload, with the same
    // platform. So each of the two recursions is a second check for the other.
    hit || texts
        .iter()
        .any(|text| refuses_at(text, platform, depth + 1, followed))
}

/// True when `text` has `/dev/tcp/` or `/dev/udp/` (SMA-1015). bash opens a
/// network connection for a redirect from or to such a path. When stdin is a
/// socket, `bash -c` can read a startup file.
///
/// The rule reads the text without escaped newlines, quote characters and `\`.
/// It does not find a path that an expansion makes.
fn names_a_network_path(text: &str) -> bool {
    let bare = without_quote_chars(&text.replace("\\\n", ""));
    bare.contains("/dev/tcp/") || bare.contains("/dev/udp/")
}

/// True when a program of the segment is one of [`REFUSED_PROGRAMS`], by base
/// name.
fn has_a_refused_program(segment: &SegmentReading<'_>, platform: Platform) -> bool {
    segment
        .entries
        .iter()
        .any(|e| REFUSED_PROGRAMS.contains(&platform.base_name(&e.command.program).as_ref()))
}

/// True when an output redirect of the segment has a target with a `.git`
/// component. In a `.git` directory, the line can write a hook or the
/// configuration. A literal `.git` component counts also when the target has a
/// `$`, a backtick or a glob.
fn writes_into_git_dir(segment: &SegmentReading<'_>, platform: Platform) -> bool {
    segment
        .entries
        .iter()
        .flat_map(|entry| &entry.command.redirects)
        .any(|r| names_git_dir(&r.target, platform))
}

/// True when the segment has a program that can run another command from its
/// arguments (SMA-1004). Names are compared by base name.
///
/// A program of [`RUNNERS`] is always a hit. For `find`, `fd` and `git`, only
/// some arguments are a hit, and a segment from which the shell can make an
/// option is a hit too.
fn runs_its_arguments(segment: &SegmentReading<'_>, platform: Platform) -> bool {
    // The words of the first `find` and `fd` of the segment have the words of
    // each later one. So one check for each is sufficient.
    let (mut find, mut fd) = (None::<usize>, None::<usize>);
    let mut gits = Vec::new();
    for entry in &segment.entries {
        let program = platform.base_name(&entry.command.program);
        let wrappers = entry.wrappers.iter().map(|w| platform.base_name(w));
        // No wrapper is in `RUNNERS`, so no known line needs the wrappers. The
        // check of them is fail-closed code.
        if wrappers
            .chain([program.clone()])
            .any(|n| RUNNERS.contains(&n.as_ref()))
        {
            return true;
        }
        let program = program.as_ref();
        if !matches!(program, "find" | "gfind" | "fd" | "fdfind" | "git") {
            continue;
        }
        // The words of this program are not known. No known line comes here: this
        // is fail-closed code.
        let Some(word) = entry.word else {
            return true;
        };
        match program {
            "git" => gits.push(word),
            "fd" | "fdfind" => fd = Some(fd.map_or(word, |first| first.min(word))),
            _ => find = Some(find.map_or(word, |first| first.min(word))),
        }
    }
    if find.is_none() && fd.is_none() && gits.is_empty() {
        return false;
    }
    // The words have the empty words, because an empty word can be the value of
    // an option.
    let after = |word: usize| segment.words.get(word + 1..).unwrap_or_default();
    // `-exec` also finds `-execdir`, and `-ok` also finds `-okdir`.
    // `-fprint…` and `-fls` write a file, such as `.git/config`.
    let find_runs = |w: &String| {
        w.contains("-exec")
            || w.contains("-ok")
            || w.starts_with("-fprint")
            || w.starts_with("-fls")
    };
    let fd_runs = |w: &String| w.starts_with("--exec") || is_cluster_with(w, &['x', 'X']);
    can_make_an_option(segment.text)
        || find.is_some_and(|word| after(word).iter().any(find_runs))
        || fd.is_some_and(|word| after(word).iter().any(fd_runs))
        || git_runs_its_arguments(&segment.words, &gits, platform)
}

/// True for a word of short options that has one of `letters`.
fn is_cluster_with(word: &str, letters: &[char]) -> bool {
    !word.starts_with("--") && word.starts_with('-') && word.contains(letters)
}

/// True when `word` is one of [`GIT_RUNNER_OPTIONS`] or a prefix of one of them
/// with at least one letter, with or without a value after a `=`.
///
/// `--separate-git-dir` puts the hooks into a directory with another name. Its
/// prefixes count here only from `--sep`. The check of `--se` needs the
/// subcommand, so [`git_runs_its_arguments`] does it.
fn is_git_runner_option(word: &str) -> bool {
    let name = word.split('=').next().unwrap_or(word);
    name.len() > 2 && GIT_RUNNER_OPTIONS.iter().any(|o| o.starts_with(name))
        || name.len() >= "--sep".len() && "--separate-git-dir".starts_with(name)
}

/// True when `word` is `--bare` or `--mirror`, or a prefix of one of them with
/// at least one letter. `--branch` is not such a prefix. Only `init` and `clone`
/// make a repository with these options.
fn is_bare_option(word: &str) -> bool {
    let name = word.split('=').next().unwrap_or(word);
    name.len() > 2 && ["--bare", "--mirror"].iter().any(|o| o.starts_with(name))
}

/// True when the merge strategy `value` is not one of [`GIT_STRATEGIES`], or
/// when there is no value.
fn is_unknown_strategy(value: Option<&str>) -> bool {
    !value.is_some_and(|v| GIT_STRATEGIES.contains(&v))
}

/// True when `word` is `--strategy`, or a prefix of it from `--st`, and the
/// strategy is unknown. The value is after a `=`, or it is the word `next`.
/// `--stat` and `--strategy-option` are not prefixes of `--strategy`.
fn names_a_long_strategy(word: &str, next: Option<&str>) -> bool {
    let (name, value) = match word.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (word, next),
    };
    name.len() >= 4 && "--strategy".starts_with(name) && is_unknown_strategy(value)
}

/// True when `word` has the short option `-s` and the strategy is unknown. The
/// value is the rest of the word, or it is the word `next`. The text after a
/// letter of `valued` is the value of that letter.
fn names_a_short_strategy(word: &str, next: Option<&str>, valued: &[char]) -> bool {
    let Some(letters) = word.strip_prefix('-').filter(|l| !l.starts_with('-')) else {
        return false;
    };
    let Some(at) = letters.find(|c| c == 's' || valued.contains(&c)) else {
        return false;
    };
    let (letter, rest) = letters[at..].split_at(1);
    let value = Some(rest).filter(|v| !v.is_empty()).or(next);
    letter == "s" && is_unknown_strategy(value)
}

/// True when a component of `path` is `.git`, without case. A `\` also ends a
/// component, because Windows reads it as a `/`. On Windows, a component can
/// also be another spelling of `.git`. See [`is_git_dir`].
fn names_git_dir(path: &str, platform: Platform) -> bool {
    path.split(['/', '\\']).any(|p| is_git_dir(p, platform))
}

/// True when `word` names a path with a `.git` component. The path can be the
/// word, the text after its first `=`, or the text after its last `:`, as in
/// `HEAD:.git/x`.
fn word_names_git_dir(word: &str, platform: Platform) -> bool {
    let value = word.split_once('=').map(|(_, value)| value);
    let path = word.rsplit_once(':').map(|(_, path)| path);
    [Some(word), value, path]
        .into_iter()
        .flatten()
        .any(|path| names_git_dir(path, platform))
}

/// True when a `git` at one of the places `gits` in `words` can run another
/// command. The rule refuses each form that it does not know.
///
/// Each place of a global option is read once, and the words after a subcommand
/// are read once for each rule. So the work stays linear when the walk gives
/// many `git` programs for one segment.
fn git_runs_its_arguments(words: &[String], gits: &[usize], platform: Platform) -> bool {
    let Some(&first) = gits.iter().min() else {
        return false;
    };
    let next = |i: usize| words.get(i + 1).map(String::as_str);
    // A `--` can be the value of an option, so each word is read.
    let mut rest = words.iter().enumerate().skip(first + 1);
    // In a `.git` directory, `git` can write a hook.
    if rest.any(|(i, w)| {
        is_git_runner_option(w)
            || word_names_git_dir(w, platform)
            || names_a_long_strategy(w, next(i))
    }) {
        return true;
    }
    // A later `git` that comes to a word that was read continues in the same
    // way as the earlier one.
    let mut read = vec![false; words.len()];
    // For each item of `GIT_SHORT_RULES`, the first place of its subcommand.
    let mut places = [None::<usize>; GIT_SHORT_RULES.len()];
    // The first place of a subcommand for which `--se` is `--separate-git-dir`.
    // For `push` and `branch`, it is `--set-upstream`.
    let mut separate = None::<usize>;
    // The first place of `init` or `clone`.
    let mut creates = None::<usize>;
    for &git in gits {
        let mut i = git + 1;
        while i < words.len() && !std::mem::replace(&mut read[i], true) {
            let word = words[i].as_str();
            if GIT_VALUE_OPTIONS.contains(&word) {
                if next(i).is_none() {
                    return true;
                }
                i += 2;
                continue;
            }
            // A long option can have its value after a `=`.
            let joined = word.split_once('=').is_some_and(|(name, _)| {
                name.starts_with("--") && GIT_VALUE_OPTIONS.contains(&name)
            });
            if joined || GIT_FLAGS.contains(&word) {
                i += 1;
                continue;
            }
            // Each other option, such as `-c` or `--exec-path`, is not a
            // subcommand of the list.
            if !GIT_SUBCOMMANDS.contains(&word) {
                return true;
            }
            if !matches!(word, "push" | "branch") {
                separate = Some(separate.map_or(i, |place| place.min(i)));
            }
            if matches!(word, "init" | "clone") {
                creates = Some(creates.map_or(i, |place| place.min(i)));
            }
            if let Some(k) = GIT_SHORT_RULES.iter().position(|&(s, ..)| s == word) {
                places[k] = Some(places[k].map_or(i, |place| place.min(i)));
            }
            break;
        }
    }
    let is_se = |w: &String| w.split('=').next() == Some("--se");
    if separate.is_some_and(|place| words.iter().skip(place + 1).any(is_se)) {
        return true;
    }
    if creates.is_some_and(|place| words.iter().skip(place + 1).any(|w| is_bare_option(w))) {
        return true;
    }
    GIT_SHORT_RULES
        .iter()
        .zip(places)
        .any(|(&(_, letters, valued), place)| {
            place.is_some_and(|place| {
                words.iter().enumerate().skip(place + 1).any(|(i, w)| {
                    is_cluster_with(w, letters)
                        || valued.is_some_and(|v| names_a_short_strategy(w, next(i), v))
                })
            })
        })
}

/// True when the segment has an assignment word that is not safe (SMA-1002).
fn sets_an_unsafe_variable(segment: &SegmentReading<'_>) -> bool {
    // A word such as `PATH+=:.` is a program for the parser and for dash. An
    // assignment in the place of the duration of `timeout` is a program too.
    let mut programs = segment.entries.iter().map(|e| e.command.program.as_str());
    segment.assignments.iter().any(|a| !is_safe(a))
        || programs.any(is_shell_assignment)
        || segment
            .program_like
            .iter()
            .any(|word| can_name_another_program(word))
}

/// True for `NAME=value` and for `NAME+=value`. `NAME[index]=value` is always
/// an unread form.
fn is_shell_assignment(word: &str) -> bool {
    is_env_assignment(word)
        || word
            .split_once("+=")
            .is_some_and(|(name, _)| is_env_assignment(&format!("{name}=")))
}

/// True when the name of `assignment` is on the safe list and its value cannot
/// change the program. `NAME+=value` is never safe.
fn is_safe(assignment: &str) -> bool {
    let Some((name, value)) = assignment.split_once('=') else {
        return false;
    };
    // An expansion without quotes splits the value at each blank, so a value
    // with a blank can give more words. This rule alone is not sufficient: a
    // glob or a brace in the value also gives more words. For the words before
    // the program of a wrapper, as in `nice -n $CI ls`, `can_make_an_option`
    // refuses the expansion.
    if !SAFE_NAMES.contains(&name) || value.contains([' ', '\t', '\n']) {
        return false;
    }
    // A locale value with a `/` names a file. The shell expands a `~` at the
    // start of a value and after a `:`.
    let is_locale = name == "LANG" || name.starts_with("LC_");
    !(is_locale && value.contains(['/', '$', '~']))
}

/// True when a shell can make an option, or more words, from `text`, which is a
/// word or a segment as it is in the source.
///
/// These are a hit:
///
/// - a `$` or a backtick outside single quotes;
/// - a `*`, `?` or `[` without quotes;
/// - a `{` without quotes, when the rest of the word without its quote characters
///   has a `,` or a `..`. zsh and ksh remove the quotes first, so `{5\..6}` is a
///   range there. A `{x}` with only letters, digits or `-` in it, as in
///   `@{u}..`, is not such a `{` when the word has no other `}` after it. bash
///   makes two words from `{a},a}`, so a later `}` counts;
/// - a number glob of zsh. See [`has_number_glob`].
///
/// A `\` makes the next `$`, glob character or `{` ordinary. A `~`, `stash@{0}`
/// and `HEAD@{1}..HEAD` are not a hit. The other glob characters of zsh need no rule: a `(` is an
/// unread form, and `^`, `#` and `~` are glob characters only with `extendedglob`.
fn can_make_an_option(text: &str) -> bool {
    let bytes = text.as_bytes();
    let (mut in_single, mut in_double) = (false, false);
    // True after a `{` without quotes in the present word.
    let mut in_brace = false;
    // The place of the `}` of the first `{x}` of the present word that was not
    // read as a `{`, whether a `,` or a `..` came after it, and whether another
    // `}` came after it.
    let mut closed: Option<usize> = None;
    let (mut separator, mut closer) = (false, false);
    // True when the last character that is not a quote character is a `.`.
    let mut after_dot = false;
    let mut i = 0;
    while i < bytes.len() {
        let mut c = bytes[i];
        i += 1;
        if c == b'\\' && !in_single {
            match bytes.get(i) {
                None | Some(b'\n' | b'\'' | b'"' | b'\\') => {
                    i += 1;
                    continue;
                }
                Some(&next) => c = next,
            }
            i += 1;
        } else if in_single {
            if c == b'\'' {
                in_single = false;
            }
        } else {
            match c {
                b'$' | b'`' => return true,
                b'"' => in_double = !in_double,
                _ if in_double => {}
                b'\'' => in_single = true,
                b'*' | b'?' | b'[' => return true,
                // The scan of a `{x}` reads no `{`, so each byte is in one scan
                // at most.
                b'{' => match closed_group(bytes, i) {
                    Some(end) => closed = closed.or(Some(end)),
                    None => in_brace = true,
                },
                b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'<' | b'>' => {
                    in_brace = false;
                    closed = None;
                    (separator, closer) = (false, false);
                }
                _ => {}
            }
        }
        if matches!(c, b'\'' | b'"' | b'\\') {
            continue;
        }
        let open = in_brace || closed.is_some();
        if open && (c == b',' || (c == b'.' && after_dot)) {
            if in_brace {
                return true;
            }
            separator = true;
        }
        // `i` is the index after `c`.
        closer |= c == b'}' && closed.is_some_and(|end| i - 1 > end);
        // With a later `}`, the `{` of the `{x}` can open a brace.
        if separator && closer {
            return true;
        }
        // The `..` must come after the `{`.
        after_dot = open && c == b'.';
    }
    has_number_glob(text, text.len())
}

/// The index of the `}` when `bytes` from `from` are one or more letters, digits
/// or `-` and then a `}`.
fn closed_group(bytes: &[u8], from: usize) -> Option<usize> {
    let rest = bytes.get(from..)?;
    let len = rest
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'-')
        .count();
    (len > 0 && rest.get(len) == Some(&b'}')).then_some(from + len)
}

/// True when `text` has a number glob of zsh, such as `<5-6>` or `<->`, that
/// starts at or before `end`. It has no quotes. The parser reads it as two
/// redirects, but zsh makes the names of files from it, also without
/// `extendedglob`. So `<5-6> x ls` runs the file `5`.
fn has_number_glob(text: &str, end: usize) -> bool {
    let bytes = text.as_bytes();
    let (mut in_single, mut in_double) = (false, false);
    let mut i = 0;
    while i < bytes.len() && i <= end {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            _ if in_single => {}
            b'\\' => i += 1,
            b'"' => in_double = !in_double,
            b'<' if !in_double => {
                let digits = |from: usize| {
                    let rest = bytes[from..].iter();
                    from + rest.take_while(|b| b.is_ascii_digit()).count()
                };
                let dash = digits(i + 1);
                if bytes.get(dash) == Some(&b'-') && bytes.get(digits(dash + 1)) == Some(&b'>') {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// True when the system can run a path or another word if it takes the
/// assignment `word` as a program name. `nice TZ=/../x ls` runs the file `x`
/// when there is a directory `TZ=`. Each character that can expand to a path or
/// to more words is a hit too.
fn can_name_another_program(word: &str) -> bool {
    word.contains(['/', '~', '$', '*', '?', '[', '{'])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_match::linear_time::assert_linear;
    use crate::command_match::{resolve_for_allow_on, Platform};

    /// The result of the sh rules. The rules for `cmd.exe` have their own test.
    fn some(line: &str) -> bool {
        resolve_for_allow_on(line, Platform::Other).is_some()
    }

    #[test]
    fn an_assignment_must_be_on_the_safe_list() {
        for line in [
            "PATH=. ls",
            "GIT_SSH_COMMAND=x git fetch",
            "LD_PRELOAD=./x.so ls",
            "HOME=.; git status",
            "FOO=1 make",
            "X=1",
            "echo a; FOO=1",
            "sudo PATH=. ls",
            "sudo -u root PATH=. ls",
            "TZ=UTC PATH=. ls",
            "bash -c 'PATH=. ls'",
            "ls &>f PATH=. ls",
            "ls # 'a\nPATH=. ls # '",
            "PA\\\nTH=. ls",
            "LANG=./x ls",
            "LC_ALL=$x ls",
            "LANG=~/x ls",
            "ls | PATH=. ls",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in [
            "TZ=UTC date",
            "LANG=C sort f",
            "LC_ALL=en_US.UTF-8 ls",
            "CI=1 make",
            "RUST_LOG=debug ls",
            "TZ=UTC",
            "make CC=gcc",
            "dd if=x",
            "echo a=b",
            "echo PATH=.",
        ] {
            assert!(some(line), "{line:?}");
        }
    }

    /// The names of the spec (SMA-1002). They are written here, so that a name
    /// that leaves [`SAFE_NAMES`] is found.
    #[test]
    fn each_safe_name_of_the_spec_is_permitted() {
        let names = [
            "LANG",
            "LC_ALL",
            "LC_COLLATE",
            "LC_CTYPE",
            "LC_MESSAGES",
            "LC_MONETARY",
            "LC_NUMERIC",
            "LC_TIME",
            "TZ",
            "NO_COLOR",
            "FORCE_COLOR",
            "CLICOLOR",
            "CLICOLOR_FORCE",
            "COLORTERM",
            "CARGO_TERM_COLOR",
            "CI",
            "RUST_BACKTRACE",
            "RUST_LOG",
            "SOURCE_DATE_EPOCH",
            "PYTHONUNBUFFERED",
            "PYTHONDONTWRITEBYTECODE",
        ];
        assert_eq!(names.len(), 21);
        for name in names {
            assert!(some(&format!("{name}=1 ls")), "{name:?}");
        }
    }

    /// Debian names `fd` as `fdfind` (SMA-1004).
    #[test]
    fn fdfind_has_the_rule_of_fd() {
        for line in [
            "fdfind -x touch c",
            "fdfind -X touch",
            "fdfind . -Hx touch",
            "fdfind --exec touch c",
            "fdfind --exec-batch x",
            "/usr/bin/fdfind -x touch c",
            "fdfind $x",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in ["fdfind rs src", "fdfind -H rs", "fdfind --extension rs"] {
            assert!(some(line), "{line:?}");
        }
    }

    /// Bash also reads `NAME+=value` and `NAME[index]=value` as assignments.
    #[test]
    fn the_other_assignment_forms_of_bash_are_refused() {
        for line in [
            "PATH+=:. ls",
            "PATH+=:.; ls",
            "TZ=UTC PATH+=:. ls",
            "TZ+=x ls",
            "sudo PATH+=:. ls",
            "nice PATH+=:. ls",
            "ls &>f PATH+=:. ls",
            "PATH[0]=. ls",
            "PATH[0]=.; ls",
            "PATH[0]+=:. ls",
            "bash -c 'PATH+=:. ls'",
        ] {
            assert!(!some(line), "{line:?}");
        }
        assert!(some("echo PATH+=:."));
    }

    #[test]
    fn an_assignment_is_found_at_each_place_before_the_program() {
        for line in [
            ">f PATH=. ls",
            "2>&1 PATH=. ls",
            "<f PATH=. ls",
            "<<<x PATH=. ls",
            "'' PATH=. ls",
            "PATH=. >f",
            "PATH=. &>f ls",
            "timeout 5 PATH=. ls",
            "timeout 5 sudo PATH=. ls",
            "sudo '' PATH=. ls",
            "env PATH=. ls",
            "env -S 'PATH=. ls'",
            "sh -c \"sh -c 'PATH=. ls'\"",
            "timeout 5 bash -c 'PATH=. ls'",
            // The parser follows these texts, but they are not `-c` payloads.
            "ksh 'PATH=. ls'",
            "ksh -c 'PATH=. ls'",
        ] {
            assert!(!some(line), "{line:?}");
        }
    }

    /// The first reading of `<&0 x` gives the command `0`. The shell runs `x`, and
    /// the rewritten reading gives `x`.
    #[test]
    fn an_assignment_after_a_copied_input_is_refused() {
        for line in [
            "<&0 PATH=. ls",
            "3<&0 PATH=. ls",
            "ls; <&$? PATH=. ls",
            "<&0 sudo PATH=. ls",
            "<&0 TZ=UTC PATH+=:. ls",
            "<&0 'TZ=/../x' ls",
            "<&0 bash -c 'PATH=. ls'",
            "<&0 PATH=. &>f ls",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in ["cat <&0", "<&0 make CC=gcc", "<&0 TZ=UTC ls"] {
            assert!(some(line), "{line:?}");
        }
    }

    /// The parser reads a quoted `"TZ=x"` and the word in `nice TZ=x` as an
    /// assignment, but the system runs it as a program.
    #[test]
    fn an_assignment_that_can_be_a_program_has_no_path() {
        for line in [
            "\"PATH=.\" ls",
            "'TZ=/../x' ls",
            "T\\Z=/../x ls",
            "TZ'='/../x ls",
            "nice TZ=/../x ls",
            "timeout 5 TZ=/../x ls",
            "sudo TZ=$CI ls",
            "'TZ=/../x' nice ls",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in [
            "TZ=Europe/Berlin date",
            "TZ='Europe/Berlin' date",
            "TZ=$x date",
            "TZ=Europe/Berlin nice date",
            "sudo TZ=UTC date",
        ] {
            assert!(some(line), "{line:?}");
        }
    }

    /// `$CI` without quotes becomes more than one word.
    #[test]
    fn a_value_with_a_blank_is_refused() {
        for line in [
            "CI='5 touch c'; nice -n $CI ls",
            "CI=5\\ touch ls",
            "CI='5\ttouch' ls",
            "CI='5\ntouch' ls",
        ] {
            assert!(!some(line), "{line:?}");
        }
    }

    #[test]
    fn a_locale_value_names_no_file() {
        for line in [
            "LANG=x:~ ls",
            "LC_ALL='$x' ls",
            "LC_TIME=/x ls",
            "LANG=~ ls",
        ] {
            assert!(!some(line), "{line:?}");
        }
        assert!(some("LC_ALL= ls"));
    }

    /// The shell can make the program of the wrapper from the word.
    #[test]
    fn an_expansion_between_a_wrapper_and_its_program_is_refused() {
        for line in [
            "nice -n {5,x} ls",
            "nice -n {5..6} ls",
            "nice -n {5,\"x\"} ls",
            "nice -n * ls",
            "nice -n ? ls",
            "nice -n [5x] ls",
            "nice -n $_ ls",
            "nice -n \"$CI\" ls",
            "timeout $T ls",
            "timeout \"$T\" ls",
            "timeout 5 nice -n * ls",
            "nice -n * timeout 5 ls",
            "TZ=UTC nice -n * ls",
            "sudo TZ=UTC -u * ls",
            ">f nice -n * ls",
            "nice >f -n * ls",
            "nice -n \\\n* ls",
            "nice -n {5,\\\nx} ls",
            "bash -c 'nice -n * ls'",
            "bash -c 'nice -n $1 ls' _ '5 x'",
            "ls &>f nice -n * ls",
            "<&0 nice -n * ls",
            "CI=*; nice -n $CI ls",
            "CI={5,x}; nice -n $CI ls",
            "stdbuf -o {L,x} ls",
            "sudo -u {root,x} ls",
            // zsh and ksh remove the quotes before they read the `..`.
            "nice -n {5'.'.6} ls",
            "nice -n {5'..'6} ls",
            "nice -n {5.\"\".6} ls",
            "nice -n {5\\..6} ls",
            "nice -n {5.\\.6} ls",
            "nice -n {5.\\\n.6} ls",
            "timeout 5 nice -n {5\\..6} ls",
            "nice -p ./touch{8\\..9} ls",
            // No program: the shell can make one.
            "nice -n {5,x}",
            "timeout 5 nice -n *",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in [
            "timeout 5 ls *.rs",
            "nice ls $x",
            "nice -n 5 ls {a,b}",
            "TZ=$x nice ls",
            "nice >$x ls",
            "nice -n '*' ls",
            "nice -n \\* ls",
            "nice -n '{5,x}' ls",
            "sudo -u {0} ls",
            "sudo -u ~ ls",
            "ls {a,b} * $x",
            "ls *; nice ls",
            "sudo -u stash@{0} ls",
            "sudo -u HEAD@{upstream} ls",
            "sudo -u HEAD@{1.day.ago} ls",
        ] {
            assert!(some(line), "{line:?}");
        }
    }

    /// zsh reads `<5-6>` as a glob for the files `5` and `6`. The parser reads
    /// it as two redirects.
    #[test]
    fn a_number_glob_before_the_end_of_the_program_is_refused() {
        for line in [
            "nice -n <5-6> x 5 ls",
            "nice -n <5-6> x -- ls",
            "timeout <5-6> x 5 ls",
            "nice -n <-> x 5 ls",
            "nice -n <5-> x 5 ls",
            "nice -n <-6> x 5 ls",
            "nice -n <5\\\n-6> x 5 ls",
            "nice -n <5-6> ls",
            "timeout 5 nice -n <5-6> x 5 ls",
            "bash -c 'nice -n <5-6> x 5 ls'",
            "<&0 nice -n <5-6> x 5 ls",
            // Also without a wrapper, and joined to the program.
            "<5-6> x ls",
            ">f TZ=UTC <5-6> x ls",
            "ls<5-6> x",
            "nice ls<5-6> x",
            "ls; <5-6> x",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in [
            "nice ls <5-6> x",
            "ls <5-6> x",
            "nice <f ls",
            "nice <&0 ls",
            "nice 2>&1 ls",
            "nice <5 >f ls",
            "nice <5-6 ls",
            "nice <5- >f ls",
            "nice '<5-6>' ls",
            "nice \\<5-6 ls",
            "<f ls",
        ] {
            assert!(some(line), "{line:?}");
        }
    }

    /// The first reading gives the command `0`, so it has no payload. The rewritten
    /// reading gives `bash` and its payload. Here the `-c` word is not the first
    /// word after the options, so it is no shell text.
    #[test]
    fn a_payload_after_a_script_word_is_read() {
        for line in ["<&0 bash x -c 'PATH=. ls'", "<&0 bash -- -c 'PATH=. ls'"] {
            assert!(!some(line), "{line:?}");
        }
    }

    #[test]
    fn can_make_an_option_reads_the_quotes() {
        for text in [
            "$x",
            "a$",
            "\"$x\"",
            "\"`x`\"",
            "`x`",
            "a*",
            "?",
            "[a]",
            "{a,b}",
            "a{1..2}",
            "{a,'b'}",
            "{'a,b'}",
            "{'a..b'}",
            "'a'*",
            "\"a\"*",
            "\\\\*",
            "\"\\\\$x\"",
            "{0} {a,b}",
            "{a},a}",
            "{},a",
            "{a},a'}'",
            "{a},a\\}",
            "{a}..}",
            "{a}{b},",
            "x{@{u},-c}",
            "{x{y}z,-c}",
            "HEAD@{2}..HEAD@{1}",
            "{5'.'.6}",
            "{5'..'6}",
            "{5\\..6}",
            "{5\\,6}",
            "{5' ',6}",
            "a <5-6> b",
            "<->",
        ] {
            assert!(can_make_an_option(text), "{text:?}");
        }
        for text in [
            "a",
            "~",
            "HEAD~1",
            "stash@{0}",
            "{a} , b",
            "{a} ..",
            "a,b",
            "a..b",
            "'$x'",
            "'*'",
            "\"*\"",
            "\"{a,b}\"",
            "\\$x",
            "\"\\$x\"",
            "\\*",
            "\\{a,b}",
            "{a;b,c}",
            "HEAD@{upstream}",
            "HEAD@{1.day.ago}",
            "@{u}..",
            "@{u}..HEAD",
            "HEAD@{1}..HEAD",
            "{a},a",
            "a..{b}.",
            "<f >g",
            "<&- <&0 2>&1",
            "'<5-6>' \"<5-6>\" \\<5-6>",
        ] {
            assert!(!can_make_an_option(text), "{text:?}");
        }
    }

    /// An assignment word with a quote in its name is a program name.
    #[test]
    fn a_program_like_assignment_has_no_expansion() {
        for value in ["/x", "~", "$CI", "*", "?", "[x]", "{a}"] {
            let line = format!("'TZ'={value} ls");
            assert!(!some(&line), "{line:?}");
        }
        assert!(some("'TZ'=UTC ls"));
        assert!(!some("timeout TZ=UTC ls"));
    }

    /// `refuses` reads the shell texts itself, up to the maximum depth.
    #[test]
    fn a_shell_text_is_read_up_to_the_maximum_depth() {
        let nested = |levels: usize, inner: &str| {
            (0..levels).fold(inner.to_owned(), |line, _| {
                format!("bash -c '{}'", line.replace('\'', r"'\''"))
            })
        };
        for (levels, inner, refused) in [
            (MAX_REENTRY_DEPTH, "ls", false),
            (MAX_REENTRY_DEPTH, "PATH=. ls", true),
            (MAX_REENTRY_DEPTH + 1, "ls", true),
        ] {
            let line = nested(levels, inner);
            assert_eq!(refuses(&line, Platform::Other), refused, "{line:?}");
            assert_eq!(some(&line), !refused, "{line:?}");
        }
    }

    #[test]
    fn a_program_that_runs_its_arguments_is_refused() {
        for line in [
            "xargs touch c",
            "echo c | xargs touch",
            "/usr/bin/xargs touch c",
            "sudo xargs touch c",
            "busybox sh -c x",
            "ksh -c x",
            "su -c x",
            "ssh h x",
            "watch ls",
            "tmux new x",
            "find . -exec touch c ;",
            "find . -execdir touch c ;",
            "find . -ok touch c ;",
            "find . '-ex'ec touch c ;",
            "find . -ex\\\nec touch c ;",
            "find . \"${TZ}ec\" touch c ;",
            "find . $x",
            "find . {-exec,touch,c}",
            "fd -x touch c",
            "fd . -Hx touch",
            "fd --exec-batch x",
            "git -c core.pager=x log",
            "git --config-env=a=b log",
            "git --exec-path=. log",
            "git -C . bisect run x",
            "git config x y",
            "git submodule foreach x",
            "git archive x",
            "git xyz",
            "git grep -nOx y",
            "git grep --open y",
            "git clone -qu x r",
            "git clone --upl=x r",
            "git clone --template=x r",
            "git rebase -fx x",
            "git rebase --exec x",
            "git push --exec=x",
            "git ls-remote -o -- --upload-pack=x .",
            "git \"$TZ\" status",
            "git add *.rs",
            "git status {x{y}z,-c}",
            "timeout 5 git -c a=b log",
            "/usr/bin/git -c a=b log",
            "git -C",
            "git status &>f git -c a=b log",
            // `git` writes a file, as a configuration or a hook.
            "git log -1 --format='x' --output=.git/config",
            "git diff --output .git/config",
            "git log --ou=x",
            "git --work-tree=.git/hooks checkout HEAD -- post-checkout",
            "git --work-tree b status",
            "git -C .git/hooks status",
            "git -C x/.GIT/hooks status",
            "git -C .git status",
            "git -C x/.GIT status",
            "git -C .git/ status",
            "git -C .git//hooks status",
            "git -C '.git\\hooks' status",
            "git -C 'x\\.Git' status",
            // `--git-dir` makes the present directory the work tree.
            "git --git-dir=.git status",
            "git --git-dir x/.git status",
            "git --git-dir=a status",
            "git log {a},a}",
            // A path in `.git`, and a git directory with another name.
            "git mv x .git/hooks/x",
            "git mv x .GIT/hooks",
            "git mv x '.git\\hooks'",
            "git mv x .git//hooks",
            "git worktree add .git/hooks/y",
            "git clone r .git/x",
            "git add a=.git/x",
            "git log --x=.git",
            "git show HEAD:.git/x",
            "git commit -m \".git/ is ignored\"",
            "git init --separate-git-dir=g .",
            "git init --separate-git-dir g .",
            "git init --sep=g .",
            "git init --se=g .",
            "git init --se g .",
            "git clone --se=g r d",
            // A bare repository has no `.git` directory.
            "git --bare init",
            "git -C sub --bare init -q",
            "git init -q --bare g",
            "git init --ba g",
            "git clone -q --bare . g",
            "git clone --mirror . g",
            "git clone --m . g",
            "git init -q --bare g; git log -1 --format='x' > g/config; git -C g ls-remote x",
            "git clone --separate-git-dir=g r d",
            "git status {x{y}z,-c}",
            "git status x{@{u},-c}",
            "git log HEAD@{2}..HEAD@{1}",
            "git -C ../.git/x status",
            "git --git-dir .git/x status",
            "git --git-dir=a/.git/./x status",
            // `find` writes a file.
            "find . -fprint .git/config",
            "find . -fprint0 x",
            "find . -fprintf x y",
            "gfind . -fls x",
            // A merge strategy names a program.
            "git cherry-pick --strategy=y/../evil b",
            "git rebase --strategy y/../evil b",
            "git merge --st=x b",
            "git revert --strat x b",
            "git merge b --strategy",
            "git rebase -s x/../evil",
            "git pull --rebase -s x/../evil . master",
            "git merge -sx/../evil b",
            "git rebase -ms x/../evil b",
            "git merge -s",
            "git pull -s '' . b",
        ] {
            assert!(!some(line), "{line:?}");
        }
    }

    #[test]
    fn a_plain_line_of_these_programs_still_matches() {
        for line in [
            "find . -name '*.rs'",
            "find . -type f",
            "fd rs src",
            "git",
            "git --version",
            "git status",
            "git -C sub status",
            "git --no-pager log --oneline",
            "git commit -m \"fix: a (b), c\"",
            "git log --oneline | head -5",
            "git diff HEAD~1 -- src/a.rs",
            "git push -u origin x",
            "git stash drop stash@{0}",
            "[ -d .git ] && git status",
            "git status && ls *.rs",
            "git commit --amend --no-edit",
            "git checkout -b x",
            "timeout 5 git status",
            "git clone https://h/r",
            "git rebase main",
            "git grep -n x",
            "git clone --recurse-submodules r",
            "git log --pretty=format:'%h %s'",
            "git diff --stat",
            "git show HEAD:a.rs",
            "git restore --staged .",
            "git checkout -- .",
            "git branch -vv",
            "git push --force-with-lease",
            "git commit -s -m x",
            "git commit --only a",
            "git clone --origin o r",
            "git cherry-pick -s a",
            "git revert -s a",
            "git am -s a",
            "git merge -s ours x",
            "git merge -sort x",
            "git merge --strategy=recursive --strategy-option=theirs x",
            "git merge --strategy resolve x",
            "git rebase -s octopus x",
            "git pull -s subtree",
            "git merge -Xsubtree=a x",
            "git rebase -X theirs a",
            "git rebase --onto a b",
            "git -C .gitx/hooks status",
            "git -C x.git status",
            "git -C .github status",
            "git add x.git",
            "git add .github/workflows/a.yml",
            "git add .gitignore",
            "git clone https://h/r.git",
            "git commit -m \"fix the .git/hooks docs\"",
            "git commit -m \".git is ignored\"",
            "git push --set-upstream origin x",
            "git push --se origin x",
            "git branch --se=o/x",
            "git push --mirror",
            "git push --mirror origin",
            "git clone --branch main r",
            "git clone --branch=main r",
            "git init -q",
            "git merge -mfixes x",
            "git merge -Fsome x",
            "git merge -Ss b",
            "git rebase -Xours b",
            "git rebase -Ss b",
            "git pull -Xtheirs",
            "git pull -Ss",
            "git log {a},b {c}}",
            "git log {a} b,c}",
            "git log @{-1}..HEAD",
            "git commit --signoff -m x",
            "git diff --staged",
            "git reset --soft HEAD~1",
            "git log @{u}..",
            "git log @{u}..HEAD",
            "git log HEAD@{1}..HEAD",
            "git --help",
            "git --namespace a status",
            "git --namespace=a log",
            "find . -print",
            "find . -print0",
            "find . -printf '%p'",
            "find . -ls",
        ] {
            assert!(some(line), "{line:?}");
        }
    }

    /// The other parts of the `git` rule, and more common options.
    #[test]
    fn the_git_rule_reads_each_word() {
        for line in [
            "git '' status",
            "git -Csub status",
            "git --git-dir",
            "git -C sub -c a=b log",
            "git clone -c a=b r",
            "git log -- --e",
            "git fetch --receive-pack=x",
            "git -C a -C b bisect",
            // A later `git` of the same segment.
            "nice -a git -C git -c a=b log",
            "env -S 'git status'",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in [
            "git -C '' status",
            "git -p -P --paginate --literal-pathspecs --no-optional-locks log",
            "git diff --cached --exit-code",
            "git rebase --continue",
            "git checkout --ours a",
            "git log -x -O -u",
            "git log -- -",
        ] {
            assert!(some(line), "{line:?}");
        }
    }

    /// An output redirect into `.git` can write a hook or the configuration.
    #[test]
    fn a_redirect_into_a_git_directory_is_refused() {
        for line in [
            "git log > .git/config",
            "echo x >> .git/hooks/post-checkout",
            "ls &> .GIT/x",
            "ls &>> .git/x",
            "ls >| .git/x",
            "ls >&.git/x",
            "ls <> .git/x",
            "ls 2>x/.git/y",
            "echo x>.git",
            ">.git/config",
            "ls; > '.git\\config'",
            "bash -c 'echo x > .git/config'",
            "ls &>f echo > .git/x",
            "<&0 ls > .git/x",
            "nice -n 5 ls > .git/x",
            // A literal `.git` component counts, whatever the shell adds.
            "echo x > .git/config$x",
            "echo x > .git/config*",
            "echo x > '.git/a$b'",
            "echo x > .git/$x",
            "echo x > .git/*",
            "echo x > .git/`x`",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in [
            "git log > out.txt",
            "echo x > .gitignore",
            "echo x > x.git",
            "cat < .git/HEAD",
            "ls 2>&1",
            "ls .git > f",
        ] {
            assert!(some(line), "{line:?}");
        }
    }

    /// The names are written here, so that a name that leaves [`RUNNERS`] is
    /// found.
    #[test]
    fn each_runner_is_refused() {
        let runners = [
            "xargs",
            "parallel",
            "watch",
            "entr",
            "script",
            "expect",
            "flock",
            "setsid",
            "chroot",
            "unshare",
            "nsenter",
            "ionice",
            "taskset",
            "chrt",
            "setarch",
            "strace",
            "ltrace",
            "caffeinate",
            "systemd-run",
            "start-stop-daemon",
            "at",
            "batch",
            "crontab",
            "ssh",
            "gxargs",
            "arch",
            "prlimit",
            "setpriv",
            "numactl",
            "tmux",
            "screen",
            "fakeroot",
            "su",
            "pkexec",
            "run0",
            "runuser",
            "busybox",
            "toybox",
            "zsh",
            "ksh",
            "mksh",
            "ash",
            "rbash",
            "csh",
            "tcsh",
            "fish",
            "pwsh",
            "powershell",
            "gtimeout",
            "gnice",
            "genv",
            "gnohup",
            "gstdbuf",
            "gchroot",
            "gtime",
            "sg",
        ];
        for program in runners {
            assert!(!some(&format!("{program} x")), "{program:?}");
        }
        for line in [
            "gtimeout 5 touch c",
            "gnice -n 5 x",
            "genv X=1 y",
            "gnohup x",
            "gstdbuf -o0 x",
            "sg group x",
        ] {
            assert!(!some(line), "{line:?}");
        }
    }

    /// Rows for the branches of the rules that the other tests do not read.
    #[test]
    fn the_runner_rules_read_each_program_of_a_segment() {
        for line in [
            "fd -X touch",
            "git --help config",
            "git log --config=x",
            "git clone --config a=b r",
            // Only a later `git` of the segment is a hit.
            "timeout -C git status git -n fd log",
            // Only the `-x` after the first `fd` of the segment is a hit.
            "nice -ufd fd -x nice -S fd",
            // The same for the first `find`.
            "nice -ufind find -exec nice -S find",
            // Only a word after the first `git` is a hit.
            "timeout -C git log --output=x git log",
            // Only the words after the first place of a subcommand have the
            // short option, `--se` or `--bare`.
            "timeout -C git rebase -x git rebase",
            "timeout -C git init --se=g git init",
            "timeout -C git init --bare git init",
        ] {
            assert!(!some(line), "{line:?}");
        }
    }

    /// The walk gives a `git` program at each second word, and each of them
    /// reads the global options after it. Without the record of the places that
    /// were read, this line needs a quadratic time.
    #[test]
    fn many_git_programs_read_each_option_once() {
        let lines = |n| vec!["nice -a git ".to_owned() + &"-C git ".repeat(n) + "log"];
        assert_linear(10_000, lines, some);
        assert!(some(&lines(10_000)[0]));
    }

    #[test]
    fn sudo_as_a_program_and_the_bash_startup_paths_are_refused() {
        for line in [
            "sudo",
            "sudo -s",
            "sudo -i",
            "sudo -s echo",
            "sudo -e f",
            "echo x | sudo -s",
            "doas -s",
            "/usr/bin/sudo rm x",
            "/usr/bin/doas rm x",
            "sudo -h host echo x",
            "nice sudo",
            "sudo -u root &>f echo x",
            "bash -c 'sudo -s'",
            "unset SHLVL",
            "unset SHLVL; bash -c :",
            "bash -c 'unset X'",
            "/bin/unset X",
            "command unset X",
            "builtin unset X",
            "bash -c : < /dev/tcp/h/1",
            "cat < /dev/udp/h/1",
            "cat < '/dev/t'cp/h/1",
            "cat < \"/dev/u\"dp/h/1",
            "cat < /dev/t\\cp/h/1",
            "cat < /dev/t\\\ncp/h/1",
            "bash -c 'cat < /dev/t\\cp/h/1'",
            "echo \"see /dev/tcp/ docs\"",
        ] {
            assert!(!some(line), "{line:?}");
        }
        for line in [
            "sudo rm x",
            "sudo -u root rm x",
            "doas rm x",
            "ls /dev/null",
            "ls /dev/tcp",
            "echo unset",
            "echo sudo",
        ] {
            assert!(some(line), "{line:?}");
        }
    }

    #[test]
    fn long_lines_finish_in_linear_time() {
        let lines = |n: usize| {
            vec![
                "TZ=UTC ls; ".repeat(n),
                "TZ=UTC ".repeat(n) + "ls",
                "TZ=UTC ".repeat(n),
                "sudo ".to_owned() + &"TZ=UTC ".repeat(n) + "ls",
                "sudo TZ=UTC ".repeat(n) + "ls",
                "bash -c 'TZ=UTC ls'; ".repeat(n),
                (0..n).map(|k| format!("bash -c 'ls {k}'; ")).collect(),
                "ls &>f TZ=UTC ".repeat(n),
                "nice -n 5 ".repeat(n) + "ls",
                "nice -n 5 ls {a; ".repeat(n),
                format!("nice -n {} ls", "{a".repeat(n)),
                format!("nice -n {} ls", "{'.'a".repeat(n)),
                format!("nice -n 5 {} ls", "<5 ".repeat(n)),
                format!("nice -n 5 <{} ls", "5".repeat(n)),
                format!("nice {} ls", "-n {5} ".repeat(n)),
                "ls <&0 ".repeat(n),
                "TZ=UTC <&0 ls &>f x; ".repeat(n),
                format!("ksh '{}'", "TZ=UTC ls; ".repeat(n)),
                "git status; ".repeat(n),
                "git log ".to_owned() + &"-n5 ".repeat(n),
                "git ".to_owned() + &"-C git ".repeat(n) + "status",
                "find . ".to_owned() + &"-name x ".repeat(n),
                "fd a ".to_owned() + &"-H ".repeat(n),
                "nice ".to_owned() + &"-a git ".repeat(n),
                "nice ".to_owned() + &"-a git -C ".repeat(n),
                "nice ".to_owned() + &"-a find ".repeat(n),
                "nice ".to_owned() + &"-a git rebase ".repeat(n),
                "echo ".to_owned() + &"> a ".repeat(n),
                "echo > a; ".repeat(n),
                "ls ".to_owned() + &"/dev/ ".repeat(n),
                "ls ".to_owned() + &"/dev/t\\\n".repeat(n),
                "sudo ".repeat(n) + "ls",
                "<&-x ".repeat(n),
                "env _ ".repeat(n) + "ls",
                "echo a[ ".repeat(n),
            ]
        };
        assert_linear(2_000, lines, some);
    }
}
