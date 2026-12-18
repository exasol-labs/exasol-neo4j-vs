//! A small property graph, the virtual schema built over it, and the rows each virtual table holds.
//!
//! Pattern tables are modelled as given match rows (the evaluator does not interpret pattern text): the
//! rows are what Neo4j would return for the pattern on this graph.

use crate::Error;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use neo4j_vs_core::catalog::{
    self, ColumnNotes, NodeTypeProperty, RelTypeProperty, TableNotes, column_notes, parse_patterns,
    table_notes,
};
use neo4j_vs_core::request::{DataType, TableMetadata};

/// A value in either engine.
#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    /// NULL / null.
    Null,
    /// A boolean.
    Bool(bool),
    /// An integer (Neo4j `Long`, Exasol `DECIMAL(p,0)`).
    Int(i64),
    /// A float (Neo4j `Double`, Exasol `DOUBLE`), possibly NaN in Neo4j.
    Float(f64),
    /// A string.
    Str(String),
}

impl Val {
    /// A canonical text for multiset comparison: `1` and `1.0` are the same number.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Val::Null => "null".into(),
            Val::Bool(b) => format!("b:{b}"),
            Val::Int(i) => format!("n:{i}"),
            Val::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("n:{f:.0}"),
            Val::Float(f) => format!("n:{f}"),
            Val::Str(s) => format!("s:{s}"),
        }
    }

    /// The value as a number, if it is one.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn num(&self) -> Option<f64> {
        match self {
            Val::Int(i) => Some(*i as f64),
            Val::Float(f) => Some(*f),
            _ => None,
        }
    }

    /// Ordering between two non-null values of comparable types; `None` when they are not comparable.
    #[must_use]
    pub fn compare(&self, other: &Val) -> Option<Ordering> {
        match (self, other) {
            (Val::Int(a), Val::Int(b)) => Some(a.cmp(b)),
            (Val::Str(a), Val::Str(b)) => Some(a.cmp(b)),
            (Val::Bool(a), Val::Bool(b)) => Some(a.cmp(b)),
            _ => self.num()?.partial_cmp(&other.num()?),
        }
    }
}

/// A node.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// Element ID.
    pub id: String,
    /// Labels.
    pub labels: BTreeSet<String>,
    /// Properties (a missing property is absent).
    pub props: BTreeMap<String, Val>,
}

/// A relationship.
#[derive(Debug, Clone, PartialEq)]
pub struct Rel {
    /// Element ID.
    pub id: String,
    /// Type.
    pub rel_type: String,
    /// Start node ID.
    pub start: String,
    /// End node ID.
    pub end: String,
    /// Properties.
    pub props: BTreeMap<String, Val>,
}

/// One match of a pattern table: node variables and expression-column values (raw, as Neo4j returns them).
#[derive(Debug, Clone, PartialEq)]
pub struct PatternRow {
    /// Pattern-local node variable to node ID.
    pub vars: BTreeMap<String, String>,
    /// Expression column to value.
    pub exprs: BTreeMap<String, Val>,
}

/// The graph and its pattern matches.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Graph {
    /// Nodes.
    pub nodes: Vec<Node>,
    /// Relationships.
    pub rels: Vec<Rel>,
    /// Pattern table name to its match rows.
    pub patterns: BTreeMap<String, Vec<PatternRow>>,
    /// List properties, by node ID and property name (Neo4j lists hold no nulls).
    pub lists: BTreeMap<(String, String), Vec<Val>>,
}

impl Graph {
    /// Properties of the node or relationship with this element ID.
    #[must_use]
    pub fn props(&self, id: &str) -> Option<&BTreeMap<String, Val>> {
        self.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| &n.props)
            .or_else(|| self.rels.iter().find(|r| r.id == id).map(|r| &r.props))
    }
}

/// A deterministic pseudo-random source (`SplitMix64`).
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    /// Seeded.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// Next 64 bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (0 when `n` is 0).
    #[allow(clippy::cast_possible_truncation)]
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    /// True with probability `percent`/100.
    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    /// One element of a non-empty slice.
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        items.get(self.below(items.len()))
    }
}

