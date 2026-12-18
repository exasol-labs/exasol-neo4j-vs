//! The scan UDF against the prototype's UDFs, value by value: `tests/fixtures/scan_values.json` holds what
//! Exasol stored for 139 Cypher values in each EMITS type, through the prototype's Java UDF (`java`), its
//! Rust UDF on neo4rs 0.8 (`proto_rust`) and `NEO4J_VS.NEO4J_SCAN` (`rust`). Regenerate it with
//! `tests/e2e/capture_scan_values.py` after `make e2e` (needs the prototype's scripts in Exasol).
//!
//! The output must be byte-identical to the Java UDF's, except the deviations listed here, each with its
//! reason; and wherever the two prototypes agree, identical to both.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use serde_json::Value as Json;

/// (Cypher, EMITS type, why the output differs from the Java UDF's).
const DEVIATIONS: &[(&str, &str, &str)] = &[
    ("RETURN 1.4 AS c0", "DECIMAL(18,0)", ROUND),
    ("RETURN 1.5 AS c0", "DECIMAL(18,0)", ROUND),
    ("RETURN 2.5 AS c0", "DECIMAL(18,0)", ROUND),
    ("RETURN -1.5 AS c0", "DECIMAL(18,0)", ROUND),
    ("RETURN 8.41e21 AS c0", "VARCHAR(2000)", DIGITS),
    ("RETURN 2.82879384806159e17 AS c0", "VARCHAR(2000)", DIGITS),
    ("RETURN 1.0e23 AS c0", "VARCHAR(2000)", DIGITS),
    (
        "RETURN {name: 'x', key: 1, iri: 'y', zeta: true, alpha: null} AS c0",
        "VARCHAR(2000)",
        "two keys share a bucket of Java's HashMap: Java keeps the order Neo4j sent them in, which neo4rs \
         does not keep; the scan takes them in key order",
    ),
];

const ROUND: &str = "Java's emit refuses a fraction for a scale-0 DECIMAL; the scan rounds half away from \
                     zero, which here is what Exasol's own CAST gives (the fixture's exasol_cast)";
const DIGITS: &str = "Exasol's JVM predates Java 19 and prints non-shortest digits; the scan prints the \
                      shortest, as Java 19 and later do";

fn fixture() -> Vec<Json> {
    serde_json::from_str(include_str!("fixtures/scan_values.json")).unwrap()
}

fn key(case: &Json) -> (&str, &str) {
    (case["cypher"].as_str().unwrap(), case["type"].as_str().unwrap())
}

#[test]
fn output_matches_the_java_udf_except_the_listed_deviations() {
    let cases = fixture();
    assert!(cases.len() >= 139, "{}", cases.len());
    let mut wrong = Vec::new();
    for case in &cases {
        let listed = DEVIATIONS.iter().find(|(c, t, _)| (*c, *t) == key(case));
        let same = case["rust"] == case["java"];
        match (listed, same) {
            (None, false) => wrong.push(format!(
                "{:?}: java {}, rust {}",
                key(case),
                case["java"],
                case["rust"]
            )),
            (Some(_), true) => wrong.push(format!("{:?} is listed as a deviation but matches", key(case))),
            _ => {}
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    for (cypher, typ, _) in DEVIATIONS {
        assert!(
            cases.iter().any(|c| key(c) == (*cypher, *typ)),
            "{cypher} {typ} is not in the fixture"
        );
    }
}

#[test]
fn where_the_prototypes_agree_the_scan_agrees_with_both() {
    let cases = fixture();
    let agreeing: Vec<&Json> = cases.iter().filter(|c| c["java"] == c["proto_rust"]).collect();
    assert!(agreeing.len() > 60, "{}", agreeing.len());
    for case in agreeing {
        assert_eq!(case["rust"], case["java"], "{:?}", key(case));
    }
}

/// Where Java's emit fails, the scan stores what Exasol's own `CAST(<double> AS DECIMAL)` gives. (Where
/// Java succeeds the two may differ: `CAST` rounds the binary value, 1.005 to 1.00; Java and the scan round
/// its shortest digits, to 1.01.)
#[test]
fn where_java_fails_rounding_follows_exasol() {
    let mut checked = 0;
    for case in fixture() {
        if let (Some(cast), "ERROR") = (case.get("exasol_cast"), case["java"].as_str().unwrap_or("")) {
            assert_eq!(case["rust"], *cast, "{:?}", key(&case));
            checked += 1;
        }
    }
    assert_eq!(checked, 4);
}
