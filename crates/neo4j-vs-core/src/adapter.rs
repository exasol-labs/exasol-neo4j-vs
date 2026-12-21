//! The adapter calls (P4): parsing each request, validating the virtual schema's properties, and writing
//! the response.
//!
//! Pure like the rest of `core`: the one call that needs Neo4j, discovery, comes in as a closure, so every
//! path is testable without a database.
//!
//! | Request | Answer |
//! |---|---|
//! | `createVirtualSchema`, `refresh` | the catalog, from discovery plus `PATTERNS` and `TYPE_OVERRIDES` |
//! | `setProperties` | the catalog again; no new catalog when only `JOIN_PUSHDOWN` or `SCAN_UDF` changed |
//! | `getCapabilities` | [`capabilities`] |
//! | `pushdown` | [`pushdown`] |
//! | `dropVirtualSchema` | nothing to clean up |

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

use serde::Deserialize;
use serde_json::{Map, Value as Json, json};

use crate::capabilities::capabilities;
use crate::catalog::{
    self, NodeTypeProperty, PatternSpec, RelTypeProperty, parse_patterns, parse_type_overrides,
};
use crate::cypher::is_plain_identifier;
use crate::fallback::{pushdown, sql_ident};
use crate::plan::compile;
use crate::request::{DataType, PushdownCall, SchemaMetadataInfo, Select};
use crate::{CompileError, Invalid};

/// The properties a virtual schema takes.
pub const PROPERTIES: &[&str] = &[
    "CONNECTION_NAME",
    "PATTERNS",
    "TYPE_OVERRIDES",
    "UNDIRECTED_TABLES",
    "JOIN_PUSHDOWN",
    "SCAN_UDF",
];

/// Properties that change only how queries are answered, not the catalog.
const QUERY_ONLY: &[&str] = &["JOIN_PUSHDOWN", "SCAN_UDF"];

/// What Neo4j's schema procedures returned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Schema {
    /// `db.schema.nodeTypeProperties()`.
    pub nodes: Vec<NodeTypeProperty>,
    /// `db.schema.relTypeProperties()`.
    pub rels: Vec<RelTypeProperty>,
}

/// A virtual schema's properties, validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Properties {
    /// `CONNECTION_NAME`: the CONNECTION holding the Neo4j address and credentials.
    pub connection: String,
    /// `PATTERNS`: the pattern tables.
    pub patterns: BTreeMap<String, PatternSpec>,
    /// `TYPE_OVERRIDES`: column types that replace the discovered ones.
    pub overrides: BTreeMap<String, DataType>,
    /// `UNDIRECTED_TABLES`: relationship types that also get an undirected `U_<TYPE>` table.
    pub undirected: Vec<String>,
    /// `JOIN_PUSHDOWN` (default `ON`).
    pub join_pushdown: bool,
    /// `SCAN_UDF`, when set.
    pub scan_udf: Option<String>,
}

impl Properties {
    /// Validates the properties; each message names the property and says what it must be.
    ///
    /// # Errors
    ///
    /// [`Invalid::Property`] for an unknown or malformed property, or a missing `CONNECTION_NAME`;
    /// [`Invalid::Patterns`] for an invalid pattern.
    pub fn parse(props: &BTreeMap<String, String>) -> Result<Self, Invalid> {
        if let Some(unknown) = props.keys().find(|k| !PROPERTIES.contains(&k.as_str())) {
            let hint = closest(unknown).map_or_else(String::new, |p| format!("Did you mean {p}? "));
            return Err(Invalid::Property(format!(
                "unknown property {unknown}. {hint}The properties are {}.",
                PROPERTIES.join(", ")
            )));
        }
        let connection = props.get("CONNECTION_NAME").cloned().ok_or_else(|| {
            Invalid::Property(
                "CONNECTION_NAME is not set: name the CONNECTION that holds the Neo4j address, user and \
                 password, e.g. CONNECTION_NAME = 'NEO4J'"
                    .into(),
            )
        })?;
        let patterns = props
            .get("PATTERNS")
            .map_or_else(|| Ok(BTreeMap::new()), |p| parse_patterns(p))?;
        let overrides = props
            .get("TYPE_OVERRIDES")
            .map_or_else(|| Ok(BTreeMap::new()), |o| parse_type_overrides(o))?;
        let undirected = props.get("UNDIRECTED_TABLES").map_or_default(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect()
        });
        let join_pushdown = match props.get("JOIN_PUSHDOWN").map(|v| v.to_ascii_uppercase()) {
            None => true,
            Some(v) if v == "ON" => true,
            Some(v) if v == "OFF" => false,
            Some(_) => {
                return Err(Invalid::Property(
                    "JOIN_PUSHDOWN must be 'ON' (the default) or 'OFF' (push only scans and filters)".into(),
                ));
            }
        };
        let scan_udf = props.get("SCAN_UDF").cloned();
        if let Some(udf) = &scan_udf
            && !is_script_name(udf)
        {
            return Err(Invalid::Property(format!(
                "SCAN_UDF {udf:?} is not a script name: write SCHEMA.SCRIPT, e.g. SCAN_UDF = 'NEO4J_VS.NEO4J_SCAN'"
            )));
        }
        Ok(Self {
            connection,
            patterns,
            overrides,
            undirected,
            join_pushdown,
            scan_udf,
        })
    }
}

