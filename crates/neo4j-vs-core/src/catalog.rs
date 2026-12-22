//! The catalog (step 2 of P2): node, relationship and pattern tables, their adapter notes, the type
//! mapping, `PATTERNS` parsing and validation, and type overrides.
//!
//! Metadata building is pure: it takes the rows of `db.schema.nodeTypeProperties()` and
//! `db.schema.relTypeProperties()` (fetched by the adapter entry point) and returns the tables.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::Invalid;
use crate::comments;
use crate::cypher::{escape_identifier, is_plain_identifier, pattern_vars, rename_vars, updating_clause};
use crate::request::{ColumnMetadata, DataType, TableMetadata};

/// What a table is, from its adapter notes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum TableNotes {
    /// `N_<LABEL>`: `(n:Label)`.
    Node {
        /// The Neo4j label.
        label: String,
    },
    /// `R_<TYPE>`: `(s)-[r:TYPE]->(e)`; `U_<TYPE>`: `(s)-[r:TYPE]-(e)`, each relationship in both
    /// directions (a self-loop once).
    Rel {
        /// The Neo4j relationship type.
        #[serde(rename = "type")]
        rel_type: String,
        /// Undirected (`U_<TYPE>`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        undirected: bool,
    },
    /// `N_ANY`: every node, whatever its labels: `(n)`.
    #[serde(rename = "anynode")]
    AnyNode,
    /// `R_ANY`: every relationship, whatever its type: `(s)-[r]->(e)`.
    #[serde(rename = "anyrel")]
    AnyRel,
    /// `L_<LABEL>_<PROPERTY>`: one row per element of a list property,
    /// `MATCH (n:Label) WHERE n.prop IS NOT NULL UNWIND range(0, size(n.prop) - 1) AS i`.
    List {
        /// The Neo4j label.
        label: String,
        /// The list property.
        prop: String,
    },
    /// An administrator-defined pattern table.
    Pattern {
        /// The `MATCH` pattern text.
        #[serde(rename = "match")]
        pattern: String,
        /// Optional `WHERE` text of the pattern.
        #[serde(default, rename = "where")]
        condition: Option<String>,
        /// `true`: set semantics (distinct node tuples); `false`: one row per match.
        #[serde(default = "yes")]
        distinct: bool,
    },
    /// An administrator-defined procedure table: `CALL { WITH <inputs> <call> RETURN … }`.
    Call {
        /// The body: reading clauses that end in `YIELD …` (or `WITH …`), over the inputs.
        call: String,
        /// Node variables the body reads, bound by the join (or by `MATCH (v)` when nothing binds them).
        inputs: Vec<String>,
        /// `true`: `RETURN DISTINCT`; `false`: one row per yielded row.
        #[serde(default = "yes")]
        distinct: bool,
    },
}

fn yes() -> bool {
    true
}

/// What a column is, from its adapter notes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ColumnNotes {
    /// The element ID of a node variable.
    Id {
        /// The table-local variable (`n`, `s`, `e`, or a pattern's node variable).
        var: String,
    },
    /// The element ID of the relationship variable.
    Relid {
        /// The table-local variable (`r`).
        var: String,
    },
    /// A property of a variable.
    Prop {
        /// The table-local variable.
        var: String,
        /// The Neo4j property name.
        prop: String,
        /// Neo4j's value is not always a string (a list, mixed types, a point, …): in a text column the scan
        /// writes its text (S11), which Cypher cannot compare, order or aggregate the same way. Such a
        /// column is only projected; Exasol evaluates everything else on the text (P3-01).
        #[serde(default, skip_serializing_if = "is_false")]
        text: bool,
    },
    /// A node's labels as text, as the scan writes a list: `["A", "B"]`.
    Labels {
        /// The table-local node variable (`n`).
        var: String,
    },
    /// A relationship's type: `type(r)`.
    #[serde(rename = "reltype")]
    RelType {
        /// The table-local relationship variable (`r`).
        var: String,
    },
    /// A list table's position: `i + 1` (Exasol counts from 1).
    Ordinal {
        /// The table-local index variable (`i`).
        var: String,
    },
    /// A list table's element: `n.prop[i]`.
    Item {
        /// The table-local node variable (`n`).
        var: String,
        /// The list property.
        prop: String,
        /// The table-local index variable (`i`).
        index: String,
        /// As for [`ColumnNotes::Prop`]: an element is not always a string.
        #[serde(default, skip_serializing_if = "is_false")]
        text: bool,
    },
    /// A pattern table's typed expression column.
    Expr {
        /// The Cypher expression over the pattern's variables.
        expr: String,
    },
}

