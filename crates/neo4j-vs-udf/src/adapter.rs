//! `NEO4J_VS.NEO4J_ADAPTER`: the virtual schema's adapter script.
//!
//! Every request is answered by `neo4j_vs_core::adapter::answer`. This module adds the one part that needs
//! Neo4j, discovery: it reads the CONNECTION and runs Neo4j's two schema procedures through the same
//! driver as the scan.

use exasol_udf_sdk::{UdfContext, UdfError};
use neo4j_vs_bolt::{Driver, Scan, ScanError, Value, redact};
use neo4j_vs_core::adapter::{Schema, answer_checked};
use neo4j_vs_core::catalog::{NodeTypeProperty, RelTypeProperty};

/// Labels, property name and property types; `c0..c2` as the driver expects.
pub const NODES: &str = "CALL db.schema.nodeTypeProperties() YIELD nodeLabels, propertyName, propertyTypes \
                         RETURN nodeLabels AS c0, propertyName AS c1, propertyTypes AS c2";
/// Relationship type, property name and property types.
pub const RELS: &str = "CALL db.schema.relTypeProperties() YIELD relType, propertyName, propertyTypes \
                        RETURN relType AS c0, propertyName AS c1, propertyTypes AS c2";

/// The adapter call's body, with the driver as a parameter so tests can fake Neo4j.
///
/// # Errors
///
/// A [`UdfError::User`] starting `NEO4J_ADAPTER: `, naming what to fix.
pub fn call<D: Driver>(ctx: &mut dyn UdfContext, json: &str, driver: &D) -> Result<String, UdfError> {
    let schema = ctx.script_schema();
    let ctx: &dyn UdfContext = ctx;
    answer_checked(
        json,
        &schema,
        |connection| discover(ctx, driver, connection),
        |connection, statement| explain(ctx, driver, connection, statement),
    )
    .map_err(|e| UdfError::User(format!("NEO4J_ADAPTER: {e}")))
}

/// Runs an `EXPLAIN` statement through the CONNECTION: Neo4j plans it and returns no rows (P4-01).
fn explain<D: Driver>(
    ctx: &dyn UdfContext,
    driver: &D,
    connection: &str,
    statement: &str,
) -> Result<(), String> {
    run(ctx, driver, connection, statement, 0).map(drop)
}

/// Reads Neo4j's schema through the CONNECTION.
fn discover<D: Driver>(ctx: &dyn UdfContext, driver: &D, connection: &str) -> Result<Schema, String> {
    let nodes = run(ctx, driver, connection, NODES, 3)?
        .iter()
        .map(|row| {
            let [labels, property, types] = row.as_slice() else {
                return Err(Shape);
            };
            Ok(NodeTypeProperty {
                labels: strings(labels)?,
                property: name(property)?,
                types: strings(types)?,
            })
        })
        .collect::<Result<Vec<_>, Shape>>()
        .map_err(|Shape| "db.schema.nodeTypeProperties returned a row of an unexpected shape")?;
    let rels = run(ctx, driver, connection, RELS, 3)?
        .iter()
        .map(|row| {
            let [rel_type, property, types] = row.as_slice() else {
                return Err(Shape);
            };
            Ok(RelTypeProperty {
                rel_type: name(rel_type)?.ok_or(Shape)?,
                property: name(property)?,
                types: strings(types)?,
            })
        })
        .collect::<Result<Vec<_>, Shape>>()
        .map_err(|Shape| "db.schema.relTypeProperties returned a row of an unexpected shape")?;
    Ok(Schema { nodes, rels })
}

/// The rows of one read statement through the CONNECTION. Driver messages lose the password and the
/// address.
fn run<D: Driver>(
    ctx: &dyn UdfContext,
    driver: &D,
    connection: &str,
    cypher: &str,
    columns: usize,
) -> Result<Vec<Vec<Value>>, String> {
    let (object, options) = crate::scan::open(ctx, connection, "NEO4J_ADAPTER")?;
    let secrets = [object.password.as_str(), object.address.as_str()];
    let scan = Scan {
        options,
        user: &object.user,
        password: &object.password,
        cypher,
        params: Vec::new(),
        columns,
    };
    let mut rows = Vec::new();
    driver
        .scan::<ScanError>(&scan, &mut |row| {
            rows.push(row);
            Ok(())
        })
        .map_err(|e| redact(&e.to_string(), &secrets))?;
    Ok(rows)
}

