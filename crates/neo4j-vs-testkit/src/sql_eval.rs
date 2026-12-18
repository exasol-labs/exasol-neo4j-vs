//! A reference evaluator for a pushdown request with Exasol's SQL semantics: three-valued logic, `IN`
//! ignoring NULL members, `SUM` of nothing is NULL, explicit NULL ordering, LIKE with ESCAPE.

use crate::Error;
use std::cmp::Ordering;
use std::collections::BTreeSet;

use neo4j_vs_core::cypher::CmpOp;
use neo4j_vs_core::request::{Expr, From, JoinType, OrderBy, Select};

use crate::cypher_eval::{and, cmp, not};
use crate::model::Val;

/// Column key: `(alias, column)`.
pub type Col = (String, String);

/// A relation: column keys and rows.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Relation {
    /// Columns in order.
    pub cols: Vec<Col>,
    /// Rows, values in column order.
    pub rows: Vec<Vec<Val>>,
}

/// Evaluates `select` with `table(alias, table)` giving each table's relation.
///
/// # Errors
///
/// When a table or column is unknown.
pub fn run(
    select: &Select,
    table: &dyn Fn(&str, &str) -> Result<Relation, Error>,
) -> Result<Vec<Vec<Val>>, Error> {
    let rel = from(&select.from, table)?;
    finish(
        select,
        &rel,
        &Expr::conjuncts(select.filter.as_ref())
            .into_iter()
            .cloned()
            .collect::<Vec<_>>(),
    )
}

fn from(node: &From, table: &dyn Fn(&str, &str) -> Result<Relation, Error>) -> Result<Relation, Error> {
    match node {
        From::Table { name, alias } => table(alias.as_deref().unwrap_or(name), name),
        From::Join {
            join_type,
            left,
            right,
            condition,
        } => {
            let l = from(left, table)?;
            let r = from(right, table)?;
            let mut cols = l.cols.clone();
            cols.extend(r.cols.iter().cloned());
            let mut out = Relation { cols, rows: vec![] };
            let mut right_used = vec![false; r.rows.len()];
            for lr in &l.rows {
                let mut matched = false;
                for (rr, used) in r.rows.iter().zip(right_used.iter_mut()) {
                    let mut row = lr.clone();
                    row.extend(rr.iter().cloned());
                    if eval(condition, &out.cols, &row, None)? == Val::Bool(true) {
                        matched = true;
                        *used = true;
                        out.rows.push(row);
                    }
                }
                if !matched && matches!(join_type, JoinType::LeftOuter | JoinType::FullOuter) {
                    let mut row = lr.clone();
                    row.extend(r.cols.iter().map(|_| Val::Null));
                    out.rows.push(row);
                }
            }
            if matches!(join_type, JoinType::RightOuter | JoinType::FullOuter) {
                for (rr, used) in r.rows.iter().zip(right_used) {
                    if !used {
                        let mut row: Vec<Val> = l.cols.iter().map(|_| Val::Null).collect();
                        row.extend(rr.iter().cloned());
                        out.rows.push(row);
                    }
                }
            }
            Ok(out)
        }
    }
}