impl ColumnNotes {
    /// The `text` flag of a property or list element column (P3-01).
    fn text_mut(&mut self) -> Option<&mut bool> {
        match self {
            ColumnNotes::Prop { text, .. } | ColumnNotes::Item { text, .. } => Some(text),
            _ => None,
        }
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
fn is_false(b: &bool) -> bool {
    !*b
}

/// Whether a column of these Neo4j types holds text the scan writes rather than Neo4j strings: every type
/// but `String` that [`type_of`] maps to `VARCHAR`.
fn rendered(neo_types: &BTreeSet<String>) -> bool {
    type_of(neo_types).is_text() && !(neo_types.len() == 1 && neo_types.contains("String"))
}

/// Parses table notes.
///
/// # Errors
///
/// [`Invalid::Notes`] when the notes are missing or malformed.
pub fn table_notes(t: &TableMetadata) -> Result<TableNotes, Invalid> {
    let text = t
        .adapter_notes
        .as_deref()
        .ok_or_else(|| Invalid::Notes(t.name.clone()))?;
    serde_json::from_str(text).map_err(|_| Invalid::Notes(t.name.clone()))
}

/// Parses column notes.
///
/// # Errors
///
/// [`Invalid::Notes`] when the notes are missing or malformed.
pub fn column_notes(table: &str, c: &ColumnMetadata) -> Result<ColumnNotes, Invalid> {
    let name = || format!("{table}.{}", c.name);
    let text = c.adapter_notes.as_deref().ok_or_else(|| Invalid::Notes(name()))?;
    serde_json::from_str(text).map_err(|_| Invalid::Notes(name()))
}

impl DataType {
    /// A type with only a kind (`DOUBLE`, `BOOLEAN`, `DATE`, `TIMESTAMP`).
    #[must_use]
    pub fn simple(kind: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            size: None,
            precision: None,
            scale: None,
            character_set: None,
            other: BTreeMap::new(),
        }
    }

    /// `VARCHAR(size) UTF8`.
    #[must_use]
    pub fn varchar(size: u32) -> Self {
        Self {
            size: Some(size),
            character_set: Some("UTF8".to_owned()),
            ..Self::simple("VARCHAR")
        }
    }

    /// `DECIMAL(precision, scale)`.
    #[must_use]
    pub fn decimal(precision: u32, scale: u32) -> Self {
        Self {
            precision: Some(precision),
            scale: Some(scale),
            ..Self::simple("DECIMAL")
        }
    }

    /// The SQL spelling used in `EMITS`, e.g. `VARCHAR(2000) UTF8`, `DECIMAL(19,0)`.
    #[must_use]
    pub fn sql(&self) -> String {
        let cs = self.character_set.as_deref().unwrap_or("UTF8");
        match self.kind.as_str() {
            "VARCHAR" | "CHAR" => format!("{}({}) {cs}", self.kind, self.size.unwrap_or(2000)),
            "DECIMAL" => format!(
                "DECIMAL({},{})",
                self.precision.unwrap_or(18),
                self.scale.unwrap_or(0)
            ),
            other => other.to_owned(),
        }
    }

    /// Whether the type holds text (rule S1 applies).
    #[must_use]
    pub fn is_text(&self) -> bool {
        matches!(self.kind.as_str(), "VARCHAR" | "CHAR")
    }

    /// Parses an SQL type such as `VARCHAR(100) ASCII`, `DECIMAL(9)`, `DOUBLE PRECISION`.
    ///
    /// # Errors
    ///
    /// [`Invalid::Type`] for an unknown type or an out-of-range size.
    pub fn parse(text: &str) -> Result<Self, Invalid> {
        let bad = || Invalid::Type(text.to_owned());
        let upper = text.trim().to_ascii_uppercase();
        let (head, rest) = upper
            .split_once('(')
            .map_or((upper.as_str(), ""), |(h, r)| (h.trim(), r));
        let (args, tail) = rest.split_once(')').unwrap_or(("", rest));
        let nums: Vec<u32> = if args.is_empty() {
            vec![]
        } else {
            args.split(',')
                .map(|n| n.trim().parse().map_err(|_| bad()))
                .collect::<Result<_, _>>()?
        };
        let tail = tail.trim();
        match (head, nums.as_slice()) {
            ("VARCHAR" | "CHAR", [size]) => {
                let max = if head == "CHAR" { 2000 } else { 2_000_000 };
                let cs = match tail {
                    "" | "UTF8" => "UTF8",
                    "ASCII" => "ASCII",
                    _ => return Err(bad()),
                };
                if *size == 0 || *size > max {
                    return Err(bad());
                }
                Ok(Self {
                    size: Some(*size),
                    character_set: Some(cs.to_owned()),
                    ..Self::simple(head)
                })
            }
            ("DECIMAL", [p]) if (1..=36).contains(p) && tail.is_empty() => Ok(Self::decimal(*p, 0)),
            ("DECIMAL", [p, s]) if (1..=36).contains(p) && s <= p && tail.is_empty() => {
                Ok(Self::decimal(*p, *s))
            }
            ("DOUBLE" | "DOUBLE PRECISION" | "BOOLEAN" | "DATE" | "TIMESTAMP", []) if tail.is_empty() => {
                Ok(Self::simple(if head == "DOUBLE PRECISION" {
                    "DOUBLE"
                } else {
                    head
                }))
            }
            _ => Err(bad()),
        }
    }
}

/// A schema procedure's type name in the names of Neo4j 4.4 and 5 (`Long`, `String[]`, …).
///
/// From 2026.x (Cypher 25), `db.schema.*TypeProperties` write Cypher type names instead: `INTEGER NOT NULL`
/// for `Long`, `LIST<STRING NOT NULL> NOT NULL` for `StringArray` (found live in P4). Older servers write
/// `StringArray`, which becomes `String[]`. A name not listed is kept, and maps to text.
#[must_use]
pub fn legacy_type_name(name: &str) -> String {
    let name = name.trim();
    let name = name.strip_suffix(" NOT NULL").unwrap_or(name);
    if let Some(inner) = name.strip_prefix("LIST<").and_then(|n| n.strip_suffix('>')) {
        return format!("{}[]", legacy_type_name(inner));
    }
    let legacy = match name {
        "INTEGER" => "Long",
        "FLOAT" => "Double",
        "STRING" => "String",
        "BOOLEAN" => "Boolean",
        "DATE" => "Date",
        "LOCAL DATETIME" => "LocalDateTime",
        "ZONED DATETIME" => "DateTime",
        "LOCAL TIME" => "LocalTime",
        "ZONED TIME" => "Time",
        "DURATION" => "Duration",
        "POINT" => "Point",
        other => return other.replace("Array", "[]"),
    };
    legacy.to_owned()
}

/// Neo4j schema type name to Exasol type; heterogeneous or unknown types become text.
#[must_use]
pub fn type_of(neo_types: &BTreeSet<String>) -> DataType {
    let mut it = neo_types.iter();
    match (it.next().map(String::as_str), it.next()) {
        (Some("Long" | "Integer"), None) => DataType::decimal(19, 0),
        (Some("Double" | "Float"), None) => DataType::simple("DOUBLE"),
        (Some("Boolean"), None) => DataType::simple("BOOLEAN"),
        (Some("Date"), None) => DataType::simple("DATE"),
        (Some("LocalDateTime"), None) => DataType::simple("TIMESTAMP"),
        _ => DataType::varchar(2000), // String, and heterogeneous or unmapped types as text
    }
}

/// Neo4j name to an Exasol identifier: upper case, `[A-Z0-9_]`, starting with a letter.
#[must_use]
pub fn sql_name(neo_name: &str) -> String {
    let n: String = neo_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    if n.starts_with(|c: char| c.is_ascii_uppercase()) {
        n
    } else {
        format!("P_{n}")
    }
}

/// A property's column name: [`sql_name`], with `P_` before an Exasol reserved word, which would fail unquoted
/// (`date` → `P_DATE`; P3-02).
fn column_name(neo_name: &str) -> String {
    let n = sql_name(neo_name);
    if crate::reserved::is_reserved(&n) {
        format!("P_{n}")
    } else {
        n
    }
}

/// One row of `db.schema.nodeTypeProperties()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeTypeProperty {
    /// `nodeLabels`.
    pub labels: Vec<String>,
    /// `propertyName` (absent for a label without properties).
    pub property: Option<String>,
    /// `propertyTypes`.
    pub types: Vec<String>,
}

/// One row of `db.schema.relTypeProperties()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelTypeProperty {
    /// `relType` as Neo4j writes it (`:TYPE` or ``:`TYPE` ``).
    pub rel_type: String,
    /// `propertyName`.
    pub property: Option<String>,
    /// `propertyTypes`.
    pub types: Vec<String>,
}

/// An administrator-defined pattern table (one entry of the `PATTERNS` property).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatternSpec {
    /// The `MATCH` pattern (a pattern table); empty for a procedure table.
    #[serde(default, rename = "match")]
    pub pattern: String,
    /// The body of a procedure table, instead of `match`: `CALL apoc.algo.dijkstra(src, dst, 'R>', 'w')
    /// YIELD path, weight`.
    #[serde(default)]
    pub call: Option<String>,
    /// A procedure table's input node variables: imported into the body, bound by joins.
    #[serde(default)]
    pub inputs: Vec<String>,
    /// Node variables exposed as `<VAR>_ID` columns, in order.
    pub nodes: Vec<String>,
    /// Optional `WHERE` of the pattern.
    #[serde(default, rename = "where")]
    pub condition: Option<String>,
    /// Set (default) or bag semantics.
    #[serde(default = "yes")]
    pub distinct: bool,
    /// Typed expression columns, in the order written.
    #[serde(default, deserialize_with = "ordered")]
    pub columns: Vec<(String, ColumnSpec)>,
}

/// A pattern table's expression column.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColumnSpec {
    /// Cypher expression over the pattern's variables.
    pub expr: String,
    /// Exasol type: an object like `{"type": "DECIMAL", "precision": 9, "scale": 0}` or text like `DECIMAL(9,0)`.
    #[serde(rename = "type")]
    pub data_type: TypeSpec,
}

/// A type given as a protocol object or as SQL text.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum TypeSpec {
    /// `"DECIMAL(9,0)"`.
    Text(String),
    /// `{"type": "DECIMAL", "precision": 9, "scale": 0}`.
    Object(DataType),
}

impl TypeSpec {
    fn resolve(&self) -> Result<DataType, Invalid> {
        match self {
            TypeSpec::Text(t) => DataType::parse(t),
            TypeSpec::Object(d) => DataType::parse(&d.sql()).map(|_| d.clone()),
        }
    }
}