/// The property graph schema: node labels with typed properties, relationship types with typed properties.
const NODE_PROPS: &[(&str, &str)] = &[("name", "String"), ("k", "Long"), ("x", "Double")];
const LABELS: &[&str] = &["A", "B"];
/// List properties, with the type names of Neo4j 5 (`StringArray` maps to `String[]`).
const LIST_PROPS: &[(&str, &str)] = &[("tags", "StringArray"), ("ks", "LongArray")];
/// A property of mixed types (P3-01): an integer on some nodes, a string on others, so the catalog shows it
/// as text. Its values are chosen so that an integer and a string share a text (`5` and `"5"`).
const MIXED_PROP: &str = "m";
const REL_TYPES: &[(&str, &[(&str, &str)])] = &[("R", &[("w", "Long")]), ("S", &[])];

/// The pattern tables of the test schema.
pub const PATTERNS: &str = r#"{
    "PA": {"match": "(a:A)", "where": "a.k > 0", "nodes": ["a"]},
    "PR2": {"match": "(src)-[:R]->(mid)-[:R]->(dst)", "nodes": ["src", "dst"]},
    "PS": {"match": "p = (a)-[:S]->(b)", "nodes": ["a", "b"], "distinct": false,
           "columns": {"HOPS": {"expr": "length(p)", "type": "DECIMAL(9,0)"},
                       "BN": {"expr": "b.name", "type": "VARCHAR(2000) UTF8"}}},
    "PC": {"call": "CALL test.scores(a) YIELD node, score WITH node AS b, score", "inputs": ["a"],
           "nodes": ["a", "b"], "distinct": false,
           "columns": {"SCORE": {"expr": "score", "type": "DOUBLE"}}},
    "PD": {"call": "CALL test.reach(a) YIELD node WITH node AS b", "inputs": ["a"], "nodes": ["a", "b"]},
    "PE": {"call": "CALL test.rank() YIELD node, score WITH node AS n, score", "nodes": ["n"], "distinct": false,
           "columns": {"SCORE": {"expr": "score", "type": "DOUBLE"}}}
}"#;

/// A property value, or `None` (missing) about one time in six.
fn gen_prop(rng: &mut Rng, kind: &str) -> Option<Val> {
    match kind {
        "String" => ["", "ab", "b", "Ab%", "x_y", "zz"]
            .get(rng.below(7))
            .map(|s| Val::Str((*s).to_owned())),
        "Long" => [-1, 0, 1, 2, 5].get(rng.below(6)).map(|i| Val::Int(*i)),
        _ => [0.5, -1.5, 2.0, f64::NAN]
            .get(rng.below(5))
            .map(|f| Val::Float(*f)),
    }
}

/// A random graph of up to 6 nodes and 8 relationships, with its pattern matches.
#[must_use]
pub fn graph(rng: &mut Rng) -> Graph {
    let mut g = Graph::default();
    for i in 0..rng.below(7) {
        let labels = LABELS
            .iter()
            .filter(|_| rng.chance(60))
            .map(|l| (*l).to_owned())
            .collect();
        let mut props: BTreeMap<String, Val> = NODE_PROPS
            .iter()
            .filter_map(|(p, t)| gen_prop(rng, t).map(|v| ((*p).to_owned(), v)))
            .collect();
        let mixed = match rng.below(6) {
            0 => None,
            1 | 2 => [1, 5, -1].get(rng.below(3)).map(|i| Val::Int(*i)),
            _ => ["1", "5", "05", "ab", ""]
                .get(rng.below(5))
                .map(|s| Val::Str((*s).to_owned())),
        };
        props.extend(mixed.map(|v| (MIXED_PROP.to_owned(), v)));
        g.nodes.push(Node {
            id: format!("n{i}"),
            labels,
            props,
        });
    }
    if !g.nodes.is_empty() {
        for i in 0..rng.below(9) {
            let (rel_type, props) = REL_TYPES
                .get(rng.below(REL_TYPES.len()))
                .copied()
                .unwrap_or(("R", &[]));
            let start = format!("n{}", rng.below(g.nodes.len()));
            let end = format!("n{}", rng.below(g.nodes.len()));
            let props = props
                .iter()
                .filter_map(|(p, t)| gen_prop(rng, t).map(|v| ((*p).to_owned(), v)))
                .collect();
            g.rels.push(Rel {
                id: format!("r{i}"),
                rel_type: rel_type.to_owned(),
                start,
                end,
                props,
            });
        }
    }
    for n in &g.nodes {
        for (p, t) in LIST_PROPS {
            if rng.chance(70) {
                let element = if *t == "LongArray" { "Long" } else { "String" };
                let items = (0..rng.below(4)).filter_map(|_| gen_prop(rng, element)).collect();
                g.lists.insert((n.id.clone(), (*p).to_owned()), items);
            }
        }
    }
    g.patterns = pattern_rows(&g);
    g
}