/// Everything after `FROM`, over an already joined relation, with `filter` as the `WHERE` conjuncts.
///
/// # Errors
///
/// When a column is unknown.
pub fn finish(select: &Select, rel: &Relation, filter: &[Expr]) -> Result<Vec<Vec<Val>>, Error> {
    let cols = &rel.cols;
    let mut rows = Vec::new();
    for r in &rel.rows {
        if and(&filter
            .iter()
            .map(|c| eval(c, cols, r, None))
            .collect::<Result<Vec<_>, _>>()?)
            == Val::Bool(true)
        {
            rows.push(r.clone());
        }
    }
    let select_list: Vec<Expr> = match &select.select_list {
        None => cols.iter().map(|(a, c)| Expr::column(a, "", c)).collect(),
        Some(l) if l.is_empty() => vec![Expr::LiteralBool {
            value: neo4j_vs_core::request::Flag(true),
        }],
        Some(l) => l.clone(),
    };
    let order = select.order_by.clone().unwrap_or_default();
    let group_by = select.group_by.clone().unwrap_or_default();
    let aggregating = select.aggregation_type.is_some()
        || !group_by.is_empty()
        || select_list.iter().any(Expr::has_aggregate);
    // Each output: (projected values, order key values).
    let mut out: Vec<(Vec<Val>, Vec<Val>)> = Vec::new();
    if aggregating {
        let mut groups: Vec<(Vec<String>, Vec<&Vec<Val>>)> = Vec::new();
        for r in &rows {
            let k = group_by
                .iter()
                .map(|g| eval(g, cols, r, None).map(|v| v.key()))
                .collect::<Result<Vec<_>, _>>()?;
            match groups.iter_mut().find(|(gk, _)| *gk == k) {
                Some((_, m)) => m.push(r),
                None => groups.push((k, vec![r])),
            }
        }
        if group_by.is_empty() && groups.is_empty() {
            groups.push((vec![], vec![]));
        }
        let nulls: Vec<Val> = cols.iter().map(|_| Val::Null).collect();
        for (_, members) in groups {
            let first = members.first().copied().unwrap_or(&nulls);
            let ctx = Some(members.as_slice());
            if let Some(h) = &select.having
                && eval(h, cols, first, ctx)? != Val::Bool(true)
            {
                continue;
            }
            let vals = select_list
                .iter()
                .map(|x| eval(x, cols, first, ctx))
                .collect::<Result<_, _>>()?;
            let keys = order
                .iter()
                .map(|o| eval(&o.expression, cols, first, ctx))
                .collect::<Result<_, _>>()?;
            out.push((vals, keys));
        }
    } else {
        for r in &rows {
            let vals = select_list
                .iter()
                .map(|x| eval(x, cols, r, None))
                .collect::<Result<_, _>>()?;
            let keys = order
                .iter()
                .map(|o| eval(&o.expression, cols, r, None))
                .collect::<Result<_, _>>()?;
            out.push((vals, keys));
        }
    }
    out.sort_by(|(_, a), (_, b)| order_cmp(&order, a, b));
    let (skip, take) = select.limit.map_or((0, usize::MAX), |l| {
        (
            usize::try_from(l.offset.unwrap_or(0)).unwrap_or(usize::MAX),
            usize::try_from(l.num_elements).unwrap_or(usize::MAX),
        )
    });
    Ok(out.into_iter().skip(skip).take(take).map(|(v, _)| v).collect())
}

