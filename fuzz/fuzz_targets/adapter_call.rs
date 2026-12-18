//! Oracle (P4): any bytes as an adapter call give a response that is JSON with the request's `type`, or an
//! error. Never a panic. Discovery returns a small fixed schema.
#![no_main]

use libfuzzer_sys::fuzz_target;
use neo4j_vs_core::adapter::{Schema, answer};
use neo4j_vs_core::catalog::{NodeTypeProperty, RelTypeProperty};

fuzz_target!(|text: &str| {
    let discover = |_: &str| -> Result<Schema, String> {
        Ok(Schema {
            nodes: vec![NodeTypeProperty {
                labels: vec!["Asset".into()],
                property: Some("name".into()),
                types: vec!["String".into()],
            }],
            rels: vec![RelTypeProperty {
                rel_type: ":DEPENDS_ON".into(),
                property: None,
                types: vec![],
            }],
        })
    };
    if let Ok(response) = answer(text, "NEO4J_VS", discover) {
        let response: serde_json::Value = serde_json::from_str(&response).expect("the response is JSON");
        assert!(response["type"].is_string());
    }
});
