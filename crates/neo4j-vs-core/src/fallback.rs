//! The pushdown answer and the fallback ladder (step 8 of P2).
//!
//! Strategies, best first:
//! * `cypher`: the whole request is one Cypher statement;
//! * `split`: the join tree, the translatable filter conjuncts and the needed columns are one Cypher
//!   statement; the rest (other conjuncts, aggregation, ordering, limit) runs in Exasol SQL around it;
//! * `tables`: every table is its own Cypher scan; joins (RIGHT and FULL OUTER included) and everything
//!   else run in Exasol SQL.
//!
//! Before the ladder: a filter Exasol folded to `FALSE` (`WHERE 1 = 0`, `x AND 1 = 0`) is answered without
//! Neo4j. Every table becomes an empty relation of its column types, so aggregates such as `COUNT(*)` still
//! return their one row, and the scan UDF never runs.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::Invalid;
use crate::error::CompileError;
use crate::plan::{CypherPlan, Param, compile};
use crate::request::{Expr, Flag, From, PushdownCall, Select, TableMetadata};

/// The scan UDF used when the virtual schema does not set `SCAN_UDF`.
pub const DEFAULT_SCAN_UDF: &str = "NEO4J_VS.NEO4J_SCAN";

/// Which plan answered the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// One Cypher statement.
    Cypher,
    /// Cypher core plus Exasol SQL.
    Split,
    /// Per-table scans joined in Exasol.
    Tables,
    /// The filter is constant false: empty relations, no scan.
    Empty,
}

impl Strategy {
    /// `cypher`, `split` or `tables`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Strategy::Cypher => "cypher",
            Strategy::Split => "split",
            Strategy::Tables => "tables",
            Strategy::Empty => "empty",
        }
    }
}

/// The SQL Exasol runs for a pushdown, and the plan that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pushdown {
    /// The pushdown SQL.
    pub sql: String,
    /// The strategy.
    pub strategy: Strategy,
}

/// Where the scan runs: the connection and the scan UDF, from the virtual schema's properties.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// `CONNECTION_NAME`.
    pub connection: String,
    /// `SCAN_UDF` (default [`DEFAULT_SCAN_UDF`]).
    pub scan_udf: String,
}

impl Target {
    /// Reads the target from the call's schema properties.
    ///
    /// # Errors
    ///
    /// [`Invalid::Request`] when `CONNECTION_NAME` is missing.
    pub fn of(call: &PushdownCall) -> Result<Self, Invalid> {
        let props = &call.schema_metadata_info.properties;
        let connection = props
            .get("CONNECTION_NAME")
            .cloned()
            .ok_or_else(|| Invalid::Request("CONNECTION_NAME is not set".into()))?;
        let scan_udf = props
            .get("SCAN_UDF")
            .cloned()
            .unwrap_or_else(|| DEFAULT_SCAN_UDF.to_owned());
        Ok(Self { connection, scan_udf })
    }
}

/// Answers a pushdown call with the best strategy that applies.
///
/// # Errors
///
/// [`CompileError::Invalid`] for a request inconsistent with its metadata; [`CompileError::Unsupported`]
/// only when not even a single table can be scanned (which the catalog's validation prevents).
pub fn pushdown(call: &PushdownCall) -> Result<Pushdown, CompileError> {
    let target = Target::of(call)?;
    let select = &call.pushdown_request;
    let tables = &call.involved_tables;
    if matches!(select.filter, Some(Expr::LiteralBool { value: Flag(false) })) {
        return Ok(Pushdown {
            sql: tables_sql(select, tables, None)?,
            strategy: Strategy::Empty,
        });
    }
    match compile(select, tables) {
        Ok(plan) => {
            return Ok(Pushdown {
                sql: scan_sql(&plan, &target, None),
                strategy: Strategy::Cypher,
            });
        }
        Err(CompileError::Unsupported(_)) => {}
        Err(e) => return Err(e),
    }
    match split(select, tables, &target) {
        Ok(sql) => {
            return Ok(Pushdown {
                sql,
                strategy: Strategy::Split,
            });
        }
        Err(CompileError::Unsupported(_)) => {}
        Err(e) => return Err(e),
    }
    Ok(Pushdown {
        sql: tables_sql(select, tables, Some(&target))?,
        strategy: Strategy::Tables,
    })
}

