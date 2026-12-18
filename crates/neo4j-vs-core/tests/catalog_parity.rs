//! P4 exit: the catalog the adapter builds equals the prototype's (virtual schema `NEO_RS`), offline. The
//! table kinds P6 added are listed on their own.
//!
//! The fixture holds what Neo4j's schema procedures returned for the fixture graph, the virtual schema's
//! properties, and `NEO_RS`'s tables as Exasol stored them: column names, SQL types and adapter notes. It is
//! written by `tests/e2e/adapter_e2e.py --capture`, which also checks the same equality live.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::collections::BTreeMap;

use neo4j_vs_core::adapter::{Schema, answer};
use neo4j_vs_core::catalog::{NodeTypeProperty, RelTypeProperty};
use neo4j_vs_core::request::TableMetadata;
use neo4j_vs_core::reserved;
use serde::Deserialize;
use serde_json::{Value as Json, json};

#[derive(Deserialize)]
struct Fixture {
    properties: BTreeMap<String, String>,
    nodes: Vec<(Vec<String>, Option<String>, Vec<String>)>,
    rels: Vec<(String, Option<String>, Vec<String>)>,
    tables: BTreeMap<String, Table>,
}

#[derive(Deserialize, Debug, PartialEq)]
struct Table {
    notes: Json,
    columns: Vec<(String, String, Json)>,
}

fn notes(text: Option<&String>) -> Json {
    serde_json::from_str(text.unwrap()).unwrap()
}

#[test]
fn the_catalog_equals_the_prototypes() {
    let f: Fixture = serde_json::from_str(include_str!("fixtures/catalog_neo_rs.json")).unwrap();
    let schema = Schema {
        nodes: f
            .nodes
            .into_iter()
            .map(|(labels, property, types)| NodeTypeProperty {
                labels,
                property,
                types,
            })
            .collect(),
        rels: f
            .rels
            .into_iter()
            .map(|(rel_type, property, types)| RelTypeProperty {
                rel_type,
                property,
                types,
            })
            .collect(),
    };
    let request = json!({"type": "createVirtualSchema",
        "schemaMetadataInfo": {"name": "NEO", "properties": f.properties}});
    let response = answer(&request.to_string(), "NEO4J_VS", |_: &str| {
        Ok::<_, String>(schema.clone())
    })
    .unwrap();
    let response: Json = serde_json::from_str(&response).unwrap();
    let tables: Vec<TableMetadata> =
        serde_json::from_value(response["schemaMetadata"]["tables"].clone()).unwrap();
    // P6 added kinds the prototype did not have: they are compared on their own below.
    let (added, prototype_kinds): (Vec<&TableMetadata>, Vec<&TableMetadata>) = tables.iter().partition(|t| {
        !matches!(
            notes(t.adapter_notes.as_ref())["kind"].as_str(),
            Some("node" | "rel" | "pattern")
        )
    });
    let added: Vec<(&str, Json)> = added
        .iter()
        .map(|t| (t.name.as_str(), notes(t.adapter_notes.as_ref())))
        .collect();
    assert_eq!(
        added,
        vec![
            ("N_ANY", json!({"kind": "anynode"})),
            (
                "L_ASSET_TAGS",
                json!({"kind": "list", "label": "Asset", "prop": "tags"})
            ),
            (
                "L_CRITICAL_TAGS",
                json!({"kind": "list", "label": "Critical", "prop": "tags"})
            ),
            ("R_ANY", json!({"kind": "anyrel"})),
        ]
    );
    // P3-01 (graph-fusion study) marks text columns whose Neo4j values are not strings; the prototype
    // pushed predicates on them. Those flags are compared on their own and set aside.
    let mut flagged = Vec::new();
    let mut renamed = Vec::new();
    let ours: BTreeMap<String, Table> = prototype_kinds
        .into_iter()
        .map(|t| {
            let columns = t
                .columns
                .iter()
                .map(|c| {
                    let mut n = notes(c.adapter_notes.as_ref());
                    if n.as_object_mut().and_then(|o| o.remove("text")).is_some() {
                        flagged.push(format!("{}.{}", t.name, c.name));
                    }
                    // P3-02: a property named after a reserved word gets `P_`; the prototype kept the word.
                    let name = match c.name.strip_prefix("P_") {
                        Some(word) if reserved::is_reserved(word) => {
                            renamed.push(format!("{}.{}", t.name, c.name));
                            word.to_owned()
                        }
                        _ => c.name.clone(),
                    };
                    (name, c.data_type.sql(), n)
                })
                .collect();
            (
                t.name.clone(),
                Table {
                    notes: notes(t.adapter_notes.as_ref()),
                    columns,
                },
            )
        })
        .collect();
    assert_eq!(
        ours.keys().collect::<Vec<_>>(),
        f.tables.keys().collect::<Vec<_>>()
    );
    for (name, table) in &f.tables {
        assert_eq!(&ours[name], table, "{name}");
    }
    assert_eq!(ours.len(), 18);
    assert_eq!(flagged, ["N_ASSET.TAGS", "N_CRITICAL.TAGS"]);
    assert_eq!(renamed, ["R_HAS_TYPE.P_ASSERTION"]);
}
