//! Oracle (invariant 7): an accepted name renders as exactly one quoted identifier that denotes the same name;
//! a refused name is empty or contains a backslash (rule S12).
#![no_main]

use libfuzzer_sys::fuzz_target;
use neo4j_vs_core::cypher::escape_identifier;
use neo4j_vs_testkit::parse_quoted_identifier;

fuzz_target!(|name: &str| {
    match escape_identifier(name) {
        Ok(text) => assert_eq!(parse_quoted_identifier(&text).as_deref(), Some(name)),
        Err(_) => assert!(name.is_empty() || name.contains('\\')),
    }
});
