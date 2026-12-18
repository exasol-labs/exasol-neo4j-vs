//! The adapter's discovery against a real Neo4j: set `NEO4J_TEST_URI` (and `NEO4J_TEST_PASSWORD`; user
//! `neo4j`), as for `neo4j-vs-bolt`'s live tests. Skipped when unset. `make neo4j-it` runs it for one server;
//! the `neo4j-integration` CI job for every server of the Gate 0 matrix.
//!
//! The test writes a few nodes with labels of its own (`P4…`), reads the schema through the adapter, and
//! deletes them again.
#![cfg(not(coverage))]
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use exasol_udf_sdk::ConnectionObject;
use exasol_udf_sdk::test_support::TestContext;
use neo4j_vs::adapter;
use neo4j_vs_bolt::{ConnectionOptions, Neo4rs};
use neo4rs::{Graph, query};
use serde_json::{Value as Json, json};

fn server() -> Option<(String, String)> {
    let uri = std::env::var("NEO4J_TEST_URI").ok()?;
    Some((uri, std::env::var("NEO4J_TEST_PASSWORD").unwrap_or_default()))
}

/// Runs one write statement on its own runtime (the adapter builds its own, which must not nest).
fn write(uri: &str, password: &str, cypher: &str) {
    let config = ConnectionOptions::parse(uri)
        .unwrap()
        .driver_config("neo4j", password)
        .build()
        .unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let g = Graph::connect(config).unwrap();
            g.run(query(cypher)).await.unwrap();
        });
}

fn columns(table: &Json) -> Vec<String> {
    table["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            let t = &c["dataType"];
            format!("{} {}", c["name"].as_str().unwrap(), t["type"].as_str().unwrap())
        })
        .collect()
}

#[test]
fn discovery_reads_labels_types_and_properties() {
    let Some((uri, password)) = server() else { return };
    let cleanup = "MATCH (n) WHERE n:P4Asset OR n:P4Critical DETACH DELETE n";
    write(&uri, &password, cleanup);
    write(
        &uri,
        &password,
        "CREATE (a:P4Asset {name: 'pump', serial: 7, tags: ['x', 'y']})-[:P4_DEPENDS {w: 2.5}]->\
         (b:P4Asset:P4Critical {name: 'valve', since: date('2024-01-02')}), (a)-[:`P4 LOCATED AT`]->(b)",
    );
    let mut ctx = TestContext::scalar(vec![])
        .with_script_schema("NEO4J_VS")
        .with_connection(
            "neo",
            ConnectionObject {
                kind: "PASSWORD".into(),
                address: uri.clone(),
                user: "neo4j".into(),
                password: password.clone(),
            },
        );
    let request = json!({"type": "createVirtualSchema",
        "schemaMetadataInfo": {"name": "VS", "properties": {"CONNECTION_NAME": "NEO"}}});
    let result = adapter::call(&mut ctx, &request.to_string(), &Neo4rs);
    write(&uri, &password, cleanup);
    let response: Json = serde_json::from_str(&result.unwrap()).unwrap();
    let tables = response["schemaMetadata"]["tables"].as_array().unwrap();
    let table = |name: &str| {
        tables
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert_eq!(
        columns(table("N_P4ASSET")),
        [
            "NODE_ID VARCHAR",
            "NAME VARCHAR",
            "SERIAL DECIMAL",
            "SINCE DATE",
            "TAGS VARCHAR"
        ]
    );
    assert_eq!(
        columns(table("N_P4CRITICAL")),
        ["NODE_ID VARCHAR", "NAME VARCHAR", "SINCE DATE"]
    );
    assert_eq!(
        columns(table("R_P4_DEPENDS")),
        ["REL_ID VARCHAR", "START_ID VARCHAR", "END_ID VARCHAR", "W DOUBLE"]
    );
    let located = table("R_P4_LOCATED_AT");
    assert_eq!(
        columns(located),
        ["REL_ID VARCHAR", "START_ID VARCHAR", "END_ID VARCHAR"]
    );
    assert_eq!(
        located["adapterNotes"],
        r#"{"kind":"rel","type":"P4 LOCATED AT"}"#
    );
}

#[test]
fn a_wrong_password_is_reported_without_it() {
    let Some((uri, _)) = server() else { return };
    let address = format!(
        "{uri}{}timeout_ms=3000",
        if uri.contains('?') { '&' } else { '?' }
    );
    let mut ctx = TestContext::scalar(vec![]).with_connection(
        "neo",
        ConnectionObject {
            kind: "PASSWORD".into(),
            address: address.clone(),
            user: "neo4j".into(),
            password: "not-the-password".into(),
        },
    );
    let request = json!({"type": "refresh",
        "schemaMetadataInfo": {"name": "VS", "properties": {"CONNECTION_NAME": "NEO"}}});
    let e = adapter::call(&mut ctx, &request.to_string(), &Neo4rs)
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("NEO4J_ADAPTER: reading the Neo4j schema failed"),
        "{e}"
    );
    assert!(!e.contains("not-the-password") && !e.contains(&address), "{e}");
}