/// SQL ordering of two rows' sort keys: NULLS FIRST/LAST, then ASC/DESC.
fn order_cmp(order: &[OrderBy], a: &[Val], b: &[Val]) -> Ordering {
    for (o, (x, y)) in order.iter().zip(a.iter().zip(b)) {
        let ord = match (*x == Val::Null, *y == Val::Null) {
            (true, true) => Ordering::Equal,
            (true, false) => {
                if o.nulls_last {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
            (false, true) => {
                if o.nulls_last {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (false, false) => {
                let v = x.compare(y).unwrap_or(Ordering::Equal);
                if o.is_ascending { v } else { v.reverse() }
            }
        };
        if ord.is_ne() {
            return ord;
        }
    }
    Ordering::Equal
}

fn literal_number(text: &str) -> Val {
    text.parse::<i64>()
        .map_or_else(|_| text.parse::<f64>().map_or(Val::Null, Val::Float), Val::Int)
}

/// Evaluates `e` on row `r`; inside an aggregation, `group` holds the group's rows.
///
/// # Errors
///
/// When a column is unknown.
#[allow(clippy::many_single_char_names, clippy::too_many_lines)] // a transcription of the grammar
pub fn eval(e: &Expr, cols: &[Col], r: &[Val], group: Option<&[&Vec<Val>]>) -> Result<Val, Error> {
    let b = |x: &Expr| eval(x, cols, r, group);
    let c = |op, l: &Expr, rr: &Expr| -> Result<Val, Error> { Ok(cmp(op, &b(l)?, &b(rr)?)) };
    Ok(match e {
        Expr::Column { name, .. } => {
            let alias = e.alias().unwrap_or_default();
            let i = cols
                .iter()
                .position(|(a, c)| c == name && (a == alias || alias.is_empty()))
                .ok_or_else(|| format!("unknown column {alias}.{name}"))?;
            r.get(i).cloned().unwrap_or(Val::Null)
        }
        Expr::LiteralNull => Val::Null,
        Expr::LiteralBool { value } => Val::Bool(value.0),
        // Exasol: the empty string is NULL.
        Expr::LiteralString { value } => {
            if value.is_empty() {
                Val::Null
            } else {
                Val::Str(value.clone())
            }
        }
        Expr::LiteralExactnumeric { value } => literal_number(&value.0),
        Expr::LiteralDouble { value } => value.0.parse::<f64>().map_or(Val::Null, Val::Float),
        Expr::PredicateAnd { expressions } => {
            and(&expressions.iter().map(b).collect::<Result<Vec<_>, _>>()?)
        }
        Expr::PredicateOr { expressions } => not(&and(&expressions
            .iter()
            .map(|x| b(x).map(|v| not(&v)))
            .collect::<Result<Vec<_>, _>>()?)),
        Expr::PredicateNot { expression } => not(&b(expression)?),
        Expr::PredicateEqual { left, right } => c(CmpOp::Eq, left, right)?,
        Expr::PredicateNotequal { left, right } => c(CmpOp::Ne, left, right)?,
        Expr::PredicateLess { left, right } => c(CmpOp::Lt, left, right)?,
        Expr::PredicateLessequal { left, right } => c(CmpOp::Le, left, right)?,
        Expr::PredicateGreater { left, right } => c(CmpOp::Gt, left, right)?,
        Expr::PredicateGreaterequal { left, right } => c(CmpOp::Ge, left, right)?,
        Expr::PredicateIsNull { expression } => Val::Bool(b(expression)? == Val::Null),
        Expr::PredicateIsNotNull { expression } => Val::Bool(b(expression)? != Val::Null),
        Expr::PredicateBetween {
            expression,
            left,
            right,
        } => {
            let v = b(expression)?;
            and(&[cmp(CmpOp::Ge, &v, &b(left)?), cmp(CmpOp::Le, &v, &b(right)?)])
        }
        Expr::PredicateInConstlist {
            expression,
            arguments,
        } => {
            let v = b(expression)?;
            let items = arguments.iter().map(b).collect::<Result<Vec<_>, _>>()?;
            if v == Val::Null {
                Val::Null
            } else {
                // Exasol ignores NULL members: 7 IN (NULL, 40) is FALSE.
                Val::Bool(items.iter().any(|i| cmp(CmpOp::Eq, &v, i) == Val::Bool(true)))
            }
        }
        Expr::PredicateLike {
            expression,
            pattern,
            escape_char,
        } => {
            let esc = match escape_char {
                Some(x) => match b(x)? {
                    Val::Str(s) => s.chars().next(),
                    _ => return Ok(Val::Null),
                },
                None => None,
            };
            match (b(expression)?, b(pattern)?) {
                (Val::Str(v), Val::Str(p)) => Val::Bool(like(&v, &p, esc)),
                _ => Val::Null,
            }
        }
        Expr::FunctionAggregate {
            name,
            distinct,
            arguments,
        } => {
            let rows = group.ok_or("aggregate outside an aggregation")?;
            let args = arguments.as_deref().unwrap_or_default();
            let name = name.to_ascii_uppercase();
            let Some(arg) = args.first() else {
                return Ok(Val::Int(i64::try_from(rows.len()).unwrap_or(i64::MAX)));
            };
            let mut vs = Vec::new();
            let mut seen = BTreeSet::new();
            for row in rows {
                let v = eval(arg, cols, row, None)?;
                if v != Val::Null && (!distinct.unwrap_or(false) || seen.insert(v.key())) {
                    vs.push(v);
                }
            }
            aggregate(&name, &vs)
        }
        Expr::FunctionScalar { name, arguments } => {
            scalar(name, &arguments.iter().map(b).collect::<Result<Vec<_>, _>>()?)?
        }
        Expr::FunctionScalarCase {
            arguments,
            basis,
            results,
            ..
        } => eval_case(arguments, basis.as_deref(), results, &b)?,
    })
}

/// `CASE` in Exasol: a simple `CASE` compares with `=` (a NULL basis matches nothing); the result after
/// the arms is the `ELSE`.
fn eval_case(
    arguments: &[Expr],
    basis: Option<&Expr>,
    results: &[Expr],
    b: &dyn Fn(&Expr) -> Result<Val, Error>,
) -> Result<Val, Error> {
    let basis = basis.map(b).transpose()?;
    for (a, v) in arguments.iter().zip(results) {
        let a = b(a)?;
        let hit = match &basis {
            Some(x) => cmp(CmpOp::Eq, x, &a),
            None => a,
        };
        if hit == Val::Bool(true) {
            return b(v);
        }
    }
    results.get(arguments.len()).map_or(Ok(Val::Null), b)
}

/// Exasol's scalar functions, for the values the generator produces.
fn scalar(name: &str, args: &[Val]) -> Result<Val, Error> {
    let text = |v: &Val| match v {
        Val::Str(s) => Some(s.clone()),
        Val::Int(i) => Some(i.to_string()),
        _ => None,
    };
    let int = |v: Option<&Val>| match v {
        Some(Val::Int(i)) => Some(*i),
        _ => None,
    };
    Ok(match (name, args) {
        (_, [Val::Null, ..]) if name != "CONCAT" => Val::Null,
        ("LOWER", [Val::Str(x)]) => Val::Str(x.to_lowercase()),
        ("UPPER", [Val::Str(x)]) => Val::Str(x.to_uppercase()),
        ("SUBSTR", [Val::Str(x), rest @ ..]) => {
            // From 1 (0 counts as 1); past the end, or an empty result, is NULL.
            let chars: Vec<char> = x.chars().collect();
            let start = usize::try_from(int(rest.first()).unwrap_or(1).max(1) - 1).unwrap_or(0);
            let len = int(rest.get(1)).map_or(usize::MAX, |l| usize::try_from(l).unwrap_or(0));
            let out: String = chars.iter().skip(start).take(len).collect();
            if out.is_empty() { Val::Null } else { Val::Str(out) }
        }
        ("CONCAT", _) => {
            let out: String = args.iter().filter_map(text).collect();
            if out.is_empty() { Val::Null } else { Val::Str(out) }
        }
        (_, [_, Val::Null]) => Val::Null,
        ("ADD" | "SUB" | "MULT", [Val::Int(l), Val::Int(r)]) => Val::Int(
            match name {
                "ADD" => l.checked_add(*r),
                "SUB" => l.checked_sub(*r),
                _ => l.checked_mul(*r),
            }
            .ok_or("integer overflow")?,
        ),
        ("ADD" | "SUB" | "MULT" | "FLOAT_DIV", [l, r]) => {
            let (l, r) = (l.num().ok_or("not a number")?, r.num().ok_or("not a number")?);
            Val::Float(match name {
                "ADD" => l + r,
                "SUB" => l - r,
                "MULT" => l * r,
                _ => l / r,
            })
        }
        ("NEG", [Val::Int(x)]) => Val::Int(x.checked_neg().ok_or("integer overflow")?),
        ("NEG", [Val::Float(x)]) => Val::Float(-x),
        _ => return Err(format!("scalar function {name} on {args:?}").into()),
    })
}

fn aggregate(name: &str, vs: &[Val]) -> Val {
    #[allow(clippy::cast_precision_loss)]
    let n = vs.len() as f64;
    match name {
        "COUNT" => Val::Int(i64::try_from(vs.len()).unwrap_or(i64::MAX)),
        _ if vs.is_empty() => Val::Null,
        "SUM" => crate::cypher_eval::int_sum(vs)
            .map_or_else(|| Val::Float(vs.iter().filter_map(Val::num).sum()), Val::Int),
        "AVG" => Val::Float(vs.iter().filter_map(Val::num).sum::<f64>() / n),
        "MIN" | "MAX" => {
            let mut best = vs.first().cloned().unwrap_or(Val::Null);
            for v in vs {
                let better = v
                    .compare(&best)
                    .is_some_and(|o| if name == "MIN" { o.is_lt() } else { o.is_gt() });
                if better {
                    best = v.clone();
                }
            }
            best
        }
        _ => Val::Null,
    }
}

/// SQL LIKE with an optional escape character.
#[must_use]
pub fn like(value: &str, pattern: &str, escape: Option<char>) -> bool {
    #[derive(Clone, Copy, PartialEq)]
    enum T {
        Any,
        One,
        Lit(char),
    }
    let mut toks = Vec::new();
    let mut it = pattern.chars();
    while let Some(c) = it.next() {
        toks.push(match c {
            c if Some(c) == escape => T::Lit(it.next().unwrap_or(c)),
            '%' => T::Any,
            '_' => T::One,
            c => T::Lit(c),
        });
    }
    let v: Vec<char> = value.chars().collect();
    // Greedy wildcard matching, backtracking only to the most recent `%`: O(|value| x |pattern|).
    let (mut vi, mut pi) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while let Some(&x) = v.get(vi) {
        match toks.get(pi) {
            Some(T::Any) => {
                star = Some((pi, vi));
                pi += 1;
            }
            Some(T::One) => {
                vi += 1;
                pi += 1;
            }
            Some(T::Lit(c)) if *c == x => {
                vi += 1;
                pi += 1;
            }
            _ => match star {
                Some((sp, sv)) => {
                    star = Some((sp, sv + 1));
                    pi = sp + 1;
                    vi = sv + 1;
                }
                None => return false,
            },
        }
    }
    toks.get(pi..).unwrap_or_default().iter().all(|t| *t == T::Any)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    #[allow(clippy::unnecessary_box_returns, reason = "every caller needs the box")]
    fn s(v: &str) -> Box<Expr> {
        Box::new(Expr::LiteralString { value: v.into() })
    }

    type Comparison = fn(Box<Expr>, Box<Expr>) -> Expr;

    fn select(from: From) -> Select {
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

    fn table(name: &str) -> From {
        From::Table {
            name: name.into(),
            alias: Some("X".into()),
        }
    }

    fn provider(alias: &str, name: &str) -> Result<Relation, Error> {
        if name != "T" {
            return Err("unknown table".into());
        }
        Ok(Relation {
            cols: vec![(alias.to_owned(), "C".to_owned())],
            rows: vec![vec![Val::Int(1)]],
        })
    }

    /// An unknown column in every position of every clause is reported.
    #[test]
    #[allow(clippy::too_many_lines, reason = "one table of cases")]
    fn every_read_reports_an_unknown_column() {
        let u = || Box::new(Expr::column("X", "T", "NOPE"));
        let ok = || Box::new(Expr::column("X", "T", "C"));
        let case =
            |basis: Option<Box<Expr>>, arguments: Vec<Expr>, results: Vec<Expr>| Expr::FunctionScalarCase {
                name: None,
                arguments,
                basis,
                results,
            };
        let agg = |arguments: Option<Vec<Expr>>| Expr::FunctionAggregate {
            name: "COUNT".into(),
            distinct: None,
            arguments,
        };
        let mut filters = vec![
            // Inside NOT, so the AND is not split into WHERE conjuncts.
            Expr::PredicateNot {
                expression: Box::new(Expr::PredicateAnd {
                    expressions: vec![*u()],
                }),
            },
            Expr::PredicateOr {
                expressions: vec![*u()],
            },
            Expr::PredicateNot { expression: u() },
            Expr::PredicateIsNull { expression: u() },
            Expr::PredicateIsNotNull { expression: u() },
            Expr::PredicateBetween {
                expression: u(),
                left: ok(),
                right: ok(),
            },
            Expr::PredicateBetween {
                expression: ok(),
                left: u(),
                right: ok(),
            },
            Expr::PredicateBetween {
                expression: ok(),
                left: ok(),
                right: u(),
            },
            Expr::PredicateInConstlist {
                expression: u(),
                arguments: vec![],
            },
            Expr::PredicateInConstlist {
                expression: ok(),
                arguments: vec![*u()],
            },
            Expr::PredicateLike {
                expression: ok(),
                pattern: ok(),
                escape_char: Some(u()),
            },
            Expr::PredicateLike {
                expression: u(),
                pattern: ok(),
                escape_char: None,
            },
            Expr::PredicateLike {
                expression: ok(),
                pattern: u(),
                escape_char: None,
            },
            agg(Some(vec![*ok()])),
            Expr::FunctionScalar {
                name: "ADD".into(),
                arguments: vec![*u(), *ok()],
            },
            // Not a function of the model: an error too.
            Expr::FunctionScalar {
                name: "ABS".into(),
                arguments: vec![*ok()],
            },
            case(Some(u()), vec![*ok()], vec![*ok()]),
            case(None, vec![*u()], vec![*ok()]),
            case(
                None,
                vec![Expr::LiteralBool {
                    value: neo4j_vs_core::request::Flag(true),
                }],
                vec![*u()],
            ),
            case(
                None,
                vec![Expr::LiteralBool {
                    value: neo4j_vs_core::request::Flag(false),
                }],
                vec![*ok(), *u()],
            ),
        ];
        let sides: [Comparison; 6] = [
            |left, right| Expr::PredicateEqual { left, right },
            |left, right| Expr::PredicateNotequal { left, right },
            |left, right| Expr::PredicateLess { left, right },
            |left, right| Expr::PredicateLessequal { left, right },
            |left, right| Expr::PredicateGreater { left, right },
            |left, right| Expr::PredicateGreaterequal { left, right },
        ];
        for f in sides {
            filters.push(f(u(), ok()));
            filters.push(f(ok(), u()));
        }
        let mut selects: Vec<Select> = filters
            .into_iter()
            .map(|f| Select {
                filter: Some(f),
                ..select(table("T"))
            })
            .collect();
        let order = |e: Box<Expr>| {
            Some(vec![OrderBy {
                expression: *e,
                is_ascending: true,
                nulls_last: true,
            }])
        };
        let grouped = Select {
            group_by: Some(vec![*ok()]),
            ..select(table("T"))
        };
        let join = |left: &str, right: &str, condition: Box<Expr>| From::Join {
            join_type: JoinType::Inner,
            left: Box::new(table(left)),
            right: Box::new(table(right)),
            condition: *condition,
        };
        selects.extend([
            select(table("NOPE")),
            select(join("NOPE", "T", ok())),
            select(join("T", "NOPE", ok())),
            select(join("T", "T", u())),
            Select {
                select_list: Some(vec![*u()]),
                ..select(table("T"))
            },
            Select {
                order_by: order(u()),
                ..select(table("T"))
            },
            Select {
                group_by: Some(vec![*u()]),
                ..select(table("T"))
            },
            Select {
                having: Some(*u()),
                ..grouped.clone()
            },
            Select {
                select_list: Some(vec![*u()]),
                ..grouped.clone()
            },
            Select {
                order_by: order(u()),
                ..grouped.clone()
            },
            Select {
                select_list: Some(vec![agg(Some(vec![*u()]))]),
                ..select(table("T"))
            },
        ]);
        for s in &selects {
            assert!(run(s, &provider).is_err());
        }
    }

    #[test]
    fn like_backtracks_to_the_last_percent_only() {
        assert!(like("abcabd", "%abd", None));
        assert!(like("a%b", "a!%b", Some('!')));
        assert!(!like("aXb", "a!%b", Some('!')));
        assert!(like("aXbYc", "a_b%", None));
        assert!(!like(&"a".repeat(80), &("%a".repeat(40) + "b"), None));
    }

    /// Exasol's scalar functions on the values the generator never produces.
    #[test]
    fn scalar_functions() {
        let (i, f, s) = (Val::Int, Val::Float, |x: &str| Val::Str(x.into()));
        assert_eq!(scalar("CONCAT", &[s("a"), i(1), Val::Null]).ok(), Some(s("a1")));
        assert_eq!(scalar("CONCAT", &[Val::Null]).ok(), Some(Val::Null));
        assert_eq!(scalar("SUBSTR", &[s("abc"), i(9)]).ok(), Some(Val::Null));
        assert_eq!(scalar("SUBSTR", &[s("abc"), i(0), i(2)]).ok(), Some(s("ab")));
        assert!(scalar("ADD", &[i(i64::MAX), i(1)]).is_err());
        assert!(scalar("NEG", &[i(i64::MIN)]).is_err());
        assert!(scalar("ADD", &[s("a"), i(1)]).is_err());
        assert!(scalar("ADD", &[i(1), s("a")]).is_err());
        assert_eq!(scalar("SUB", &[f(1.5), i(1)]).ok(), Some(f(0.5)));
        assert_eq!(scalar("MULT", &[f(1.5), i(2)]).ok(), Some(f(3.0)));
        assert_eq!(scalar("SUB", &[i(1), Val::Null]).ok(), Some(Val::Null));
        assert!(scalar("ABS", &[i(1)]).is_err());
    }

    #[test]
    fn exasol_reads_the_empty_string_as_null() {
        assert_eq!(eval(&s(""), &[], &[], None).ok(), Some(Val::Null));
    }

    #[test]
    fn a_null_escape_character_makes_like_null() {
        let like = Expr::PredicateLike {
            expression: s("a"),
            pattern: s("a"),
            escape_char: Some(Box::new(Expr::LiteralNull)),
        };
        assert_eq!(eval(&like, &[], &[], None).ok(), Some(Val::Null));
    }

    #[test]
    fn unknown_names_are_errors() {
        let col = Expr::Column {
            column_nr: None,
            name: "C".into(),
            table_name: "T".into(),
            table_alias: Some("X".into()),
        };
        assert_eq!(
            eval(&col, &[], &[], None).err().map(|e| e.to_string()).as_deref(),
            Some("unknown column X.C")
        );
        assert_eq!(aggregate("STDDEV", &[Val::Int(1)]), Val::Null);
    }
}