fn row(vars: &[(&str, &str)], exprs: Vec<(&str, Val)>) -> PatternRow {
    PatternRow {
        vars: vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        exprs: exprs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
    }
}

/// What Neo4j returns for each pattern of [`PATTERNS`] on `g`.
fn pattern_rows(g: &Graph) -> BTreeMap<String, Vec<PatternRow>> {
    let mut out = BTreeMap::new();
    let pa = g
        .nodes
        .iter()
        .filter(|n| n.labels.contains("A") && n.props.get("k").and_then(Val::num).is_some_and(|k| k > 0.0))
        .map(|n| row(&[("a", &n.id)], vec![]))
        .collect();
    out.insert("PA".to_owned(), pa);
    let r: Vec<&Rel> = g.rels.iter().filter(|r| r.rel_type == "R").collect();
    let mut pr2 = Vec::new();
    for r1 in &r {
        for r2 in r.iter().filter(|r2| r2.start == r1.end && r2.id != r1.id) {
            pr2.push(row(
                &[("src", &r1.start), ("mid", &r1.end), ("dst", &r2.end)],
                vec![],
            ));
        }
    }
    out.insert("PR2".to_owned(), pr2);
    let ps = g
        .rels
        .iter()
        .filter(|r| r.rel_type == "S")
        .map(|r| {
            let bn = g
                .props(&r.end)
                .and_then(|p| p.get("name"))
                .cloned()
                .unwrap_or(Val::Null);
            row(
                &[("a", &r.start), ("b", &r.end)],
                vec![("HOPS", Val::Int(1)), ("BN", bn)],
            )
        })
        .collect();
    out.insert("PS".to_owned(), ps);
    // Procedure tables: what the procedure yields for each input node. `test.scores` yields the end of
    // each `R` relationship with its weight; `test.reach` the end of every relationship (repeats included).
    let pc = r
        .iter()
        .map(|x| {
            let score = x.props.get("w").and_then(Val::num).map_or(Val::Null, Val::Float);
            row(&[("a", &x.start), ("b", &x.end)], vec![("SCORE", score)])
        })
        .collect();
    out.insert("PC".to_owned(), pc);
    let pd = g
        .rels
        .iter()
        .map(|x| row(&[("a", &x.start), ("b", &x.end)], vec![]))
        .collect();
    out.insert("PD".to_owned(), pd);
    // `test.rank` has no inputs (like a graph algorithm over the whole graph): every node with its `k` as the
    // score, nodes labelled `B` twice.
    let pe = g
        .nodes
        .iter()
        .flat_map(|n| {
            let score = n.props.get("k").and_then(Val::num).map_or(Val::Null, Val::Float);
            let times = if n.labels.contains("B") { 2 } else { 1 };
            std::iter::repeat_n(row(&[("n", &n.id)], vec![("SCORE", score)]), times)
        })
        .collect();
    out.insert("PE".to_owned(), pe);
    out
}

/// The virtual schema's tables for the fixed graph schema (independent of the data, as after a refresh of
/// a database that holds every label and type).
///
/// # Errors
///
/// When the catalog rejects the schema (a bug).
pub fn tables() -> Result<Vec<TableMetadata>, Error> {
    schema(PATTERNS, &BTreeMap::new())
}

