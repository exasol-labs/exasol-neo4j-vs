//! A reference evaluator for compiled Cypher plans, with Cypher's semantics (not Exasol's): `null`
//! propagation, `count`/`sum` as Cypher computes them, `null` sorting last, `=~` as a full-string regex.
//!
//! It evaluates the plan's clauses, not its text; pattern fragments read the graph's given match rows.
//! A variable read before any clause binds it is an error (the placement invariant).

use crate::Error;
use std::collections::{BTreeMap, BTreeSet};

use neo4j_vs_core::cypher::{ArithOp, CExpr, CmpOp, Normalise};
use neo4j_vs_core::plan::{Clause, CypherPlan, Fragment, Param};

use crate::model::{Graph, Val, labels_text};

type Row = BTreeMap<String, Val>;

fn pattern_key(alias: &str) -> String {
    format!("\u{0}{alias}")
}

/// Evaluates `plan` on `g`: the result rows, columns `c0…`.
///
/// # Errors
///
/// When the plan reads an unbound variable or uses an unknown pattern table.
pub fn run(plan: &CypherPlan, g: &Graph) -> Result<Vec<Vec<Val>>, Error> {
    let ev = Eval {
        g,
        params: &plan.params,
        tables: BTreeMap::new(),
    };
    ev.run(plan)
}

struct Eval<'a> {
    g: &'a Graph,
    params: &'a [Param],
    tables: BTreeMap<String, String>,
}

