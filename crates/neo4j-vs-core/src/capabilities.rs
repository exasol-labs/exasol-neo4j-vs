//! The capabilities the adapter advertises (step 9 of P2).

use std::collections::BTreeMap;

/// Every capability: Exasol pushes these, and anything the Cypher compiler cannot express falls back.
pub const ALL: &[&str] = &[
    "SELECTLIST_PROJECTION",
    "SELECTLIST_EXPRESSIONS",
    "FILTER_EXPRESSIONS",
    "AGGREGATE_SINGLE_GROUP",
    "AGGREGATE_GROUP_BY_COLUMN",
    "AGGREGATE_GROUP_BY_EXPRESSION",
    "AGGREGATE_HAVING",
    "ORDER_BY_COLUMN",
    "ORDER_BY_EXPRESSION",
    "LIMIT",
    "LIMIT_WITH_OFFSET",
    "JOIN",
    "JOIN_TYPE_INNER",
    "JOIN_TYPE_LEFT_OUTER",
    "JOIN_TYPE_RIGHT_OUTER",
    "JOIN_TYPE_FULL_OUTER",
    "JOIN_CONDITION_EQUI",
    "JOIN_CONDITION_ALL",
    "LITERAL_NULL",
    "LITERAL_STRING",
    "LITERAL_EXACTNUMERIC",
    "LITERAL_DOUBLE",
    "LITERAL_BOOL",
    "FN_PRED_AND",
    "FN_PRED_OR",
    "FN_PRED_NOT",
    "FN_PRED_EQUAL",
    "FN_PRED_NOTEQUAL",
    "FN_PRED_LESS",
    "FN_PRED_LESSEQUAL",
    "FN_PRED_BETWEEN",
    "FN_PRED_IN_CONSTLIST",
    "FN_PRED_IS_NULL",
    "FN_PRED_IS_NOT_NULL",
    "FN_PRED_LIKE",
    "FN_PRED_LIKE_ESCAPE",
    "FN_AGG_COUNT",
    "FN_AGG_COUNT_STAR",
    "FN_AGG_COUNT_DISTINCT",
    "FN_AGG_SUM",
    "FN_AGG_MIN",
    "FN_AGG_MAX",
    "FN_AGG_AVG",
    "FN_AGG_SUM_DISTINCT",
    "FN_AGG_AVG_DISTINCT",
    // P6: scalar functions the compiler translates with Exasol's semantics (others fall back).
    "FN_LOWER",
    "FN_UPPER",
    "FN_SUBSTR",
    "FN_CONCAT",
    "FN_ADD",
    "FN_SUB",
    "FN_MULT",
    "FN_FLOAT_DIV",
    "FN_NEG",
    "FN_CASE",
];

/// The capabilities for a virtual schema's properties. `JOIN_PUSHDOWN = 'OFF'` is a diagnostic mode: only
/// scans and filters are pushed, so every join, aggregate, ordering and limit runs in Exasol.
#[must_use]
pub fn capabilities(properties: &BTreeMap<String, String>) -> Vec<&'static str> {
    let off = properties
        .get("JOIN_PUSHDOWN")
        .is_some_and(|v| v.eq_ignore_ascii_case("OFF"));
    ALL.iter()
        .copied()
        .filter(|c| {
            !off || !["JOIN", "AGGREGATE", "FN_AGG", "ORDER_BY", "LIMIT"]
                .iter()
                .any(|p| c.starts_with(p))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(v: Option<&str>) -> BTreeMap<String, String> {
        v.map(|v| ("JOIN_PUSHDOWN".to_owned(), v.to_owned()))
            .into_iter()
            .collect()
    }

    #[test]
    fn full_and_diagnostic_sets() {
        assert_eq!(capabilities(&props(None)).len(), ALL.len());
        assert_eq!(capabilities(&props(Some("on"))).len(), ALL.len());
        let off = capabilities(&props(Some("off")));
        assert!(off.contains(&"FILTER_EXPRESSIONS") && off.contains(&"FN_PRED_LIKE"));
        assert!(
            !off.iter()
                .any(|c| c.starts_with("JOIN") || c.starts_with("FN_AGG") || c.starts_with("LIMIT"))
        );
        assert_eq!(off.len(), 31);
    }
}
