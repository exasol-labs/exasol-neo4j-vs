//! Test support shared by the workspace's property tests, fuzz targets and integration tests.
//!
//! Dev-only: no production crate depends on it (checked by `scripts/check_layering.sh`).
#![forbid(unsafe_code)]

pub mod cypher_eval;
pub mod equivalence;
pub mod model;
pub mod requests;
pub mod sql_eval;

/// The error of the reference evaluators and generators: any error, with its message.
pub type Error = Box<dyn std::error::Error + Send + Sync>;

use proptest::prelude::*;

/// Number of cases for a property test: `PROPTEST_CASES` when set (the nightly job raises it), else `default`.
#[must_use]
pub fn cases(default: u32) -> u32 {
    cases_from(std::env::var("PROPTEST_CASES").ok().as_deref(), default)
}

fn cases_from(env: Option<&str>, default: u32) -> u32 {
    env.and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Names as they occur in Neo4j catalogs, weighted towards the hard cases: backticks, backslashes,
/// `\u0060` escape sequences, whitespace, control characters, non-ASCII, and the empty name.
pub fn identifier() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => "[A-Za-z_][A-Za-z0-9_]{0,12}",
        3 => "[a-z`\\\\ éü😀\t\n]{0,8}",
        1 => Just(r"x\u0060y".to_owned()),
        1 => Just(String::new()),
        2 => any::<String>(),
    ]
}

/// Reference parser for one backtick-quoted Cypher identifier that must span the whole `text`.
///
/// Returns the name it denotes, or `None` when `text` is not exactly one quoted identifier.
#[must_use]
pub fn parse_quoted_identifier(text: &str) -> Option<String> {
    let inner = text.strip_prefix('`')?.strip_suffix('`')?;
    let mut name = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '`' {
            // Inside the quotes a backtick only appears doubled; a single one would end the identifier.
            if chars.next() != Some('`') {
                return None;
            }
        }
        name.push(c);
    }
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;

    #[test]
    fn cases_reads_the_environment_value() {
        assert_eq!(cases_from(None, 7), 7);
        assert_eq!(cases_from(Some("100000"), 7), 100_000);
        assert_eq!(cases_from(Some("lots"), 7), 7);
        assert!(cases(7) > 0);
    }

    #[test]
    fn parser_accepts_one_identifier() {
        assert_eq!(parse_quoted_identifier("`a``b`").as_deref(), Some("a`b"));
        assert_eq!(parse_quoted_identifier("``").as_deref(), Some(""));
    }

    #[test]
    fn parser_rejects_anything_else() {
        for text in ["a", "`a", "a`", "`a`b`", "`a` `b`", "`"] {
            assert_eq!(parse_quoted_identifier(text), None, "{text}");
        }
    }

    #[test]
    fn strategy_produces_the_hard_cases() {
        let mut runner = TestRunner::deterministic();
        let strategy = identifier();
        let names: Vec<String> = (0..500)
            .map(|_| strategy.new_tree(&mut runner).unwrap().current())
            .collect();
        assert!(names.iter().any(String::is_empty));
        assert!(names.iter().any(|n| n.contains('`')));
        assert!(names.iter().any(|n| n.contains('\\')));
    }
}
