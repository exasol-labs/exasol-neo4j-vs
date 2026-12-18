//! Invariant 8: every strategy that applies (cypher, split, tables) returns what Exasol would return.

use crate::Error;
use neo4j_vs_core::CompileError;
use neo4j_vs_core::fallback::{SplitPlan, TableScan, split_plan, table_scans};
use neo4j_vs_core::plan::compile;
use neo4j_vs_core::request::{Select, TableMetadata};

use crate::model::{Graph, Rng, Val, graph, table_rows, tables};
use crate::sql_eval::{self, Relation};
use crate::{cypher_eval, requests};

/// One generated case: a graph, the schema, a request.
#[derive(Debug, Clone)]
pub struct Case {
    /// The graph.
    pub graph: Graph,
    /// The virtual schema.
    pub tables: Vec<TableMetadata>,
    /// The request.
    pub select: Select,
}

/// The case for a seed.
///
/// # Errors
///
/// When the test schema cannot be built (a bug).
pub fn case(seed: u64) -> Result<Case, Error> {
    tables().map(|tables| {
        let mut rng = Rng::new(seed);
        let graph = graph(&mut rng);
        let select = requests::request(&mut rng, &tables);
        Case {
            graph,
            tables,
            select,
        }
    })
}

/// Which strategies applied to a case.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Applied {
    /// One Cypher statement.
    pub cypher: bool,
    /// Split.
    pub split: bool,
}

fn base(c: &Case) -> impl Fn(&str, &str) -> Result<Relation, Error> + '_ {
    move |alias: &str, table: &str| {
        let t = c.tables.iter().find(|t| t.name == table).ok_or("unknown table")?;
        Ok(Relation {
            cols: t
                .columns
                .iter()
                .map(|col| (alias.to_owned(), col.name.clone()))
                .collect(),
            rows: table_rows(&c.graph, t)?,
        })
    }
}

fn canonical(rows: &[Vec<Val>], ordered: bool) -> Vec<String> {
    let mut v: Vec<String> = rows
        .iter()
        .map(|r| r.iter().map(Val::key).collect::<Vec<_>>().join(" | "))
        .collect();
    if !ordered {
        v.sort();
    }
    v
}

fn same(what: &str, want: &[Vec<Val>], got: &[Vec<Val>], ordered: bool) -> Result<(), Error> {
    let (w, g) = (canonical(want, ordered), canonical(got, ordered));
    if w == g {
        Ok(())
    } else {
        Err(format!("{what} differs from Exasol semantics\n  want {w:?}\n  got  {g:?}").into())
    }
}

/// `Ok(None)` when the strategy does not apply (`Unsupported`), an error for any other compiler error.
fn applies<T>(what: &str, r: Result<T, CompileError>) -> Result<Option<T>, Error> {
    match r {
        Ok(t) => Ok(Some(t)),
        Err(CompileError::Unsupported(_)) => Ok(None),
        Err(e) => Err(format!("{what}: {e}").into()),
    }
}

/// The split strategy's answer: the Cypher core, then the SQL outside it.
fn split_rows(p: &SplitPlan, g: &Graph) -> Result<Vec<Vec<Val>>, Error> {
    cypher_eval::run(&p.core, g).and_then(|rows| {
        let rel = Relation {
            cols: p.columns.clone(),
            rows,
        };
        sql_eval::finish(&p.outer, &rel, &p.residual)
    })
}

/// The per-table strategy's answer: one Cypher scan per alias, the whole statement in SQL over them.
fn table_rows_of(c: &Case, scans: &[TableScan]) -> Result<Vec<Vec<Val>>, Error> {
    let scanned = scans
        .iter()
        .map(|s| {
            cypher_eval::run(&s.plan, &c.graph).map(|rows| {
                let cols = s.columns.iter().map(|n| (s.alias.clone(), n.clone())).collect();
                (s.alias.clone(), Relation { cols, rows })
            })
        })
        .collect::<Result<Vec<_>, _>>();
    scanned.and_then(|scanned| {
        let provider = |alias: &str, _: &str| -> Result<Relation, Error> {
            let found = scanned.iter().find(|(a, _)| a == alias).map(|(_, r)| r.clone());
            found.ok_or(Error::from("an alias without a scan"))
        };
        sql_eval::run(&c.select, &provider)
    })
}

/// Checks invariant 8 for a case.
///
/// # Errors
///
/// A description of the first strategy whose answer differs, or of a compiler error that is not
/// `Unsupported`.
pub fn check(c: &Case) -> Result<Applied, Error> {
    let want = sql_eval::run(&c.select, &base(c))?;
    let ordered = c.select.order_by.is_some();
    let cypher = applies("cypher", compile(&c.select, &c.tables))
        .and_then(|p| p.map(|p| cypher_eval::run(&p, &c.graph)).transpose());
    let split = applies("split", split_plan(&c.select, &c.tables))
        .and_then(|p| p.map(|p| split_rows(&p, &c.graph)).transpose());
    let tables = applies("tables", table_scans(&c.select, &c.tables))
        .and_then(|s| s.map(|s| table_rows_of(c, &s)).transpose());
    let applied = Applied {
        cypher: matches!(cypher, Ok(Some(_))),
        split: matches!(split, Ok(Some(_))),
    };
    [("cypher", cypher), ("split", split), ("tables", tables)]
        .into_iter()
        .try_for_each(|(what, got)| got.and_then(|g| g.map_or(Ok(()), |g| same(what, &want, &g, ordered))))
        .map(|()| applied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use neo4j_vs_core::request::{ColumnMetadata, DataType, Expr, From};

    #[test]
    fn differing_rows_are_reported() {
        let e = same("cypher", &[vec![Val::Int(1)]], &[], false)
            .err()
            .map(|e| e.to_string());
        assert!(e.is_some_and(|e| e.starts_with("cypher differs")));
    }

    /// A case reading `X.<column>` from table `<table>`, with a relationship table `RX` whose column `E` is
    /// an expression column (which only a pattern table may have) and a table `BADNOTES` with unreadable notes.
    fn odd_case(table: &str, column: &str) -> Case {
        let mut c = case(1).unwrap();
        let rel_type = c.graph.rels[0].rel_type.clone();
        let odd = |name: &str, notes: String| TableMetadata {
            comment: None,
            name: name.into(),
            adapter_notes: Some(notes),
            columns: vec![ColumnMetadata {
                comment: None,
                name: "E".into(),
                data_type: DataType::varchar(1),
                adapter_notes: Some(r#"{"kind": "expr", "expr": "1"}"#.into()),
            }],
        };
        c.tables
            .push(odd("RX", format!(r#"{{"kind": "rel", "type": "{rel_type}"}}"#)));
        c.tables.push(odd("BADNOTES", "{".into()));
        c.select = Select {
            from: From::Table {
                name: table.into(),
                alias: Some("X".into()),
            },
            filter: None,
            select_list: Some(vec![Expr::column("X", table, column)]),
            select_list_data_types: None,
            aggregation_type: None,
            group_by: None,
            having: None,
            order_by: None,
            limit: None,
        };
        c
    }

    fn error(c: &Case) -> String {
        check(c).err().map(|e| e.to_string()).unwrap_or_default()
    }

    #[test]
    fn invalid_requests_are_reported() {
        assert_eq!(error(&odd_case("RX", "NOPE")), "unknown column X.NOPE");
        assert!(error(&odd_case("RX", "E")).starts_with("cypher: "));
        assert_eq!(error(&odd_case("NOPE", "E")), "unknown table");
        assert!(!error(&odd_case("BADNOTES", "E")).is_empty());
    }
}