/// The tables for the fixed graph schema with the given `PATTERNS` text and type overrides.
///
/// # Errors
///
/// When the catalog rejects the patterns or the overrides.
pub fn schema(patterns: &str, overrides: &BTreeMap<String, DataType>) -> Result<Vec<TableMetadata>, Error> {
    let nodes: Vec<NodeTypeProperty> = LABELS
        .iter()
        .flat_map(|l| {
            NODE_PROPS
                .iter()
                .chain(LIST_PROPS)
                .map(move |(p, t)| NodeTypeProperty {
                    labels: vec![(*l).to_owned()],
                    property: Some((*p).to_owned()),
                    types: vec![(*t).to_owned()],
                })
                .chain(std::iter::once(NodeTypeProperty {
                    labels: vec![(*l).to_owned()],
                    property: Some(MIXED_PROP.to_owned()),
                    types: vec!["Long".into(), "String".into()],
                }))
        })
        .collect();
    let rels: Vec<RelTypeProperty> = REL_TYPES
        .iter()
        .flat_map(|(t, props)| {
            let base = RelTypeProperty {
                rel_type: format!(":`{t}`"),
                property: None,
                types: vec![],
            };
            std::iter::once(base).chain(props.iter().map(move |(p, ty)| RelTypeProperty {
                rel_type: format!(":{t}"),
                property: Some((*p).to_owned()),
                types: vec![(*ty).to_owned()],
            }))
        })
        .collect();
    let patterns = parse_patterns(patterns)?;
    let mut built = catalog::build(&nodes, &rels, &patterns, overrides)?;
    catalog::add_undirected(&mut built, &["S".to_owned()])?;
    Ok(built.tables)
}

/// A node's labels as the scan writes a list of strings (S11): `["A", "B"]`, `"` escaped. The model's
/// labels are sorted; Neo4j's order is its own, the same on both sides of a comparison.
#[must_use]
pub fn labels_text(labels: &BTreeSet<String>) -> String {
    let quoted: Vec<String> = labels
        .iter()
        .map(|l| format!("\"{}\"", l.replace('"', "\\\"")))
        .collect();
    format!("[{}]", quoted.join(", "))
}

/// Exasol stores `''` and NaN as NULL (rules S1, S2).
#[must_use]
pub fn stored(v: Val, dt: &DataType) -> Val {
    match as_text(v, dt) {
        Val::Str(s) if s.is_empty() && dt.is_text() => Val::Null,
        Val::Float(f) if f.is_nan() => Val::Null,
        v => v,
    }
}

/// A value in a text column as the scan writes it (S11): a non-string as its text.
#[must_use]
pub fn as_text(v: Val, dt: &DataType) -> Val {
    match v {
        Val::Int(i) if dt.is_text() => Val::Str(i.to_string()),
        v => v,
    }
}

/// The rows of `N_ANY` (every node) or `R_ANY` (every relationship).
fn catalogue_rows(g: &Graph, notes: &TableNotes, cols: &[(ColumnNotes, &DataType)]) -> Vec<Vec<Val>> {
    if matches!(notes, TableNotes::AnyNode) {
        let node = |n: &Node, c: &ColumnNotes| match c {
            ColumnNotes::Labels { .. } => Val::Str(labels_text(&n.labels)),
            _ => Val::Str(n.id.clone()),
        };
        return g
            .nodes
            .iter()
            .map(|n| cols.iter().map(|(c, _)| node(n, c)).collect())
            .collect();
    }
    let rel = |r: &Rel, c: &ColumnNotes| match c {
        ColumnNotes::Relid { .. } => Val::Str(r.id.clone()),
        ColumnNotes::RelType { .. } => Val::Str(r.rel_type.clone()),
        ColumnNotes::Id { var } if var == "s" => Val::Str(r.start.clone()),
        _ => Val::Str(r.end.clone()),
    };
    g.rels
        .iter()
        .map(|r| cols.iter().map(|(c, _)| rel(r, c)).collect())
        .collect()
}

