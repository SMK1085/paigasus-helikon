//! Test: the values that the API returned in the probes fit the input and the output schema.
//!
//! The probe folder holds the cases and the response bodies (SMA-848, R2.1). Each body that has a
//! value gives one check. The input schema S must accept the value. Cases 19 and 51 are the
//! documented exceptions: there the API returns a value that S rejects. When the transform of S
//! gives S', S' must give the same verdict as S.
//!
//! The test panics when the probe folder is missing. It never skips.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::native_schema::native_output_schema;

/// The cases where the API returns a value that S rejects. Case 19: the API does not enforce
/// `pattern`. Cases 50 and 51: the API merges `allOf` members as a union of structs. See spec
/// R2.1 (`docs/superpowers/specs/2026-12-10-sma-848-anthropic-forced-tool-choice-design.md`).
const API_DIFFERS: [u32; 3] = [19, 50, 51];

/// The fewest values that the test must check.
const MIN_CHECKED: usize = 30;

fn probe_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/superpowers/probes/2026-12-11-sma-848-closed-schema");
    assert!(
        dir.is_dir(),
        "the probe folder is missing: {}",
        dir.display()
    );
    dir
}

/// The (case number, schema) pairs of one `cases*.jsonl` file, in order.
fn read_cases(dir: &Path, file: &str) -> Vec<(u32, Value)> {
    let text = std::fs::read_to_string(dir.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap_or_else(|e| panic!("{file}: {e}"));
            let name = v["name"].as_str().expect("case name");
            let number = name
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| panic!("{file}: no case number in {name:?}"));
            (number, v["schema"].clone())
        })
        .collect()
}

/// The value in a response body, or `None` for an error body. `bedrock` selects the
/// direct-API shape or the Bedrock shape.
fn value_of(body: &Value, bedrock: bool) -> Option<Value> {
    let content = if bedrock {
        body.pointer("/output/message/content")?
    } else {
        body.get("content")?
    };
    let text: String = content
        .as_array()?
        .iter()
        .filter(|p| bedrock || p["type"] == "text")
        .filter_map(|p| p["text"].as_str())
        .collect();
    if text.is_empty() {
        return None;
    }
    Some(serde_json::from_str(&text).unwrap_or_else(|e| panic!("body text is not JSON: {e}")))
}

/// Check every value of one output folder against the cases. Returns the count of checked values.
fn check_folder(
    dir: &Path,
    folder: &str,
    cases: &[(u32, Value)],
    bedrock: bool,
    failures: &mut Vec<String>,
) -> usize {
    let mut checked = 0;
    for (i, (number, schema)) in cases.iter().enumerate() {
        let path = dir.join(folder).join(format!("{:03}.json", i + 1));
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue; // an error result: Bedrock has a `.err` file instead
        };
        let body: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{} is not JSON: {e}", path.display()));
        let Some(value) = value_of(&body, bedrock) else {
            continue; // an error body
        };
        let label = format!("{folder} case {number}");
        let s = jsonschema::validator_for(schema)
            .unwrap_or_else(|e| panic!("{label}: S does not compile: {e}"));
        let s_ok = s.is_valid(&value);
        let expected = !API_DIFFERS.contains(number);
        if s_ok != expected {
            failures.push(format!(
                "{label}: S verdict {s_ok}, expected {expected}, value {value}"
            ));
        }
        if let Ok(native) = native_output_schema(schema) {
            let p = jsonschema::validator_for(&native.schema)
                .unwrap_or_else(|e| panic!("{label}: S' does not compile: {e}"));
            let p_ok = p.is_valid(&value);
            if p_ok != s_ok {
                failures.push(format!(
                    "{label}: S verdict {s_ok}, S' verdict {p_ok}, value {value}"
                ));
            }
        }
        checked += 1;
    }
    checked
}

#[test]
fn probe_values_match_s_and_s_prime() {
    let dir = probe_dir();
    let mut cases = read_cases(&dir, "cases2.jsonl");
    cases.extend(read_cases(&dir, "cases3.jsonl"));
    let cases4 = read_cases(&dir, "cases4.jsonl");
    assert_eq!(cases.first().map(|c| c.0), Some(15));
    assert_eq!(cases.last().map(|c| c.0), Some(55));
    assert_eq!(cases4.first().map(|c| c.0), Some(56));

    let mut all = cases.clone();
    all.extend(cases4.iter().cloned());

    let mut failures = Vec::new();
    let mut checked = check_folder(&dir, "out-anthropic", &cases, false, &mut failures);
    checked += check_folder(&dir, "out-anthropic-cases4", &cases4, false, &mut failures);
    checked += check_folder(&dir, "out-bedrock", &all, true, &mut failures);

    eprintln!("probe values checked: {checked}");
    assert!(
        failures.is_empty(),
        "probe values failed:\n{}",
        failures.join("\n")
    );
    assert!(
        checked >= MIN_CHECKED,
        "only {checked} probe values checked, expected at least {MIN_CHECKED}"
    );
}