/// The known property within two edits of `name`, if there is one.
fn closest(name: &str) -> Option<&'static str> {
    let upper = name.to_ascii_uppercase();
    PROPERTIES
        .iter()
        .copied()
        .map(|p| (edits(&upper, p), p))
        .filter(|(d, _)| *d <= 2)
        .min()
        .map(|(_, p)| p)
}

/// Levenshtein distance.
fn edits(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = i;
        let mut next = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let above = row.get(j + 1).copied().unwrap_or(usize::MAX);
            let left = next.last().copied().unwrap_or(usize::MAX);
            let cost = diagonal + usize::from(ca != *cb);
            next.push(cost.min(above + 1).min(left + 1));
            diagonal = above;
        }
        row = next;
    }
    row.last().copied().unwrap_or(0)
}

/// `NAME` or `SCHEMA.NAME`, each part a plain identifier or a double-quoted one without `"`.
fn is_script_name(text: &str) -> bool {
    let part = |p: &str| {
        is_plain_identifier(p)
            || p.strip_prefix('"')
                .and_then(|q| q.strip_suffix('"'))
                .is_some_and(|q| !q.is_empty() && !q.contains('"'))
    };
    let parts: Vec<&str> = text.split('.').collect();
    (1..=2).contains(&parts.len()) && parts.into_iter().all(part)
}

/// The scan UDF next to the adapter script: `<schema>.NEO4J_SCAN`.
#[must_use]
pub fn default_scan_udf(script_schema: &str) -> String {
    if is_plain_identifier(script_schema) && script_schema.to_ascii_uppercase() == script_schema {
        format!("{script_schema}.NEO4J_SCAN")
    } else {
        format!("{}.NEO4J_SCAN", sql_ident(script_schema))
    }
}

/// One adapter call.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// `createVirtualSchema`.
    Create(SchemaMetadataInfo),
    /// `refresh`, of every table or only of the `requestedTables`.
    Refresh(SchemaMetadataInfo, Option<Vec<String>>),
    /// `setProperties`: the current properties and the changes (`None` removes one).
    SetProperties(SchemaMetadataInfo, BTreeMap<String, Option<String>>),
    /// `getCapabilities`.
    Capabilities(SchemaMetadataInfo),
    /// `pushdown`.
    Pushdown(Box<PushdownCall>),
    /// `dropVirtualSchema`.
    Drop,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    schema_metadata_info: Option<SchemaMetadataInfo>,
    #[serde(default)]
    requested_tables: Option<Vec<String>>,
    #[serde(default)]
    properties: BTreeMap<String, Option<String>>,
}

impl Request {
    /// Parses an adapter call.
    ///
    /// # Errors
    ///
    /// [`Invalid::Request`] for malformed JSON, a missing `schemaMetadataInfo` or an unknown request type.
    pub fn parse(json: &str) -> Result<Self, Invalid> {
        let envelope: Envelope = serde_json::from_str(json).map_err(|e| Invalid::Request(e.to_string()))?;
        let info = || {
            envelope
                .schema_metadata_info
                .clone()
                .ok_or_else(|| Invalid::Request("schemaMetadataInfo is missing".into()))
        };
        Ok(match envelope.kind.as_str() {
            "createVirtualSchema" => Request::Create(info()?),
            "refresh" => Request::Refresh(info()?, envelope.requested_tables.clone()),
            "setProperties" => Request::SetProperties(info()?, envelope.properties.clone()),
            "getCapabilities" => Request::Capabilities(info()?),
            "pushdown" => Request::Pushdown(Box::new(PushdownCall::parse(json)?)),
            "dropVirtualSchema" => Request::Drop,
            other => return Err(Invalid::Request(format!("unknown request type {other:?}"))),
        })
    }
}

