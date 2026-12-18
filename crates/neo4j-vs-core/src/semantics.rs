//! The semantic contract (plan §4) as code: the rules that make a Cypher answer equal Exasol's.
//!
//! | Rule | Where |
//! |---|---|
//! | S1 `''` is NULL, S2 NaN is NULL | [`normalise_for`] (rendered by `CExpr::Normalised`) |
//! | S3 `SUM` over no values is NULL | `CExpr::Sum` |
//! | S4 explicit NULL ordering | the compiler's `ORDER BY` (`o IS NULL ASC/DESC` first) |
//! | S5 `IN` ignores NULL members | the compiler drops `literal_null` members |
//! | S6 result types | [`count_type`], [`sum_type`] |
//! | S7 LIKE | [`like_to_regex`]; with `ESCAPE`, [`like_escape_to_regex`] |
//! | S12 names with `\` | `cypher::escape_identifier` refuses them |

use crate::cypher::Normalise;
use crate::request::DataType;

/// The normalisation a column of this type needs, if any (S1, S2).
#[must_use]
pub fn normalise_for(dt: &DataType) -> Option<Normalise> {
    if dt.is_text() {
        Some(Normalise::EmptyStringIsNull)
    } else if dt.kind == "DOUBLE" {
        Some(Normalise::NanIsNull)
    } else {
        None
    }
}

/// `COUNT` is `DECIMAL(18,0)` in Exasol (S6).
#[must_use]
pub fn count_type() -> DataType {
    DataType::decimal(18, 0)
}

/// `SUM(DECIMAL(p,s))` is `DECIMAL(min(36, p+11), s)`; other types keep their type (S6).
#[must_use]
pub fn sum_type(arg: &DataType) -> DataType {
    if arg.kind == "DECIMAL" {
        DataType::decimal((arg.precision.unwrap_or(18) + 11).min(36), arg.scale.unwrap_or(0))
    } else {
        arg.clone()
    }
}

/// A LIKE pattern (without ESCAPE) as a regex for Cypher's `=~`, which matches the whole string (S7).
///
/// `%` becomes `.*`, `_` becomes `.`, `(?s)` lets both match line breaks, and every other character that
/// is special in a regex is escaped (the same set as Python's `re.escape`).
#[must_use]
pub fn like_to_regex(pattern: &str) -> String {
    let mut out = String::from("(?s)");
    for c in pattern.chars() {
        match c {
            '%' => out.push_str(".*"),
            '_' => out.push('.'),
            _ => push_literal(&mut out, c),
        }
    }
    out
}

/// A LIKE pattern with an `ESCAPE` character as a regex (S7): the escape character makes the next character
/// literal, whatever it is (checked live: `'ab' LIKE 'a\b' ESCAPE '\'` is true).
///
/// `None` for a pattern Exasol rejects ("Unmatched escape sequence"): one that ends in the escape character.
/// The pushdown then leaves the predicate to Exasol, which reports the error.
#[must_use]
pub fn like_escape_to_regex(pattern: &str, escape: char) -> Option<String> {
    let mut out = String::from("(?s)");
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c == escape => push_literal(&mut out, chars.next()?),
            '%' => out.push_str(".*"),
            '_' => out.push('.'),
            _ => push_literal(&mut out, c),
        }
    }
    Some(out)
}

/// One character that matches itself: escaped when it is special in a regex (the set of Python's
/// `re.escape`).
fn push_literal(out: &mut String, c: char) {
    if matches!(
        c,
        '(' | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '?'
            | '*'
            | '+'
            | '-'
            | '|'
            | '^'
            | '$'
            | '\\'
            | '.'
            | '&'
            | '~'
            | '#'
            | ' '
            | '\t'
            | '\n'
            | '\r'
            | '\u{0b}'
            | '\u{0c}'
    ) {
        out.push('\\');
    }
    out.push(c);
}

/// `AVG` is a `DOUBLE` in Exasol, whatever the argument's type (S6; captured live, P6).
#[must_use]
pub fn avg_type() -> DataType {
    DataType::simple("DOUBLE")
}