/// `SELECT CAST(NULL AS <type>) AS "<name>", … FROM DUAL WHERE FALSE`: a scan's columns, and no rows.
#[must_use]
pub fn empty_sql(plan: &CypherPlan, names: &[String]) -> String {
    let cols: Vec<String> = plan
        .emits
        .iter()
        .zip(names)
        .map(|(t, name)| format!("CAST(NULL AS {}) AS {}", t.sql(), sql_ident(name)))
        .collect();
    format!("SELECT {} FROM DUAL WHERE FALSE", cols.join(", "))
}

/// `SELECT <udf>('<conn>', '<cypher>', 'p0', <value>, …) EMITS ("C0" <type>, …)`.
#[must_use]
pub fn scan_sql(plan: &CypherPlan, target: &Target, names: Option<&[String]>) -> String {
    let mut args = vec![sql_string(&target.connection), sql_string(&plan.cypher())];
    for (i, p) in plan.params.iter().enumerate() {
        args.push(format!("'p{i}'"));
        args.push(match p {
            Param::Str(s) => sql_string(s),
            Param::Num(n) => n.clone(),
            Param::Double(d) => format!("CAST({d} AS DOUBLE)"),
        });
    }
    let cols: Vec<String> = plan
        .emits
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let name = names
                .and_then(|n| n.get(i))
                .cloned()
                .unwrap_or_else(|| format!("C{i}"));
            format!("{} {}", sql_ident(&name), t.sql())
        })
        .collect();
    format!(
        "SELECT {}({}) EMITS ({})",
        target.scan_udf,
        args.join(", "),
        cols.join(", ")
    )
}

/// A SQL string literal.
#[must_use]
pub fn sql_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// A quoted SQL identifier.
#[must_use]
pub fn sql_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn all_columns(select: &Select, tables: &[TableMetadata]) -> Vec<(String, String)> {
    select
        .from
        .aliases()
        .into_iter()
        .flat_map(|(alias, table)| {
            // A table joined twice is listed twice in `involvedTables`: take the first entry.
            tables
                .iter()
                .find(|t| t.name == table)
                .into_iter()
                .flat_map(|t| t.columns.iter().map(|c| c.name.clone()))
                .map(move |c| (alias.clone(), c))
        })
        .collect()
}

fn column_ref(alias: &str, name: &str, select: &Select) -> Expr {
    let table = select
        .from
        .aliases()
        .into_iter()
        .find(|(a, _)| a == alias)
        .map_or_default(|(_, t)| t);
    Expr::column(alias, &table, name)
}

