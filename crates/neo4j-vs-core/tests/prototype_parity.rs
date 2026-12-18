//! Golden parity: for every pushdown captured from the reviewed Python prototype (415 + 165 differential
//! queries, the expressiveness catalogue and X01), the Rust compiler produces the same pushdown SQL.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use neo4j_vs_core::fallback::pushdown;
use neo4j_vs_core::request::PushdownCall;
use serde_json::Value;

const FIXTURES: &[(&str, &str)] = &[
    (
        "diff_seed42",
        include_str!("fixtures/prototype/diff_seed42.jsonl"),
    ),
    ("diff_seed7", include_str!("fixtures/prototype/diff_seed7.jsonl")),
    ("catalogue", include_str!("fixtures/prototype/catalogue.jsonl")),
];

/// Pushdowns where the Rust output deliberately differs from the prototype: bugs the property tests found
/// (invariant 8). Their Rust output is reviewed as an insta snapshot.
const EXCEPTIONS: &[(&str, &str)] = &[
    ("catalogue/C06a#0", LEFT_NODE),
    ("catalogue/C06a#1", LEFT_NODE),
    ("catalogue/C06b#0", LEFT_NODE),
    ("catalogue/C14#0", LEFT_NODE),
    ("catalogue/A01#0", LEFT_NODE),
];

const LEFT_NODE: &str = "LEFT JOIN of a node table on an ID bound earlier: the prototype re-used the bound variable \
    (`OPTIONAL MATCH (x:Label)`), so a node without the label still filled the optional side's columns; Rust \
    matches a fresh variable with an element-ID equality, which is NULL when the match fails";

