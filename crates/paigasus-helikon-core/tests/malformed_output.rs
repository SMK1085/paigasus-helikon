//! SMA-870 — the `MalformedOutput` finish reason.

use paigasus_helikon_core::FinishReason;

#[test]
fn malformed_output_serde_form_is_externally_tagged() {
    let r = FinishReason::MalformedOutput("x".into());
    let j = serde_json::to_value(&r).unwrap();
    assert_eq!(j, serde_json::json!({"MalformedOutput": "x"}));
    assert_eq!(serde_json::from_value::<FinishReason>(j).unwrap(), r);
}