fn ordered<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(String, ColumnSpec)>, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Vec<(String, ColumnSpec)>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("an object of column specs")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(entry) = map.next_entry()? {
                out.push(entry);
            }
            Ok(out)
        }
    }
    d.deserialize_map(V)
}

/// Parses and validates the `PATTERNS` property (a JSON object of name to [`PatternSpec`]).
///
/// # Errors
///
/// [`Invalid::Patterns`] naming the pattern and the problem.
pub fn parse_patterns(text: &str) -> Result<BTreeMap<String, PatternSpec>, Invalid> {
    let specs: BTreeMap<String, PatternSpec> =
        serde_json::from_str(text).map_err(|e| Invalid::Patterns(format!("PATTERNS is not valid: {e}")))?;
    for (name, spec) in &specs {
        let bad = |why: String| Invalid::Patterns(format!("pattern {name}: {why}"));
        if !is_plain_identifier(name) || name.to_ascii_uppercase() != *name {
            return Err(bad("the table name must be an upper-case identifier".into()));
        }
        let mut texts = [
            spec.pattern.as_str(),
            spec.call.as_deref().unwrap_or_default(),
            spec.condition.as_deref().unwrap_or_default(),
        ]
        .into_iter()
        .chain(spec.columns.iter().map(|(_, c)| c.expr.as_str()));
        if let Some(word) = texts.find_map(updating_clause) {
            return Err(bad(format!(
                "{word} changes the graph; a pattern table only reads"
            )));
        }
        if let Some(call) = &spec.call {
            check_call(spec, call).map_err(bad)?;
            continue;
        }
        if !spec.inputs.is_empty() {
            return Err(bad("`inputs` belong to a procedure table (`call`)".into()));
        }
        if spec.pattern.trim().is_empty() {
            return Err(bad("`match` is empty".into()));
        }
        if spec.nodes.is_empty() {
            return Err(bad("`nodes` must name at least one node variable".into()));
        }
        let declared = pattern_vars(&spec.pattern);
        for v in &spec.nodes {
            if !declared.contains(v) {
                return Err(bad(format!("node variable `{v}` does not occur in the pattern")));
            }
        }
        if spec.distinct && !spec.columns.is_empty() {
            return Err(bad(
                "a distinct pattern table exposes only node ID columns; set \"distinct\": false".into(),
            ));
        }
        check_columns(spec).map_err(bad)?;
    }
    Ok(specs)
}

/// Column names unique and plain, types valid.
fn check_columns(spec: &PatternSpec) -> Result<(), String> {
    let mut seen: BTreeSet<String> = spec.nodes.iter().map(|v| format!("{}_ID", sql_name(v))).collect();
    for (col, c) in &spec.columns {
        if !is_plain_identifier(col) || !seen.insert(col.clone()) {
            return Err(format!("column `{col}` is not a unique identifier"));
        }
        c.data_type
            .resolve()
            .map_err(|_| format!("column `{col}` has an invalid type"))?;
    }
    Ok(())
}

/// A procedure table: a body and no `match` or `where`; every node variable plain and used by the body;
/// every input exposed as a node column. `distinct` applies to every returned column.
fn check_call(spec: &PatternSpec, call: &str) -> Result<(), String> {
    if !spec.pattern.is_empty() || spec.condition.is_some() {
        return Err("a procedure table has a `call` body and no `match` or `where`".into());
    }
    if call.trim().is_empty() {
        return Err("`call` is empty".into());
    }
    if spec.nodes.is_empty() {
        return Err("`nodes` must name at least one node variable".into());
    }
    for v in &spec.nodes {
        let used = rename_vars(call, &BTreeSet::from([v.clone()]), |_| String::new()) != call;
        if !is_plain_identifier(v) || !used {
            return Err(format!("node variable `{v}` does not occur in the call body"));
        }
    }
    if let Some(v) = spec.inputs.iter().find(|v| !spec.nodes.contains(v)) {
        return Err(format!("input `{v}` is not one of `nodes`"));
    }
    check_columns(spec)
}

/// Parses `TYPE_OVERRIDES`: `{"N_ASSET.TAGS": "VARCHAR(20000) UTF8", …}`.
///
/// # Errors
///
/// [`Invalid::Property`] for malformed JSON or a bad type, naming the column.
pub fn parse_type_overrides(text: &str) -> Result<BTreeMap<String, DataType>, Invalid> {
    let raw: BTreeMap<String, String> = serde_json::from_str(text).map_err(|e| {
        Invalid::Property(format!(
            "TYPE_OVERRIDES is not valid: {e}. Write a JSON object like {{\"N_ASSET.TAGS\": \"VARCHAR(20000) UTF8\"}}"
        ))
    })?;
    raw.into_iter()
        .map(|(k, v)| {
            DataType::parse(&v)
                .map(|t| (k.clone(), t))
                .map_err(|e| Invalid::Property(format!("TYPE_OVERRIDES {k}: {e}")))
        })
        .collect()
}

/// The catalog that metadata building produced, and what it had to leave out.
#[derive(Debug, Clone, PartialEq)]
pub struct Catalog {
    /// Tables in name order of their kind: `N_ANY` and the node tables, list tables, `R_ANY` and the
    /// relationship tables, pattern tables.
    pub tables: Vec<TableMetadata>,
    /// Labels, types or properties that could not be mapped (rule S12), with the reason.
    pub skipped: Vec<String>,
}

const ID_SIZE: u32 = 100;

fn col(name: String, data_type: DataType, notes: &ColumnNotes) -> ColumnMetadata {
    ColumnMetadata {
        comment: None,
        name,
        data_type,
        adapter_notes: Some(json(notes)),
    }
}

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// Builds the virtual schema's tables from Neo4j's schema procedures, the patterns and the overrides.
///
/// # Errors
///
/// [`Invalid::Property`] when an override names a column that does not exist; [`Invalid::Type`] for a
/// pattern column of an invalid type.
pub fn build(
    nodes: &[NodeTypeProperty],
    rels: &[RelTypeProperty],
    patterns: &BTreeMap<String, PatternSpec>,
    overrides: &BTreeMap<String, DataType>,
) -> Result<Catalog, Invalid> {
    let mut skipped = Vec::new();
    let mut by_label: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    for r in nodes {
        for label in &r.labels {
            if usable(&mut skipped, "label", label) {
                add_property(
                    by_label.entry(label.clone()).or_default(),
                    r.property.as_ref(),
                    &r.types,
                    &mut skipped,
                );
            }
        }
    }
    let mut by_type: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    for r in rels {
        // Neo4j writes `:TYPE`, or `` :`TYPE` `` when the name needs quoting, with inner backticks NOT doubled
        // (checked on 4.4 and 2026.11: the type A`B is written :`A`B`).
        let t = match r.rel_type.strip_prefix(":`").and_then(|t| t.strip_suffix('`')) {
            Some(quoted) => quoted.to_owned(),
            None => r.rel_type.trim_start_matches(':').to_owned(),
        };
        if usable(&mut skipped, "relationship type", &t) {
            add_property(
                by_type.entry(t).or_default(),
                r.property.as_ref(),
                &r.types,
                &mut skipped,
            );
        }
    }
    let id = || DataType::varchar(ID_SIZE);
    let mut tables = Vec::new();
    // The catalogue tables keep their names: a label `Any` becomes `N_ANY_2`.
    let mut names = BTreeSet::from(["N_ANY".to_owned(), "R_ANY".to_owned()]);
    tables.push(any_node_table());
    for (label, props) in &by_label {
        let mut cols = vec![col("NODE_ID".into(), id(), &ColumnNotes::Id { var: "n".into() })];
        cols.extend(prop_columns(props, "n", &format!(":{label}"), &cols));
        tables.push(table(
            unique(&mut names, format!("N_{}", sql_name(label))),
            cols,
            &TableNotes::Node { label: label.clone() },
        ));
    }
    tables.extend(list_tables(&by_label, &mut names));
    tables.push(any_rel_table());
    for (rel_type, props) in &by_type {
        let mut cols = vec![
            col("REL_ID".into(), id(), &ColumnNotes::Relid { var: "r".into() }),
            col("START_ID".into(), id(), &ColumnNotes::Id { var: "s".into() }),
            col("END_ID".into(), id(), &ColumnNotes::Id { var: "e".into() }),
        ];
        cols.extend(prop_columns(
            props,
            "r",
            &format!("relationship type :{rel_type}"),
            &cols,
        ));
        let rel_notes = TableNotes::Rel {
            rel_type: rel_type.clone(),
            undirected: false,
        };
        tables.push(table(
            unique(&mut names, format!("R_{}", sql_name(rel_type))),
            cols,
            &rel_notes,
        ));
    }
    for (pattern_name, spec) in patterns {
        // A generated table keeps its name: a pattern of the same name is refused, not renamed (P4-02).
        if let Some(owner) = tables.iter().find(|t| t.name == *pattern_name) {
            return Err(taken(pattern_name, &generated_from(owner)));
        }
        tables.push(pattern_table(pattern_name.clone(), spec)?);
    }
    comments::annotate(&mut tables);
    apply_overrides(&mut tables, overrides)?;
    Ok(Catalog { tables, skipped })
}