/// P6 translates more than the prototype did: such a pushdown may differ only by moving to a strictly better
/// strategy (split or tables became cypher, tables became split), or by grouping in two phases on a
/// normalised key. Each is reviewed in the snapshot `p6_improvements`, with the reasons.
fn p6_reason(request: &Value, sql: &str, want: &str) -> String {
    let text = request.to_string();
    let why: Vec<&str> = [
        (text.contains("escapeChar"), "LIKE … ESCAPE is translated"),
        (text.contains(r#""name":"AVG""#), "AVG is translated"),
        (
            text.contains(r#""having""#),
            "an expression over aggregates (HAVING) is translated",
        ),
        (
            is_two_phase(sql),
            "two-phase aggregation on a normalised group key",
        ),
        (
            is_bounded(sql),
            "a filter on a length column bounds the variable-length relationship",
        ),
        (
            request["pushdownRequest"]["selectList"]
                .as_array()
                .is_some_and(|l| {
                    l.iter()
                        .any(|e| e["type"].as_str().is_some_and(|t| t.starts_with("literal_")))
                }),
            "a literal in the select list is projected with the type Exasol gives it",
        ),
    ]
    .into_iter()
    .filter_map(|(on, why)| on.then_some(why))
    .collect();
    let p7 = is_expanding(sql, want).then_some(
        "an unfiltered pattern endpoint is bound by the pattern, not matched first and checked per pair (P7)",
    );
    match (why.is_empty(), p7) {
        (false, None) => format!("{} (P6)", why.join("; ")),
        (false, Some(p7)) => format!("{} (P6); {p7}", why.join("; ")),
        (true, p7) => p7.unwrap_or_default().to_owned(),
    }
}

/// Whether fewer pattern tables are checked per bound pair (`RETURN DISTINCT true AS _hit`) than in the
/// prototype: the pattern binds an endpoint instead (P7).
fn is_expanding(sql: &str, want: &str) -> bool {
    sql.matches("AS `_hit`").count() < want.matches("AS `_hit`").count()
}

/// Whether the Cypher groups in two phases (the first phase names its raw keys `k0`, …).
fn is_two_phase(sql: &str) -> bool {
    sql.contains(" AS k0")
}

/// Whether a variable-length relationship has an upper bound the patterns do not write (`*1..2`).
fn is_bounded(sql: &str) -> bool {
    sql.contains("*1..2]")
}

/// The strategy of a pushdown SQL text: 0 cypher, 1 split, 2 tables.
fn rank(sql: &str) -> u8 {
    if sql.matches("CYPHER_SCAN(").count() > 1 {
        2
    } else {
        u8::from(!sql.starts_with("SELECT NEOX.CYPHER_SCAN("))
    }
}

/// The prototype ran with the default scan UDF of its time.
const PROTOTYPE_SCAN_UDF: &str = "NEOX.CYPHER_SCAN";

pub(crate) fn cases() -> Vec<(String, Value, String)> {
    let mut out = Vec::new();
    for (file, text) in FIXTURES {
        for line in text.lines() {
            let rec: Value = serde_json::from_str(line).unwrap();
            for (i, p) in rec["pushdowns"].as_array().unwrap().iter().enumerate() {
                let mut request = p["request"].clone();
                request["schemaMetadataInfo"]["properties"]["SCAN_UDF"] = PROTOTYPE_SCAN_UDF.into();
                let id = format!(
                    "{file}/{}#{i}",
                    rec["id"]
                        .as_str()
                        .map_or_else(|| rec["id"].to_string(), str::to_owned)
                );
                out.push((id, request, p["prototype_sql"].as_str().unwrap().to_owned()));
            }
        }
    }
    out
}

#[test]
fn rust_matches_the_prototype_byte_for_byte() {
    let cases = cases();
    assert_eq!(cases.len(), 415 + 165 + 77, "fixture count");
    let mut failures = Vec::new();
    let mut strategies = std::collections::BTreeMap::new();
    let mut exceptions = Vec::new();
    let mut improvements = Vec::new();
    for (id, request, want) in &cases {
        let got = PushdownCall::parse(&request.to_string())
            .map_err(|e| e.to_string())
            .and_then(|c| pushdown(&c).map_err(|e| e.to_string()));
        if let Some((_, why)) = EXCEPTIONS.iter().find(|(x, _)| x == id) {
            let sql = got.unwrap();
            assert_ne!(
                sql.sql, *want,
                "{id} is listed as an exception but equals the prototype"
            );
            *strategies.entry(sql.strategy.name()).or_insert(0) += 1;
            exceptions.push(format!(
                "== {id}\n-- why: {why}\n-- prototype:\n{want}\n-- rust ({}):\n{}",
                sql.strategy.name(),
                sql.sql
            ));
            continue;
        }
        match got {
            Ok(p) if p.sql == *want => *strategies.entry(p.strategy.name()).or_insert(0) += 1,
            Ok(p)
                if rank(&p.sql) < rank(want)
                    || (rank(&p.sql) == rank(want)
                        && (is_two_phase(&p.sql) || is_bounded(&p.sql) || is_expanding(&p.sql, want))) =>
            {
                *strategies.entry(p.strategy.name()).or_insert(0) += 1;
                improvements.push(format!(
                    "== {id}\n-- why: {}\n-- prototype:\n{want}\n-- rust ({}):\n{}",
                    p6_reason(request, &p.sql, want),
                    p.strategy.name(),
                    p.sql
                ));
            }
            Ok(p) => failures.push(format!(
                "{id}\n--- prototype\n{want}\n--- rust ({})\n{}",
                p.strategy.name(),
                p.sql
            )),
            Err(e) => failures.push(format!("{id}\n--- prototype\n{want}\n--- rust error: {e}")),
        }
    }
    // The prototype's mix over the same captures was 492 cypher, 123 split, 42 tables; P6 moves all 124
    // improvements (every split, and one tables plan) to cypher.
    if failures.is_empty() {
        assert_eq!(format!("{strategies:?}"), r#"{"cypher": 616, "tables": 41}"#);
    }
    insta::assert_snapshot!("prototype_exceptions", exceptions.join("\n\n"));
    insta::assert_snapshot!("p6_improvements", improvements.join("\n\n"));
    assert!(
        failures.is_empty(),
        "{} of {} differ; first:\n{}",
        failures.len(),
        cases.len(),
        failures.iter().take(5).cloned().collect::<Vec<_>>().join("\n\n")
    );
}