/// Why an adapter call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdapterError {
    /// A request or property that can never work.
    #[error(transparent)]
    Invalid(#[from] Invalid),
    /// A pushdown that no strategy answers.
    #[error(transparent)]
    Compile(#[from] CompileError),
    /// Reading Neo4j's schema failed.
    #[error("reading the Neo4j schema failed: {0}")]
    Discovery(String),
    /// Neo4j refuses a pattern table's query (P4-01).
    #[error("pattern {0}: Neo4j refuses its query: {1}")]
    Pattern(String, String),
}

/// Answers one adapter call without checking pattern tables against Neo4j: [`answer_checked`] with an
/// `explain` that accepts everything.
///
/// # Errors
///
/// [`AdapterError`], with a message for the user.
pub fn answer<E: Display>(
    json: &str,
    script_schema: &str,
    discover: impl FnOnce(&str) -> Result<Schema, E>,
) -> Result<String, AdapterError> {
    answer_checked(json, script_schema, discover, |_: &str, _: &str| Ok::<(), E>(()))
}

/// Answers one adapter call. `script_schema` is the adapter script's schema, where the scan UDF lives
/// unless `SCAN_UDF` says otherwise; `discover` reads Neo4j's schema through the named CONNECTION, and
/// `explain(connection, statement)` runs an `EXPLAIN` statement there. Every catalog build (`CREATE`,
/// `REFRESH`, changed properties) explains each pattern table's query, so Neo4j refuses a syntax error or an
/// unknown procedure then, not at the first query (P4-01).
///
/// # Errors
///
/// [`AdapterError`], with a message for the user.
pub fn answer_checked<E: Display>(
    json: &str,
    script_schema: &str,
    discover: impl FnOnce(&str) -> Result<Schema, E>,
    explain: impl FnMut(&str, &str) -> Result<(), E>,
) -> Result<String, AdapterError> {
    let response = match Request::parse(json)? {
        Request::Create(info) => metadata("createVirtualSchema", &info.properties, None, discover, explain)?,
        Request::Refresh(info, requested) => metadata(
            "refresh",
            &info.properties,
            requested.as_deref(),
            discover,
            explain,
        )?,
        Request::SetProperties(info, changes) => {
            let mut props = info.properties.clone();
            for (k, v) in &changes {
                match v.as_deref() {
                    None | Some("") => props.remove(k),
                    Some(v) => props.insert(k.clone(), v.to_owned()),
                };
            }
            let differing: BTreeSet<&String> = changes
                .keys()
                .filter(|k| info.properties.get(*k) != props.get(*k))
                .collect();
            if differing.iter().all(|k| QUERY_ONLY.contains(&k.as_str())) {
                Properties::parse(&props)?;
                json!({"type": "setProperties"})
            } else {
                metadata("setProperties", &props, None, discover, explain)?
            }
        }
        Request::Capabilities(info) => {
            json!({"type": "getCapabilities", "capabilities": capabilities(&info.properties)})
        }
        Request::Pushdown(mut call) => {
            let props = &mut call.schema_metadata_info.properties;
            if !props.contains_key("SCAN_UDF") {
                props.insert("SCAN_UDF".into(), default_scan_udf(script_schema));
            }
            json!({"type": "pushdown", "sql": pushdown(&call)?.sql})
        }
        Request::Drop => json!({"type": "dropVirtualSchema"}),
    };
    Ok(response.to_string())
}

/// The `schemaMetadata` answer: every table, or only the requested ones (which the response names).
fn metadata<E: Display>(
    kind: &str,
    props: &BTreeMap<String, String>,
    requested: Option<&[String]>,
    discover: impl FnOnce(&str) -> Result<Schema, E>,
    mut explain: impl FnMut(&str, &str) -> Result<(), E>,
) -> Result<Json, AdapterError> {
    let valid = Properties::parse(props)?;
    let schema = discover(&valid.connection).map_err(|e| AdapterError::Discovery(e.to_string()))?;
    let mut cat = catalog::build(&schema.nodes, &schema.rels, &valid.patterns, &valid.overrides)?;
    catalog::add_undirected(&mut cat, &valid.undirected)?;
    // A pattern table whose query does not compile is left to fail at query time, as before.
    let queries = valid.patterns.keys().filter_map(|name| {
        compile(&Select::all(name), &cat.tables)
            .ok()
            .map(|p| (name, p.cypher()))
    });
    for (name, cypher) in queries {
        explain(&valid.connection, &format!("EXPLAIN {cypher}"))
            .map_err(|e| AdapterError::Pattern(name.clone(), e.to_string()))?;
    }
    if let Some(names) = requested {
        cat.tables.retain(|t| names.contains(&t.name));
    }
    let mut meta = Map::new();
    meta.insert("tables".into(), json!(cat.tables));
    if !cat.skipped.is_empty() {
        // Exasol shows the schema's notes in EXA_ALL_VIRTUAL_SCHEMAS.ADAPTER_NOTES.
        meta.insert(
            "adapterNotes".into(),
            json!(json!({"skipped": cat.skipped}).to_string()),
        );
    }
    let mut response = Map::new();
    response.insert("type".into(), json!(kind));
    response.insert("schemaMetadata".into(), Json::Object(meta));
    if let Some(names) = requested {
        response.insert("requestedTables".into(), json!(names));
    }
    Ok(Json::Object(response))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn schema() -> Schema {
        Schema {
            nodes: vec![NodeTypeProperty {
                labels: vec!["Asset".into()],
                property: Some("name".into()),
                types: vec!["String".into()],
            }],
            rels: vec![RelTypeProperty {
                rel_type: ":DEPENDS_ON".into(),
                property: None,
                types: vec![],
            }],
        }
    }

    #[allow(clippy::unnecessary_wraps, reason = "the discovery signature")]
    fn ok(_: &str) -> Result<Schema, String> {
        Ok(schema())
    }

    /// Discovery that fails: a request that must not discover would fail with it.
    fn refuse(_: &str) -> Result<Schema, String> {
        Err("no route".into())
    }

    fn request(kind: &str, properties: &[(&str, &str)], extra: &Json) -> String {
        let mut r =
            json!({"type": kind, "schemaMetadataInfo": {"name": "VS", "properties": props(properties)}});
        r.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        r.to_string()
    }

    fn answered(json: &str) -> Json {
        serde_json::from_str(&answer(json, "NEO4J_VS", ok).unwrap()).unwrap()
    }

    fn table_names(r: &Json) -> Vec<&str> {
        r["schemaMetadata"]["tables"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn create_and_refresh_build_the_catalog() {
        let r = answered(&request(
            "createVirtualSchema",
            &[("CONNECTION_NAME", "C")],
            &json!({}),
        ));
        assert_eq!(r["type"], "createVirtualSchema");
        assert_eq!(table_names(&r), ["N_ANY", "N_ASSET", "R_ANY", "R_DEPENDS_ON"]);
        assert_eq!(
            r["schemaMetadata"]["tables"][0]["columns"][1]["dataType"]["type"],
            "VARCHAR"
        );
        assert!(r["schemaMetadata"].get("adapterNotes").is_none());
        assert!(r.get("requestedTables").is_none());

        let r = answered(&request("refresh", &[("CONNECTION_NAME", "C")], &json!({})));
        assert_eq!(table_names(&r), ["N_ANY", "N_ASSET", "R_ANY", "R_DEPENDS_ON"]);
        let only = json!({"requestedTables": ["R_DEPENDS_ON"]});
        let r = answered(&request("refresh", &[("CONNECTION_NAME", "C")], &only));
        assert_eq!(table_names(&r), ["R_DEPENDS_ON"]);
        assert_eq!(r["requestedTables"], json!(["R_DEPENDS_ON"]));
    }

    #[test]
    fn discovery_gets_the_connection_and_its_errors_are_reported() {
        let mut seen = String::new();
        let create = request("createVirtualSchema", &[("CONNECTION_NAME", "NEO")], &json!({}));
        answer(&create, "S", |c: &str| -> Result<Schema, String> {
            seen = c.to_owned();
            Ok(Schema::default())
        })
        .unwrap();
        assert_eq!(seen, "NEO");
        let e = answer(&create, "S", refuse).unwrap_err();
        assert_eq!(e, AdapterError::Discovery("no route".into()));
        assert_eq!(e.to_string(), "reading the Neo4j schema failed: no route");
    }

    #[test]
    fn unmappable_names_are_noted_on_the_schema() {
        let create = request("createVirtualSchema", &[("CONNECTION_NAME", "C")], &json!({}));
        let r = answer(&create, "S", |_: &str| -> Result<Schema, String> {
            let mut s = schema();
            s.nodes[0].labels.push(format!("Bad{}u0041", char::from(92)));
            Ok(s)
        })
        .unwrap();
        let r: Json = serde_json::from_str(&r).unwrap();
        let notes: Json =
            serde_json::from_str(r["schemaMetadata"]["adapterNotes"].as_str().unwrap()).unwrap();
        assert!(
            notes["skipped"][0].as_str().unwrap().contains("backslash"),
            "{notes}"
        );
    }

    /// P4-01: every catalog build explains each pattern table's query; a refusal names the pattern. A change
    /// of a query-only property builds no catalog and explains nothing.
    #[test]
    fn pattern_tables_are_explained() {
        let p = [
            ("CONNECTION_NAME", "C"),
            (
                "PATTERNS",
                r#"{"DEPS": {"match": "(a)-[:DEPENDS_ON]->(b)", "nodes": ["a", "b"]},
                    "SELF": {"match": "(a)-[:DEPENDS_ON]->(a)", "nodes": ["a"]}}"#,
            ),
        ];
        let run = |json: &str, refuse: &str| {
            let mut seen = Vec::new();
            let r = answer_checked(json, "NEO4J_VS", ok, |connection: &str, statement: &str| {
                seen.push(format!("{connection}: {statement}"));
                if statement.contains(refuse) {
                    Err("Invalid input".to_owned())
                } else {
                    Ok(())
                }
            });
            (r.map_err(|e| e.to_string()), seen)
        };
        for kind in ["createVirtualSchema", "refresh"] {
            let (r, seen) = run(&request(kind, &p, &json!({})), "never");
            assert!(r.is_ok(), "{r:?}");
            assert_eq!(seen.len(), 2, "{seen:?}");
            assert!(
                seen[0].starts_with("C: EXPLAIN CALL { MATCH (deps_a)-[:DEPENDS_ON]->(deps_b)"),
                "{seen:?}"
            );
        }
        let (r, _) = run(&request("createVirtualSchema", &p, &json!({})), "self_a");
        assert_eq!(
            r,
            Err("pattern SELF: Neo4j refuses its query: Invalid input".to_owned())
        );
        let (r, seen) = run(
            &request(
                "setProperties",
                &p,
                &json!({"properties": {"JOIN_PUSHDOWN": "OFF"}}),
            ),
            "",
        );
        assert!(r.is_ok() && seen.is_empty(), "{r:?} {seen:?}");
    }

    #[test]
    fn patterns_and_overrides_apply() {
        let p = [
            ("CONNECTION_NAME", "C"),
            (
                "PATTERNS",
                r#"{"DEPS": {"match": "(a)-[:DEPENDS_ON]->(b)", "nodes": ["a", "b"]}}"#,
            ),
            ("TYPE_OVERRIDES", r#"{"N_ASSET.NAME": "VARCHAR(20) UTF8"}"#),
        ];
        let r = answered(&request("createVirtualSchema", &p, &json!({})));
        assert_eq!(
            table_names(&r),
            ["N_ANY", "N_ASSET", "R_ANY", "R_DEPENDS_ON", "DEPS"]
        );
        assert_eq!(
            r["schemaMetadata"]["tables"][1]["columns"][1]["dataType"]["size"],
            20
        );
        // UNDIRECTED_TABLES: a table per known type, a note for an unknown one.
        let u = [
            ("CONNECTION_NAME", "C"),
            ("UNDIRECTED_TABLES", " DEPENDS_ON, ,NOPE"),
        ];
        let r = answered(&request("createVirtualSchema", &u, &json!({})));
        assert_eq!(
            table_names(&r),
            ["N_ANY", "N_ASSET", "R_ANY", "R_DEPENDS_ON", "U_DEPENDS_ON"]
        );
        assert_eq!(
            r["schemaMetadata"]["tables"][4]["adapterNotes"],
            r#"{"kind":"rel","type":"DEPENDS_ON","undirected":true}"#
        );
        let notes = r["schemaMetadata"]["adapterNotes"].as_str().unwrap_or_default();
        assert!(
            notes.contains("UNDIRECTED_TABLES: no relationship type NOPE"),
            "{notes}"
        );
        // A pattern holding the undirected table's name refuses the statement (P4-02).
        let clash = [
            ("CONNECTION_NAME", "C"),
            ("UNDIRECTED_TABLES", "DEPENDS_ON"),
            (
                "PATTERNS",
                r#"{"U_DEPENDS_ON": {"match": "(a)-->(b)", "nodes": ["a", "b"]}}"#,
            ),
        ];
        let e = answer(&request("createVirtualSchema", &clash, &json!({})), "S", ok).unwrap_err();
        assert!(
            e.to_string()
                .starts_with("pattern U_DEPENDS_ON: the name is taken"),
            "{e}"
        );
        let bad = [
            ("CONNECTION_NAME", "C"),
            ("TYPE_OVERRIDES", r#"{"N_ASSET.NOPE": "DATE"}"#),
        ];
        let e = answer(&request("refresh", &bad, &json!({})), "S", ok).unwrap_err();
        assert!(e.to_string().contains("N_ASSET.NOPE"), "{e}");
    }

    #[test]
    fn set_properties_rebuilds_only_when_the_catalog_changes() {
        let current = [("CONNECTION_NAME", "C")];
        let set = |changes: Json| request("setProperties", &current, &json!({"properties": changes}));
        let r = answered(&set(
            json!({"PATTERNS": r#"{"DEPS": {"match": "(a)-->(b)", "nodes": ["a"]}}"#}),
        ));
        assert_eq!(r["type"], "setProperties");
        assert_eq!(
            table_names(&r),
            ["N_ANY", "N_ASSET", "R_ANY", "R_DEPENDS_ON", "DEPS"]
        );
        for changes in [
            json!({"JOIN_PUSHDOWN": "OFF"}),
            json!({"SCAN_UDF": "S.SCAN", "JOIN_PUSHDOWN": null}),
            json!({"CONNECTION_NAME": "C"}),
        ] {
            let r = answer(&set(changes), "S", refuse).unwrap();
            assert_eq!(r, r#"{"type":"setProperties"}"#);
        }
        // Still validated: a bad value is refused, and removing the connection too.
        let e = answer(&set(json!({"JOIN_PUSHDOWN": "maybe"})), "S", refuse).unwrap_err();
        assert!(e.to_string().contains("JOIN_PUSHDOWN must be"), "{e}");
        for removal in [json!({"CONNECTION_NAME": null}), json!({"CONNECTION_NAME": ""})] {
            let e = answer(&set(removal), "S", ok).unwrap_err();
            assert!(e.to_string().contains("CONNECTION_NAME is not set"), "{e}");
        }
    }

    #[test]
    fn capabilities_drop_and_pushdown() {
        let r = answered(&request(
            "getCapabilities",
            &[("JOIN_PUSHDOWN", "OFF")],
            &json!({}),
        ));
        assert_eq!(r["type"], "getCapabilities");
        let caps: Vec<&str> = r["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Json::as_str)
            .collect();
        assert!(caps.contains(&"FILTER_EXPRESSIONS") && !caps.contains(&"JOIN"));
        assert_eq!(
            answered(r#"{"type": "dropVirtualSchema"}"#),
            json!({"type": "dropVirtualSchema"})
        );

        let call = |props: &[(&str, &str)]| {
            let cols = json!([{"name": "NODE_ID", "dataType": {"type": "VARCHAR", "size": 100},
                "adapterNotes": r#"{"kind":"id","var":"n"}"#}]);
            request(
                "pushdown",
                props,
                &json!({"involvedTables": [{"name": "N_A", "columns": cols,
                    "adapterNotes": r#"{"kind":"node","label":"A"}"#}],
                    "pushdownRequest": {"type": "select", "from": {"type": "table", "name": "N_A"}}}),
            )
        };
        let r = answered(&call(&[("CONNECTION_NAME", "C")]));
        assert!(
            r["sql"].as_str().unwrap().contains("NEO4J_VS.NEO4J_SCAN('C'"),
            "{r}"
        );
        let r = answered(&call(&[("CONNECTION_NAME", "C"), ("SCAN_UDF", "X.Y")]));
        assert!(r["sql"].as_str().unwrap().contains("X.Y('C'"), "{r}");
        let e = answer(&call(&[]), "S", ok).unwrap_err();
        assert_eq!(
            e,
            AdapterError::Compile(CompileError::Invalid(Invalid::Request(
                "CONNECTION_NAME is not set".into()
            )))
        );
    }

    #[test]
    fn malformed_requests() {
        for (json, why) in [
            ("{", "EOF"),
            (
                r#"{"type": "createVirtualSchema"}"#,
                "schemaMetadataInfo is missing",
            ),
            (
                r#"{"type": "explode", "schemaMetadataInfo": {"name": "V"}}"#,
                "unknown request type \"explode\"",
            ),
            (
                r#"{"type": "pushdown", "schemaMetadataInfo": {"name": "V"}}"#,
                "missing field",
            ),
            (r#"{"type": "refresh"}"#, "schemaMetadataInfo is missing"),
            (r#"{"type": "setProperties"}"#, "schemaMetadataInfo is missing"),
            (r#"{"type": "getCapabilities"}"#, "schemaMetadataInfo is missing"),
        ] {
            let e = answer(json, "S", ok).unwrap_err();
            let message = e.to_string();
            assert!(
                message.starts_with("malformed adapter request: "),
                "{json}: {message}"
            );
            assert!(message.contains(why), "{json}: {message}");
        }
    }

    #[test]
    fn property_messages_say_what_to_do() {
        for (pairs, why) in [
            (
                vec![("CONECTION_NAME", "C")],
                "unknown property CONECTION_NAME. Did you mean CONNECTION_NAME?",
            ),
            (
                vec![("CONNECTION_NAME", "C"), ("FOO", "1")],
                "unknown property FOO. The properties are",
            ),
            (vec![("PATTERNS", "{}")], "CONNECTION_NAME is not set"),
            (
                vec![("CONNECTION_NAME", "C"), ("PATTERNS", "[")],
                "PATTERNS is not valid",
            ),
            (
                vec![("CONNECTION_NAME", "C"), ("TYPE_OVERRIDES", "[")],
                "TYPE_OVERRIDES is not valid",
            ),
            (
                vec![("CONNECTION_NAME", "C"), ("TYPE_OVERRIDES", r#"{"A.B": "BLOB"}"#)],
                "TYPE_OVERRIDES A.B",
            ),
            (
                vec![("CONNECTION_NAME", "C"), ("JOIN_PUSHDOWN", "yes")],
                "'ON' (the default) or 'OFF'",
            ),
            (
                vec![("CONNECTION_NAME", "C"), ("SCAN_UDF", "x; DROP")],
                "write SCHEMA.SCRIPT",
            ),
        ] {
            let e = Properties::parse(&props(&pairs)).unwrap_err();
            assert!(e.to_string().contains(why), "{pairs:?}: {e}");
        }
        let p = Properties::parse(&props(&[
            ("CONNECTION_NAME", "C"),
            ("JOIN_PUSHDOWN", "off"),
            ("SCAN_UDF", "\"my schema\".NEO4J_SCAN"),
        ]))
        .unwrap();
        assert!(!p.join_pushdown);
        assert_eq!(p.scan_udf.as_deref(), Some("\"my schema\".NEO4J_SCAN"));
        assert!(
            Properties::parse(&props(&[("CONNECTION_NAME", "C"), ("JOIN_PUSHDOWN", "On")]))
                .unwrap()
                .join_pushdown
        );
    }

    #[test]
    fn script_names_and_the_default_scan() {
        for good in ["S", "S.T", "\"a b\".T", "_x.\"Y\""] {
            assert!(is_script_name(good), "{good}");
        }
        for bad in ["", "S.", ".T", "A.B.C", "\"\".T", "\"a\"b\".T", "S T", "S.T;"] {
            assert!(!is_script_name(bad), "{bad}");
        }
        assert_eq!(default_scan_udf("NEO4J_VS"), "NEO4J_VS.NEO4J_SCAN");
        assert_eq!(default_scan_udf("my\"vs"), "\"my\"\"vs\".NEO4J_SCAN");
        assert_eq!(edits("", "AB"), 2);
        assert_eq!(edits("KITTEN", "SITTING"), 3);
        assert_eq!(edits("ABC", "C"), 2);
        // A plain name that is not upper case would change meaning unquoted.
        assert_eq!(default_scan_udf("my_vs"), "\"my_vs\".NEO4J_SCAN");
        assert_eq!(closest("join_pushdwn"), Some("JOIN_PUSHDOWN"));
        assert_eq!(closest("XYZ"), None);
    }
}
