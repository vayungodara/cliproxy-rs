//! Embedded registry metadata must agree with the bundled Codex client catalog.
use cpa_core::registry::{Catalog, MODELS_JSON};
use serde_json::Value;

#[test]
fn sol_context_matches_bundled_codex_catalog_for_every_plan() {
    let client: Value = serde_json::from_str(include_str!("../../cpa-common/src/codex_client_models.json")).unwrap();
    let sol = client["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["slug"] == "gpt-6.1-sol")
        .unwrap();
    let context = sol["context_window"].as_i64().unwrap();
    assert_eq!(context, 500_000);
    // The opt-in maximum is a separate capability, not the default context.
    assert_eq!(sol["max_context_window"], 872_000);
    let catalog = Catalog::parse(MODELS_JSON).unwrap();
    for plan in ["codex-team", "codex-plus", "codex-pro"] {
        let model = catalog
            .channel(plan)
            .iter()
            .find(|model| model.id == "gpt-6.1-sol")
            .unwrap();
        assert_eq!(model.raw["context_length"].as_i64(), Some(context), "{plan}");
        assert_eq!(model.raw["max_completion_tokens"], 128_000, "{plan}");
    }
}
