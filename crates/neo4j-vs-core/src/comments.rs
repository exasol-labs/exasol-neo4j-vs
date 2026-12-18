//! Generated comments on the virtual schema's tables and columns (layer 1 of `Investigation_Comments.md`).
//!
//! Neo4j has no comments of its own, and Exasol refuses `COMMENT ON` a virtual table or column, so the
//! adapter writes them: what each table and column is in Neo4j, and the facts users otherwise read the
//! user guide for. Exasol stores them in `EXA_ALL_TABLES.TABLE_COMMENT` and `EXA_ALL_COLUMNS.COLUMN_COMMENT`.
//! A comment longer than [`MAX`] characters would refuse the whole `CREATE`, so every comment is cut to fit.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::catalog::{ColumnNotes, TableNotes, column_notes, table_notes};
use crate::request::TableMetadata;

/// Exasol's limit for a table or column comment, in characters (checked on 2026.2).
pub const MAX: usize = 2000;

/// How much of a pattern's or procedure's Cypher a table comment quotes.
const QUOTE: usize = 300;

/// `text`, cut to at most `max` characters with `…` at the end when it is longer.
#[must_use]
pub fn fit(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// A property column's comment, from what only the catalog build knows: the owner (`:Asset`), the Neo4j
/// property name and its observed types.
#[must_use]
pub fn property(owner: &str, prop: &str, types: &BTreeSet<String>, column: &str, text: bool) -> String {
    let types = types.iter().map(String::as_str).collect::<Vec<_>>().join(" or ");
    let types = if types.is_empty() {
        "type unknown".to_owned()
    } else {
        types
    };
    let mut s = format!("Neo4j property `{prop}` of {owner} ({types}).");
    if let Some(word) = column
        .strip_prefix("P_")
        .filter(|w| crate::reserved::is_reserved(w))
    {
        let _ = write!(s, " Named {column} because {word} is an Exasol reserved word.");
    }
    if text {
        s.push_str(
            " Shown as text. Only reading the column is pushed to Neo4j; filters, sorting, grouping and \
             aggregates on it run in Exasol on the text.",
        );
    }
    s
}

/// Writes the generated comment of every table, and of every column that has none yet (property columns
/// get theirs at build time, see [`property`]).
pub fn annotate(tables: &mut [TableMetadata]) {
    let lists: Vec<(String, String, String)> = tables
        .iter()
        .filter_map(|t| match table_notes(t) {
            Ok(TableNotes::List { label, prop }) => Some((label, prop, t.name.clone())),
            _ => None,
        })
        .collect();
    // A table that has its comment is done: annotating twice changes nothing.
    for t in tables.iter_mut().filter(|t| t.comment.is_none()) {
        let Ok(notes) = table_notes(t) else { continue };
        t.comment = Some(fit(&table(&notes), MAX));
        for c in &mut t.columns {
            let Ok(cn) = column_notes(&t.name, c) else {
                continue;
            };
            let text = match (&c.comment, &cn, &notes) {
                // A list property of a label: point to its list table.
                (Some(own), ColumnNotes::Prop { prop, .. }, TableNotes::Node { label }) => {
                    match lists.iter().find(|(l, p, _)| l == label && p == prop) {
                        Some((_, _, list)) => format!("{own} One row per element: {list}."),
                        None => own.clone(),
                    }
                }
                (Some(own), _, _) => own.clone(),
                (None, cn, notes) => column(&c.name, cn, notes),
            };
            c.comment = Some(fit(&text, MAX));
        }
    }
}

fn table(notes: &TableNotes) -> String {
    match notes {
        TableNotes::Node { label } => format!(
            "Nodes with label :{label}, one row per node. Join relationship tables on NODE_ID = START_ID or \
             NODE_ID = END_ID."
        ),
        TableNotes::AnyNode => {
            "Every node, whatever its labels, one row per node. LABELS lists them as text, e.g. [\"Asset\", \"Pump\"]."
                .to_owned()
        }
        TableNotes::Rel {
            rel_type,
            undirected: false,
        } => format!("Relationships of type :{rel_type}, one row per relationship, from START_ID to END_ID."),
        TableNotes::Rel {
            rel_type,
            undirected: true,
        } => format!(
            "Relationships of type :{rel_type} in both directions: two rows per relationship, the second with \
             START_ID and END_ID swapped (UNDIRECTED_TABLES)."
        ),
        TableNotes::AnyRel => {
            "Every relationship, whatever its type, one row per relationship, from START_ID to END_ID.".to_owned()
        }
        TableNotes::List { label, prop } => format!(
            "One row per element of the list property `{prop}` of :{label}. POS counts from 1; ITEM is the element."
        ),
        TableNotes::Pattern {
            pattern,
            condition,
            distinct,
        } => {
            let text = match condition {
                Some(w) => format!("MATCH {pattern} WHERE {w}"),
                None => format!("MATCH {pattern}"),
            };
            let rows = if *distinct {
                "Rows are distinct."
            } else {
                "One row per match."
            };
            format!("Pattern table (PATTERNS): {}. {rows}", fit(&text, QUOTE))
        }
        TableNotes::Call {
            call,
            inputs,
            distinct,
        } => {
            let runs = if inputs.is_empty() {
                "It has no inputs and runs once per query.".to_owned()
            } else {
                format!("It runs once per row of its inputs ({}).", inputs.join(", "))
            };
            let rows = if *distinct { " Rows are distinct." } else { "" };
            format!("Procedure table (PATTERNS): {}. {runs}{rows}", fit(call, QUOTE))
        }
    }
}

const ELEMENT_ID: &str = "Safe for joins within one query that runs as one Cypher statement. Not a key: \
                          Neo4j may reuse it after a delete (user guide §5, trap 5).";

fn column(name: &str, cn: &ColumnNotes, notes: &TableNotes) -> String {
    match (cn, notes) {
        (ColumnNotes::Relid { .. }, _) => format!("Neo4j element ID of the relationship. {ELEMENT_ID}"),
        (ColumnNotes::Id { var }, TableNotes::Rel { .. } | TableNotes::AnyRel) => {
            let end = if var == "s" { "start" } else { "end" };
            format!("Neo4j element ID of the relationship's {end} node. {ELEMENT_ID}")
        }
        (ColumnNotes::Id { var }, TableNotes::Pattern { .. } | TableNotes::Call { .. }) => {
            format!("Neo4j element ID of the pattern's node `{var}`. {ELEMENT_ID}")
        }
        (ColumnNotes::Id { .. }, _) => format!("Neo4j element ID of the node. {ELEMENT_ID}"),
        (ColumnNotes::Labels { .. }, _) => {
            "The node's labels as text, e.g. [\"Asset\", \"Pump\"].".to_owned()
        }
        (ColumnNotes::RelType { .. }, _) => "The relationship's type, e.g. DEPENDS_ON.".to_owned(),
        (ColumnNotes::Ordinal { .. }, _) => {
            "Position of the element in the list, counting from 1.".to_owned()
        }
        (ColumnNotes::Item { text, .. }, _) => {
            let mut s = "The list element.".to_owned();
            if *text {
                s.push_str(" The list holds elements of more than one type, so they are shown as text; filters on it run in Exasol.");
            }
            s
        }
        (ColumnNotes::Expr { expr }, _) => format!("Cypher: {}", fit(expr, QUOTE)),
        // Property columns get their comment at build time; one without (hand-made notes) names itself.
        (ColumnNotes::Prop { prop, .. }, _) => format!("Neo4j property `{prop}` ({name})."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_made_columns_get_a_comment_or_none() {
        use crate::request::{ColumnMetadata, DataType};
        let column = |name: &str, notes: &str| ColumnMetadata {
            name: name.into(),
            data_type: DataType::varchar(10),
            adapter_notes: Some(notes.into()),
            comment: None,
        };
        let mut tables = vec![TableMetadata {
            name: "N_A".into(),
            adapter_notes: Some(r#"{"kind":"node","label":"A"}"#.into()),
            comment: None,
            columns: vec![
                column("X", r#"{"kind":"prop","var":"n","prop":"x"}"#),
                column("BAD", "{"),
            ],
        }];
        annotate(&mut tables);
        let comments: Vec<_> = tables[0].columns.iter().map(|c| c.comment.as_deref()).collect();
        assert_eq!(comments, [Some("Neo4j property `x` (X)."), None]);
    }

    #[test]
    fn long_text_is_cut_to_fit() {
        assert_eq!(fit("abc", 3), "abc");
        assert_eq!(fit("abcd", 3), "ab…");
        assert_eq!(fit("äöüß", 2), "ä…");
        assert_eq!(fit("", 0), "");
    }

    #[test]
    fn property_comments_say_where_a_column_comes_from() {
        let types = |ts: &[&str]| ts.iter().map(|t| (*t).to_owned()).collect::<BTreeSet<_>>();
        assert_eq!(
            property(":Asset", "name", &types(&["String"]), "NAME", false),
            "Neo4j property `name` of :Asset (String)."
        );
        assert_eq!(
            property(":Order", "date", &types(&["Date"]), "P_DATE", false),
            "Neo4j property `date` of :Order (Date). Named P_DATE because DATE is an Exasol reserved word."
        );
        let mixed = property(":Asset", "serial", &types(&["Long", "String"]), "SERIAL", true);
        assert!(
            mixed.starts_with("Neo4j property `serial` of :Asset (Long or String). Shown as text."),
            "{mixed}"
        );
        // `P_1X` (a name not starting with a letter) is no reserved word.
        assert_eq!(
            property(":A", "1x", &types(&[]), "P_1X", false),
            "Neo4j property `1x` of :A (type unknown)."
        );
    }
}
