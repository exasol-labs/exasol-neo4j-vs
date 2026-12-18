//! Generated comments: every table and column of every kind
//! has one, within Exasol's limit, and the texts are reviewed in a snapshot.

#![allow(clippy::unwrap_used)]

use neo4j_vs_core::catalog::{
    NodeTypeProperty, RelTypeProperty, add_undirected, build, parse_patterns, parse_type_overrides,
};
use neo4j_vs_core::comments::{MAX, annotate};

fn node(labels: &[&str], prop: Option<&str>, types: &[&str]) -> NodeTypeProperty {
    NodeTypeProperty {
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        property: prop.map(str::to_owned),
        types: types.iter().map(|t| (*t).to_owned()).collect(),
    }
}

fn rel(rel_type: &str, prop: Option<&str>, types: &[&str]) -> RelTypeProperty {
    RelTypeProperty {
        rel_type: rel_type.into(),
        property: prop.map(str::to_owned),
        types: types.iter().map(|t| (*t).to_owned()).collect(),
    }
}

fn catalog(patterns: &str) -> neo4j_vs_core::catalog::Catalog {
    let nodes = [
        node(&["Asset"], Some("name"), &["String"]),
        node(&["Asset"], Some("first name"), &["String"]),
        node(&["Asset"], Some("date"), &["Date"]),
        node(&["Asset"], Some("tags"), &["StringArray"]),
        node(&["Asset"], Some("serial"), &["Long", "String"]),
        node(&["Asset"], Some("codes"), &["LongArray", "StringArray"]),
        node(&["Asset"], Some("kw"), &["Double"]),
    ];
    let rels = [rel(":DEPENDS_ON", Some("since"), &["Long"])];
    let overrides = parse_type_overrides(r#"{"N_ASSET.KW": "DECIMAL(9,2)"}"#).unwrap();
    let mut cat = build(&nodes, &rels, &parse_patterns(patterns).unwrap(), &overrides).unwrap();
    add_undirected(&mut cat, &["DEPENDS_ON".into()]).unwrap();
    cat
}

const PATTERNS: &str = r#"{
    "REACH": {"match": "(src:Asset)-[:DEPENDS_ON*1..]->(dst:Asset)", "nodes": ["src", "dst"]},
    "PATHS": {"match": "p = (a:Asset)-[:DEPENDS_ON*1..3]->(b)", "where": "a <> b", "nodes": ["a", "b"], "distinct": false,
              "columns": {"HOPS": {"expr": "length(p)", "type": "DECIMAL(9,0)"}}},
    "RANK": {"call": "CALL gds.pageRank.stream('g') YIELD nodeId, score WITH gds.util.asNode(nodeId) AS n, score",
             "nodes": ["n"], "distinct": false, "columns": {"SCORE": {"expr": "score", "type": "DOUBLE"}}},
    "NEAR": {"call": "CALL x.near(a) YIELD node WITH node AS b", "inputs": ["a"], "nodes": ["a", "b"]}
}"#;

#[test]
fn every_table_and_column_has_a_comment() {
    let cat = catalog(PATTERNS);
    let mut all = Vec::new();
    for t in &cat.tables {
        let tc = t.comment.as_deref().unwrap_or_default();
        assert!(!tc.is_empty() && tc.chars().count() <= MAX, "{}", t.name);
        all.push(format!("{}: {tc}", t.name));
        for c in &t.columns {
            let cc = c.comment.as_deref().unwrap_or_default();
            assert!(
                !cc.is_empty() && cc.chars().count() <= MAX,
                "{}.{}",
                t.name,
                c.name
            );
            all.push(format!("  {}: {cc}", c.name));
        }
    }
    insta::assert_snapshot!("generated_comments", all.join("\n"));
}

#[test]
fn long_patterns_are_quoted_in_part() {
    let long = "(a:Asset)".to_owned() + &"-[:DEPENDS_ON]->(:Asset)".repeat(500) + "-[:DEPENDS_ON]->(b:Asset)";
    let expr = format!("a.name + '{}'", "x".repeat(5000));
    let patterns = serde_json::json!({"LONG": {"match": long, "nodes": ["a", "b"], "distinct": false,
        "columns": {"E": {"expr": expr, "type": "VARCHAR(10) UTF8"}}}})
    .to_string();
    let cat = catalog(&patterns);
    let t = cat.tables.iter().find(|t| t.name == "LONG").unwrap();
    let tc = t.comment.as_deref().unwrap();
    assert!(tc.chars().count() < 500 && tc.contains("…"), "{tc}");
    let e = t
        .columns
        .iter()
        .find(|c| c.name == "E")
        .unwrap()
        .comment
        .as_deref()
        .unwrap();
    assert!(e.chars().count() < 500 && e.ends_with('…'), "{e}");
}

#[test]
fn annotating_twice_changes_nothing() {
    let mut cat = catalog(PATTERNS);
    let before = cat.tables.clone();
    annotate(&mut cat.tables);
    assert_eq!(cat.tables, before);
    // A table without valid notes gets no comment, and nothing fails.
    let mut odd = vec![neo4j_vs_core::request::TableMetadata {
        name: "ODD".into(),
        adapter_notes: Some("{".into()),
        comment: None,
        columns: vec![],
    }];
    annotate(&mut odd);
    assert_eq!(odd[0].comment, None);
}
