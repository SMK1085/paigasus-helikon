//! Pins the backend the CLI builds for `provider = "openai"` (SMA-962).
//! Own binary: it sets `OPENAI_API_KEY` for the whole process.

use paigasus_helikon_cli::model::build_model;
use paigasus_helikon_cli::sidecar::ModelDef;
use paigasus_helikon_core::Model;

#[test]
fn openai_def_builds_responses_backend() {
    // Single-test binary: no other thread reads the environment.
    std::env::set_var("OPENAI_API_KEY", "sk-test");
    let def = ModelDef::Openai {
        id: "gpt-6-luna".to_owned(),
    };
    let model = build_model(&def, std::path::Path::new(".")).unwrap();
    // server_managed_state survives only on the Responses backend.
    assert!(model.capabilities().server_managed_state);
    assert!(model.capabilities().tools);
}