impl Eval<'_> {
    fn run(mut self, plan: &CypherPlan) -> Result<Vec<Vec<Val>>, Error> {
        let mut rows: Vec<Row> = vec![Row::new()];
        for c in &plan.clauses {
            rows = match c {
                Clause::Match {
                    alias,
                    table,
                    fragment,
                } => {
                    self.tables.insert(alias.clone(), table.clone());
                    let mut out = Vec::new();
                    for r in &rows {
                        out.extend(self.matches(alias, table, fragment, r)?);
                    }
                    out
                }
                Clause::Filter(xs) => {
                    let mut out = Vec::new();
                    for r in rows {
                        if self.all_true(xs, &r)? {
                            out.push(r);
                        }
                    }
                    out
                }
                Clause::Aggregate(items) => self.aggregate(items, &rows)?,
            };
        }
        let mut out: Vec<(Vec<Val>, Vec<Val>)> = Vec::new();
        for r in &rows {
            // The scan writes each value in its `EMITS` type: a non-string in a text column as its text.
            let cols = plan
                .projection
                .iter()
                .zip(plan.emits.iter().map(Some).chain(std::iter::repeat(None)))
                .map(|(p, dt)| {
                    let v = self.eval(p, r)?;
                    Ok::<_, Error>(dt.map_or(v.clone(), |dt| crate::model::as_text(v, dt)))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let keys = plan
                .order
                .iter()
                .map(|o| self.eval(&o.key, r))
                .collect::<Result<Vec<_>, _>>()?;
            out.push((cols, keys));
        }
        out.sort_by(|(_, a), (_, b)| {
            for (o, (x, y)) in plan.order.iter().zip(a.iter().zip(b)) {
                // `o IS NULL ASC|DESC`, then `o ASC|DESC`
                let nulls = (*x == Val::Null).cmp(&(*y == Val::Null));
                let nulls = if o.nulls_last { nulls } else { nulls.reverse() };
                let value = x.compare(y).unwrap_or(std::cmp::Ordering::Equal);
                let value = if o.ascending { value } else { value.reverse() };
                let ord = nulls.then(value);
                if ord.is_ne() {
                    return ord;
                }
            }
            std::cmp::Ordering::Equal
        });
        let skip = usize::try_from(plan.skip.unwrap_or(0)).unwrap_or(usize::MAX);
        let limit = plan
            .limit
            .map_or(usize::MAX, |l| usize::try_from(l).unwrap_or(usize::MAX));
        Ok(out.into_iter().skip(skip).take(limit).map(|(c, _)| c).collect())
    }

    fn all_true(&self, xs: &[CExpr], r: &Row) -> Result<bool, Error> {
        for x in xs {
            if self.eval(x, r)? != Val::Bool(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Binds `var` to `id` in `r`, or checks an existing binding.
    fn bind(r: &mut Row, var: &str, id: &str) -> bool {
        match r.get(var) {
            Some(Val::Str(v)) => v == id,
            Some(_) => false,
            None => {
                r.insert(var.to_owned(), Val::Str(id.to_owned()));
                true
            }
        }
    }

    /// `MATCH (var:Label) WHERE var.prop IS NOT NULL UNWIND range(0, size(var.prop) - 1) AS index`.
    fn list_rows(&self, var: &str, label: &str, prop: &str, index: &str, r: &Row) -> Vec<Row> {
        let mut out = Vec::new();
        for n in self.g.nodes.iter().filter(|n| n.labels.contains(label)) {
            let len = self
                .g
                .lists
                .get(&(n.id.clone(), prop.to_owned()))
                .map_or(0, Vec::len);
            for i in 0..len {
                let mut m = r.clone();
                if Self::bind(&mut m, var, &n.id) {
                    m.insert(index.to_owned(), Val::Int(i64::try_from(i).unwrap_or(-1)));
                    out.push(m);
                }
            }
        }
        out
    }

    fn matches(&self, alias: &str, table: &str, f: &Fragment, r: &Row) -> Result<Vec<Row>, Error> {
        let mut out = Vec::new();
        let (optional, on, new_vars): (bool, &[CExpr], Vec<&str>) = match f {
            Fragment::Node {
                optional,
                var,
                label,
                on,
            } => {
                for n in self
                    .g
                    .nodes
                    .iter()
                    .filter(|n| label.as_ref().is_none_or(|l| n.labels.contains(l)))
                {
                    let mut m = r.clone();
                    if Self::bind(&mut m, var, &n.id) {
                        out.push(m);
                    }
                }
                (*optional, on, vec![var])
            }
            Fragment::Rel {
                optional,
                start,
                rel,
                rel_type,
                undirected,
                end,
                on,
            } => {
                for x in self
                    .g
                    .rels
                    .iter()
                    .filter(|x| rel_type.as_ref().is_none_or(|t| x.rel_type == *t))
                {
                    // Undirected: both directions, a self-loop once.
                    let back = *undirected && x.start != x.end;
                    for (s, e) in [(&x.start, &x.end), (&x.end, &x.start)]
                        .into_iter()
                        .take(1 + usize::from(back))
                    {
                        let mut m = r.clone();
                        if Self::bind(&mut m, start, s)
                            && Self::bind(&mut m, end, e)
                            && Self::bind(&mut m, rel, &x.id)
                        {
                            out.push(m);
                        }
                    }
                }
                (*optional, on, vec![start, rel, end])
            }
            Fragment::List {
                var,
                label,
                prop,
                index,
            } => {
                out = self.list_rows(var, label, prop, index, r);
                (false, &[], vec![])
            }
            Fragment::BagPattern { vars, .. } => {
                out = self.bag_rows(alias, table, vars, r)?;
                (false, &[], vec![])
            }
            Fragment::Call {
                nodes,
                columns,
                distinct,
                ..
            } => {
                out = self.call_rows(table, nodes, columns, *distinct, r)?;
                (false, &[], vec![])
            }
            Fragment::DistinctPattern {
                vars,
                imports,
                returns,
                ..
            } => {
                out = self.distinct_pattern(table, vars, imports, returns, r)?;
                (false, &[], vec![])
            }
        };
        let mut kept = Vec::new();
        for m in out {
            if self.all_true(on, &m)? {
                kept.push(m);
            }
        }
        if optional && kept.is_empty() {
            let mut m = r.clone();
            for v in new_vars {
                m.entry(v.to_owned()).or_insert(Val::Null);
            }
            kept.push(m);
        }
        Ok(kept)
    }

    /// `MATCH <pattern>`: one row per match that agrees with the bound nodes, its index kept for the
    /// expression columns.
    fn bag_rows(
        &self,
        alias: &str,
        table: &str,
        vars: &[(String, String)],
        r: &Row,
    ) -> Result<Vec<Row>, Error> {
        let mut out = Vec::new();
        for (i, p) in self
            .g
            .patterns
            .get(table)
            .ok_or("unknown pattern table")?
            .iter()
            .enumerate()
        {
            let mut m = r.clone();
            if vars
                .iter()
                .all(|(local, v)| p.vars.get(local).is_some_and(|id| Self::bind(&mut m, v, id)))
            {
                m.insert(pattern_key(alias), Val::Int(i64::try_from(i).unwrap_or(-1)));
                out.push(m);
            }
        }
        Ok(out)
    }

    /// `CALL { WITH inputs <body> RETURN [DISTINCT] … }`: the procedure's rows that agree with the bound
    /// nodes, the expression columns bound to their variables; DISTINCT per input binding.
    fn call_rows(
        &self,
        table: &str,
        nodes: &[(String, String)],
        columns: &[(String, String)],
        distinct: bool,
        r: &Row,
    ) -> Result<Vec<Row>, Error> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for p in self.g.patterns.get(table).ok_or("unknown pattern table")? {
            let mut m = r.clone();
            if !nodes
                .iter()
                .all(|(local, v)| p.vars.get(local).is_some_and(|id| Self::bind(&mut m, v, id)))
            {
                continue;
            }
            let mut key: Vec<String> = nodes
                .iter()
                .map(|(local, _)| p.vars.get(local).cloned().unwrap_or_default())
                .collect();
            for (column, v) in columns {
                let value = p.exprs.get(column).cloned().unwrap_or(Val::Null);
                key.push(value.key());
                m.insert(v.clone(), value);
            }
            if !distinct || seen.insert(key) {
                out.push(m);
            }
        }
        Ok(out)
    }

    /// `CALL { WITH imports MATCH … RETURN DISTINCT returns }`.
    fn distinct_pattern(
        &self,
        table: &str,
        vars: &[(String, String)],
        imports: &[String],
        returns: &[String],
        r: &Row,
    ) -> Result<Vec<Row>, Error> {
        let mut out = Vec::new();
        for v in imports {
            if !r.contains_key(v) {
                return Err(format!("CALL imports unbound variable {v}").into());
            }
        }
        let mut seen = BTreeSet::new();
        for p in self.g.patterns.get(table).ok_or("unknown pattern table")? {
            // Inside the subquery only the imported variables are bound.
            let mut inner: Row = imports
                .iter()
                .filter_map(|v| r.get(v).map(|x| (v.clone(), x.clone())))
                .collect();
            if !vars
                .iter()
                .all(|(local, v)| p.vars.get(local).is_some_and(|id| Self::bind(&mut inner, v, id)))
            {
                continue;
            }
            let tuple: Vec<String> = returns
                .iter()
                .map(|v| inner.get(v).map(Val::key).unwrap_or_default())
                .collect();
            if seen.insert(tuple) {
                let mut m = r.clone();
                for v in returns {
                    m.insert(v.clone(), inner.get(v).cloned().unwrap_or(Val::Null));
                }
                out.push(m);
            }
        }
        Ok(out)
    }

    fn aggregate(&self, items: &[(CExpr, String)], rows: &[Row]) -> Result<Vec<Row>, Error> {
        let (keys, aggs): (Vec<_>, Vec<_>) = items.iter().partition(|(e, _)| !is_aggregate(e));
        let mut groups: Vec<(Vec<String>, Row, Vec<&Row>)> = Vec::new();
        for r in rows {
            let mut key_row = Row::new();
            for (e, n) in &keys {
                key_row.insert(n.clone(), self.eval(e, r)?);
            }
            let k: Vec<String> = key_row.values().map(Val::key).collect();
            match groups.iter_mut().find(|(gk, _, _)| *gk == k) {
                Some((_, _, members)) => members.push(r),
                None => groups.push((k, key_row, vec![r])),
            }
        }
        if keys.is_empty() && groups.is_empty() {
            groups.push((vec![], Row::new(), vec![]));
        }
        let mut out = Vec::new();
        for (_, mut row, members) in groups {
            for (e, n) in &aggs {
                row.insert(n.clone(), self.agg(e, &members)?);
            }
            out.push(row);
        }
        Ok(out)
    }

    fn values(&self, x: &CExpr, rows: &[&Row], distinct: bool) -> Result<Vec<Val>, Error> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for r in rows {
            let v = self.eval(x, r)?;
            if v != Val::Null && (!distinct || seen.insert(v.key())) {
                out.push(v);
            }
        }
        Ok(out)
    }

    fn agg(&self, e: &CExpr, rows: &[&Row]) -> Result<Val, Error> {
        let count = |n: usize| Val::Int(i64::try_from(n).unwrap_or(i64::MAX));
        Ok(match e {
            CExpr::CountStar => count(rows.len()),
            CExpr::Count(d, x) => count(self.values(x, rows, *d)?.len()),
            CExpr::Sum(d, x) => {
                // CASE WHEN count(x) = 0 THEN null ELSE sum([DISTINCT] x) END
                let vs = self.values(x, rows, *d)?;
                if vs.is_empty() { Val::Null } else { sum(&vs) }
            }
            CExpr::Avg(d, x) => {
                // CASE WHEN count(x) = 0 THEN null ELSE toFloat(sum(x)) / count(x) END
                let vs = self.values(x, rows, *d)?;
                #[allow(clippy::cast_precision_loss)]
                let len = vs.len() as f64;
                match sum(&vs) {
                    _ if vs.is_empty() => Val::Null,
                    total => Val::Float(total.num().unwrap_or(f64::NAN) / len),
                }
            }
            CExpr::AvgOf(sums, counts) => {
                // CASE WHEN count(s) = 0 THEN null ELSE toFloat(sum(s)) / sum(n) END
                let (sums, counts) = (self.values(sums, rows, false)?, self.values(counts, rows, false)?);
                match (sum(&sums), sum(&counts)) {
                    _ if sums.is_empty() => Val::Null,
                    (s, n) => Val::Float(s.num().unwrap_or(f64::NAN) / n.num().unwrap_or(f64::NAN)),
                }
            }
            CExpr::Min(x) | CExpr::Max(x) => {
                let vs = self.values(x, rows, false)?;
                let pick = |a: Val, b: Val| {
                    let less = b.compare(&a).is_some_and(std::cmp::Ordering::is_lt);
                    if less == matches!(e, CExpr::Min(_)) { b } else { a }
                };
                vs.into_iter().reduce(pick).unwrap_or(Val::Null)
            }
            _ => return Err("not an aggregate".into()),
        })
    }

    fn param(&self, i: usize) -> Result<Val, Error> {
        Ok(match self.params.get(i).ok_or("unknown parameter")? {
            Param::Str(s) => Val::Str(s.clone()),
            Param::Num(n) => n
                .parse::<i64>()
                .map(Val::Int)
                .or_else(|_| n.parse::<f64>().map(Val::Float))?,
            Param::Double(d) => Val::Float(d.parse()?),
        })
    }

    fn var<'r>(r: &'r Row, v: &str) -> Result<&'r Val, Error> {
        r.get(v)
            .ok_or_else(|| format!("variable {v} is read before it is bound").into())
    }

    #[allow(clippy::many_single_char_names, clippy::too_many_lines)] // a transcription of the grammar
    fn eval(&self, e: &CExpr, r: &Row) -> Result<Val, Error> {
        let b = |x: &CExpr| self.eval(x, r);
        Ok(match e {
            CExpr::ElementId(v) => Self::var(r, v)?.clone(),
            CExpr::Prop { var, prop } => match Self::var(r, var)? {
                Val::Str(id) => self
                    .g
                    .props(id)
                    .and_then(|p| p.get(prop))
                    .cloned()
                    .unwrap_or(Val::Null),
                _ => Val::Null,
            },
            CExpr::PatternExpr { alias, column, .. } => {
                let table = self.tables.get(alias).ok_or("pattern alias")?;
                match Self::var(r, &pattern_key(alias))? {
                    Val::Int(i) => usize::try_from(*i)
                        .ok()
                        .and_then(|i| self.g.patterns.get(table).and_then(|ps| ps.get(i)))
                        .and_then(|p| p.exprs.get(column))
                        .cloned()
                        .unwrap_or(Val::Null),
                    _ => Val::Null,
                }
            }
            CExpr::Normalised(Normalise::EmptyStringIsNull, x) => match b(x)? {
                Val::Str(s) if s.is_empty() => Val::Null,
                v => v,
            },
            CExpr::Normalised(Normalise::NanIsNull, x) => match b(x)? {
                Val::Float(f) if f.is_nan() => Val::Null,
                v => v,
            },
            CExpr::Null => Val::Null,
            CExpr::Bool(v) => Val::Bool(*v),
            CExpr::Param(i) => self.param(*i)?,
            CExpr::And(xs) => {
                let vs = xs.iter().map(b).collect::<Result<Vec<_>, _>>()?;
                and(&vs)
            }
            CExpr::Or(xs) => {
                let vs = xs.iter().map(b).collect::<Result<Vec<_>, _>>()?;
                not(&and(&vs.iter().map(not).collect::<Vec<_>>()))
            }
            CExpr::Not(x) => not(&b(x)?),
            CExpr::Cmp(op, l, rr) => cmp(*op, &b(l)?, &b(rr)?),
            CExpr::IsNull(x) => Val::Bool(b(x)? == Val::Null),
            CExpr::IsNotNull(x) => Val::Bool(b(x)? != Val::Null),
            CExpr::Between { x, lo, hi } => {
                let v = b(x)?;
                and(&[cmp(CmpOp::Le, &b(lo)?, &v), cmp(CmpOp::Le, &v, &b(hi)?)])
            }
            CExpr::In(x, items) => {
                let v = b(x)?;
                let vs = items.iter().map(b).collect::<Result<Vec<_>, _>>()?;
                if v == Val::Null {
                    Val::Null
                } else if vs.iter().any(|i| cmp(CmpOp::Eq, &v, i) == Val::Bool(true)) {
                    Val::Bool(true)
                } else if vs.contains(&Val::Null) {
                    Val::Null
                } else {
                    Val::Bool(false)
                }
            }
            CExpr::Regex(x, p) => match (b(x)?, self.param(*p)?) {
                (Val::Str(s), Val::Str(re)) => {
                    let re = regex::Regex::new(&format!("^(?:{re})$"))?;
                    Val::Bool(re.is_match(&s))
                }
                _ => Val::Null,
            },
            CExpr::Ref(n) => Self::var(r, n)?.clone(),
            CExpr::Item { var, prop, index } => match (Self::var(r, var)?, Self::var(r, index)?) {
                (Val::Str(id), Val::Int(i)) => usize::try_from(*i)
                    .ok()
                    .and_then(|i| self.g.lists.get(&(id.clone(), prop.clone()))?.get(i).cloned())
                    .unwrap_or(Val::Null),
                _ => Val::Null,
            },
            CExpr::Labels(var) => match Self::var(r, var)? {
                Val::Str(id) => self
                    .g
                    .nodes
                    .iter()
                    .find(|n| n.id == *id)
                    .map_or(Val::Null, |n| Val::Str(labels_text(&n.labels))),
                _ => Val::Null,
            },
            CExpr::RelType(var) => match Self::var(r, var)? {
                Val::Str(id) => self
                    .g
                    .rels
                    .iter()
                    .find(|x| x.id == *id)
                    .map_or(Val::Null, |x| Val::Str(x.rel_type.clone())),
                _ => Val::Null,
            },
            CExpr::Ordinal(index) => match Self::var(r, index)? {
                Val::Int(i) => Val::Int(i + 1),
                _ => Val::Null,
            },
            CExpr::Guard { witness, value } => {
                if *Self::var(r, witness)? == Val::Null {
                    Val::Null
                } else {
                    b(value)?
                }
            }
            CExpr::CountStar
            | CExpr::Count(..)
            | CExpr::Sum(..)
            | CExpr::Avg(..)
            | CExpr::AvgOf(..)
            | CExpr::Min(_)
            | CExpr::Max(_) => {
                return Err("aggregate outside an aggregation".into());
            }
            CExpr::EmptyString => Val::Str(String::new()),
            CExpr::Func(name, args) => {
                let args = args.iter().map(b).collect::<Result<Vec<_>, _>>()?;
                func(name, &args)?
            }
            CExpr::Arith(op, l, rr) => arith(*op, &b(l)?, &b(rr)?)?,
            CExpr::Neg(x) => match b(x)? {
                Val::Int(i) => Val::Int(i.checked_neg().ok_or("integer overflow")?),
                Val::Float(f) => Val::Float(-f),
                _ => Val::Null,
            },
            CExpr::Case { arms, otherwise } => {
                for (c, v) in arms {
                    if b(c)? == Val::Bool(true) {
                        return b(v);
                    }
                }
                otherwise.as_deref().map_or(Ok(Val::Null), b)?
            }
        })
    }
}