/// A table's rows as Exasol sees them, columns in table order.
///
/// # Errors
///
/// For notes the evaluator does not know (a bug).
pub fn table_rows(g: &Graph, t: &TableMetadata) -> Result<Vec<Vec<Val>>, Error> {
    let notes = table_notes(t)?;
    let cols: Vec<(ColumnNotes, &DataType)> = t
        .columns
        .iter()
        .map(|c| column_notes(&t.name, c).map(|n| (n, &c.data_type)))
        .collect::<Result<_, _>>()?;
    let prop = |props: &BTreeMap<String, Val>, p: &str, dt: &DataType| {
        stored(props.get(p).cloned().unwrap_or(Val::Null), dt)
    };
    let mut rows = Vec::new();
    match notes {
        TableNotes::Node { label } => {
            for n in g.nodes.iter().filter(|n| n.labels.contains(&label)) {
                rows.push(
                    cols.iter()
                        .map(|(c, dt)| match c {
                            ColumnNotes::Prop { prop: p, .. } => prop(&n.props, p, dt),
                            _ => Val::Str(n.id.clone()),
                        })
                        .collect(),
                );
            }
        }
        TableNotes::AnyNode | TableNotes::AnyRel => rows = catalogue_rows(g, &notes, &cols),
        TableNotes::List { label, prop: p } => {
            for n in g.nodes.iter().filter(|n| n.labels.contains(&label)) {
                for (i, v) in g
                    .lists
                    .get(&(n.id.clone(), p.clone()))
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    rows.push(
                        cols.iter()
                            .map(|(c, dt)| match c {
                                ColumnNotes::Ordinal { .. } => Val::Int(i64::try_from(i).unwrap_or(-1) + 1),
                                ColumnNotes::Item { .. } => stored(v.clone(), dt),
                                _ => Val::Str(n.id.clone()),
                            })
                            .collect(),
                    );
                }
            }
        }
        TableNotes::Rel { rel_type, undirected } => {
            for r in g.rels.iter().filter(|r| r.rel_type == rel_type) {
                // Undirected: both directions, a self-loop once.
                let back = undirected && r.start != r.end;
                for (s, e) in [(&r.start, &r.end), (&r.end, &r.start)]
                    .into_iter()
                    .take(1 + usize::from(back))
                {
                    rows.push(
                        cols.iter()
                            .map(|(c, dt)| match c {
                                ColumnNotes::Relid { .. } => Val::Str(r.id.clone()),
                                ColumnNotes::Id { var } if var == "s" => Val::Str(s.clone()),
                                ColumnNotes::Id { .. } => Val::Str(e.clone()),
                                ColumnNotes::Prop { prop: p, .. } => prop(&r.props, p, dt),
                                _ => Val::Null,
                            })
                            .collect(),
                    );
                }
            }
        }
        TableNotes::Pattern { distinct, .. } | TableNotes::Call { distinct, .. } => {
            let mut seen = BTreeSet::new();
            for m in g.patterns.get(&t.name).into_iter().flatten() {
                let r: Vec<Val> = t
                    .columns
                    .iter()
                    .zip(&cols)
                    .map(|(c, (n, dt))| match n {
                        ColumnNotes::Id { var } => m.vars.get(var).map_or(Val::Null, |v| Val::Str(v.clone())),
                        _ => stored(m.exprs.get(&c.name).cloned().unwrap_or(Val::Null), dt),
                    })
                    .collect();
                if !distinct || seen.insert(r.iter().map(Val::key).collect::<Vec<_>>()) {
                    rows.push(r);
                }
            }
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use neo4j_vs_core::request::ColumnMetadata;

    #[test]
    fn booleans_compare() {
        assert_eq!(Val::Bool(false).compare(&Val::Bool(true)), Some(Ordering::Less));
    }

    #[test]
    fn bad_patterns_and_overrides_are_errors() {
        assert!(schema("{", &BTreeMap::new()).is_err());
        // A pattern holding the undirected table's name (P4-02).
        assert!(
            schema(
                r#"{"U_S": {"match": "(a)-->(b)", "nodes": ["a", "b"]}}"#,
                &BTreeMap::new()
            )
            .is_err()
        );
        let over = BTreeMap::from([("NOPE.X".to_owned(), DataType::varchar(1))]);
        assert!(schema(PATTERNS, &over).is_err());
    }

    fn table(notes: &str, column_notes: &str) -> TableMetadata {
        TableMetadata {
            comment: None,
            name: "T".into(),
            adapter_notes: Some(notes.into()),
            columns: vec![ColumnMetadata {
                comment: None,
                name: "E".into(),
                data_type: DataType::varchar(1),
                adapter_notes: Some(column_notes.into()),
            }],
        }
    }

    #[test]
    fn table_rows_read_what_the_notes_say() {
        let mut g = graph(&mut Rng::new(1));
        g.rels.truncate(1);
        let rel_type = g.rels[0].rel_type.clone();
        let rel = format!(r#"{{"kind": "rel", "type": "{rel_type}"}}"#);
        // An expression column outside a pattern table (the compiler refuses it) reads NULL.
        let rows = table_rows(&g, &table(&rel, r#"{"kind": "expr", "expr": "1"}"#)).ok();
        assert_eq!(rows, Some(vec![vec![Val::Null]]));
        assert!(table_rows(&g, &table("{", "{}")).is_err());
        assert!(table_rows(&g, &table(&rel, "{")).is_err());
    }
}
