//! Oracle: the Cypher regex for a LIKE pattern compiles and matches exactly what LIKE matches, by both the
//! compiler's own matcher and the reference evaluator's.
#![no_main]

use libfuzzer_sys::fuzz_target;
use neo4j_vs_core::semantics::{like_matches, like_to_regex};
use neo4j_vs_testkit::sql_eval::like;

fuzz_target!(|input: (&str, &str)| {
    let (value, pattern) = input;
    let re = regex::Regex::new(&format!("^(?:{})$", like_to_regex(pattern))).expect("the regex compiles");
    let want = like(value, pattern, None);
    assert_eq!(like_matches(value, pattern), want);
    assert_eq!(re.is_match(value), want);
});