/// Adds `U_<TYPE>` for each type `UNDIRECTED_TABLES` names: the columns of `R_<TYPE>` (overrides
/// included), read in both directions. A type without a relationship table is noted as skipped.
///
/// # Errors
///
/// [`Invalid::Patterns`] when a pattern table has the name `U_<TYPE>` (P4-02).
pub fn add_undirected(cat: &mut Catalog, types: &[String]) -> Result<(), Invalid> {
    let mut names: BTreeSet<String> = cat.tables.iter().map(|t| t.name.clone()).collect();
    for wanted in types {
        let found = cat.tables.iter().find(|t| {
            matches!(table_notes(t), Ok(TableNotes::Rel { rel_type, undirected: false }) if rel_type == *wanted)
        });
        let Some(r) = found else {
            cat.skipped
                .push(format!("UNDIRECTED_TABLES: no relationship type {wanted}"));
            continue;
        };
        let name = format!("U_{}", sql_name(wanted));
        let pattern = cat.tables.iter().find(|t| {
            t.name == name
                && matches!(
                    table_notes(t),
                    Ok(TableNotes::Pattern { .. } | TableNotes::Call { .. })
                )
        });
        if pattern.is_some() {
            return Err(taken(
                &name,
                &format!("the undirected table of relationship type :{wanted} (UNDIRECTED_TABLES)"),
            ));
        }
        let notes = TableNotes::Rel {
            rel_type: wanted.clone(),
            undirected: true,
        };
        let u = table(unique(&mut names, name), r.columns.clone(), &notes);
        cat.tables.push(u);
    }
    comments::annotate(&mut cat.tables);
    Ok(())
}

/// A pattern table's name is taken by a table Neo4j's schema generates.
fn taken(name: &str, owner: &str) -> Invalid {
    Invalid::Patterns(format!(
        "pattern {name}: the name is taken by {owner}. Rename the pattern; a name that does not start with \
         N_, R_, L_ or U_ cannot collide with a generated table"
    ))
}

/// What a generated table holds, for [`taken`].
fn generated_from(t: &TableMetadata) -> String {
    match table_notes(t) {
        Ok(TableNotes::Node { label }) => format!("the table of label :{label}"),
        Ok(TableNotes::Rel { rel_type, .. }) => format!("the table of relationship type :{rel_type}"),
        Ok(TableNotes::List { label, prop }) => format!("the list table of property `{prop}` of :{label}"),
        _ => format!("the generated table {}", t.name),
    }
}

/// Replaces the type of each column that `TYPE_OVERRIDES` names.
fn apply_overrides(
    tables: &mut [TableMetadata],
    overrides: &BTreeMap<String, DataType>,
) -> Result<(), Invalid> {
    for (key, dt) in overrides {
        let unknown = || {
            Invalid::Property(format!(
                "TYPE_OVERRIDES names {key}, which is not a column of the virtual schema: write TABLE.COLUMN, \
                 e.g. N_ASSET.NAME"
            ))
        };
        let (t, c) = key.split_once('.').ok_or_else(unknown)?;
        let column = tables
            .iter_mut()
            .filter(|x| x.name == t)
            .flat_map(|x| x.columns.iter_mut())
            .find(|x| x.name == c)
            .ok_or_else(unknown)?;
        // A typed property shown as text from now on: its values are not strings (P3-01).
        if dt.is_text()
            && !column.data_type.is_text()
            && let Ok(mut notes) = column_notes(t, column)
            && let Some(text) = notes.text_mut()
        {
            *text = true;
            column.adapter_notes = Some(json(&notes));
        }
        column.data_type = dt.clone();
        let note = format!("Type set by TYPE_OVERRIDES: {}.", dt.sql());
        column.comment = Some(comments::fit(
            &column
                .comment
                .as_deref()
                .map_or(note.clone(), |c| format!("{c} {note}")),
            comments::MAX,
        ));
    }
    Ok(())
}

/// A pattern or procedure table from its `PATTERNS` entry.
fn pattern_table(name: String, spec: &PatternSpec) -> Result<TableMetadata, Invalid> {
    let mut cols: Vec<ColumnMetadata> = spec
        .nodes
        .iter()
        .map(|v| {
            col(
                format!("{}_ID", sql_name(v)),
                DataType::varchar(ID_SIZE),
                &ColumnNotes::Id { var: v.clone() },
            )
        })
        .collect();
    for (column, cs) in &spec.columns {
        cols.push(col(
            column.clone(),
            cs.data_type.resolve()?,
            &ColumnNotes::Expr {
                expr: cs.expr.clone(),
            },
        ));
    }
    let pattern_notes = match &spec.call {
        Some(call) => TableNotes::Call {
            call: call.clone(),
            inputs: spec.inputs.clone(),
            distinct: spec.distinct,
        },
        None => TableNotes::Pattern {
            pattern: spec.pattern.clone(),
            condition: spec.condition.clone(),
            distinct: spec.distinct,
        },
    };
    Ok(table(name, cols, &pattern_notes))
}

/// `N_ANY(NODE_ID, LABELS)`: every node, whatever its labels (P6).
fn any_node_table() -> TableMetadata {
    let n = || "n".to_owned();
    table(
        "N_ANY".into(),
        vec![
            col(
                "NODE_ID".into(),
                DataType::varchar(ID_SIZE),
                &ColumnNotes::Id { var: n() },
            ),
            col(
                "LABELS".into(),
                DataType::varchar(2000),
                &ColumnNotes::Labels { var: n() },
            ),
        ],
        &TableNotes::AnyNode,
    )
}

