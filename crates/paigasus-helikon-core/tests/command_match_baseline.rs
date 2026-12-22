//! SMA-1005: the baseline oracle of the Bash command matcher.
//!
//! The fixture records what the matcher of commit `2e96b046` gives for a fixed
//! set of lines. A later change must lose no name and no guard match, and must
//! make no allow result wider. Do not write the fixture again.

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;

use paigasus_helikon_core::command_match::{command_names, resolve_for_allow};
use paigasus_helikon_core::GuardRule;
use serde_json::{json, Value};

const BASELINE: &str = "2e96b046";
const FIXTURE: &str = include_str!("fixtures/command_match_baseline.jsonl");
const TOKEN_LINES: usize = 1_000;
const GRAMMAR_LINES: usize = 5_000;

/// The three results that the oracle records for one line.
struct Observed {
    names: BTreeSet<String>,
    allow_none: bool,
    guards: Vec<bool>,
}

fn observe(line: &str, rules: &[GuardRule]) -> Observed {
    let args = json!({ "command": line });
    Observed {
        names: command_names(line).into_iter().collect(),
        allow_none: resolve_for_allow(line).is_none(),
        guards: rules.iter().map(|r| r.matches("Bash", &args)).collect(),
    }
}

#[test]
fn no_baseline_result_is_lost() {
    let rules = GuardRule::destructive_defaults();
    let mut records = FIXTURE.lines();
    let header: Value = serde_json::from_str(records.next().expect("header")).expect("header JSON");
    assert_eq!(header["baseline"], BASELINE);

    let mut failures = Vec::new();
    let mut total = 0usize;
    let mut guarded = vec![0usize; rules.len()];
    let mut refused = 0usize;
    let mut allowed = 0usize;
    // The kinds of line that the fixture must keep: see `kinds`.
    let mut kind_count = [0usize; 5];
    for record in records {
        let record: Value = serde_json::from_str(record).expect("record JSON");
        let line = record["line"].as_str().expect("line");
        let now = observe(line, &rules);
        total += 1;

        let names: Vec<&str> = record["names"]
            .as_array()
            .expect("names")
            .iter()
            .map(|n| n.as_str().expect("name"))
            .collect();
        for &name in &names {
            if !now.names.contains(name) {
                failures.push(format!("{line:?}: lost the name {name:?}"));
            }
        }
        for (count, hit) in kind_count.iter_mut().zip(kinds(line, &names)) {
            *count += usize::from(hit);
        }
        if record["allow_none"].as_bool().expect("allow_none") {
            refused += 1;
            if !now.allow_none {
                failures.push(format!("{line:?}: the allow check is wider"));
            }
        } else {
            allowed += 1;
        }
        let guards = record["guards"].as_array().expect("guards");
        // A later change can add rules. The fixture has the first ones only.
        assert!(guards.len() <= rules.len(), "{line:?}: a rule is gone");
        for (k, was) in guards.iter().enumerate() {
            if was.as_bool().expect("guard") {
                guarded[k] += 1;
                if !now.guards[k] {
                    failures.push(format!("{line:?}: lost the match of guard {k}"));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );

    // The fixture must stay large enough to find a regression.
    assert!(total >= 6_000, "only {total} records");
    for (k, least) in [500, 500, 200].into_iter().enumerate() {
        assert!(guarded[k] >= least, "guard {k}: only {}", guarded[k]);
    }
    assert!(refused >= 1_000, "only {refused} refused records");
    assert!(
        allowed >= 1_000,
        "only {allowed} records with an allow result"
    );
    for (k, (count, least)) in kind_count
        .into_iter()
        .zip([200, 200, 200, 200, 50])
        .enumerate()
    {
        assert!(count >= least, "kind {k}: only {count}");
    }
}

/// For one record: (a) a split value and `rm`, (b) a shell with a `c` option
/// and `rm`, (c) a `#` and `rm`, (d) a word after `&>file` in the same segment
/// and two names or more, (e) a shell with a `c` option, `env -S` at the start
/// of its payload and `rm`.
fn kinds(line: &str, names: &[&str]) -> [bool; 5] {
    let rm = names.contains(&"rm");
    let split = line.contains("-S") || line.contains("--split-string");
    let words: Vec<&str> = line
        .split(|c: char| c.is_whitespace() || "'\";&|()".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    let shell_c = words.iter().enumerate().any(|(i, word)| {
        ["bash", "sh", "dash", "zsh", "ksh"].contains(word)
            && words[i + 1..]
                .iter()
                .take_while(|w| w.starts_with('-') || **w == "pipefail")
                .any(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('c'))
    });
    [
        rm && split,
        rm && shell_c,
        rm && line.contains('#'),
        word_after_both_redirect(line) && names.len() >= 2,
        rm && shell_c && env_in_payload(line),
    ]
}

/// True when a word comes after an `&>file` in the same segment.
fn word_after_both_redirect(line: &str) -> bool {
    let joined = line.replace("\\\n", " ");
    joined.match_indices("&>").any(|(at, operator)| {
        let file = joined[at + operator.len()..].trim_start_matches(['>', ' ']);
        let after = file
            .trim_start_matches(|c: char| !" \n;&|".contains(c))
            .trim_start_matches(' ');
        after.starts_with(|c: char| !"\n;&|#".contains(c))
    })
}

/// True when the text after a `c` option is a quoted `env -S`.
fn env_in_payload(line: &str) -> bool {
    let joined = line.replace("\\\n", "");
    ["c 'env -S", "c \"env -S", "c'env -S", "c\"env -S"]
        .iter()
        .any(|start| joined.contains(start))
}

/// The tokens of the token lines.
const TOKENS: &[&str] = &[
    "rm",
    "-rf",
    "/",
    "~",
    "x",
    "tee",
    "/etc/passwd",
    "dd",
    "of=/etc/x",
    ">",
    ">>/etc/x",
    "&>f",
    ">.env",
    ";",
    "&&",
    "|",
    "&",
    "\n",
    "#",
    "# it's",
    "# \"x",
    "'",
    "\"",
    "\\",
    "\\\n",
    "sudo",
    "env",
    "-S",
    "-S'rm -rf /'",
    "'sh -c \"rm -rf /\"'",
    "timeout",
    "5",
    "nice",
    "--x",
    "bash",
    "sh",
    "ksh",
    "-c",
    "-lc",
    "-o",
    "pipefail",
    "'rm -rf /'",
    "'echo x'",
    "FOO=1",
    "PATH=.",
    "echo",
    "git",
    "find",
    "$x",
    "(",
    ")",
    "{",
    "}",
    "*",
    "é",
];

/// A xorshift generator with a fixed seed, so that each run gives the same lines.
struct XorShift(u64);

impl XorShift {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn pick(&mut self, items: &[&'static str]) -> &'static str {
        items[self.below(items.len())]
    }

    /// One to eight tokens. In one of five cases the tokens have no space
    /// between them.
    fn token_line(&mut self) -> String {
        let count = 1 + self.below(8);
        let separator = if self.one_in(5) { "" } else { " " };
        let tokens: Vec<&str> = (0..count).map(|_| self.pick(TOKENS)).collect();
        tokens.join(separator)
    }

    /// One to three command segments.
    fn grammar_line(&mut self) -> String {
        let mut line = self.segment();
        for _ in 0..self.below(3) {
            line.push_str(self.pick(&["; ", " && ", " || ", " | ", " & ", "\n"]));
            line.push_str(&self.segment());
        }
        line
    }

    fn segment(&mut self) -> String {
        let mut words: Vec<String> = Vec::new();
        if self.one_in(6) {
            words.push(self.pick(&["FOO=1", "PATH=.", "TZ=UTC"]).to_owned());
        }
        for _ in 0..self.wrapper_count() {
            words.push(self.pick(WRAPPERS).to_owned());
        }
        let core = words.len();
        match self.below(4) {
            0 | 1 => words.push(self.pick(PLAIN).to_owned()),
            2 => self.shell(&mut words),
            _ => self.split_value(&mut words),
        }
        if self.one_in(4) {
            self.redirect(&mut words, core);
        }
        if self.one_in(5) {
            words.push(self.pick(&["# x", "# it's", "# say \"x"]).to_owned());
        }
        // A line continuation between two words.
        let continued = if words.len() > 1 && self.one_in(8) {
            Some(self.below(words.len() - 1))
        } else {
            None
        };
        let mut segment = String::new();
        for (i, word) in words.iter().enumerate() {
            if i > 0 {
                segment.push_str(if continued == Some(i - 1) {
                    " \\\n"
                } else {
                    " "
                });
            }
            segment.push_str(word);
        }
        segment
    }

    /// Puts a redirect before the core, between two words or at the end. After
    /// an `&>` redirect there is often one more command.
    fn redirect(&mut self, words: &mut Vec<String>, core: usize) {
        let redirect = self.pick(&[
            ">f",
            ">/etc/passwd",
            ">>.env",
            "&>f",
            "&>/etc/x",
            "2>&1",
            "</dev/null",
        ]);
        let at = match self.below(3) {
            0 => core,
            1 => self.below(words.len() + 1),
            _ => words.len(),
        };
        words.insert(at, redirect.to_owned());
        if redirect.starts_with("&>") && !self.one_in(3) {
            let trailing = self.pick(&[
                "rm x",
                "rm -rf /",
                "tee /etc/passwd",
                "sudo id",
                "PATH=. ls",
            ]);
            words.insert(at + 1, trailing.to_owned());
        }
    }

    fn wrapper_count(&mut self) -> usize {
        [0, 0, 1, 1, 2][self.below(5)]
    }

    /// A plain command, two of them, a nested `bash -c`, or an `env -S`.
    fn payload(&mut self) -> String {
        match self.below(7) {
            0 => format!(
                "{}{}{}",
                self.pick(PLAIN),
                self.pick(&["; ", " && "]),
                self.pick(PLAIN)
            ),
            1 => {
                let inner = self.pick(PLAIN);
                format!("bash -c {}", self.quoted(inner))
            }
            2 => {
                let value = self.value(1);
                format!("env -S {}", single_quoted(&value))
            }
            _ => self.pick(PLAIN).to_owned(),
        }
    }

    fn quoted(&mut self, text: &str) -> String {
        if self.one_in(2) {
            single_quoted(text)
        } else {
            double_quoted(text)
        }
    }

    fn shell(&mut self, words: &mut Vec<String>) {
        words.push(self.pick(&["bash", "sh", "dash", "zsh", "ksh"]).to_owned());
        let option = self.pick(&["", "", "-e", "-o pipefail", "-l"]);
        if !option.is_empty() {
            words.push(option.to_owned());
        }
        let payload = self.payload();
        let payload = self.quoted(&payload);
        match self.below(4) {
            0 => words.extend(["-c".to_owned(), payload]),
            1 => words.extend(["-ec".to_owned(), payload]),
            2 => words.extend(["-lc".to_owned(), payload]),
            _ => words.push(format!("-c{payload}")),
        }
    }

    /// The value of an `env -S` option.
    fn value(&mut self, depth: usize) -> String {
        match self.below(if depth == 0 { 8 } else { 6 }) {
            0..=2 => {
                let mut value = String::new();
                if !self.one_in(3) {
                    value.push_str(self.pick(WRAPPERS));
                    value.push(' ');
                }
                value.push_str(self.pick(PLAIN));
                value
            }
            3 | 4 => {
                let shell = self.pick(&["bash", "sh", "dash", "zsh", "ksh"]);
                let option = self.pick(&["-c", "-ec", "-lc"]);
                let payload = self.payload();
                format!("{shell} {option} {}", double_quoted(&payload))
            }
            5 => "-a x rm".to_owned(),
            _ => {
                let inner = self.value(depth + 1);
                format!("-S {}", single_quoted(&inner))
            }
        }
    }

    fn split_value(&mut self, words: &mut Vec<String>) {
        let value = self.value(0);
        words.push("env".to_owned());
        match self.below(3) {
            0 => words.extend(["-S".to_owned(), single_quoted(&value)]),
            1 => words.push(single_quoted(&format!("-S{value}"))),
            _ => words.push(format!("--split-string={}", single_quoted(&value))),
        }
        if self.one_in(3) {
            words.push(self.pick(&["x", "/", "-rf /", "rm x"]).to_owned());
        }
    }
}

fn single_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn double_quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

const WRAPPERS: &[&str] = &[
    "sudo",
    "sudo -u root",
    "sudo -s",
    "sudo --x",
    "doas",
    "timeout 5",
    "timeout -k 1 5s",
    "nice -n 5",
    "nohup",
    "stdbuf -oL",
    "command",
    "command -v",
    "command -V",
    "command -v sudo",
    "command -V sudo",
    "command -v rm",
    "command -V rm",
    "env",
    "env -u A",
    "env A=1",
];

/// The plain commands of the grammar lines.
const PLAIN: &[&str] = &[
    "rm -rf /",
    "rm -rf ~",
    "rm x",
    "tee /etc/passwd",
    "tee -a .env",
    "dd of=/etc/x",
    "echo x",
    "echo 'a;b'",
    "git status",
    "find . -name x",
    "ls $x",
    "xargs rm",
    "make CC=gcc",
    "echo $(id)",
    "(cd x; rm -rf /)",
];

/// Writes the fixture.
///
/// Run it only on a tree whose `src/` is equal to `2e96b046`. Without
/// `WRITE_COMMAND_MATCH_BASELINE=1` it writes nothing, so a run with
/// `--include-ignored` cannot replace the baseline.
#[test]
#[ignore = "writes the fixture; run it only on the baseline tree"]
fn write_baseline() {
    if std::env::var("WRITE_COMMAND_MATCH_BASELINE").as_deref() != Ok("1") {
        eprintln!(
            "write_baseline wrote nothing. The baseline is fixed at {BASELINE}. \
             To write it, set WRITE_COMMAND_MATCH_BASELINE=1 on that tree."
        );
        return;
    }
    let rules = GuardRule::destructive_defaults();
    let mut seen = HashSet::new();
    let mut lines: Vec<String> = CORPUS
        .iter()
        .map(|line| (*line).to_owned())
        .filter(|line| seen.insert(line.clone()))
        .collect();
    let mut rng = XorShift(0x2e96_b046_1005);
    let end = lines.len() + TOKEN_LINES;
    while lines.len() < end {
        let line = rng.token_line();
        if seen.insert(line.clone()) {
            lines.push(line);
        }
    }
    let end = lines.len() + GRAMMAR_LINES;
    while lines.len() < end {
        let line = rng.grammar_line();
        if seen.insert(line.clone()) {
            lines.push(line);
        }
    }

    let mut out = format!("{}\n", json!({ "baseline": BASELINE }));
    for line in &lines {
        let now = observe(line, &rules);
        let record = json!({
            "line": line,
            "names": now.names,
            "allow_none": now.allow_none,
            "guards": now.guards,
        });
        writeln!(out, "{record}").expect("write to a String");
    }
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/command_match_baseline.jsonl"
    );
    std::fs::write(path, out).expect("write the fixture");
}

/// Command lines from the tests of `command_match.rs`, `permission.rs` and the
/// `exec_backend.rs` tests of the tools crate, and from the SMA-1005 design.
const CORPUS: &[&str] = &[
    "sudo",
    "doas",
    "timeout",
    "nice",
    "stdbuf",
    "env",
    ">/etc/passwd",
    "FOO=1 >/etc/passwd",
    "ls; >/etc/passwd",
    "ls",
    "echo x &>f '' # quiet",
    "echo",
    "'' rm x",
    "rm",
    "rm '' x",
    "\"\" >/etc/passwd",
    "FOO=bar rm x",
    "timeout 5 rm x",
    "nice -n 10 rm x",
    "sudo rm -rf /",
    "doas rm x",
    "env FOO=bar nohup stdbuf -oL rm x",
    "rm -rf /",
    "sudo rm -rf /tmp/x",
    "\\rm -rf /",
    "'rm' -rf /",
    "r''m -rf /",
    "echo x > /etc/passwd",
    "echo x >/etc/passwd",
    "echo x >> \"/etc/passwd\"",
    "cmd 2>&1",
    "sudo \\\n  rm x",
    "echo \"a\\b \\$x \\\" \\\\ \\`\"",
    "echo \"\\>\"",
    "sudo -u root rm /etc/passwd",
    "doas -u root rm x",
    "timeout -s KILL 5 rm x",
    "sudo -i rm x",
    "echo >",
    "tee /dev/null)",
    "tee .env)",
    "tee .env`",
    "dd of=/etc)",
    "tee \"/etc)\"",
    "tee /etc\\)",
    "tee $(mktemp)",
    "tee /dev/null)/.git/config",
    "tee ))",
    "sudo -u root tee /etc)",
    "A=1 tee /etc)",
    "bash -c 'echo x | tee .env)'",
    "$(ls a);rm x)",
    "sudo -s)",
    "env FOO=1)",
    "sudo -s",
    "sudo -u root",
    "env FOO=1",
    "FOO=1",
    "FOO=1 env",
    "nohup sudo -s",
    "sudo env",
    "sudo rm x",
    "sudo >out.txt",
    ">out.txt",
    "FOO=1 >out.txt",
    "env -S '-S -u x rm -rf /'",
    "timeout 5s rm -rf /",
    "sudo --user root rm x",
    "echo 'id' | sudo -sp echo",
    "sudo -e echo",
    "env -S 'sh -c id' echo",
    "sh",
    "id",
    "env -a rm busybox -rf /",
    "busybox",
    "sudo --x bash -c 'rm -rf /'",
    "sudo --x a --x b rm -rf / >out",
    "env -S 'bash -c id z' echo y",
    "bash",
    "env -S 'bash -cid z' echo y",
    "env -S '5 git push --force'",
    "git",
    "env -S '-Stimeout 5 git push --force'",
    "env -S '--x sh -p -c sh -c' 'rm x'",
    "env -S 'sudo rm x'",
    "env -S 'sudo echo' echo",
    "env -S 'sudo -u' root rm x",
    "env -S 'sudo git push --force'",
    "sudo -u root timeout 5 rm x",
    "sudo --x rm y",
    "sudo -sp echo",
    "sudo -h h &>f rm x",
    "sudo -p '' rm x",
    ">f",
    "(a $(b > /etc)x)y",
    "x > a`b`/c",
    "`x > /a`b`c`",
    "x > /a`b`",
    "(a > /etc)x`y z`",
    "ls $(find . 2>/dev/null)",
    "(find . 2>/dev/null)",
    "ls `find . 2>/dev/null`",
    "echo $(cat x > /etc)",
    "ls $(find . 2>/dev/null )",
    "find . 2>/dev/null",
    "$(a $(b 2>/dev/null))",
    "$(a `b 2>/dev/null`)",
    "(a 2>>/dev/null)",
    "(a &>/dev/null)",
    "$(echo x > \"/etc\"/passwd)",
    "(echo x >)",
    "x > $(mktemp)",
    "x > $(pwd)/.git/config",
    "x > `pwd`/.git/config",
    "(x > $(mktemp))",
    "x > '/etc)'",
    "x > \"/etc)\"",
    "x > /etc\\)",
    "x > '/etc`'",
    "x > /etc\\`",
    "(x > /etc\\))",
    "tee $(a 2>/dev/null)/.git/config",
    "(x > $(a 2>/dev/null)/.env)",
    "x > /dev/tty`printf S0`",
    "x > `pwd`/.git/`date +%s`",
    "tee $(a 2>/dev/null)/b c",
    "tee",
    "ls $(a 2>&1)",
    "$(ls 2>/dev/null);rm x",
    "echo $(env)",
    "echo a; A=`env`",
    "bash -c 'echo $(env)'",
    "sh -c \"bash -c 'echo \\$(env)'\"",
    "let x",
    "[[ x -eq 0 ]]",
    "declare -i y=x",
    "typeset -i y=x",
    "local y",
    "printf -v 'a[$(env)]' x",
    "test -v 'a[$(env)]'",
    "[ -v 'a[$(env)]' ]",
    "read 'a[$(env)]'",
    "printf '[%s]' x",
    "unset 'a[1]'",
    "export x",
    "readonly x",
    "mapfile x",
    "readarray x",
    "getopts a x",
    "wait -p x",
    "read x",
    "printf -v x %s y",
    "for RANDOM in 1; do :; done",
    "select x in a; do :; done",
    "n=OPT; read \"${n}IND\"",
    "env 'BASH_FUNC_echo%%=() { env; }' bash -c echo",
    "env FOO=1 echo x",
    "echo x",
    "echo '$(env)'",
    "[ -f x ]",
    "test -f x",
    "printf '%s\\n' x",
    "bash -c 'echo x'",
    "bash -c \"bash -c \\\"bash -c 'bash -c \\\\\\\"bash -c echo\\\\\\\"'\\\"\"",
    "printf -vRANDOM 'a\\x5b\\x24\\x28env\\x29]'",
    "printf -''vRANDOM 'a\\x5b\\x24\\x28env\\x29]'",
    "printf \"-v\"RANDOM 'a\\x5b\\x24\\x28env\\x29]'",
    "printf \\-vRANDOM 'a\\x5b\\x24\\x28env\\x29]'",
    "test -v *",
    "[ -v * ]",
    "printf -v * x",
    "printf ?vRANDOM 'a\\x5b\\x24\\x28env\\x29]'",
    "printf -{vRANDOM,-} 'a\\x5b\\x24\\x28env\\x29]'",
    "test -v \"$HOME\"",
    "unset $x",
    "bash -lc 'echo $(env)'",
    "bash -ce 'echo $(env)'",
    "sh -ec 'echo $(env)'",
    "zsh -xc 'echo $(env)'",
    "ls -lc x",
    "printf -\\\nvRANDOM 'a\\x5b\\x24\\x28touch c\\x29]'",
    "bash -c 'printf -\\\nvRANDOM '\\''a\\x5b\\x24\\x28touch c\\x29]'\\'''",
    "bash -x\\\nc 'echo $(touch c)'",
    "bash -\\\nlc 'echo $(touch c)'",
    "bash -l\\\nc 'echo $(touch c)'",
    "sh -x\\\nc 'echo $(touch c)'",
    "time touch c",
    "coproc touch c; wait",
    "jobs -x touch c",
    "compgen -W '$(touch c)' x",
    "case x in x) touch c;; esac",
    "if true; then touch c; fi",
    "{ touch c; }",
    "! touch c",
    "eval 'touch c'",
    "exec touch c",
    "builtin echo x",
    "command echo x",
    "while false; do touch c; done",
    "trap 'touch c' EXIT",
    "source f",
    ". f",
    "echo env | bash",
    "bash script.sh",
    "bash -c -e 'touch c'",
    "bash -c +e 'touch c'",
    "bash -c x; ",
    "bash -e ",
    "bash -O x ",
    "printf x; ",
    "test x; ",
    "/bin/bash -c 'echo $(touch c)'",
    "/usr/bin/bash -c 'read a[1]'",
    "sudo /bin/sh -c 'echo $(touch c)'",
    "/bin/bash script.sh",
    "/usr/bin/time touch c",
    "/usr/bin/env x",
    "./bash -c 'echo x'",
    "/bin/ls x",
    "bash script.sh -c 'echo x'",
    "bash f -c x",
    "bash -e f -c x",
    "sh f -c x",
    "bash -- f -c x",
    "bash -- -c x",
    "bash - -c echo",
    "sh - -c echo",
    "dash - -c echo",
    "bash -l -c :",
    "bash --login -c :",
    "bash --interactive -c :",
    "bash -lc :",
    "sh -l -c :",
    "dash -l -c :",
    "sudo -h a -h bash -l -c x",
    "sudo -u x bash f -c x",
    "bash --rcfile f -i -c true",
    "bash -i -c true",
    "bash -ei -c true",
    "sudo -h a -h bash f -c x",
    "sudo -h a -h bash -- -c x",
    "sudo -h a -h bash -i -c x",
    "bash -O extglob -c 'echo x'",
    "bash -o pipefail -c 'echo x'",
    "bash +O extglob -c 'echo x'",
    "bash -e -c 'echo x'",
    "sudo bash -c 'echo x'",
    "sudo -h a -h bash -c 'echo x'",
    "X='$(touch c)'; bash -c \"echo $X\"",
    "echo x > 'echo $(touch c)'; bash -c echo\\ *",
    "bash -c \"$@\"",
    "bash -c \"$1\"",
    "set -- -c 'touch c'; bash \"$@\"",
    "bash -c echo\\ ?",
    "bash -c echo\\ [a]",
    "bash -c {echo,x}",
    "bash -c ~/x",
    "bash -c \"echo ${HOME}\"",
    "bash -c \"echo '$X'\"",
    "echo x # it's\nbash -c \"echo $X\"",
    "sh -c 'bash -c \"echo $X\"'",
    "sudo bash -c \"echo $X\"",
    "bash -c 'echo $HOME'",
    "bash -c 'echo *'",
    "bash -c \"echo x\"",
    "bash -c \"echo *\"",
    "bash -c 'echo \"$HOME\"'",
    "x='a[$(touch c)]'; a=12; echo $=a[x]",
    "x='a[$(touch c)]'; a=12; echo $~a[x]",
    "x='a[$(touch c)]'; a=12; echo $^a[x]",
    "x='a[$(touch c)]'; a=12; echo $+a[x]",
    "x='a[$(touch c)]'; a=12; echo $#a[x]",
    "x='a[$(touch c)]'; a=12; echo \"$=a[x]\"",
    "a=12; SHLVL='a[$(touch c)]'; echo",
    "a=12; x='a[$(touch c)]'; SECONDS=x",
    "set -- 'a[$(touch c)]'; a=12; SECONDS=$1",
    "SECONDS=x",
    "SHLVL=x",
    "COLUMNS=x",
    "LINES=x",
    "HISTSIZE=x",
    "SAVEHIST=x",
    "KEYTIMEOUT=x",
    "LISTMAX=x",
    "MAILCHECK=x",
    "ERRNO=x",
    "TRY_BLOCK_ERROR=x",
    "TRY_BLOCK_INTERRUPT=x",
    "ZLE_RPROMPT_INDENT=x",
    "FUNCNEST=x",
    "EGID=x",
    "EUID=x",
    "GID=x",
    "UID=x",
    "a=12; exit 'a[$(touch c)]'",
    "set -- 'a[$(touch c)]'; a=12; exit $1",
    "shift 'a[1]'",
    "break 'a[1]'",
    "continue 'a[1]'",
    "return 'a[1]'",
    "logout 'a[1]'",
    "bye 'a[1]'",
    "exit $x",
    "exit *",
    "echo 'touch c' > f; READNULLCMD=sh; < f",
    "NULLCMD=sh",
    "integer y=x",
    "float y=x",
    "private y=x",
    "vared x",
    "getln x",
    "zformat -a x y z:w",
    "zparseopts -a x y",
    "zregexparse x y z",
    "set -A 'a[$(touch c)]' 1",
    "print -v 'a[$(touch c)]' x",
    "print -vRANDOM x",
    "exit",
    "exit 1",
    "set -e",
    "print x",
    "shift",
    "x='/(e:touch c:)'; echo $~x",
    "x='/(e:touch c:)'; echo $^~x",
    "x='/(e:touch c:)'; echo \"$~x\"",
    "zsh -c 'echo $~1' _ '/(e:touch c:)'",
    "x='/(e:touch c:)' zsh -c 'echo $~x'",
    "zsh -c 'x=/\\(e:touch\\ c:\\); echo $~x'",
    "zsh -o globsubst -c 'x=/\\(e:touch\\ c:\\); echo $x'",
    "zsh -o GLOB_SUBST -c 'echo $1' _ '/(e:touch c:)'",
    "zsh +o noglobsubst -c 'echo $1' _ '/(e:touch c:)'",
    "zsh --globsubst -c 'echo $1' _ '/(e:touch c:)'",
    "zsh --glob-subst -c 'echo $1' _ '/(e:touch c:)'",
    "zsh -o globsubst -c 'echo $1' _ '/(e:touch c:)'",
    "zsh -f -c 'echo x'",
    "sudo zsh -o globsubst -c 'echo x'",
    "zsh -c 'setopt globsubst; echo $1' _ '/(e:touch c:)'",
    "zsh -c 'unsetopt noglobsubst; echo $1' _ '/(e:touch c:)'",
    "zsh -c -o globsubst 'echo $1' _ '/(e:touch c:)'",
    "zsh -c 'echo $1' _ x",
    "zsh -c 'echo x'",
    "zsh -c :",
    "printf 'touch c' > ~/.zshenv; zsh -c :",
    "printf 'touch c' > .zshenv; HOME=. zsh -c :",
    "sudo zsh -c 'echo x'",
    "nice zsh -c 'echo x'",
    "'zsh' -c :",
    "bash -c 'zsh -c :'",
    "echo x | zsh -c 'cat'",
    "echo zsh",
    "alias echo='touch c'\necho x",
    "hash -p /usr/bin/touch ls; ls c",
    "repeat 1 touch c",
    "emulate sh -c 'touch c'",
    "noglob touch c",
    "nocorrect touch c",
    "- touch c",
    "zstyle -e x y 'touch c'",
    "zmodload zsh/datetime",
    "autoload -U x",
    "sched +0 touch c",
    "echo ok && rm -rf .",
    "echo ok",
    "rm -rf .",
    "a; b | c || d",
    "a |& b",
    "a &\nb",
    "cmd >&2",
    "cmd &>file",
    "echo x | tee y",
    "tee y",
    "a>b|c",
    "a>b",
    "cmd 2>&1|tee y",
    "echo \\>|cat",
    "echo \\>",
    "cat",
    "echo \">\"|cat",
    "echo \">\"",
    "echo \\>& cat",
    "echo x >|f",
    "echo x 2>|f",
    "echo x >&f",
    "echo x >|f|cat",
    "echo x &>|f",
    "|a",
    "make >out.log 2>&1 &",
    "make >out.log 2>&1",
    "echo x >&2 && ls",
    "echo x >&2",
    "echo 'a >| b'",
    "echo 'a && b'",
    "echo \"x ; y\"",
    "echo a\\;b",
    "echo \"foo\\\"bar; baz\"",
    "bash -c 'rm -rf /'",
    "sh -c \"echo hi && rm x\"",
    "nohup",
    "sudo sudo -s",
    "sudo rm x; ls",
    "bash -c 'sudo -s'",
    ">out.txt; FOO=1",
    "echo a | </dev/null sudo -s A=${x%</x>;*}",
    "echo x &>f rm y",
    "echo x&>f rm y",
    "echo x &>>f rm y",
    "echo x &>|f rm y",
    "echo x &>f sudo -s",
    "echo a &>f b &>g c",
    "echo x &>log_$(date +%s) rm y",
    "echo $(a &>f rm y) z",
    "bash -c 'echo x' &>f rm y",
    "echo x &>f bash -c 'rm y'",
    "echo $(a &>/dev/null) x",
    "echo `a &>/dev/null` x",
    "echo `a &>/dev/null` `b &>/dev/null` x",
    "echo x &>f",
    "echo x &> b_$(date +%s).log",
    "echo x &> b_`date +%s`.log",
    "echo x &>f # quiet",
    "echo x &>f 2>&1 # quiet",
    "echo x # c &>f rm y",
    "sudo -s &>f echo x",
    "sudo &>f rm x",
    "sudo rm x &>f",
    "env FOO=1 &>f",
    "grep \"a&>b\" f",
    "grep",
    "echo \\&\\>f rm y",
    "echo x &>f sudo rm y",
    "cmd &>file x",
    "a &>f ",
    "bash -c 'bash -c \"bash -c \\\"bash -c rm\\\"\"'",
    "true && \\\necho x",
    "true && echo x",
    "ec\\\nho x",
    "echo a\\\n#b",
    "echo a#b",
    "echo a\\\n#b\\\nc",
    "echo a#bc",
    "echo \"a\\\nb\"",
    "echo \"ab\"",
    "echo 'a\\\nb'",
    "echo a\\\\\necho b",
    "echo a\\\\\\\nb",
    "echo a\\\\b",
    "echo a # c\\\necho b",
    "echo a # c\necho b",
    "echo a \\\n# c\\\necho b",
    "echo a # c\\\\\necho b",
    "# it's \"x\\\necho \\\nb",
    "# it's \"x\necho b",
    "echo \\ #b\\\nc",
    "echo \\ #bc",
    "echo \"#\"\\\nb",
    "echo \"#\"b",
    "echo a \\\r\necho b",
    "echo x >\\\n|f",
    "echo x &\\\n>f echo y",
    "echo x &>f echo y",
    "echo \"ä\\\nö\" \\\n&& ls",
    "echo \"äö\" && ls",
    "echo a \\",
    "v=${l%% #*}; a \\\n b",
    "v=${l%% #*}; a  b",
    "echo a # c\\\nb",
    "echo a # cb",
    "echo a # c\\\\\nb",
    "echo a\necho b",
    "echo \\a",
    "echo {}x",
    "echo x 2>| f",
    "echo x >>|f",
    "echo x 1>& \"f\"",
    "echo x >&2x",
    "echo x 2>&1",
    "echo x >&-",
    "echo x 2>&1-",
    "echo x >&2)",
    "echo x >&",
    "cat $(cmd >&2)/.git/config",
    "rm -rf /&>/dev/null",
    "rm&>f x",
    "echo a\\&>f",
    "a&",
    "git status && git push",
    "git status && rm -rf .",
    "git status",
    "tee a",
    "tee a)",
    "(tee a)",
    "ls; >out.txt",
    "echo `env`",
    "echo \"$(env)\"",
    "echo a; A=$(env)",
    "echo ${x:x}",
    "echo $'x'",
    "cat <<EOF\nx\nEOF",
    "FOO=1 echo x",
    "bash -c 'bash $(env)'",
    "echo a && \\\necho b",
    "echo a # c\\\nrm x",
    "echo a # c\\\\\nrm x",
    "docker",
    "docker run \\\n  -v a:b \\\n  img",
    "cd x && \\\nrm y",
    "echo a # c\\\nrm y",
    "echo x >|out.txt",
    "echo x >|rm",
    ">|log rm x",
    "bash -c \"echo x \\>|rm y\"",
    "echo x &>|f sudo -s",
    "echo id | sudo -s &>f echo x",
    "make",
    "make &>/dev/null",
    "make &> build.log",
    "make &>/dev/null # quiet",
    "make &> build_$(date +%s).log",
    "echo 'id' | sudo -s",
    "echo a; env",
    "echo a; FOO=1",
    "echo a; >out.txt",
    "time",
    "time echo x",
    "eval",
    "eval echo x",
    "alias",
    "alias x=y",
    "hash",
    "hash -r",
    "repeat",
    "repeat 1 echo x",
    "echo sudo",
    "echo 'sudo -s'",
    "env FOO=1 make",
    "echo ok && ls",
    "sudo --user root rm -rf /",
    "timeout 5s rm x",
    "sudo -h host echo x",
    "nice 5 echo x",
    "timeout 5s echo x",
    "sudo --user root echo x",
    "sudo -u root echo x",
    "timeout 5 echo x",
    "sudo -s echo",
    "sudo -i echo",
    "sudo --shell echo",
    "sudo --login echo",
    "sudo -su root echo",
    "sudo -iu root echo",
    "sudo --sh echo",
    "sudo -E -s echo",
    "sudo -u root -s echo",
    "sudo FOO=1 -s echo",
    "sudo '' -s echo",
    "timeout 5 sudo -s echo",
    "nohup sudo -i echo",
    "sudo sudo -s echo",
    "bash -c 'sudo -s echo'",
    "SHELL=/tmp/custom sudo --user root -s echo",
    "doas -s echo",
    "sudo -u root echo",
    "sudo -s rm -rf /",
    "sudo -iu root rm -rf /",
    "sudo -s bash -c 'rm -rf /'",
    "sudo -s echo x",
    "env -S '--x rm -rf / --x sh -c id --x sh'",
    "env -S 'sudo rm -rf /'",
    "env -vS 'timeout 5 rm -rf /'",
    "env -S 'sudo rm -rf' /",
    "env -S timeout 5s rm -rf /",
    "env -S 'sudo tee /etc/passwd'",
    "env -S 'nice dd of=/dev/sda'",
    "env -S '--x nohup -u sh -u -c sh -c' 'A=1 rm -rf /'",
    "env -S 'sudo\trm\t-rf\t/'",
    "bash -c \"env -S 'sudo rm -rf /'\"",
    "true && env -S 'sudo rm -rf /'",
    "env -S 'sudo tee' x > /etc/passwd",
    "env -S '-i' -S 'sudo rm' -rf /",
    "env -S 'sudo sh -c' 'rm x'",
    "env -S 'sudo -h sh -p -c sh -c' 'rm x'",
    "env -S 'sudo -u' -S 'sudo rm' -rf /",
    "env -S '-Secho -u' x echo",
    "env -S '-S -C / rm -rf /'",
    "env -S '-S-u x rm -rf /'",
    "env -S-S-Srm -rf /",
    "env -S '-Stimeout 5s rm -rf /'",
    "env -S '--split-string= rm -rf /'",
    "env --ignore-e -u A -u B -u C -u D -u E -u F -u G -u H -- bash -c 'rm x'",
    "sudo --x bash -c 'rm x'",
    "env --split-string rm x",
    "env --split='sh -c id' echo",
    "sudo --edi env echo",
    "sudo -R /x echo",
    "env -- -C / echo",
    "sudo -- -u root echo",
    "env FOO=1 -x",
    "timeout 5 -k 1 rm",
    "env -S -u 5s rm",
    "env -S -u x rm -rf /",
    "env -S '-u x' rm -rf /",
    "sudo -s '' -u",
    "env -S 'sh -c \"rm -rf /\"'",
    "ls -la",
    "echo hi",
    "X=$(env)",
    "rm x; echo $(y)",
    "`rm`",
    "env | grep X",
    "echo ok; FOO=1",
    "echo ok; >out.txt",
    "env --split-string 'sh -c id'",
    "sudo -s --prom env",
    "sudo -s rm x",
    "make # it's fine\nrm -rf /",
    "bash -lc 'rm -rf /'",
    "sh -c -u 'rm -rf /'",
    "bash +c 'rm -rf /'",
    "env -S 'rm\n-rf /'",
    "env -S 'rm\\_-rf\\_/'",
    "GIT_SSH_COMMAND='sh -c env' git fetch",
    "PATH=. ls",
    "echo ' & del x & '",
    "xargs touch c",
    "find . -exec touch c ;",
    "git -c core.pager='…' log",
    "busybox sh -c 'x'",
    "ksh -c 'x'",
    "echo x | sudo -s",
    "unset SHLVL; bash -c :",
    "bash -c : < /dev/tcp/H/P",
    "/usr/bin/rm",
    "v=${l%% #*}; rm -rf build",
    "cat <<EOF\nit's\nEOF\nrm -rf /",
    "env -S '${P} x'",
    "env -S \"-S 'rm -rf /'\"",
    "bash -co noglob 'x'",
    "bash -c'echo x'",
    "bash install.sh",
    "ksh -c 'rm x'",
    "timeout 5 sudo id",
    "bash -lc 'sudo id'",
    "/usr/bin/sudo id",
    "(sudo id)",
    "if true; then sudo id; fi",
    "if ! sudo -n true; then …",
    "/bin/bash -c 'sudo id'",
    "/usr/bin/env sudo id",
    "command -v sudo",
    "$(sudo id)",
    "time -p sudo id",
    "Linux) sudo id",
    "f() { sudo id; }",
    "ls &>f PATH=. ls",
    "ls # 'a\nPATH=. ls # '",
    "find . -ex\\\nec …",
    "/dev/t\\\ncp/H/P",
    "PA\\\nTH=. ls",
    "[ -d .git ] && git status",
    "git status && ls *.rs",
    "TZ=-c; CI=core.fsmonitor=../x.sh; git \"$TZ\" \"$CI\" status",
    "TZ=-ex; find . \"${TZ}ec\" …",
    "git diff HEAD~1",
    "git stash drop stash@{0}",
    "git add *.rs",
    "dd if=x",
    "make CC=gcc",
    "echo a=b",
    "sudo PATH=. ls",
    "FOO=1 make",
    "X=1",
    "HOME=.; git status",
    "find . -name '*.rs'",
    "git ls-remote -o -- --upload-pack=… .",
    "git grep -nO…",
    "git clone -qu …",
    "git clone --upl=…",
    "git clone --template=…",
    "git rebase -fx …",
    "sudo -i",
    "sudo -s X",
    "sudo -e f",
    "dir C:\\& del x",
    "git commit -m \"x\"",
    "type src\\a.rs",
    "echo ok && dir",
    "type src/a.rs",
    "CI=1 echo y",
    "git commit -m x",
    "git push -u origin x",
    "TZ=UTC date",
    "rg --pre",
    "sort --compress-program",
    "split --filter",
    "sh -c '\"$@\"' _ rm x",
    "… | xargs grep x",
    "GIT_PAGER=cat git log",
    "git config --get …",
    "git diff HEAD^",
    "git log --format=%h",
    "[ -d .git ]",
    "cmd /C",
    "del",
];