/// Whether one conjunct compiles over the join tree.
fn translatable(select: &Select, tables: &[TableMetadata], conjunct: &Expr) -> Result<bool, CompileError> {
    let first = all_columns(select, tables).into_iter().next();
    // One column keeps the probe cheap; the answer depends on the filter only.
    let mut probe = empty(select);
    probe.filter = Some(conjunct.clone());
    probe.select_list = Some(first.iter().map(|(a, c)| column_ref(a, c, select)).collect());
    match compile(&probe, tables) {
        Ok(_) => Ok(true),
        Err(CompileError::Unsupported(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

fn empty(select: &Select) -> Select {
    empty_from(select.from.clone())
}

/// A split plan: a Cypher core relation `Q` and the Exasol SQL around it.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitPlan {
    /// The core statement: the join tree, the translatable conjuncts, the needed columns.
    pub core: CypherPlan,
    /// `(alias, column)` of every core output, in order; the SQL names them `"alias$column"`.
    pub columns: Vec<(String, String)>,
    /// The statement Exasol evaluates over `Q` (its `FROM` is ignored).
    pub outer: Select,
    /// The conjuncts Exasol evaluates.
    pub residual: Vec<Expr>,
}

/// Plans the split strategy.
///
/// # Errors
///
/// [`CompileError::Unsupported`] when the join tree itself is not translatable.
pub fn split_plan(select: &Select, tables: &[TableMetadata]) -> Result<SplitPlan, CompileError> {
    let mut push = Vec::new();
    let mut residual = Vec::new();
    for c in Expr::conjuncts(select.filter.as_ref()) {
        if translatable(select, tables, c)? {
            push.push(c.clone());
        } else {
            residual.push(c.clone());
        }
    }
    let mut needed = BTreeSet::new();
    let parts = select
        .select_list
        .iter()
        .flatten()
        .chain(select.group_by.iter().flatten())
        .chain(&select.having);
    for e in parts
        .chain(select.order_by.iter().flatten().map(|o| &o.expression))
        .chain(&residual)
    {
        e.collect_columns(&mut needed);
    }
    let all = all_columns(select, tables);
    let mut columns: Vec<(String, String)> = all
        .iter()
        .filter(|c| select.select_list.is_none() || needed.contains(*c))
        .cloned()
        .collect();
    if columns.is_empty() {
        columns.extend(all.into_iter().take(1));
    }
    let core_select = Select {
        filter: if push.is_empty() {
            None
        } else {
            Some(Expr::PredicateAnd { expressions: push })
        },
        select_list: Some(columns.iter().map(|(a, c)| column_ref(a, c, select)).collect()),
        ..empty(select)
    };
    let core = compile(&core_select, tables)?;
    let mut outer = select.clone();
    if outer.select_list.is_none() {
        outer.select_list = core_select.select_list;
    }
    Ok(SplitPlan {
        core,
        columns,
        outer,
        residual,
    })
}

fn split(select: &Select, tables: &[TableMetadata], target: &Target) -> Result<String, CompileError> {
    let plan = split_plan(select, tables)?;
    let names: Vec<String> = plan.columns.iter().map(|(a, c)| format!("{a}${c}")).collect();
    let core_sql = format!("({}) Q", scan_sql(&plan.core, target, Some(&names)));
    let colref = |alias: &str, name: &str| format!("Q.{}", sql_ident(&format!("{alias}${name}")));
    Ok(finish_sql(&plan.outer, &core_sql, &colref, &plan.residual))
}

/// One table's own scan in the per-table strategy.
#[derive(Debug, Clone, PartialEq)]
pub struct TableScan {
    /// Alias.
    pub alias: String,
    /// Virtual table.
    pub table: String,
    /// The scan: every column of the table.
    pub plan: CypherPlan,
    /// Column names, in order.
    pub columns: Vec<String>,
}

/// Plans every table's scan, left to right.
///
/// # Errors
///
/// As [`compile`] for a single-table `SELECT *`.
pub fn table_scans(select: &Select, tables: &[TableMetadata]) -> Result<Vec<TableScan>, CompileError> {
    select
        .from
        .aliases()
        .into_iter()
        .map(|(alias, table)| {
            let scan = empty_from(From::Table {
                name: table.clone(),
                alias: Some(alias.clone()),
            });
            let plan = compile(&scan, tables)?;
            let columns = tables
                .iter()
                .find(|t| t.name == table)
                .into_iter()
                .flat_map(|t| t.columns.iter().map(|c| c.name.clone()))
                .collect();
            Ok(TableScan {
                alias,
                table,
                plan,
                columns,
            })
        })
        .collect()
}

/// Every table its own scan (or, without a target, its own empty relation), joined in Exasol SQL.
fn tables_sql(
    select: &Select,
    tables: &[TableMetadata],
    target: Option<&Target>,
) -> Result<String, CompileError> {
    let colref = |alias: &str, name: &str| format!("{}.{}", sql_ident(alias), sql_ident(name));
    let scans = table_scans(select, tables)?;
    let mut next = scans.iter();
    let from = tree(&select.from, &mut next, target, &colref);
    let residual: Vec<Expr> = Expr::conjuncts(select.filter.as_ref())
        .into_iter()
        .cloned()
        .collect();
    Ok(finish_sql(select, &from, &colref, &residual))
}

fn tree<'a>(
    node: &From,
    scans: &mut impl Iterator<Item = &'a TableScan>,
    target: Option<&Target>,
    colref: &ColRef,
) -> String {
    match node {
        From::Table { .. } => scans.next().map_or_default(|s| {
            let relation = match target {
                Some(target) => scan_sql(&s.plan, target, Some(&s.columns)),
                None => empty_sql(&s.plan, &s.columns),
            };
            format!("({relation}) {}", sql_ident(&s.alias))
        }),
        From::Join {
            join_type,
            left,
            right,
            condition,
        } => {
            let l = tree(left, scans, target, colref);
            let r = tree(right, scans, target, colref);
            format!(
                "({l} {} JOIN {r} ON {})",
                join_type.sql(),
                sql_expr(condition, colref)
            )
        }
    }
}

fn empty_from(from: From) -> Select {
    Select {
        from,
        filter: None,
        select_list: None,
        select_list_data_types: None,
        aggregation_type: None,
        group_by: None,
        having: None,
        order_by: None,
        limit: None,
    }
}

/// Exasol SQL for everything after `FROM`, over `from`.
fn finish_sql(select: &Select, from: &str, colref: &ColRef, residual: &[Expr]) -> String {
    let e = |x: &Expr| sql_expr(x, colref);
    let list = |xs: &[Expr]| xs.iter().map(e).collect::<Vec<_>>().join(", ");
    let sel = match &select.select_list {
        None => "*".to_owned(),
        Some(xs) if xs.is_empty() => "TRUE".to_owned(),
        Some(xs) => list(xs),
    };
    let mut sql = format!("SELECT {sel} FROM {from}");
    if !residual.is_empty() {
        let _ = write!(
            sql,
            " WHERE {}",
            residual.iter().map(e).collect::<Vec<_>>().join(" AND ")
        );
    }
    if let Some(g) = select.group_by.as_deref().filter(|g| !g.is_empty()) {
        let _ = write!(sql, " GROUP BY {}", list(g));
    }
    if let Some(h) = &select.having {
        let _ = write!(sql, " HAVING {}", e(h));
    }
    if let Some(o) = select.order_by.as_deref().filter(|o| !o.is_empty()) {
        let parts: Vec<String> = o
            .iter()
            .map(|o| {
                let dir = if o.is_ascending { "ASC" } else { "DESC" };
                let nulls = if o.nulls_last { "LAST" } else { "FIRST" };
                format!("{} {dir} NULLS {nulls}", e(&o.expression))
            })
            .collect();
        let _ = write!(sql, " ORDER BY {}", parts.join(", "));
    }
    if let Some(l) = select.limit {
        let _ = write!(sql, " LIMIT {}", l.num_elements);
        if let Some(off) = l.offset.filter(|o| *o > 0) {
            let _ = write!(sql, " OFFSET {off}");
        }
    }
    sql
}

/// How the residual SQL refers to a column `(alias, name)`.
pub type ColRef = dyn Fn(&str, &str) -> String;

/// A pushdown expression as Exasol SQL (the residual part of a split or per-table plan).
#[must_use]
pub fn sql_expr(e: &Expr, colref: &ColRef) -> String {
    let r = |x: &Expr| sql_expr(x, colref);
    let bin = |l: &Expr, op: &str, rr: &Expr| format!("({} {op} {})", r(l), r(rr));
    match e {
        Expr::Column { name, .. } => colref(e.alias().unwrap_or_default(), name),
        Expr::LiteralNull => "NULL".into(),
        Expr::LiteralBool { value } => if value.0 { "TRUE" } else { "FALSE" }.into(),
        Expr::LiteralString { value } => sql_string(value),
        // Number text was validated when the request was parsed (`NumText`).
        Expr::LiteralExactnumeric { value } => value.0.clone(),
        Expr::LiteralDouble { value } => format!("CAST({} AS DOUBLE)", value.0),
        Expr::PredicateAnd { expressions } | Expr::PredicateOr { expressions } => {
            let op = if matches!(e, Expr::PredicateAnd { .. }) {
                " AND "
            } else {
                " OR "
            };
            format!("({})", expressions.iter().map(r).collect::<Vec<_>>().join(op))
        }
        Expr::PredicateNot { expression } => format!("(NOT {})", r(expression)),
        Expr::PredicateEqual { left, right } => bin(left, "=", right),
        Expr::PredicateNotequal { left, right } => bin(left, "<>", right),
        Expr::PredicateLess { left, right } => bin(left, "<", right),
        Expr::PredicateLessequal { left, right } => bin(left, "<=", right),
        Expr::PredicateGreater { left, right } => bin(left, ">", right),
        Expr::PredicateGreaterequal { left, right } => bin(left, ">=", right),
        Expr::PredicateIsNull { expression } => format!("({} IS NULL)", r(expression)),
        Expr::PredicateIsNotNull { expression } => format!("({} IS NOT NULL)", r(expression)),
        Expr::PredicateBetween {
            expression,
            left,
            right,
        } => format!("({} BETWEEN {} AND {})", r(expression), r(left), r(right)),
        Expr::PredicateInConstlist {
            expression,
            arguments,
        } => {
            format!(
                "({} IN ({}))",
                r(expression),
                arguments.iter().map(r).collect::<Vec<_>>().join(", ")
            )
        }
        Expr::PredicateLike {
            expression,
            pattern,
            escape_char,
        } => {
            let esc = escape_char
                .as_ref()
                .map_or_default(|c| format!(" ESCAPE {}", r(c)));
            format!("({} LIKE {}{esc})", r(expression), r(pattern))
        }
        Expr::FunctionAggregate {
            name,
            distinct,
            arguments,
        } => {
            let args = arguments.as_deref().unwrap_or_default();
            let inner = if args.is_empty() {
                "*".to_owned()
            } else {
                args.iter().map(r).collect::<Vec<_>>().join(", ")
            };
            let d = if distinct.unwrap_or(false) {
                "DISTINCT "
            } else {
                ""
            };
            format!("{}({d}{inner})", name.to_ascii_uppercase())
        }
        Expr::FunctionScalar { name, arguments } => sql_function(name, arguments, colref),
        Expr::FunctionScalarCase {
            arguments,
            basis,
            results,
            ..
        } => sql_case(arguments, basis.as_deref(), results, colref),
    }
}

/// [`sql_expr`] for a scalar function: arithmetic infix, the others by name.
fn sql_function(name: &str, arguments: &[Expr], colref: &ColRef) -> String {
    let r = |x: &Expr| sql_expr(x, colref);
    let infix = match name {
        "ADD" => Some("+"),
        "SUB" => Some("-"),
        "MULT" => Some("*"),
        "FLOAT_DIV" => Some("/"),
        _ => None,
    };
    match (infix, name, arguments) {
        (Some(op), _, [l, rr]) => format!("({} {op} {})", r(l), r(rr)),
        (_, "NEG", [x]) => format!("(-{})", r(x)),
        _ => format!(
            "{name}({})",
            arguments.iter().map(r).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// [`sql_expr`] for `CASE`; the result after the arms is the `ELSE`.
fn sql_case(arguments: &[Expr], basis: Option<&Expr>, results: &[Expr], colref: &ColRef) -> String {
    let r = |x: &Expr| sql_expr(x, colref);
    let mut sql = String::from("CASE");
    if let Some(x) = basis {
        let _ = write!(sql, " {}", r(x));
    }
    for (a, v) in arguments.iter().zip(results) {
        let _ = write!(sql, " WHEN {} THEN {}", r(a), r(v));
    }
    if let Some(e) = results.get(arguments.len()) {
        let _ = write!(sql, " ELSE {}", r(e));
    }
    sql + " END"
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;
    use crate::catalog::{NodeTypeProperty, build};
    use crate::request::{JoinType, SchemaMetadataInfo};

    fn call(select: serde_json::Value, props: &[(&str, &str)]) -> PushdownCall {
        let nodes = [NodeTypeProperty {
            labels: vec!["A".into()],
            property: Some("name".into()),
            types: vec!["String".into()],
        }];
        PushdownCall {
            schema_metadata_info: SchemaMetadataInfo {
                name: "VS".into(),
                properties: props
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            },
            involved_tables: build(&nodes, &[], &BTreeMap::new(), &BTreeMap::new())
                .unwrap()
                .tables,
            pushdown_request: serde_json::from_value(select).unwrap(),
        }
    }

    /// The SQL Exasol runs over the fallback's scans: arithmetic infix, other functions by name, `CASE`, an
    /// empty select list, and an offset only when there is one.
    #[test]
    fn exasol_sql_for_functions_case_and_the_tail() {
        let colref: &ColRef = &|a: &str, c: &str| format!("{a}.{c}");
        let e = |v: serde_json::Value| -> Expr { serde_json::from_value(v).unwrap() };
        let k = json!({"type": "column", "tableAlias": "T", "tableName": "N_T", "name": "K"});
        let one = json!({"type": "literal_exactnumeric", "value": "1"});
        let sql = |v: serde_json::Value| sql_expr(&e(v), colref);
        let f = |name: &str, args: serde_json::Value| {
            sql(json!({"type": "function_scalar", "name": name, "arguments": args}))
        };
        assert_eq!(f("ADD", json!([k, one])), "(T.K + 1)");
        assert_eq!(f("SUB", json!([k, one])), "(T.K - 1)");
        assert_eq!(f("MULT", json!([k, one])), "(T.K * 1)");
        assert_eq!(f("FLOAT_DIV", json!([k, one])), "(T.K / 1)");
        assert_eq!(f("NEG", json!([k])), "(-T.K)");
        assert_eq!(f("ABS", json!([k])), "ABS(T.K)");
        let gt = json!({"type": "predicate_greater", "left": k, "right": one});
        assert_eq!(
            sql(
                json!({"type": "function_scalar_case", "name": "CASE", "arguments": [gt], "results": [one, k]})
            ),
            "CASE WHEN (T.K > 1) THEN 1 ELSE T.K END"
        );
        assert_eq!(
            sql(
                json!({"type": "function_scalar_case", "name": "CASE", "basis": k, "arguments": [one], "results": [k]})
            ),
            "CASE T.K WHEN 1 THEN T.K END"
        );
        let tail = |select: serde_json::Value| {
            let s: Select = serde_json::from_value(select).unwrap();
            finish_sql(&s, "X", colref, &[])
        };
        let from = json!({"type": "table", "name": "N_T", "alias": "T"});
        assert_eq!(
            tail(json!({"from": from, "selectList": [], "limit": {"numElements": 5, "offset": 0}})),
            "SELECT TRUE FROM X LIMIT 5"
        );
        assert_eq!(
            tail(json!({"from": from, "selectList": [k], "limit": {"numElements": 5, "offset": 2}})),
            "SELECT T.K FROM X LIMIT 5 OFFSET 2"
        );
    }

    fn name(alias: &str, c: &str) -> serde_json::Value {
        json!({"type": "column", "tableAlias": alias, "tableName": "N_A", "name": c})
    }

    /// P3-01: a list or mixed-type property is shown as text. Projected as it is, it is pushed; anything
    /// that reads its value (a filter, an aggregate, a group key) runs in Exasol on the text.
    #[test]
    fn text_shown_non_strings_are_only_projected() {
        let node = |p: &str, types: &[&str]| NodeTypeProperty {
            labels: vec!["A".into()],
            property: Some(p.into()),
            types: types.iter().map(|t| (*t).to_owned()).collect(),
        };
        let nodes = [
            node("name", &["String"]),
            node("tags", &["StringArray"]),
            node("serial", &["Long", "String"]),
            node("codes", &["LongArray", "StringArray"]),
        ];
        let tables = build(&nodes, &[], &BTreeMap::new(), &BTreeMap::new())
            .unwrap()
            .tables;
        let run = |select: serde_json::Value| {
            let mut c = call(select, &[("CONNECTION_NAME", "C")]);
            c.involved_tables.clone_from(&tables);
            pushdown(&c).unwrap()
        };
        let x = json!({"type": "table", "name": "N_A", "alias": "X"});
        let lit = |v: &str| json!({"type": "literal_string", "value": v});
        let eq = |l: serde_json::Value, r: serde_json::Value| json!({"type": "predicate_equal", "left": l, "right": r});
        // Projected as they are: one Cypher statement; the scan writes the text.
        let p = run(json!({"from": x, "selectList": [name("X", "TAGS"), name("X", "SERIAL")]}));
        assert_eq!(p.strategy, Strategy::Cypher, "{}", p.sql);
        // A filter on the text runs in Exasol; the filter on a string property is still pushed.
        let p = run(
            json!({"from": x, "filter": {"type": "predicate_and", "expressions": [
            eq(name("X", "NAME"), lit("x")), eq(name("X", "SERIAL"), lit("5"))]}}),
        );
        assert_eq!(p.strategy, Strategy::Split, "{}", p.sql);
        assert!(p.sql.contains("ELSE x_n.`name` END = $p0)"), "{}", p.sql);
        assert!(!p.sql.contains("ELSE x_n.`serial` END ="), "{}", p.sql);
        assert!(p.sql.ends_with(r#"Q WHERE (Q."X$SERIAL" = '5')"#), "{}", p.sql);
        // Aggregates and group keys over the text run in Exasol too.
        let p = run(
            json!({"from": x, "aggregationType": "single_group", "selectList": [
            {"type": "function_aggregate", "name": "max", "arguments": [name("X", "SERIAL")]}]}),
        );
        assert_eq!(p.strategy, Strategy::Split, "{}", p.sql);
        assert!(p.sql.starts_with(r#"SELECT MAX(Q."X$SERIAL") FROM"#), "{}", p.sql);
        let p = run(
            json!({"from": x, "groupBy": [name("X", "TAGS")], "selectList": [name("X", "TAGS"),
            {"type": "function_aggregate", "name": "count", "arguments": []}]}),
        );
        assert_eq!(p.strategy, Strategy::Split, "{}", p.sql);
        assert!(p.sql.ends_with(r#"GROUP BY Q."X$TAGS""#), "{}", p.sql);
        // A list element of two types is the same.
        let codes = json!({"type": "column", "tableAlias": "L", "tableName": "L_A_CODES", "name": "ITEM"});
        let p = run(
            json!({"from": {"type": "table", "name": "L_A_CODES", "alias": "L"}, "filter": eq(codes, lit("5"))}),
        );
        assert_eq!(p.strategy, Strategy::Split, "{}", p.sql);
        assert!(p.sql.ends_with(r#"Q WHERE (Q."L$ITEM" = '5')"#), "{}", p.sql);
    }

    #[test]
    fn target_comes_from_the_properties() {
        let select = json!({"from": {"type": "table", "name": "N_A"}});
        assert_eq!(
            pushdown(&call(select.clone(), &[])),
            Err(Invalid::Request("CONNECTION_NAME is not set".into()).into())
        );
        let p = pushdown(&call(select, &[("CONNECTION_NAME", "it's")])).unwrap();
        assert!(
            p.sql.starts_with("SELECT NEO4J_VS.NEO4J_SCAN('it''s', "),
            "{}",
            p.sql
        );
        assert_eq!(Strategy::Tables.name(), "tables");
        assert_eq!(Strategy::Split.name(), "split");
    }

    #[test]
    fn invalid_requests_are_reported_by_every_strategy() {
        let props = [("CONNECTION_NAME", "C")];
        let unknown = json!({"from": {"type": "table", "name": "NOPE", "alias": "X"}});
        assert_eq!(
            pushdown(&call(unknown, &props)),
            Err(Invalid::Unknown("table NOPE".into()).into())
        );
        // The first conjunct (an escape Exasol rejects) sends the request to the split plan, whose probe of the second finds the bad column.
        let escape = json!({"type": "predicate_like", "expression": name("X", "NAME"),
            "pattern": {"type": "literal_string", "value": "a"}, "escapeChar": {"type": "literal_string", "value": "!!"}});
        let bad = json!({"type": "predicate_is_null", "expression": name("X", "NOPE")});
        let select = json!({"from": {"type": "table", "name": "N_A", "alias": "X"},
            "filter": {"type": "predicate_and", "expressions": [escape, bad]}});
        assert_eq!(
            pushdown(&call(select, &props)),
            Err(Invalid::Unknown("column N_A.NOPE".into()).into())
        );
        // A RIGHT join is for the per-table plan alone, which finds the unknown table.
        let right = json!({"from": {"type": "join", "join_type": "right_outer",
            "left": {"type": "table", "name": "N_A", "alias": "X"}, "right": {"type": "table", "name": "NOPE", "alias": "Y"},
            "condition": {"type": "predicate_equal", "left": name("X", "NAME"), "right": name("X", "NAME")}}});
        assert_eq!(
            pushdown(&call(right, &props)),
            Err(Invalid::Unknown("table NOPE".into()).into())
        );
    }

    #[test]
    fn residual_sql() {
        let x = name("X", "NAME");
        let lit = |t: &str, v: serde_json::Value| json!({"type": t, "value": v});
        let cases = [
            (json!({"type": "literal_bool", "value": true}), "TRUE"),
            (json!({"type": "literal_bool", "value": false}), "FALSE"),
            (json!({"type": "literal_null"}), "NULL"),
            (lit("literal_double", json!("1.5")), "CAST(1.5 AS DOUBLE)"),
            (
                json!({"type": "predicate_greater", "left": x, "right": lit("literal_exactnumeric", json!(2))}),
                "(x.NAME > 2)",
            ),
            (
                json!({"type": "predicate_greaterequal", "left": x, "right": lit("literal_string", json!("it's"))}),
                "(x.NAME >= 'it''s')",
            ),
            (
                json!({"type": "function_aggregate", "name": "count", "distinct": true, "arguments": [x]}),
                "COUNT(DISTINCT x.NAME)",
            ),
            (json!({"type": "function_aggregate", "name": "COUNT"}), "COUNT(*)"),
        ];
        let colref = |a: &str, c: &str| format!("{}.{c}", a.to_lowercase());
        for (e, want) in cases {
            let e: Expr = serde_json::from_value(e).unwrap();
            assert_eq!(sql_expr(&e, &colref), want);
        }
        assert_eq!(JoinType::Inner.sql(), "INNER");
    }

    #[test]
    fn per_table_plan_with_ordering_and_limit() {
        let select = json!({"from": {"type": "join", "join_type": "full_outer",
                "left": {"type": "table", "name": "N_A", "alias": "X"}, "right": {"type": "table", "name": "N_A", "alias": "Y"},
                "condition": {"type": "predicate_equal", "left": name("X", "NAME"), "right": name("Y", "NAME")}},
            "orderBy": [{"type": "order_by_element", "expression": name("X", "NAME"), "isAscending": false, "nullsLast": false}],
            "limit": {"numElements": 3, "offset": 2}});
        let p = pushdown(&call(select, &[("CONNECTION_NAME", "C"), ("SCAN_UDF", "S.SCAN")])).unwrap();
        assert_eq!(p.strategy, Strategy::Tables);
        assert!(
            p.sql
                .starts_with("SELECT * FROM ((SELECT S.SCAN('C', 'MATCH (x_n:`A`)"),
            "{}",
            p.sql
        );
        assert!(p.sql.ends_with(r#" "X" FULL OUTER JOIN (SELECT S.SCAN('C', 'MATCH (y_n:`A`)
WITH elementId(y_n) AS c0, CASE WHEN y_n.`name` = '''' THEN null ELSE y_n.`name` END AS c1
RETURN c0, c1') EMITS ("NODE_ID" VARCHAR(100) UTF8, "NAME" VARCHAR(2000) UTF8)) "Y" ON ("X"."NAME" = "Y"."NAME")) ORDER BY "X"."NAME" DESC NULLS FIRST LIMIT 3 OFFSET 2"#), "{}", p.sql);
    }
    #[test]
    fn a_constant_false_filter_needs_no_scan() {
        // Exasol folds `WHERE 1 = 0` into this filter; `COUNT(*)` must still answer one row (0).
        let select = json!({"from": {"type": "join", "join_type": "left_outer",
                "left": {"type": "table", "name": "N_A", "alias": "X"}, "right": {"type": "table", "name": "N_A", "alias": "Y"},
                "condition": {"type": "predicate_equal", "left": name("X", "NAME"), "right": name("Y", "NAME")}},
            "filter": {"type": "literal_bool", "value": false},
            "selectList": [{"type": "function_aggregate", "name": "count"}],
            "aggregationType": "single_group"});
        let p = pushdown(&call(select, &[("CONNECTION_NAME", "C")])).unwrap();
        assert_eq!((p.strategy, p.strategy.name()), (Strategy::Empty, "empty"));
        let empty = r#"(SELECT CAST(NULL AS VARCHAR(100) UTF8) AS "NODE_ID", CAST(NULL AS VARCHAR(2000) UTF8) AS "NAME" FROM DUAL WHERE FALSE)"#;
        assert_eq!(
            p.sql,
            format!(
                r#"SELECT COUNT(*) FROM ({empty} "X" LEFT OUTER JOIN {empty} "Y" ON ("X"."NAME" = "Y"."NAME")) WHERE FALSE"#
            )
        );
        assert!(!p.sql.contains(DEFAULT_SCAN_UDF));
    }

    #[test]
    fn a_false_filter_on_an_unknown_table_is_invalid() {
        let select = json!({"from": {"type": "table", "name": "NOPE", "alias": "X"},
            "filter": {"type": "literal_bool", "value": false}});
        let r = pushdown(&call(select, &[("CONNECTION_NAME", "C")]));
        assert!(r.is_err_and(|e| matches!(e, CompileError::Invalid(_))));
    }

    #[test]
    fn only_a_folded_false_filter_short_circuits() {
        for filter in [
            json!({"type": "literal_bool", "value": true}),
            json!({"type": "predicate_or", "expressions": [{"type": "literal_bool", "value": false},
                {"type": "predicate_equal", "left": name("X", "NAME"), "right": {"type": "literal_string", "value": "a"}}]}),
        ] {
            let select = json!({"from": {"type": "table", "name": "N_A", "alias": "X"}, "filter": filter});
            let p = pushdown(&call(select, &[("CONNECTION_NAME", "C")])).unwrap();
            assert_ne!(p.strategy, Strategy::Empty, "{}", p.sql);
            assert!(p.sql.contains(DEFAULT_SCAN_UDF), "{}", p.sql);
        }
    }
}