/// `R_ANY(REL_ID, TYPE, START_ID, END_ID)`: every relationship, whatever its type (P6).
fn any_rel_table() -> TableMetadata {
    let id = || DataType::varchar(ID_SIZE);
    table(
        "R_ANY".into(),
        vec![
            col("REL_ID".into(), id(), &ColumnNotes::Relid { var: "r".into() }),
            col(
                "TYPE".into(),
                DataType::varchar(2000),
                &ColumnNotes::RelType { var: "r".into() },
            ),
            col("START_ID".into(), id(), &ColumnNotes::Id { var: "s".into() }),
            col("END_ID".into(), id(), &ColumnNotes::Id { var: "e".into() }),
        ],
        &TableNotes::AnyRel,
    )
}

/// `L_<LABEL>_<PROPERTY>` for each property whose every observed type is a list.
fn list_tables(
    by_label: &BTreeMap<String, BTreeMap<String, BTreeSet<String>>>,
    names: &mut BTreeSet<String>,
) -> Vec<TableMetadata> {
    let id = || DataType::varchar(ID_SIZE);
    let mut out = Vec::new();
    for (label, props) in by_label {
        for (prop, types) in props {
            let Some(elements) = list_elements(types) else {
                continue;
            };
            let cols = vec![
                col("NODE_ID".into(), id(), &ColumnNotes::Id { var: "n".into() }),
                col(
                    "POS".into(),
                    DataType::decimal(10, 0),
                    &ColumnNotes::Ordinal { var: "i".into() },
                ),
                col(
                    "ITEM".into(),
                    type_of(&elements),
                    &ColumnNotes::Item {
                        var: "n".into(),
                        prop: prop.clone(),
                        index: "i".into(),
                        text: rendered(&elements),
                    },
                ),
            ];
            let list_notes = TableNotes::List {
                label: label.clone(),
                prop: prop.clone(),
            };
            out.push(table(
                unique(names, format!("L_{}_{}", sql_name(label), sql_name(prop))),
                cols,
                &list_notes,
            ));
        }
    }
    out
}

/// The element types of a property whose every observed type is a list (`String[]`), or `None`.
fn list_elements(types: &BTreeSet<String>) -> Option<BTreeSet<String>> {
    let elements: BTreeSet<String> = types
        .iter()
        .map(|t| t.strip_suffix("[]").map(str::to_owned))
        .collect::<Option<_>>()?;
    (!elements.is_empty()).then_some(elements)
}

fn usable(skipped: &mut Vec<String>, kind: &str, name: &str) -> bool {
    match escape_identifier(name) {
        Ok(_) => true,
        Err(e) => {
            skipped.push(format!("{kind} {name:?}: {e}"));
            false
        }
    }
}

fn add_property(
    props: &mut BTreeMap<String, BTreeSet<String>>,
    property: Option<&String>,
    types: &[String],
    skipped: &mut Vec<String>,
) {
    if let Some(p) = property.filter(|p| usable(skipped, "property", p)) {
        props
            .entry(p.clone())
            .or_default()
            .extend(types.iter().map(|t| legacy_type_name(t)));
    }
}

fn table(name: String, columns: Vec<ColumnMetadata>, notes: &TableNotes) -> TableMetadata {
    TableMetadata {
        comment: None,
        name,
        adapter_notes: Some(json(notes)),
        columns,
    }
}

/// Property columns, with SQL names made unique (`first name` and `first_name` both map to `FIRST_NAME`).
fn prop_columns(
    props: &BTreeMap<String, BTreeSet<String>>,
    var: &str,
    owner: &str,
    fixed: &[ColumnMetadata],
) -> Vec<ColumnMetadata> {
    let mut names: BTreeSet<String> = fixed.iter().map(|c| c.name.clone()).collect();
    props
        .iter()
        .map(|(p, types)| {
            let name = unique(&mut names, column_name(p));
            let mut c = col(
                name.clone(),
                type_of(types),
                &ColumnNotes::Prop {
                    var: var.into(),
                    prop: p.clone(),
                    text: rendered(types),
                },
            );
            c.comment = Some(comments::property(owner, p, types, &name, rendered(types)));
            c
        })
        .collect()
}