/// A reference LIKE matcher with Exasol's semantics (used to test [`like_to_regex`]).
#[must_use]
pub fn like_matches(value: &str, pattern: &str) -> bool {
    let v: Vec<char> = value.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    // Greedy wildcard matching: on a mismatch, only the most recent `%` takes one more character
    // (O(|value| x |pattern|); trying every split at every `%` would be exponential).
    let (mut vi, mut pi) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while let Some(&x) = v.get(vi) {
        match p.get(pi) {
            Some('%') => {
                star = Some((pi, vi));
                pi += 1;
            }
            Some(&c) if c == '_' || c == x => {
                vi += 1;
                pi += 1;
            }
            _ => match star {
                Some((sp, sv)) => {
                    star = Some((sp, sv + 1));
                    pi = sp + 1;
                    vi = sv + 1;
                }
                None => return false,
            },
        }
    }
    p.get(pi..).unwrap_or_default().iter().all(|&c| c == '%')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalisation_by_type() {
        assert_eq!(
            normalise_for(&DataType::varchar(5)),
            Some(Normalise::EmptyStringIsNull)
        );
        assert_eq!(
            normalise_for(&DataType::simple("CHAR")),
            Some(Normalise::EmptyStringIsNull)
        );
        assert_eq!(
            normalise_for(&DataType::simple("DOUBLE")),
            Some(Normalise::NanIsNull)
        );
        assert_eq!(normalise_for(&DataType::decimal(9, 0)), None);
    }

    #[test]
    fn result_types() {
        assert_eq!(count_type().sql(), "DECIMAL(18,0)");
        assert_eq!(sum_type(&DataType::decimal(19, 0)).sql(), "DECIMAL(30,0)");
        assert_eq!(sum_type(&DataType::decimal(30, 2)).sql(), "DECIMAL(36,2)");
        assert_eq!(sum_type(&DataType::simple("DECIMAL")).sql(), "DECIMAL(29,0)");
        assert_eq!(sum_type(&DataType::simple("DOUBLE")).sql(), "DOUBLE");
    }

    #[test]
    fn like_regexes() {
        assert_eq!(like_to_regex("Pump%"), "(?s)Pump.*");
        assert_eq!(like_to_regex("_ump 7"), "(?s).ump\\ 7");
        assert_eq!(like_to_regex("a.b(c)*"), "(?s)a\\.b\\(c\\)\\*");
        assert_eq!(like_to_regex("é😀\t"), "(?s)é😀\\\t");
    }

    #[test]
    fn like_with_escape() {
        let bs = char::from(92);
        let re = |p: &str| like_escape_to_regex(p, bs);
        assert_eq!(re("a%"), Some("(?s)a.*".into()));
        assert_eq!(re(&format!("a{bs}%_")), Some("(?s)a%.".into()));
        assert_eq!(re(&format!("a{bs}{bs}")), Some(format!("(?s)a{bs}{bs}")));
        assert_eq!(re(&format!("a{bs}b{bs}.")), Some(format!("(?s)ab{bs}.")));
        assert_eq!(re(&format!("a{bs}")), None);
        // The escape character may itself be a wildcard: doubled it is literal, alone it escapes.
        assert_eq!(like_escape_to_regex("a__", '_'), Some("(?s)a_".into()));
        assert_eq!(like_escape_to_regex("a_%", '_'), Some("(?s)a%".into()));
        assert_eq!(like_escape_to_regex("a_", '_'), None);
        assert_eq!(avg_type().sql(), "DOUBLE");
    }

    #[test]
    fn reference_like() {
        assert!(like_matches("Pump 7", "Pump%"));
        assert!(like_matches("Pump", "Pump%"));
        assert!(like_matches("xump", "_ump"));
        assert!(!like_matches("ump", "_ump"));
        assert!(!like_matches("Pumpe", "Pump"));
        assert!(!like_matches("Pum", "Pump"));
        assert!(like_matches("a\nb", "a%b"));
        // A `%` that must take more than its first match, and a trailing `%`.
        assert!(like_matches("abcabd", "%abd"));
        assert!(like_matches("aXbYc", "a%b%c%"));
        assert!(!like_matches("aXbYc", "a%c%b"));
        // Found by the like_to_regex fuzzer: exponential with backtracking at every `%`.
        let many = "%a".repeat(40) + "b";
        assert!(!like_matches(&"a".repeat(80), &many));
        assert!(like_matches("", "%"));
        assert!(!like_matches("", "_"));
    }
}