/// Cypher's built-in functions the compiler emits.
fn func(name: &str, args: &[Val]) -> Result<Val, Error> {
    Ok(match (name, args) {
        ("coalesce", _) => args
            .iter()
            .find(|v| **v != Val::Null)
            .cloned()
            .unwrap_or(Val::Null),
        (_, [Val::Null, ..]) => Val::Null,
        ("toLower", [Val::Str(s)]) => Val::Str(s.to_lowercase()),
        ("toUpper", [Val::Str(s)]) => Val::Str(s.to_uppercase()),
        ("substring", [Val::Str(s), Val::Int(start), rest @ ..]) => {
            let start = usize::try_from(*start)?;
            let len = match rest {
                [Val::Int(l)] => usize::try_from(*l)?,
                _ => usize::MAX,
            };
            Val::Str(s.chars().skip(start).take(len).collect())
        }
        _ => return Err(format!("function {name} on {args:?}").into()),
    })
}

/// Cypher arithmetic: `null` propagates, integers stay integers (and overflow fails), `+` joins strings.
fn arith(op: ArithOp, l: &Val, r: &Val) -> Result<Val, Error> {
    Ok(match (op, l, r) {
        (_, Val::Null, _) | (_, _, Val::Null) => Val::Null,
        (ArithOp::Add, Val::Str(a), Val::Str(b)) => Val::Str(format!("{a}{b}")),
        (_, Val::Int(a), Val::Int(b)) => Val::Int(
            match op {
                ArithOp::Add => a.checked_add(*b),
                ArithOp::Sub => a.checked_sub(*b),
                ArithOp::Mul => a.checked_mul(*b),
                ArithOp::Div => a.checked_div(*b),
            }
            .ok_or("integer overflow or division by zero")?,
        ),
        _ => {
            let (a, b) = (l.num().ok_or("not a number")?, r.num().ok_or("not a number")?);
            Val::Float(match op {
                ArithOp::Add => a + b,
                ArithOp::Sub => a - b,
                ArithOp::Mul => a * b,
                ArithOp::Div => a / b,
            })
        }
    })
}