fn unique(taken: &mut BTreeSet<String>, name: String) -> String {
    if taken.insert(name.clone()) {
        return name;
    }
    let mut n = 2;
    loop {
        let candidate = format!("{name}_{n}");
        if taken.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn type_mapping() {
        assert_eq!(type_of(&set(&["String"])).sql(), "VARCHAR(2000) UTF8");
        assert_eq!(type_of(&set(&["Long"])).sql(), "DECIMAL(19,0)");
        assert_eq!(type_of(&set(&["Integer"])).sql(), "DECIMAL(19,0)");
        assert_eq!(type_of(&set(&["Double"])).sql(), "DOUBLE");
        assert_eq!(type_of(&set(&["Float"])).sql(), "DOUBLE");
        assert_eq!(type_of(&set(&["Boolean"])).sql(), "BOOLEAN");
        assert_eq!(type_of(&set(&["Date"])).sql(), "DATE");
        assert_eq!(type_of(&set(&["LocalDateTime"])).sql(), "TIMESTAMP");
        assert_eq!(type_of(&set(&["Long", "String"])).sql(), "VARCHAR(2000) UTF8");
        assert_eq!(type_of(&set(&["Point"])).sql(), "VARCHAR(2000) UTF8");
        assert_eq!(type_of(&set(&[])).sql(), "VARCHAR(2000) UTF8");
    }

    #[test]
    fn cypher_25_type_names_read_as_the_older_ones() {
        // Every name Neo4j 2026.11 wrote for a property type, next to what 5.26 wrote (checked live).
        for (new, old) in [
            ("BOOLEAN NOT NULL", "Boolean"),
            ("INTEGER NOT NULL", "Long"),
            ("FLOAT NOT NULL", "Double"),
            ("STRING NOT NULL", "String"),
            ("DATE NOT NULL", "Date"),
            ("LOCAL DATETIME NOT NULL", "LocalDateTime"),
            ("ZONED DATETIME NOT NULL", "DateTime"),
            ("LOCAL TIME NOT NULL", "LocalTime"),
            ("ZONED TIME NOT NULL", "Time"),
            ("DURATION NOT NULL", "Duration"),
            ("POINT NOT NULL", "Point"),
            ("LIST<STRING NOT NULL> NOT NULL", "StringArray"),
            ("LIST<INTEGER NOT NULL> NOT NULL", "LongArray"),
            ("LIST<DATE NOT NULL> NOT NULL", "DateArray"),
            ("INTEGER", "Long"),
            ("VECTOR<FLOAT32>(3) NOT NULL", "VECTOR<FLOAT32>(3)"),
        ] {
            assert_eq!(legacy_type_name(new), legacy_type_name(old), "{new}");
        }
        assert_eq!(legacy_type_name("LIST<STRING NOT NULL> NOT NULL"), "String[]");
        let nodes = [NodeTypeProperty {
            labels: vec!["A".into()],
            property: Some("n".into()),
            types: vec!["INTEGER NOT NULL".into()],
        }];
        let cat = build(&nodes, &[], &BTreeMap::new(), &BTreeMap::new()).unwrap();
        assert_eq!(cat.tables[1].columns[1].data_type.sql(), "DECIMAL(19,0)");
    }

    #[test]
    fn sql_names() {
        assert_eq!(sql_name("Asset"), "ASSET");
        assert_eq!(sql_name("first name"), "FIRST_NAME");
        assert_eq!(sql_name("2d"), "P_2D");
        assert_eq!(sql_name("_x"), "P__X");
        assert_eq!(sql_name("é"), "P__");
    }

    #[test]
    fn data_type_text() {
        for (text, sql) in [
            ("varchar(10)", "VARCHAR(10) UTF8"),
            ("VARCHAR(10) ASCII", "VARCHAR(10) ASCII"),
            ("CHAR(3) UTF8", "CHAR(3) UTF8"),
            ("CHAR(2000)", "CHAR(2000) UTF8"),
            ("VARCHAR(2000000)", "VARCHAR(2000000) UTF8"),
            ("DECIMAL(9)", "DECIMAL(9,0)"),
            ("decimal(10, 2)", "DECIMAL(10,2)"),
            ("DOUBLE PRECISION", "DOUBLE"),
            ("DOUBLE", "DOUBLE"),
            ("BOOLEAN", "BOOLEAN"),
            ("DATE", "DATE"),
            ("TIMESTAMP", "TIMESTAMP"),
        ] {
            assert_eq!(DataType::parse(text).unwrap().sql(), sql, "{text}");
        }
        for bad in [
            "VARCHAR(0)",
            "CHAR(2001)",
            "VARCHAR(10) LATIN1",
            "DECIMAL(37)",
            "DECIMAL(5,6)",
            "DECIMAL(x)",
            "DECIMAL(9) X",
            "DECIMAL(9,2) UTF8",
            "DOUBLE(3)",
            "GEOMETRY",
            "",
            "DATE X",
            "DATE() X",
        ] {
            assert_eq!(DataType::parse(bad), Err(Invalid::Type(bad.into())), "{bad}");
        }
        assert!(DataType::simple("TIMESTAMP").sql() == "TIMESTAMP" && !DataType::simple("DATE").is_text());
        // The constructor and the parser agree, character set included (it is sent to Exasol).
        assert_eq!(Ok(DataType::varchar(10)), DataType::parse("VARCHAR(10) UTF8"));
        assert_eq!(
            DataType {
                size: None,
                character_set: None,
                ..DataType::simple("CHAR")
            }
            .sql(),
            "CHAR(2000) UTF8"
        );
        assert_eq!(DataType::simple("DECIMAL").sql(), "DECIMAL(18,0)");
    }

    #[test]
    fn notes_round_trip_and_errors() {
        let t = TableMetadata {
            comment: None,
            name: "T".into(),
            adapter_notes: Some(r#"{"kind": "node", "label": "A"}"#.into()),
            columns: vec![],
        };
        assert_eq!(table_notes(&t), Ok(TableNotes::Node { label: "A".into() }));
        let p = r#"{"kind": "pattern", "match": "(a)", "where": null, "distinct": true}"#;
        let t2 = TableMetadata {
            comment: None,
            adapter_notes: Some(p.into()),
            ..t.clone()
        };
        assert!(matches!(
            table_notes(&t2),
            Ok(TableNotes::Pattern {
                distinct: true,
                condition: None,
                ..
            })
        ));
        for notes in [None, Some("{".to_owned())] {
            assert_eq!(
                table_notes(&TableMetadata {
                    comment: None,
                    adapter_notes: notes,
                    ..t.clone()
                }),
                Err(Invalid::Notes("T".into()))
            );
        }
        let c = ColumnMetadata {
            comment: None,
            name: "C".into(),
            data_type: DataType::simple("DATE"),
            adapter_notes: None,
        };
        assert_eq!(column_notes("T", &c), Err(Invalid::Notes("T.C".into())));
        let c2 = ColumnMetadata {
            comment: None,
            adapter_notes: Some("[]".into()),
            ..c.clone()
        };
        assert_eq!(column_notes("T", &c2), Err(Invalid::Notes("T.C".into())));
        let c3 = ColumnMetadata {
            comment: None,
            adapter_notes: Some(r#"{"kind": "relid", "var": "r"}"#.into()),
            ..c
        };
        assert_eq!(column_notes("T", &c3), Ok(ColumnNotes::Relid { var: "r".into() }));
    }

    const PATTERNS: &str = r#"{
        "REACH": {"match": "(src)-[:R*1..]->(dst)", "nodes": ["src", "dst"]},
        "W": {"match": "w = (a:A)-[:R]->(b)", "nodes": ["a", "b"], "distinct": false, "where": "a <> b",
              "columns": {"Z": {"expr": "length(w)", "type": "DECIMAL(9,0)"},
                          "A": {"expr": "a.x", "type": {"type": "VARCHAR", "size": 10, "characterSet": "UTF8"}}}}
    }"#;

    #[test]
    fn patterns_parse_in_written_column_order() {
        let p = parse_patterns(PATTERNS).unwrap();
        let w = &p["W"];
        assert_eq!(
            w.columns.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["Z", "A"]
        );
        assert!(!w.distinct && w.condition.as_deref() == Some("a <> b"));
        assert!(p["REACH"].distinct);
    }

    #[test]
    fn pattern_validation() {
        let cases = [
            (r#"{"x": {"match": "(a)", "nodes": ["a"]}}"#, "upper-case"),
            (r#"{"A B": {"match": "(a)", "nodes": ["a"]}}"#, "upper-case"),
            (r#"{"P": {"match": " ", "nodes": ["a"]}}"#, "empty"),
            (r#"{"P": {"match": "(a)", "nodes": []}}"#, "at least one"),
            (r#"{"P": {"match": "(a)", "nodes": ["b"]}}"#, "does not occur"),
            (
                r#"{"P": {"match": "(a)", "nodes": ["a"], "columns": {"X": {"expr": "1", "type": "DATE"}}}}"#,
                "distinct",
            ),
            (
                r#"{"P": {"match": "(a)", "nodes": ["a"], "distinct": false, "columns": {"A_ID": {"expr": "1", "type": "DATE"}}}}"#,
                "unique",
            ),
            (
                r#"{"P": {"match": "(a)", "nodes": ["a"], "distinct": false, "columns": {"x y": {"expr": "1", "type": "DATE"}}}}"#,
                "unique",
            ),
            (
                r#"{"P": {"match": "(a)", "nodes": ["a"], "distinct": false, "columns": {"X": {"expr": "1", "type": "BLOB"}}}}"#,
                "invalid type",
            ),
            (
                r#"{"P": {"match": "(a)", "nodes": ["a"], "distinct": false, "columns": {"X": {"expr": "1", "type": {"type": "DECIMAL", "precision": 99}}}}}"#,
                "invalid type",
            ),
            (
                r#"{"P": {"match": "(a)", "nodes": ["a"], "distnct": false}}"#,
                "not valid",
            ),
            ("[]", "not valid"),
            (
                r#"{"P": {"match": "(a)", "nodes": ["a"], "inputs": ["a"]}}"#,
                "procedure table",
            ),
            (
                r#"{"P": {"call": "CALL x(a)", "match": "(a)", "nodes": ["a"]}}"#,
                "no `match`",
            ),
            (
                r#"{"P": {"call": "CALL x(a)", "where": "true", "nodes": ["a"]}}"#,
                "no `match`",
            ),
            (r#"{"P": {"call": " ", "nodes": ["a"]}}"#, "`call` is empty"),
            (r#"{"P": {"call": "CALL x(a)", "nodes": []}}"#, "at least one"),
            (
                r#"{"P": {"call": "CALL x(a)", "nodes": ["b"]}}"#,
                "does not occur in the call body",
            ),
            (
                r#"{"P": {"call": "CALL x(a)", "nodes": ["a"], "inputs": ["b"]}}"#,
                "not one of `nodes`",
            ),
            (
                r#"{"P": {"call": "CALL x(a)", "nodes": ["a"], "columns": {"A_ID": {"expr": "1", "type": "DATE"}}}}"#,
                "unique",
            ),
            (
                r#"{"P": {"match": "(a)", "nodes": ["a"], "distinct": false, "columns": []}}"#,
                "an object of column specs",
            ),
        ];
        for (text, why) in cases {
            let e = parse_patterns(text).unwrap_err().to_string();
            assert!(e.contains(why), "{text}: {e}");
        }
    }

    #[test]
    fn overrides() {
        let o = parse_type_overrides(r#"{"N_A.X": "DECIMAL(5,1)"}"#).unwrap();
        assert_eq!(o["N_A.X"].sql(), "DECIMAL(5,1)");
        assert!(
            parse_type_overrides(r#"{"N_A.X": "BLOB"}"#).is_err_and(|e| matches!(e, Invalid::Property(_)))
        );
        assert!(parse_type_overrides("{").is_err_and(|e| matches!(e, Invalid::Property(_))));
        // A column spec that is not an object fails inside the ordered map of columns.
        let columns = r#"{"P": {"match": "(a)", "nodes": ["a"], "columns": {"C": 1}}}"#;
        assert!(parse_patterns(columns).is_err_and(|e| matches!(e, Invalid::Patterns(_))));
        // P4-01: a pattern table only reads; every Cypher part of an entry is checked.
        for (entry, word) in [
            (
                r#"{"W": {"match": "(a:Asset) SET a.hacked = true", "nodes": ["a"]}}"#,
                "SET",
            ),
            (
                r#"{"W": {"match": "(a)", "where": "EXISTS { CREATE (x) }", "nodes": ["a"]}}"#,
                "CREATE",
            ),
            (
                r#"{"W": {"call": "CALL x.y(a) YIELD n MERGE (n)-[:R]->(a)", "inputs": ["a"], "nodes": ["a"]}}"#,
                "MERGE",
            ),
            (
                r#"{"W": {"match": "(a)", "nodes": ["a"], "distinct": false,
                "columns": {"V": {"expr": "[x IN [1] | x] + [(a)-->(b) | b.k]", "type": "DOUBLE"},
                            "D": {"expr": "a.k REMOVE a.k", "type": "DOUBLE"}}}}"#,
                "REMOVE",
            ),
        ] {
            assert_eq!(
                parse_patterns(entry).err(),
                Some(Invalid::Patterns(format!(
                    "pattern W: {word} changes the graph; a pattern table only reads"
                ))),
                "{entry}"
            );
        }
    }

    fn node(labels: &[&str], prop: Option<&str>, types: &[&str]) -> NodeTypeProperty {
        NodeTypeProperty {
            labels: labels.iter().map(ToString::to_string).collect(),
            property: prop.map(ToString::to_string),
            types: types.iter().map(ToString::to_string).collect(),
        }
    }

    fn rel(t: &str, prop: Option<&str>, types: &[&str]) -> RelTypeProperty {
        RelTypeProperty {
            rel_type: t.into(),
            property: prop.map(ToString::to_string),
            types: types.iter().map(ToString::to_string).collect(),
        }
    }

    /// P3-02: no generated column is named after a reserved word, which fails unquoted.
    #[test]
    fn pattern_names_never_take_a_generated_tables_name() {
        let nodes = [node(&["Asset"], Some("tags"), &["StringArray"])];
        let rels = [rel(":DEPENDS_ON", None, &[])];
        let pattern = |name: &str| {
            parse_patterns(&format!(
                r#"{{"{name}": {{"match": "(a)-->(b)", "nodes": ["a", "b"]}}}}"#
            ))
            .unwrap()
        };
        let none = BTreeMap::new();
        let refused = |name: &str| {
            build(&nodes, &rels, &pattern(name), &none)
                .unwrap_err()
                .to_string()
        };
        for (name, owner) in [
            ("N_ASSET", "the table of label :Asset"),
            ("R_DEPENDS_ON", "the table of relationship type :DEPENDS_ON"),
            ("L_ASSET_TAGS", "the list table of property `tags` of :Asset"),
            ("N_ANY", "the generated table N_ANY"),
            ("R_ANY", "the generated table R_ANY"),
        ] {
            assert_eq!(
                refused(name),
                format!(
                    "pattern {name}: the name is taken by {owner}. Rename the pattern; a name that does not \
                     start with N_, R_, L_ or U_ cannot collide with a generated table"
                )
            );
        }
        // A free name is kept as written, even with a generated table's prefix.
        let cat = build(&nodes, &rels, &pattern("N_HOPS"), &none).unwrap();
        assert!(cat.tables.iter().any(|t| t.name == "N_HOPS"));
        // A new label can take the name later: the REFRESH that sees it refuses.
        let later = [node(&["Hops"], None, &[])];
        assert!(
            build(&later, &rels, &pattern("N_HOPS"), &none).is_err_and(|e| e.to_string().contains(":Hops"))
        );
        // Two types of the same SQL name: the second undirected table is numbered, as the second R_ is.
        let twins = [rel(":A-B", None, &[]), rel(":A_B", None, &[])];
        let mut cat = build(&[], &twins, &BTreeMap::new(), &none).unwrap();
        add_undirected(&mut cat, &["A-B".into(), "A_B".into()]).unwrap();
        let names: Vec<_> = cat
            .tables
            .iter()
            .map(|t| t.name.as_str())
            .filter(|n| n.starts_with("U_"))
            .collect();
        assert_eq!(names, ["U_A_B", "U_A_B_2"]);
        // UNDIRECTED_TABLES does not rename its table around a pattern either.
        let mut cat = build(&nodes, &rels, &pattern("U_DEPENDS_ON"), &none).unwrap();
        let e = add_undirected(&mut cat, &["DEPENDS_ON".into()])
            .unwrap_err()
            .to_string();
        assert!(
            e.starts_with(
                "pattern U_DEPENDS_ON: the name is taken by the undirected table of relationship type \
                               :DEPENDS_ON (UNDIRECTED_TABLES)."
            ),
            "{e}"
        );
    }

    #[test]
    fn reserved_words_are_not_column_names() {
        let nodes = [
            node(&["Order"], Some("date"), &["Date"]),
            node(&["Order"], Some("p_date"), &["String"]),
            node(&["Order"], Some("level"), &["Long"]),
            node(&["Order"], Some("tags"), &["StringArray"]),
        ];
        let rels = [rel(":START", Some("end"), &["Long"])];
        let cat = build(&nodes, &rels, &BTreeMap::new(), &BTreeMap::new()).unwrap();
        let names: Vec<String> = cat
            .tables
            .iter()
            .map(|t| {
                let cols: Vec<&str> = t.columns.iter().map(|c| c.name.as_str()).collect();
                format!("{}({})", t.name, cols.join(", "))
            })
            .collect();
        assert_eq!(
            names,
            [
                "N_ANY(NODE_ID, LABELS)",
                "N_ORDER(NODE_ID, P_DATE, P_LEVEL, P_DATE_2, TAGS)",
                "L_ORDER_TAGS(NODE_ID, POS, ITEM)",
                "R_ANY(REL_ID, TYPE, START_ID, END_ID)",
                "R_START(REL_ID, START_ID, END_ID, P_END)",
            ]
        );
        for c in cat.tables.iter().flat_map(|t| &t.columns) {
            assert!(!crate::reserved::is_reserved(&c.name), "{}", c.name);
        }
    }

    #[test]
    fn the_text_flag_belongs_to_properties_and_list_elements() {
        let mut item = ColumnNotes::Item {
            var: "n".into(),
            prop: "p".into(),
            index: "i".into(),
            text: false,
        };
        *item.text_mut().unwrap() = true;
        assert!(matches!(item, ColumnNotes::Item { text: true, .. }));
        assert_eq!(ColumnNotes::Ordinal { var: "i".into() }.text_mut(), None);
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one schema, every table kind
    fn build_catalog() {
        let nodes = [
            node(&["Asset"], Some("name"), &["String"]),
            node(&["Asset"], Some("first name"), &["String"]),
            node(&["Asset"], Some("first_name"), &["Long"]),
            node(&["Asset", "Pump"], Some("tags"), &["StringArray"]),
            // Not always a list: no list table. Lists of two element types: text elements.
            node(&["Pump"], Some("mixed"), &["StringArray", "String"]),
            node(
                &["Pump"],
                Some("nums"),
                &["LIST<INTEGER NOT NULL> NOT NULL", "DoubleArray"],
            ),
            node(&["Empty"], None, &[]),
            node(&["Bad\\u0060"], Some("x"), &["String"]),
            node(&["Asset"], Some("bad\\"), &["String"]),
        ];
        let rels = [
            rel(":DEPENDS_ON", Some("w"), &["Long"]),
            rel(":`HAS TYPE`", None, &[]),
            rel(":B\\", None, &[]),
            rel(":`A`B`", None, &[]),
        ];
        let patterns = parse_patterns(PATTERNS).unwrap();
        let overrides = parse_type_overrides(
            r#"{"N_ASSET.NAME": "VARCHAR(50) UTF8", "N_ASSET.FIRST_NAME_2": "VARCHAR(30) UTF8", "W.Z": "VARCHAR(9) UTF8"}"#,
        )
        .unwrap();
        let cat = build(&nodes, &rels, &patterns, &overrides).unwrap();
        let summary: Vec<String> = cat
            .tables
            .iter()
            .map(|t| {
                format!(
                    "{}({})",
                    t.name,
                    t.columns
                        .iter()
                        .map(|c| format!("{} {}", c.name, c.data_type.sql()))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                "N_ANY(NODE_ID VARCHAR(100) UTF8, LABELS VARCHAR(2000) UTF8)",
                "N_ASSET(NODE_ID VARCHAR(100) UTF8, FIRST_NAME VARCHAR(2000) UTF8, FIRST_NAME_2 VARCHAR(30) UTF8, NAME VARCHAR(50) UTF8, TAGS VARCHAR(2000) UTF8)",
                "N_EMPTY(NODE_ID VARCHAR(100) UTF8)",
                "N_PUMP(NODE_ID VARCHAR(100) UTF8, MIXED VARCHAR(2000) UTF8, NUMS VARCHAR(2000) UTF8, TAGS VARCHAR(2000) UTF8)",
                "L_ASSET_TAGS(NODE_ID VARCHAR(100) UTF8, POS DECIMAL(10,0), ITEM VARCHAR(2000) UTF8)",
                "L_PUMP_NUMS(NODE_ID VARCHAR(100) UTF8, POS DECIMAL(10,0), ITEM VARCHAR(2000) UTF8)",
                "L_PUMP_TAGS(NODE_ID VARCHAR(100) UTF8, POS DECIMAL(10,0), ITEM VARCHAR(2000) UTF8)",
                "R_ANY(REL_ID VARCHAR(100) UTF8, TYPE VARCHAR(2000) UTF8, START_ID VARCHAR(100) UTF8, END_ID VARCHAR(100) UTF8)",
                "R_A_B(REL_ID VARCHAR(100) UTF8, START_ID VARCHAR(100) UTF8, END_ID VARCHAR(100) UTF8)",
                "R_DEPENDS_ON(REL_ID VARCHAR(100) UTF8, START_ID VARCHAR(100) UTF8, END_ID VARCHAR(100) UTF8, W DECIMAL(19,0))",
                "R_HAS_TYPE(REL_ID VARCHAR(100) UTF8, START_ID VARCHAR(100) UTF8, END_ID VARCHAR(100) UTF8)",
                "REACH(SRC_ID VARCHAR(100) UTF8, DST_ID VARCHAR(100) UTF8)",
                "W(A_ID VARCHAR(100) UTF8, B_ID VARCHAR(100) UTF8, Z VARCHAR(9) UTF8, A VARCHAR(10) UTF8)",
            ]
        );
        assert_eq!(cat.skipped.len(), 3, "{:?}", cat.skipped);
        assert_eq!(
            table_notes(&cat.tables[4]),
            Ok(TableNotes::List {
                label: "Asset".into(),
                prop: "tags".into()
            })
        );
        let list: Vec<_> = cat.tables[4]
            .columns
            .iter()
            .map(|c| column_notes("L_ASSET_TAGS", c))
            .collect();
        assert_eq!(
            list,
            vec![
                Ok(ColumnNotes::Id { var: "n".into() }),
                Ok(ColumnNotes::Ordinal { var: "i".into() }),
                Ok(ColumnNotes::Item {
                    var: "n".into(),
                    prop: "tags".into(),
                    index: "i".into(),
                    text: false
                }),
            ]
        );
        assert_eq!(
            table_notes(&cat.tables[8]),
            Ok(TableNotes::Rel {
                rel_type: "A`B".into(),
                undirected: false
            })
        );
        assert_eq!(
            table_notes(&cat.tables[9]),
            Ok(TableNotes::Rel {
                rel_type: "DEPENDS_ON".into(),
                undirected: false
            })
        );
        assert_eq!(
            column_notes("N_ASSET", &cat.tables[1].columns[1]),
            Ok(ColumnNotes::Prop {
                var: "n".into(),
                prop: "first name".into(),
                text: false
            })
        );
        // P3-01: the columns shown as text whose Neo4j values are not strings. Lists, mixed types, list
        // elements of two types, and a `Long` overridden to text; never a `String` (`NAME`, overridden too),
        // nor a pattern table's expression column (`W.Z`), whose type its author declares.
        let rendered: Vec<String> = cat
            .tables
            .iter()
            .flat_map(|t| {
                t.columns
                    .iter()
                    .filter_map(move |c| match column_notes(&t.name, c) {
                        Ok(ColumnNotes::Prop { text: true, .. } | ColumnNotes::Item { text: true, .. }) => {
                            Some(format!("{}.{}", t.name, c.name))
                        }
                        _ => None,
                    })
            })
            .collect();
        assert_eq!(
            rendered,
            [
                "N_ASSET.FIRST_NAME_2",
                "N_ASSET.TAGS",
                "N_PUMP.MIXED",
                "N_PUMP.NUMS",
                "N_PUMP.TAGS",
                "L_PUMP_NUMS.ITEM"
            ]
        );
        for over in [r#"{"N_ASSET.NOPE": "DATE"}"#, r#"{"NODOT": "DATE"}"#] {
            let bad = parse_type_overrides(over).unwrap();
            assert!(build(&nodes, &rels, &patterns, &bad).is_err_and(|e| matches!(e, Invalid::Property(_))));
        }
        // `build` takes specs as given; an unvalidated column type is still refused.
        let mut unchecked = patterns.clone();
        for spec in unchecked.values_mut() {
            spec.distinct = false;
            spec.columns.push((
                "C".into(),
                ColumnSpec {
                    expr: "1".into(),
                    data_type: TypeSpec::Text("BLOB".into()),
                },
            ));
        }
        assert!(
            build(&nodes, &rels, &unchecked, &BTreeMap::new()).is_err_and(|e| matches!(e, Invalid::Type(_)))
        );
    }

    #[test]
    fn unique_names() {
        let mut taken = BTreeSet::new();
        assert_eq!(unique(&mut taken, "A".into()), "A");
        assert_eq!(unique(&mut taken, "A".into()), "A_2");
        assert_eq!(unique(&mut taken, "A".into()), "A_3");
    }
}