/// A schema procedure's value was not of the documented type.
struct Shape;

/// A list of strings; NULL is the empty list.
fn strings(v: &Value) -> Result<Vec<String>, Shape> {
    match v {
        Value::Null => Ok(Vec::new()),
        Value::List(items) => items.iter().map(|i| name(i)?.ok_or(Shape)).collect(),
        _ => Err(Shape),
    }
}

/// A string or NULL.
fn name(v: &Value) -> Result<Option<String>, Shape> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        _ => Err(Shape),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use exasol_udf_sdk::ConnectionObject;
    use exasol_udf_sdk::test_support::TestContext;
    use serde_json::{Value as Json, json};

    use super::*;

    /// A driver with canned schema rows; records the statements it ran.
    #[derive(Default)]
    struct Fake {
        nodes: Vec<Vec<Value>>,
        rels: Vec<Vec<Value>>,
        fail: Option<ScanError>,
        /// Fail only the statements that start with this.
        fail_only: Option<&'static str>,
        seen: RefCell<Vec<(String, String, usize)>>,
    }

    impl Driver for Fake {
        fn scan<E: From<ScanError>>(
            &self,
            scan: &Scan<'_>,
            emit: &mut dyn FnMut(Vec<Value>) -> Result<(), E>,
        ) -> Result<(), E> {
            self.seen
                .borrow_mut()
                .push((scan.cypher.to_owned(), scan.user.to_owned(), scan.columns));
            if let Some(e) = self
                .fail
                .as_ref()
                .filter(|_| self.fail_only.is_none_or(|c| scan.cypher.starts_with(c)))
            {
                return Err(e.clone().into());
            }
            let rows = if scan.cypher == NODES {
                &self.nodes
            } else {
                &self.rels
            };
            rows.iter().try_for_each(|row| emit(row.clone()))
        }
    }

    fn s(x: &str) -> Value {
        Value::String(x.into())
    }

    fn list(xs: &[&str]) -> Value {
        Value::List(xs.iter().map(|x| s(x)).collect())
    }

    fn fixture() -> Fake {
        Fake {
            nodes: vec![
                vec![list(&["Asset"]), s("name"), list(&["String"])],
                vec![list(&["Asset"]), s("tags"), list(&["StringArray"])],
                vec![list(&["Site"]), Value::Null, Value::Null],
            ],
            rels: vec![
                vec![s(":DEPENDS_ON"), s("since"), list(&["Long"])],
                vec![s(":`LOCATED AT`"), Value::Null, Value::Null],
            ],
            ..Fake::default()
        }
    }

    fn context() -> TestContext {
        TestContext::scalar(vec![])
            .with_script_schema("NEO4J_VS")
            .with_connection(
                "neo",
                ConnectionObject {
                    kind: "PASSWORD".into(),
                    address: "bolt://h:7687".into(),
                    user: "reader".into(),
                    password: "s3cret".into(),
                },
            )
    }

    fn create(props: &Json) -> String {
        json!({"type": "createVirtualSchema", "schemaMetadataInfo": {"name": "VS", "properties": props}})
            .to_string()
    }

    fn columns(r: &Json, table: usize) -> Vec<String> {
        r["schemaMetadata"]["tables"][table]["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                format!(
                    "{} {}",
                    c["name"].as_str().unwrap(),
                    c["dataType"]["type"].as_str().unwrap()
                )
            })
            .collect()
    }

    /// P4-01: each pattern table's query is explained through the CONNECTION; a refusal names the pattern
    /// and never the secrets.
    #[test]
    fn pattern_tables_are_explained_at_create() {
        let props = json!({"CONNECTION_NAME": "NEO",
            "PATTERNS": r#"{"DEP": {"match": "(a:Asset)-[:DEPENDS_ON]->(b:Asset)", "nodes": ["a", "b"]}}"#});
        let fake = fixture();
        call(&mut context(), &create(&props), &fake).unwrap();
        let seen = fake.seen.borrow();
        let explained: Vec<&(String, String, usize)> = seen
            .iter()
            .filter(|(c, _, _)| c.starts_with("EXPLAIN "))
            .collect();
        assert_eq!(explained.len(), 1, "{seen:?}");
        assert!(
            explained[0]
                .0
                .contains("(dep_a:Asset)-[:DEPENDS_ON]->(dep_b:Asset)"),
            "{seen:?}"
        );
        assert_eq!((explained[0].1.as_str(), explained[0].2), ("reader", 0));
        let refusing = Fake {
            fail: Some(ScanError::Neo4j(
                "Invalid input '-' at bolt://h:7687 as s3cret".into(),
            )),
            fail_only: Some("EXPLAIN "),
            ..fixture()
        };
        let e = call(&mut context(), &create(&props), &refusing)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            e.contains(
                "NEO4J_ADAPTER: pattern DEP: Neo4j refuses its query: Neo4j: Invalid input '-' at *** as ***"
            ),
            "{e}"
        );
    }

    #[test]
    fn create_reads_the_schema_procedures() {
        let fake = fixture();
        let r = call(&mut context(), &create(&json!({"CONNECTION_NAME": "NEO"})), &fake).unwrap();
        let r: Json = serde_json::from_str(&r).unwrap();
        let names: Vec<&str> = r["schemaMetadata"]["tables"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "N_ANY",
                "N_ASSET",
                "N_SITE",
                "L_ASSET_TAGS",
                "R_ANY",
                "R_DEPENDS_ON",
                "R_LOCATED_AT"
            ]
        );
        assert_eq!(
            columns(&r, 1),
            ["NODE_ID VARCHAR", "NAME VARCHAR", "TAGS VARCHAR"]
        );
        assert_eq!(
            columns(&r, 5),
            [
                "REL_ID VARCHAR",
                "START_ID VARCHAR",
                "END_ID VARCHAR",
                "SINCE DECIMAL"
            ]
        );
        assert_eq!(
            *fake.seen.borrow(),
            [
                (NODES.to_owned(), "reader".to_owned(), 3),
                (RELS.to_owned(), "reader".to_owned(), 3)
            ]
        );
    }

    #[test]
    fn requests_without_neo4j_do_not_connect() {
        let fake = Fake::default();
        let caps = json!({"type": "getCapabilities", "schemaMetadataInfo": {"name": "VS", "properties": {}}});
        let r = call(&mut context(), &caps.to_string(), &fake).unwrap();
        assert!(r.contains("\"JOIN\""), "{r}");
        let r = call(&mut context(), r#"{"type": "dropVirtualSchema"}"#, &fake).unwrap();
        assert_eq!(r, r#"{"type":"dropVirtualSchema"}"#);
        assert!(fake.seen.borrow().is_empty());
    }

    #[test]
    fn the_default_scan_is_next_to_the_adapter() {
        let cols = json!([{"name": "NODE_ID", "dataType": {"type": "VARCHAR", "size": 100},
            "adapterNotes": r#"{"kind":"id","var":"n"}"#}]);
        let call_json = json!({"type": "pushdown",
            "schemaMetadataInfo": {"name": "VS", "properties": {"CONNECTION_NAME": "NEO"}},
            "involvedTables": [{"name": "N_A", "columns": cols, "adapterNotes": r#"{"kind":"node","label":"A"}"#}],
            "pushdownRequest": {"type": "select", "from": {"type": "table", "name": "N_A"}}});
        let mut ctx = context().with_script_schema("MY_VS");
        let r = call(&mut ctx, &call_json.to_string(), &Fake::default()).unwrap();
        assert!(r.contains("MY_VS.NEO4J_SCAN('NEO'"), "{r}");
    }

    #[test]
    fn failures_name_the_problem_and_never_the_secrets() {
        let fail = Fake {
            fail: Some(ScanError::Neo4j("auth failed for s3cret at bolt://h:7687".into())),
            ..Fake::default()
        };
        let rels_fail = Fake {
            fail: Some(ScanError::Neo4j("no such procedure".into())),
            fail_only: Some(RELS),
            ..fixture()
        };
        let e = call(
            &mut context(),
            &create(&json!({"CONNECTION_NAME": "NEO"})),
            &rels_fail,
        )
        .unwrap_err();
        assert!(e.to_string().ends_with("failed: Neo4j: no such procedure"), "{e}");
        assert_eq!(rels_fail.seen.borrow().len(), 2);
        let e = call(&mut context(), &create(&json!({"CONNECTION_NAME": "NEO"})), &fail).unwrap_err();
        assert_eq!(
            e.to_string(),
            "NEO4J_ADAPTER: reading the Neo4j schema failed: Neo4j: auth failed for *** at ***"
        );
        let e = call(
            &mut context(),
            &create(&json!({"CONNECTION_NAME": "OTHER"})),
            &fixture(),
        )
        .unwrap_err();
        assert!(
            e.to_string().ends_with(
                "NEO4J_ADAPTER cannot read CONNECTION OTHER: it does not exist, or this user may not access it"
            ),
            "{e}"
        );
        let e = call(
            &mut context(),
            &create(&json!({"CONECTION_NAME": "NEO"})),
            &fixture(),
        )
        .unwrap_err();
        assert!(e.to_string().contains("Did you mean CONNECTION_NAME?"), "{e}");
        let mut bad_address = context().with_connection(
            "neo",
            ConnectionObject {
                kind: "PASSWORD".into(),
                address: "http://h".into(),
                user: "u".into(),
                password: "p".into(),
            },
        );
        let e = call(
            &mut bad_address,
            &create(&json!({"CONNECTION_NAME": "NEO"})),
            &fixture(),
        )
        .unwrap_err();
        assert!(
            e.to_string().contains("CONNECTION NEO: unsupported scheme"),
            "{e}"
        );
    }

    #[test]
    fn rows_of_an_unexpected_shape_are_refused() {
        let req = create(&json!({"CONNECTION_NAME": "NEO"}));
        for (nodes, rels, which) in [
            (
                vec![vec![s("Asset"), Value::Null, Value::Null]],
                vec![],
                "nodeTypeProperties",
            ),
            (
                vec![vec![list(&["A"]), Value::Int(1), Value::Null]],
                vec![],
                "nodeTypeProperties",
            ),
            (
                vec![vec![list(&["A"]), Value::Null]],
                vec![],
                "nodeTypeProperties",
            ),
            (
                vec![],
                vec![vec![Value::Null, Value::Null, Value::Null]],
                "relTypeProperties",
            ),
            (
                vec![],
                vec![vec![s(":T"), Value::Null, Value::List(vec![Value::Int(1)])]],
                "relTypeProperties",
            ),
            (vec![], vec![vec![s(":T")]], "relTypeProperties"),
            (
                vec![vec![list(&["A"]), Value::Null, Value::Int(1)]],
                vec![],
                "nodeTypeProperties",
            ),
            (
                vec![],
                vec![vec![Value::Int(1), Value::Null, Value::Null]],
                "relTypeProperties",
            ),
            (
                vec![],
                vec![vec![s(":T"), Value::Int(1), Value::Null]],
                "relTypeProperties",
            ),
        ] {
            let fake = Fake {
                nodes,
                rels,
                ..Fake::default()
            };
            let e = call(&mut context(), &req, &fake).unwrap_err();
            assert!(
                e.to_string().ends_with(&format!(
                    "db.schema.{which} returned a row of an unexpected shape"
                )),
                "{e}"
            );
        }
    }
}