fn is_aggregate(e: &CExpr) -> bool {
    matches!(
        e,
        CExpr::CountStar
            | CExpr::Count(..)
            | CExpr::Sum(..)
            | CExpr::Avg(..)
            | CExpr::AvgOf(..)
            | CExpr::Min(_)
            | CExpr::Max(_)
    )
}

fn sum(vs: &[Val]) -> Val {
    int_sum(vs).map_or_else(|| Val::Float(vs.iter().filter_map(Val::num).sum()), Val::Int)
}

/// The sum when every value is an integer.
#[must_use]
pub fn int_sum(vs: &[Val]) -> Option<i64> {
    vs.iter()
        .map(|v| if let Val::Int(i) = v { Some(*i) } else { None })
        .sum()
}

/// Three-valued AND.
#[must_use]
pub fn and(vs: &[Val]) -> Val {
    if vs.contains(&Val::Bool(false)) {
        Val::Bool(false)
    } else if vs.iter().all(|v| *v == Val::Bool(true)) {
        Val::Bool(true)
    } else {
        Val::Null
    }
}

/// Three-valued NOT.
#[must_use]
pub fn not(v: &Val) -> Val {
    match v {
        Val::Bool(b) => Val::Bool(!b),
        _ => Val::Null,
    }
}

/// A comparison: NULL when either side is NULL or the values are not comparable.
#[must_use]
pub fn cmp(op: CmpOp, a: &Val, b: &Val) -> Val {
    if *a == Val::Null || *b == Val::Null {
        return Val::Null;
    }
    match a.compare(b) {
        Some(o) => Val::Bool(match op {
            CmpOp::Eq => o.is_eq(),
            CmpOp::Ne => o.is_ne(),
            CmpOp::Lt => o.is_lt(),
            CmpOp::Le => o.is_le(),
            CmpOp::Gt => o.is_gt(),
            CmpOp::Ge => o.is_ge(),
        }),
        None => match op {
            CmpOp::Eq => Val::Bool(false),
            CmpOp::Ne => Val::Bool(true),
            _ => Val::Null,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Node;
    use neo4j_vs_core::plan::SortKey;

    fn plan(clauses: Vec<Clause>, projection: Vec<CExpr>, params: Vec<Param>) -> CypherPlan {
        CypherPlan {
            clauses,
            projection,
            order: vec![],
            skip: None,
            limit: None,
            params,
            emits: vec![],
        }
    }

    fn one_node() -> Graph {
        Graph {
            nodes: vec![Node {
                id: "n1".into(),
                labels: BTreeSet::from(["A".to_owned()]),
                props: BTreeMap::new(),
            }],
            ..Graph::default()
        }
    }

    fn node(var: &str) -> Clause {
        Clause::Match {
            alias: "X".into(),
            table: "N_A".into(),
            fragment: Fragment::Node {
                optional: false,
                var: var.into(),
                label: Some("A".into()),
                on: vec![],
            },
        }
    }

    fn err(p: &CypherPlan, g: &Graph) -> String {
        run(p, g).err().map(|e| e.to_string()).unwrap_or_default()
    }

    #[test]
    fn plans_the_compiler_never_emits_are_errors() {
        let g = one_node();
        let unbound = plan(vec![], vec![CExpr::ElementId("x".into())], vec![]);
        assert_eq!(err(&unbound, &g), "variable x is read before it is bound");
        let loose = plan(vec![], vec![CExpr::CountStar], vec![]);
        assert_eq!(err(&loose, &g), "aggregate outside an aggregation");
        let import = Clause::Match {
            alias: "P".into(),
            table: "PA".into(),
            fragment: Fragment::DistinctPattern {
                text: String::new(),
                vars: vec![],
                imports: vec!["zz".into()],
                returns: vec![],
            },
        };
        assert_eq!(
            err(&plan(vec![import], vec![], vec![]), &g),
            "CALL imports unbound variable zz"
        );
        let regex = plan(
            vec![node("x")],
            vec![CExpr::Regex(Box::new(CExpr::Param(0)), 0)],
            vec![Param::Str("(".into())],
        );
        assert!(err(&regex, &g).contains("regex parse error"));
        let reverse = plan(
            vec![node("x")],
            vec![CExpr::Func("reverse", vec![CExpr::EmptyString])],
            vec![],
        );
        assert!(err(&reverse, &g).contains("function reverse"));
        let text = Box::new(CExpr::EmptyString);
        let plus = plan(
            vec![node("x")],
            vec![CExpr::Arith(ArithOp::Sub, text.clone(), text)],
            vec![],
        );
        assert_eq!(err(&plus, &g), "not a number");
        for p in [Param::Num("x".into()), Param::Double("x".into())] {
            assert!(!err(&plan(vec![], vec![CExpr::Param(0)], vec![p]), &g).is_empty());
        }
    }

    /// Cypher's functions and arithmetic on the values the compiler never sends them.
    #[test]
    fn functions_and_arithmetic() {
        let (i, f, s) = (Val::Int, Val::Float, |x: &str| Val::Str(x.into()));
        assert_eq!(func("substring", &[s("abc"), i(1)]).ok(), Some(s("bc")));
        assert!(func("substring", &[s("abc"), i(-1)]).is_err());
        assert!(func("substring", &[s("abc"), i(0), i(-1)]).is_err());
        assert!(func("reverse", &[s("abc")]).is_err());
        assert_eq!(arith(ArithOp::Div, &i(7), &i(2)).ok(), Some(i(3)));
        assert!(arith(ArithOp::Div, &i(7), &i(0)).is_err());
        assert!(arith(ArithOp::Add, &i(i64::MAX), &i(1)).is_err());
        assert_eq!(arith(ArithOp::Sub, &f(1.5), &i(1)).ok(), Some(f(0.5)));
        assert_eq!(arith(ArithOp::Mul, &f(1.5), &i(2)).ok(), Some(f(3.0)));
        assert!(arith(ArithOp::Add, &s("a"), &i(1)).is_err());
        assert!(arith(ArithOp::Add, &i(1), &s("a")).is_err());
        let g = one_node();
        let neg = |x: CExpr| run(&plan(vec![node("x")], vec![CExpr::Neg(Box::new(x))], vec![]), &g);
        assert!(neg(CExpr::Param(0)).is_err());
        let min = plan(
            vec![node("x")],
            vec![CExpr::Neg(Box::new(CExpr::Param(0)))],
            vec![Param::Num(i64::MIN.to_string())],
        );
        assert!(run(&min, &g).is_err());
        assert_eq!(neg(CExpr::Null).ok(), Some(vec![vec![Val::Null]]));
    }

    /// The catalogue tables: any node with its labels, any relationship with its type; reads of a variable
    /// that holds something else are null. An average over no values is null.
    #[test]
    fn catalogue_reads_and_empty_averages() {
        let mut g = one_node();
        g.rels.push(crate::model::Rel {
            id: "r1".into(),
            rel_type: "T".into(),
            start: "n1".into(),
            end: "n1".into(),
            props: BTreeMap::new(),
        });
        let any = Clause::Match {
            alias: "R".into(),
            table: "R_ANY".into(),
            fragment: Fragment::Rel {
                optional: false,
                start: "s".into(),
                rel: "r".into(),
                rel_type: None,
                // A self-loop matches an undirected pattern once.
                undirected: true,
                end: "e".into(),
                on: vec![],
            },
        };
        let any_node = Clause::Match {
            alias: "N".into(),
            table: "N_ANY".into(),
            fragment: Fragment::Node {
                optional: false,
                var: "x".into(),
                label: None,
                on: vec![],
            },
        };
        let p = plan(
            vec![any_node, any],
            vec![
                CExpr::Labels("x".into()),
                CExpr::RelType("r".into()),
                CExpr::Labels("r".into()),
                CExpr::RelType("x".into()),
            ],
            vec![],
        );
        let s = |x: &str| Val::Str(x.into());
        assert_eq!(
            run(&p, &g).unwrap(),
            vec![vec![s("[\"A\"]"), s("T"), Val::Null, Val::Null]]
        );
        // A list index holds an integer, not an ID.
        g.lists.insert(("n1".into(), "tags".into()), vec![s("a")]);
        let list = Clause::Match {
            alias: "L".into(),
            table: "L_A_TAGS".into(),
            fragment: Fragment::List {
                var: "x".into(),
                label: "A".into(),
                prop: "tags".into(),
                index: "i".into(),
            },
        };
        let p2 = plan(
            vec![list],
            vec![CExpr::Labels("i".into()), CExpr::RelType("i".into())],
            vec![],
        );
        assert_eq!(run(&p2, &g).unwrap(), vec![vec![Val::Null, Val::Null]]);
        for unbound in [CExpr::Labels("u".into()), CExpr::RelType("u".into())] {
            let p = plan(vec![node("x")], vec![unbound], vec![]);
            assert_eq!(err(&p, &g), "variable u is read before it is bound");
        }
        let nope = || {
            Box::new(CExpr::Prop {
                var: "x".into(),
                prop: "nope".into(),
            })
        };
        let p = plan(
            vec![
                node("x"),
                Clause::Aggregate(vec![(CExpr::AvgOf(nope(), nope()), "a".into())]),
            ],
            vec![CExpr::Ref("a".into())],
            vec![],
        );
        assert_eq!(run(&p, &g).unwrap(), vec![vec![Val::Null]]);
    }

    /// List tables: one row per element of each node's list, a bound node variable kept; reads that are not
    /// a node and an index are null.
    #[test]
    fn list_rows_and_items() {
        let mut g = one_node();
        g.nodes.push(Node {
            id: "n2".into(),
            labels: BTreeSet::from(["A".to_owned()]),
            props: BTreeMap::new(),
        });
        let s = |x: &str| Val::Str(x.into());
        g.lists.insert(("n1".into(), "tags".into()), vec![s("a")]);
        g.lists.insert(("n2".into(), "tags".into()), vec![s("b"), s("c")]);
        let list = Clause::Match {
            alias: "L".into(),
            table: "L_A_TAGS".into(),
            fragment: Fragment::List {
                var: "x".into(),
                label: "A".into(),
                prop: "tags".into(),
                index: "i".into(),
            },
        };
        let item = |var: &str, prop: &str, index: &str| CExpr::Item {
            var: var.into(),
            prop: prop.into(),
            index: index.into(),
        };
        let p = plan(
            vec![node("x"), list],
            vec![
                item("x", "tags", "i"),
                CExpr::Ordinal("i".into()),
                item("x", "nope", "i"),
                item("x", "tags", "x"),
                CExpr::Ordinal("x".into()),
            ],
            vec![],
        );
        let rows = run(&p, &g).unwrap();
        assert_eq!(rows.len(), 3);
        // A node match on a variable that holds no node (here the index) matches nothing.
        let mut clauses = p.clauses.clone();
        clauses.push(node("i"));
        assert_eq!(run(&plan(clauses, vec![], vec![]), &g).ok(), Some(vec![]));
        assert!(rows.contains(&vec![s("c"), Val::Int(2), Val::Null, Val::Null, Val::Null]));
        for unbound in [
            item("u", "tags", "i"),
            item("x", "tags", "u"),
            CExpr::Ordinal("u".into()),
        ] {
            let p = plan(vec![node("x")], vec![unbound], vec![]);
            assert_eq!(err(&p, &g), "variable u is read before it is bound");
        }
    }

    #[test]
    fn a_pattern_column_reads_null_without_a_match_index() {
        // The match index variable bound to something else (only a hand-written plan can do that).
        let g = one_node();
        let p = plan(
            vec![node(&pattern_key("P"))],
            vec![CExpr::PatternExpr {
                alias: "P".into(),
                column: "C".into(),
                text: String::new(),
            }],
            vec![],
        );
        let mut ev = Eval {
            g: &g,
            params: &p.params,
            tables: BTreeMap::new(),
        };
        ev.tables.insert("P".into(), "PA".into());
        assert_eq!(ev.run(&p).ok(), Some(vec![vec![Val::Null]]));
    }

    /// An unbound variable in every position of every clause is reported, wherever it is read.
    #[test]
    #[allow(clippy::too_many_lines, reason = "one table of cases")]
    fn every_read_reports_an_unbound_variable() {
        let g = one_node();
        let u = || Box::new(CExpr::ElementId("u".into()));
        let p = || Box::new(CExpr::Param(0));
        let params = vec![Param::Str("a".into())];
        let pattern = |alias: &str| CExpr::PatternExpr {
            alias: alias.into(),
            column: "C".into(),
            text: String::new(),
        };
        let exprs = vec![
            CExpr::Prop {
                var: "u".into(),
                prop: "p".into(),
            },
            pattern("Q"),
            pattern("X"),
            CExpr::Normalised(Normalise::EmptyStringIsNull, u()),
            CExpr::Normalised(Normalise::NanIsNull, u()),
            CExpr::And(vec![*u()]),
            CExpr::Or(vec![*u()]),
            CExpr::Not(u()),
            CExpr::Cmp(CmpOp::Eq, u(), p()),
            CExpr::Cmp(CmpOp::Eq, p(), u()),
            CExpr::IsNull(u()),
            CExpr::IsNotNull(u()),
            CExpr::Between {
                x: u(),
                lo: p(),
                hi: p(),
            },
            CExpr::Between {
                x: p(),
                lo: u(),
                hi: p(),
            },
            CExpr::Between {
                x: p(),
                lo: p(),
                hi: u(),
            },
            CExpr::In(u(), vec![]),
            CExpr::In(p(), vec![*u()]),
            CExpr::Regex(u(), 0),
            CExpr::Regex(p(), 9),
            CExpr::Ref("u".into()),
            CExpr::Guard {
                witness: "u".into(),
                value: p(),
            },
            CExpr::Guard {
                witness: "x".into(),
                value: u(),
            },
            CExpr::Func("toLower", vec![*u()]),
            CExpr::Arith(ArithOp::Add, u(), p()),
            CExpr::Arith(ArithOp::Add, p(), u()),
            CExpr::Neg(u()),
            CExpr::Case {
                arms: vec![(*u(), *p())],
                otherwise: None,
            },
            CExpr::Case {
                arms: vec![(CExpr::Bool(true), *u())],
                otherwise: None,
            },
            CExpr::Case {
                arms: vec![(CExpr::Bool(false), *p())],
                otherwise: Some(u()),
            },
        ];
        let mut plans: Vec<CypherPlan> = exprs
            .into_iter()
            .map(|e| plan(vec![node("x")], vec![e], params.clone()))
            .collect();
        let fragment = |f: Fragment| {
            plan(
                vec![Clause::Match {
                    alias: "P".into(),
                    table: "NOPE".into(),
                    fragment: f,
                }],
                vec![],
                vec![],
            )
        };
        plans.extend([
            plan(vec![node("x"), Clause::Filter(vec![*u()])], vec![], vec![]),
            plan(
                vec![node("x"), Clause::Aggregate(vec![(*u(), "g".into())])],
                vec![],
                vec![],
            ),
            plan(
                vec![
                    node("x"),
                    Clause::Aggregate(vec![(CExpr::Avg(false, u()), "a".into())]),
                ],
                vec![],
                vec![],
            ),
            plan(
                vec![
                    node("x"),
                    Clause::Aggregate(vec![(CExpr::AvgOf(u(), p()), "a".into())]),
                ],
                vec![],
                params.clone(),
            ),
            plan(
                vec![
                    node("x"),
                    Clause::Aggregate(vec![(CExpr::AvgOf(p(), u()), "a".into())]),
                ],
                vec![],
                params.clone(),
            ),
            plan(
                vec![
                    node("x"),
                    Clause::Aggregate(vec![(CExpr::Count(false, u()), "a".into())]),
                ],
                vec![],
                vec![],
            ),
            plan(
                vec![
                    node("x"),
                    Clause::Aggregate(vec![(CExpr::Sum(false, u()), "a".into())]),
                ],
                vec![],
                vec![],
            ),
            plan(
                vec![node("x"), Clause::Aggregate(vec![(CExpr::Min(u()), "a".into())])],
                vec![],
                vec![],
            ),
            CypherPlan {
                order: vec![SortKey {
                    key: *u(),
                    ascending: true,
                    nulls_last: true,
                }],
                ..plan(vec![node("x")], vec![], vec![])
            },
            plan(
                vec![Clause::Match {
                    alias: "X".into(),
                    table: "N_A".into(),
                    fragment: Fragment::Node {
                        optional: false,
                        var: "x".into(),
                        label: Some("A".into()),
                        on: vec![*u()],
                    },
                }],
                vec![],
                vec![],
            ),
            fragment(Fragment::BagPattern {
                text: String::new(),
                vars: vec![],
            }),
            fragment(Fragment::DistinctPattern {
                text: String::new(),
                vars: vec![],
                imports: vec![],
                returns: vec![],
            }),
            fragment(Fragment::Call {
                body: String::new(),
                matched: vec![],
                imports: vec![],
                returns: vec![],
                checks: vec![],
                distinct: false,
                nodes: vec![],
                columns: vec![],
            }),
        ]);
        for p in &plans {
            assert!(run(p, &g).is_err());
        }
        // `x IN [null]` for an x not in the list is null.
        let in_null = plan(vec![node("x")], vec![CExpr::In(p(), vec![CExpr::Null])], params);
        assert_eq!(run(&in_null, &g).ok(), Some(vec![vec![Val::Null]]));
    }

    #[test]
    fn only_aggregates_aggregate() {
        let g = Graph::default();
        let ev = Eval {
            g: &g,
            params: &[],
            tables: BTreeMap::new(),
        };
        assert_eq!(
            ev.agg(&CExpr::Null, &[]).err().map(|e| e.to_string()).as_deref(),
            Some("not an aggregate")
        );
    }
}
