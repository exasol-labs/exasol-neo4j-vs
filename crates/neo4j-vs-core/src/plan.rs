//! The join compiler (steps 4 to 7 of P2): one pushdown request to one Cypher statement.
//!
//! * every table alias becomes its own `MATCH` (or a correlated `CALL` for a distinct pattern table), so SQL's
//!   independent bindings hold: two aliases may bind the same relationship (S8);
//! * `ID = ID` conditions become shared variables (union-find; the smaller name represents a class, and a LEFT
//!   JOIN never renames an already emitted variable);
//! * each filter conjunct is placed right after the last table it references;
//! * for all-inner joins, node and relationship tables are matched before pattern tables;
//! * LEFT JOIN is `OPTIONAL MATCH … WHERE <ON condition>`;
//! * aggregation, `HAVING`, ordering with explicit NULL placement, `SKIP`/`LIMIT`.

use std::collections::{BTreeMap, BTreeSet};

use crate::Invalid;
use crate::catalog::{ColumnNotes, TableNotes, column_notes, table_notes};
use crate::cypher::{
    ArithOp, CExpr, CmpOp, Normalise, bound_length, escape_identifier, length_offset, local_vars, path_var,
    pattern_vars, quote, rename_vars, variable,
};
use crate::error::{CompileError, Unsupported};
use crate::request::{DataType, Expr, From, JoinType, Select, TableMetadata};
use crate::semantics::{avg_type, count_type, like_escape_to_regex, like_to_regex, normalise_for, sum_type};

/// A bound Cypher parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Param {
    /// A string.
    Str(String),
    /// An exact number, as the text Exasol sent.
    Num(String),
    /// A double, as text.
    Double(String),
}

/// One table alias as a Cypher clause.
#[derive(Debug, Clone, PartialEq)]
pub enum Fragment {
    /// `[OPTIONAL] MATCH (v:`Label`) [WHERE …]`.
    Node {
        /// `OPTIONAL MATCH` (LEFT JOIN).
        optional: bool,
        /// Node variable.
        var: String,
        /// Label; none for `N_ANY` (`(n)`).
        label: Option<String>,
        /// ON-condition conjuncts of a LEFT JOIN.
        on: Vec<CExpr>,
    },
    /// `[OPTIONAL] MATCH (s)-[r:`TYPE`]->(e) [WHERE …]`.
    Rel {
        /// `OPTIONAL MATCH` (LEFT JOIN).
        optional: bool,
        /// Start node variable.
        start: String,
        /// Relationship variable.
        rel: String,
        /// Relationship type; none for `R_ANY` (`-[r]->`).
        rel_type: Option<String>,
        /// `-[r]-`: both directions.
        undirected: bool,
        /// End node variable.
        end: String,
        /// ON-condition conjuncts of a LEFT JOIN.
        on: Vec<CExpr>,
    },
    /// `` MATCH (var:`Label`) WHERE var.`prop` IS NOT NULL UNWIND range(0, size(var.`prop`) - 1) AS index ``:
    /// a list table, one row per element.
    List {
        /// Node variable.
        var: String,
        /// Label.
        label: String,
        /// The list property.
        prop: String,
        /// Index variable (0-based).
        index: String,
    },
    /// `MATCH <pattern> [WHERE …]`: a bag pattern table, one row per match.
    BagPattern {
        /// Renamed pattern (with its declared `WHERE`).
        text: String,
        /// `(pattern-local node variable, Cypher variable)`, sorted by local name.
        vars: Vec<(String, String)>,
    },
    /// `[MATCH (m), …] CALL { [WITH <imports>] <body> RETURN [DISTINCT] <expr> AS <var>, … } [WITH * WHERE
    /// <fresh> = <var> AND …]`: a procedure table.
    Call {
        /// The body, its inputs renamed to their Cypher variables.
        body: String,
        /// Inputs nothing bound before: matched as any node.
        matched: Vec<String>,
        /// The inputs' Cypher variables, sorted.
        imports: Vec<String>,
        /// What the call returns: `(expression in the body's scope, Cypher variable)`.
        returns: Vec<(String, String)>,
        /// Output node variables bound before the call: `(returned fresh variable, bound variable)`.
        checks: Vec<(String, String)>,
        /// `RETURN DISTINCT`.
        distinct: bool,
        /// `(local node variable, Cypher variable)` for every node column, inputs included.
        nodes: Vec<(String, String)>,
        /// `(column name, Cypher variable)` for every expression column.
        columns: Vec<(String, String)>,
    },
    /// `CALL { WITH <imports> MATCH <pattern> RETURN DISTINCT <returns> }`: a set pattern table.
    DistinctPattern {
        /// Renamed pattern (with its declared `WHERE`).
        text: String,
        /// `(pattern-local node variable, Cypher variable)`, sorted by local name.
        vars: Vec<(String, String)>,
        /// Variables already bound before the call, sorted.
        imports: Vec<String>,
        /// Variables the call binds, sorted; empty means `RETURN DISTINCT true AS _hit` (quoted).
        returns: Vec<String>,
    },
}

/// One step of the statement.
#[derive(Debug, Clone, PartialEq)]
pub enum Clause {
    /// A table alias.
    Match {
        /// SQL alias.
        alias: String,
        /// Virtual table name.
        table: String,
        /// The clause.
        fragment: Fragment,
    },
    /// `WITH * WHERE a AND b …`.
    Filter(Vec<CExpr>),
    /// `WITH <key> AS g0, <aggregate> AS a1, …`.
    Aggregate(Vec<(CExpr, String)>),
}

/// One sort key: expression, ascending, NULLs last.
#[derive(Debug, Clone, PartialEq)]
pub struct SortKey {
    /// Key.
    pub key: CExpr,
    /// `ASC`.
    pub ascending: bool,
    /// `NULLS LAST`.
    pub nulls_last: bool,
}

/// A whole compiled statement.
#[derive(Debug, Clone, PartialEq)]
pub struct CypherPlan {
    /// The clauses before the projection.
    pub clauses: Vec<Clause>,
    /// Projected columns `c0…cN`.
    pub projection: Vec<CExpr>,
    /// Sort keys `o0…oN`.
    pub order: Vec<SortKey>,
    /// `SKIP`.
    pub skip: Option<u64>,
    /// `LIMIT`.
    pub limit: Option<u64>,
    /// Parameters `$p0…`.
    pub params: Vec<Param>,
    /// Exasol types of `c0…cN` (S6).
    pub emits: Vec<DataType>,
}

impl CypherPlan {
    /// The Cypher text.
    #[must_use]
    pub fn cypher(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for c in &self.clauses {
            match c {
                Clause::Match { fragment, .. } => lines.push(fragment.render()),
                Clause::Filter(xs) => lines.push(format!("WITH * WHERE {}", join(xs, " AND "))),
                Clause::Aggregate(items) => lines.push(format!(
                    "WITH {}",
                    items
                        .iter()
                        .map(|(e, n)| format!("{} AS {n}", e.render()))
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            }
        }
        let mut withs: Vec<String> = self
            .projection
            .iter()
            .enumerate()
            .map(|(i, p)| format!("{} AS c{i}", p.render()))
            .collect();
        withs.extend(
            self.order
                .iter()
                .enumerate()
                .map(|(i, o)| format!("{} AS o{i}", o.key.render())),
        );
        lines.push(format!("WITH {}", withs.join(", ")));
        let mut ret = format!(
            "RETURN {}",
            (0..self.projection.len())
                .map(|i| format!("c{i}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        if !self.order.is_empty() {
            use std::fmt::Write as _;
            let parts: Vec<String> = self
                .order
                .iter()
                .enumerate()
                .map(|(i, o)| {
                    format!(
                        "o{i} IS NULL {}, o{i} {}",
                        if o.nulls_last { "ASC" } else { "DESC" },
                        if o.ascending { "ASC" } else { "DESC" }
                    )
                })
                .collect();
            let _ = write!(ret, " ORDER BY {}", parts.join(", "));
        }
        if let Some(s) = self.skip {
            ret = format!("{ret} SKIP {s}");
        }
        if let Some(l) = self.limit {
            ret = format!("{ret} LIMIT {l}");
        }
        lines.push(ret);
        lines.join("\n")
    }
}

fn join(xs: &[CExpr], sep: &str) -> String {
    xs.iter().map(CExpr::render).collect::<Vec<_>>().join(sep)
}

impl Fragment {
    fn render(&self) -> String {
        let kw = |optional: bool| if optional { "OPTIONAL MATCH" } else { "MATCH" };
        let on = |xs: &[CExpr]| {
            if xs.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", join(xs, " AND "))
            }
        };
        let quoted = quote;
        match self {
            Fragment::Node {
                optional,
                var,
                label,
                on: w,
            } => {
                let label = label.as_deref().map_or_default(|l| format!(":{}", quoted(l)));
                format!("{} ({var}{label}){}", kw(*optional), on(w))
            }
            Fragment::Rel {
                optional,
                start,
                rel,
                rel_type,
                undirected,
                end,
                on: w,
            } => {
                let t = rel_type.as_deref().map_or_default(|t| format!(":{}", quoted(t)));
                let arrow = if *undirected { "-" } else { "->" };
                format!("{} ({start})-[{rel}{t}]{arrow}({end}){}", kw(*optional), on(w))
            }
            Fragment::List {
                var,
                label,
                prop,
                index,
            } => {
                let p = format!("{var}.{}", quoted(prop));
                format!(
                    "MATCH ({var}:{}) WHERE {p} IS NOT NULL UNWIND range(0, size({p}) - 1) AS {index}",
                    quoted(label)
                )
            }
            Fragment::BagPattern { text, .. } => format!("MATCH {text}"),
            Fragment::Call {
                body,
                matched,
                imports,
                returns,
                checks,
                distinct,
                ..
            } => render_call(body, matched, imports, returns, checks, *distinct),
            Fragment::DistinctPattern {
                text,
                imports,
                returns,
                ..
            } => {
                let head = if imports.is_empty() {
                    "CALL { ".to_owned()
                } else {
                    format!("CALL {{ WITH {} ", imports.join(", "))
                };
                let ret = if returns.is_empty() {
                    "RETURN DISTINCT true AS `_hit`".to_owned()
                } else {
                    format!("RETURN DISTINCT {}", returns.join(", "))
                };
                format!("{head}MATCH {text} {ret} }}")
            }
        }
    }
}

fn render_call(
    body: &str,
    matched: &[String],
    imports: &[String],
    returns: &[(String, String)],
    checks: &[(String, String)],
    distinct: bool,
) -> String {
    let list = |xs: Vec<String>, sep: &str| xs.join(sep);
    let head = if matched.is_empty() {
        String::new()
    } else {
        format!(
            "MATCH {} ",
            list(matched.iter().map(|v| format!("({v})")).collect(), ", ")
        )
    };
    let with = if imports.is_empty() {
        String::new()
    } else {
        format!("WITH {} ", imports.join(", "))
    };
    let items = if returns.is_empty() {
        "true AS `_hit`".to_owned()
    } else {
        list(returns.iter().map(|(e, v)| format!("{e} AS {v}")).collect(), ", ")
    };
    let tail = if checks.is_empty() {
        String::new()
    } else {
        format!(
            " WITH * WHERE {}",
            list(
                checks.iter().map(|(f, v)| format!("{f} = {v}")).collect(),
                " AND "
            )
        )
    };
    format!(
        "{head}CALL {{ {with}{body} RETURN {}{items} }}{tail}",
        distinct_kw(distinct)
    )
}

fn distinct_kw(d: bool) -> &'static str {
    if d { "DISTINCT " } else { "" }
}

fn int_literal(e: &Expr) -> Option<i64> {
    match e {
        Expr::LiteralExactnumeric { value } => value.0.parse::<i64>().ok(),
        _ => None,
    }
}

/// `(the non-literal side, the integer literal, whether the literal is on the left)`.
fn pair<'e>(l: &'e Expr, r: &'e Expr, int: impl Fn(&Expr) -> Option<i64>) -> Option<(&'e Expr, i64, bool)> {
    match (int(l), int(r)) {
        (None, Some(k)) => Some((l, k, false)),
        (Some(k), None) => Some((r, k, true)),
        _ => None,
    }
}

/// The integer bounds a comparison with a literal puts on an expression: `(expression, lower, upper)`.
fn column_bounds(f: &Expr) -> Vec<(&Expr, Option<i64>, Option<i64>)> {
    let int = int_literal;
    // (x, k, flipped): `x op k`, or `k op x` when flipped.
    let (x, lo, hi) = match f {
        Expr::PredicateEqual { left, right } => match pair(left, right, int) {
            Some((x, k, _)) => (x, Some(k), Some(k)),
            None => return vec![],
        },
        Expr::PredicateLess { left, right } | Expr::PredicateLessequal { left, right } => {
            let strict = i64::from(matches!(f, Expr::PredicateLess { .. }));
            match pair(left, right, int) {
                Some((x, k, false)) => (x, None, Some(k - strict)),
                Some((x, k, true)) => (x, Some(k + strict), None),
                None => return vec![],
            }
        }
        Expr::PredicateGreater { left, right } | Expr::PredicateGreaterequal { left, right } => {
            let strict = i64::from(matches!(f, Expr::PredicateGreater { .. }));
            match pair(left, right, int) {
                Some((x, k, false)) => (x, Some(k + strict), None),
                Some((x, k, true)) => (x, None, Some(k - strict)),
                None => return vec![],
            }
        }
        Expr::PredicateBetween {
            expression,
            left,
            right,
        } => (expression.as_ref(), int(left), int(right)),
        _ => return vec![],
    };
    vec![(x, lo, hi)]
}

/// Union-find over Cypher node variables; the smaller name represents a class.
#[derive(Debug, Default, Clone)]
pub(crate) struct Vars {
    parent: BTreeMap<String, String>,
}

impl Vars {
    /// The representative of `v`'s class; a variable no equality mentions is its own.
    pub(crate) fn find(&self, v: &str) -> String {
        let mut cur = v.to_owned();
        while let Some(p) = self.parent.get(&cur).filter(|p| **p != cur) {
            cur.clone_from(p);
        }
        cur
    }

    fn union(&mut self, a: &str, b: &str) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            let mut pair = [ra, rb];
            pair.sort();
            let [lo, hi] = pair;
            self.parent.insert(hi, lo);
        }
    }

    /// Makes `to` the representative of the class of `v` (a LEFT JOIN keeps the emitted variable).
    fn attach(&mut self, v: &str, to: &str) {
        let root = self.find(v);
        self.parent.insert(root, to.to_owned());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Inner,
    Left,
}

#[derive(Debug, Clone)]
struct Entry<'a> {
    alias: String,
    table: &'a TableMetadata,
    notes: TableNotes,
    side: Side,
    cond: Vec<&'a Expr>,
}

/// The items of a `WITH`: expressions and their names.
type WithItems = Vec<(CExpr, String)>;

/// Two-phase aggregation, when a group key is normalised (S1, S2): grouping on `CASE WHEN x = '' THEN null
/// ELSE x END` evaluates the `CASE` on every row and is about 40 % slower than grouping on `x` (C09). So
/// the first phase groups on the raw values, and the second merges the groups whose keys normalise to
/// the same value (`''` and `null`) over the few partial rows. Only when every aggregate can be merged:
/// `DISTINCT` ones cannot.
fn two_phase(items: &[(CExpr, String)], keys: usize) -> Option<(WithItems, WithItems)> {
    let (key_items, aggs) = items.split_at(keys);
    if !key_items.iter().any(|(k, _)| matches!(k, CExpr::Normalised(..))) {
        return None;
    }
    let r = |n: &str| Box::new(CExpr::Ref(n.to_owned()));
    let (mut first, mut second) = (Vec::new(), Vec::new());
    for (i, (k, name)) in key_items.iter().enumerate() {
        let raw = format!("k{i}");
        let (inner, merged) = match k {
            CExpr::Normalised(n, inner) => ((**inner).clone(), CExpr::Normalised(*n, r(&raw))),
            _ => (k.clone(), CExpr::Ref(raw.clone())),
        };
        first.push((inner, raw));
        second.push((merged, name.clone()));
    }
    for (j, (a, name)) in aggs.iter().enumerate() {
        let (m, n) = (format!("m{j}"), format!("n{j}"));
        let merged = match a {
            CExpr::CountStar | CExpr::Count(false, _) | CExpr::Sum(false, _) => CExpr::Sum(false, r(&m)),
            CExpr::Min(_) => CExpr::Min(r(&m)),
            CExpr::Max(_) => CExpr::Max(r(&m)),
            CExpr::Avg(false, x) => {
                first.push((CExpr::Count(false, x.clone()), n));
                first.push((CExpr::Sum(false, x.clone()), m.clone()));
                second.push((CExpr::AvgOf(r(&m), r(&format!("n{j}"))), name.clone()));
                continue;
            }
            _ => return None,
        };
        first.push((a.clone(), m));
        second.push((merged, name.clone()));
    }
    Some((first, second))
}

/// A literal non-negative integer (`SUBSTR` positions and lengths), or `None`.
fn literal_count(e: &Expr) -> Option<u64> {
    match e {
        Expr::LiteralExactnumeric { value } => value.0.parse().ok(),
        _ => None,
    }
}

/// Compiles `select` over `tables` into one Cypher statement.
///
/// # Errors
///
/// [`CompileError::Unsupported`] when the request needs a fallback plan; [`CompileError::Invalid`] when it
/// is inconsistent with its own metadata.
pub fn compile(select: &Select, tables: &[TableMetadata]) -> Result<CypherPlan, CompileError> {
    Compiler::new(select, tables)?.compile()
}

struct Compiler<'a> {
    select: &'a Select,
    tables: BTreeMap<&'a str, &'a TableMetadata>,
    params: Vec<Param>,
    vars: Vars,
    aliases: Vec<Entry<'a>>,
    prefixes: BTreeMap<String, String>,
    nullable: BTreeSet<String>,
    /// Conditions of inner joins whose right side is itself a join: evaluated like WHERE conjuncts.
    bushy: Vec<&'a Expr>,
    /// Conjuncts that hold on every row: inner ON conditions and WHERE, over non-nullable aliases.
    facts: Vec<&'a Expr>,
    /// Endpoints of LEFT-joined relationships attached to an earlier variable. That variable is bound even
    /// when the optional match fails, while the endpoint's column is then NULL: the column is read through
    /// a guard, and nothing may be attached to it.
    guarded: BTreeSet<String>,
    /// After aggregation: the group keys and aggregates, by the names `WITH` gave them. Every other column
    /// or aggregate is out of scope there.
    refs: Option<Vec<(Expr, String)>>,
    /// Compiling a select-list item that is a bare column: the only place a text-shown non-string column
    /// is allowed (`only_projected`).
    projecting: bool,
}

/// What an expression's values are, as far as the translation of scalar functions needs to know (P6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The NULL literal: fits anywhere.
    Null,
    /// `VARCHAR`/`CHAR`.
    Text,
    /// `DECIMAL(p,0)`: a Neo4j integer.
    Int,
    /// `DOUBLE`.
    Double,
    /// Exact decimals (`DECIMAL(p,s)` with `s > 0`: no Cypher type holds them exactly), booleans, dates,
    /// timestamps: anything Cypher's arithmetic and text functions do not share with Exasol.
    Other,
}

impl Kind {
    fn of(dt: &DataType) -> Kind {
        match dt.kind.as_str() {
            _ if dt.is_text() => Kind::Text,
            "DECIMAL" if dt.scale.unwrap_or(0) == 0 => Kind::Int,
            "DOUBLE" => Kind::Double,
            _ => Kind::Other,
        }
    }

    /// The kind of `a op b` (and of a `CASE` over both): Exasol widens integers to `DOUBLE` as Cypher does.
    fn join(self, other: Kind) -> Kind {
        match (self, other) {
            (Kind::Null, k) | (k, Kind::Null) => k,
            (a, b) if a == b => a,
            (Kind::Int | Kind::Double, Kind::Int | Kind::Double) => Kind::Double,
            _ => Kind::Other,
        }
    }

    /// Integers and doubles, whose arithmetic Cypher does as Exasol does.
    fn numeric(self) -> bool {
        matches!(self, Kind::Null | Kind::Int | Kind::Double)
    }
}

impl<'a> Compiler<'a> {
    fn new(select: &'a Select, tables: &'a [TableMetadata]) -> Result<Self, CompileError> {
        let mut c = Compiler {
            select,
            tables: tables.iter().map(|t| (t.name.as_str(), t)).collect(),
            params: Vec::new(),
            vars: Vars::default(),
            aliases: Vec::new(),
            prefixes: BTreeMap::new(),
            nullable: BTreeSet::new(),
            bushy: Vec::new(),
            facts: Vec::new(),
            guarded: BTreeSet::new(),
            refs: None,
            projecting: false,
        };
        c.flatten(&select.from, Side::Inner, vec![])?;
        let mut taken = BTreeSet::new();
        for (alias, _) in select.from.aliases() {
            let base = alias.to_lowercase();
            let mut prefix = base.clone();
            let mut n = 2;
            while !taken.insert(prefix.clone()) {
                prefix = format!("{base}_{n}");
                n += 1;
            }
            c.prefixes.insert(alias, prefix);
        }
        Ok(c)
    }

    fn flatten(&mut self, node: &'a From, side: Side, cond: Vec<&'a Expr>) -> Result<(), CompileError> {
        match node {
            From::Table { name, alias } => {
                let table = *self
                    .tables
                    .get(name.as_str())
                    .ok_or_else(|| Invalid::Unknown(format!("table {name}")))?;
                let notes = table_notes(table)?;
                let alias = alias.clone().unwrap_or_else(|| name.clone());
                self.aliases.push(Entry {
                    alias,
                    table,
                    notes,
                    side,
                    cond,
                });
                Ok(())
            }
            From::Join {
                join_type,
                left,
                right,
                condition,
            } => {
                self.flatten(left, Side::Inner, vec![])?;
                match (join_type, &**right) {
                    (JoinType::Inner, From::Table { .. }) => {
                        self.flatten(right, Side::Inner, vec![condition])
                    }
                    (JoinType::Inner, _) => {
                        // A bushy inner tree: the outer condition filters the joined rows, like WHERE (it must not
                        // become part of an OPTIONAL MATCH ending the right subtree).
                        self.flatten(right, Side::Inner, vec![])?;
                        self.bushy.push(condition);
                        Ok(())
                    }
                    (JoinType::LeftOuter, From::Table { .. }) => {
                        self.flatten(right, Side::Left, vec![condition])
                    }
                    (JoinType::LeftOuter, _) => {
                        Err(Unsupported("LEFT JOIN with a join on its right side".into()).into())
                    }
                    (j, _) => Err(Unsupported(format!("join type {}", j.sql())).into()),
                }
            }
        }
    }

    // ------------------------------------------------------------------ names and lookups

    fn var(&self, alias: &str, local: &str) -> String {
        // Every alias of the request has a prefix (callers look the alias up first).
        let prefix = self.prefixes.get(alias).map_or(alias, String::as_str);
        variable(&format!("{prefix}_{local}"))
    }

    fn entry(&self, alias: &str) -> Result<&Entry<'a>, CompileError> {
        self.aliases
            .iter()
            .find(|e| e.alias == alias)
            .ok_or_else(|| Invalid::Unknown(format!("alias {alias}")).into())
    }

    fn column_info(&self, alias: &str, name: &str) -> Result<(ColumnNotes, &'a DataType), CompileError> {
        self.column_entry(alias, name).map(|(_, notes, dt)| (notes, dt))
    }

    /// The alias's entry, and the column's notes and type.
    fn column_entry(
        &self,
        alias: &str,
        name: &str,
    ) -> Result<(&Entry<'a>, ColumnNotes, &'a DataType), CompileError> {
        let entry = self.entry(alias)?;
        let t = entry.table;
        let c = t
            .columns
            .iter()
            .find(|c| c.name == name)
            .ok_or_else(|| Invalid::Unknown(format!("column {}.{name}", t.name)))?;
        Ok((entry, column_notes(&t.name, c)?, &c.data_type))
    }

    fn resolve(&self, v: &str) -> String {
        self.vars.find(v)
    }

    fn id_var(&self, e: &Expr) -> Result<Option<String>, CompileError> {
        let Expr::Column { name, .. } = e else {
            return Ok(None);
        };
        let alias = e.alias().unwrap_or_default();
        Ok(match self.column_info(alias, name)?.0 {
            ColumnNotes::Id { var } => Some(self.var(alias, &var)),
            _ => None,
        })
    }

    fn id_equality(&self, c: &Expr) -> Result<Option<(String, String)>, CompileError> {
        let Expr::PredicateEqual { left, right } = c else {
            return Ok(None);
        };
        Ok(match (self.id_var(left)?, self.id_var(right)?) {
            (Some(a), Some(b)) => Some((a, b)),
            _ => None,
        })
    }

    /// Pattern text with the pattern's own variables renamed to the alias's (unified) variables.
    fn rename(&self, alias: &str, pattern: &str, text: &str) -> String {
        rename_vars(text, &local_vars(pattern), |v| self.resolve(&self.var(alias, v)))
    }

    // ------------------------------------------------------------------ expressions

    fn param(&mut self, p: Param) -> CExpr {
        CExpr::Param(self.param_index(p))
    }

    fn param_index(&mut self, p: Param) -> usize {
        self.params.push(p);
        self.params.len() - 1
    }

    fn column(&mut self, alias: &str, name: &str) -> Result<CExpr, CompileError> {
        let (entry, notes, dt) = self.column_entry(alias, name)?;
        let raw = match notes {
            ColumnNotes::Id { var } => {
                let own = self.var(alias, &var);
                let id = CExpr::ElementId(self.resolve(&own));
                // A LEFT JOIN's relationship may share a start/end variable bound earlier: that variable is not
                // null when the optional match fails, so the column is guarded by the relationship variable.
                if self.guarded.contains(&own) {
                    return Ok(CExpr::Guard {
                        witness: self.var(alias, "r"),
                        value: Box::new(id),
                    });
                }
                return Ok(id);
            }
            ColumnNotes::Relid { var } => return Ok(CExpr::ElementId(self.var(alias, &var))),
            ColumnNotes::Prop { var, prop, text } => {
                self.only_projected(alias, name, text, dt)?;
                escape_identifier(&prop)?;
                CExpr::Prop {
                    var: self.resolve(&self.var(alias, &var)),
                    prop,
                }
            }
            ColumnNotes::Ordinal { var } => return Ok(CExpr::Ordinal(self.var(alias, &var))),
            // Never '' (labels as text have brackets; a type is not empty): no normalisation.
            ColumnNotes::Labels { var } => return Ok(CExpr::Labels(self.resolve(&self.var(alias, &var)))),
            ColumnNotes::RelType { var } => return Ok(CExpr::RelType(self.var(alias, &var))),
            ColumnNotes::Item {
                var,
                prop,
                index,
                text,
            } => {
                self.only_projected(alias, name, text, dt)?;
                escape_identifier(&prop)?;
                CExpr::Item {
                    var: self.resolve(&self.var(alias, &var)),
                    prop,
                    index: self.var(alias, &index),
                }
            }
            ColumnNotes::Expr { .. } if matches!(entry.notes, TableNotes::Call { .. }) => {
                CExpr::Ref(self.var(alias, &format!("#{name}")))
            }
            ColumnNotes::Expr { expr } => {
                let TableNotes::Pattern { pattern, .. } = &entry.notes else {
                    return Err(Invalid::Notes(format!(
                        "{alias}.{name}: an expression column outside a pattern table"
                    ))
                    .into());
                };
                CExpr::PatternExpr {
                    alias: alias.to_owned(),
                    column: name.to_owned(),
                    text: self.rename(alias, pattern, &expr),
                }
            }
        };
        Ok(match normalise_for(dt) {
            Some(n) => CExpr::Normalised(n, Box::new(raw)),
            None => raw,
        })
    }

    /// A column the scan shows as text but whose Neo4j values are not strings is only projected (P3-01):
    /// Cypher would compare, order, group or aggregate the native values, not the text Exasol sees.
    fn only_projected(&self, alias: &str, name: &str, text: bool, dt: &DataType) -> Result<(), CompileError> {
        if text && dt.is_text() && !self.projecting {
            return Err(Unsupported(format!(
                "{alias}.{name} is a list or mixed-type property shown as text; Exasol evaluates expressions on it"
            ))
            .into());
        }
        Ok(())
    }

    fn expr(&mut self, e: &Expr) -> Result<CExpr, CompileError> {
        if let Some(refs) = &self.refs {
            if let Some((_, n)) = refs.iter().find(|(k, _)| k == e) {
                return Ok(CExpr::Ref(n.clone()));
            }
            if matches!(e, Expr::Column { .. } | Expr::FunctionAggregate { .. }) {
                return Err(Unsupported("expression after aggregation".into()).into());
            }
        }
        let b = Box::new;
        Ok(match e {
            Expr::Column { name, .. } => self.column(e.alias().unwrap_or_default(), name)?,
            Expr::LiteralNull => CExpr::Null,
            Expr::LiteralBool { value } => CExpr::Bool(value.0),
            Expr::LiteralString { value } => self.param(Param::Str(value.clone())),
            Expr::LiteralExactnumeric { value } => self.param(Param::Num(value.0.clone())),
            Expr::LiteralDouble { value } => self.param(Param::Double(value.0.clone())),
            Expr::PredicateAnd { expressions } => CExpr::And(self.exprs(expressions)?),
            Expr::PredicateOr { expressions } => CExpr::Or(self.exprs(expressions)?),
            Expr::PredicateNot { expression } => CExpr::Not(b(self.expr(expression)?)),
            Expr::PredicateEqual { left, right } => self.cmp(CmpOp::Eq, left, right)?,
            Expr::PredicateNotequal { left, right } => self.cmp(CmpOp::Ne, left, right)?,
            Expr::PredicateLess { left, right } => self.cmp(CmpOp::Lt, left, right)?,
            Expr::PredicateLessequal { left, right } => self.cmp(CmpOp::Le, left, right)?,
            Expr::PredicateGreater { left, right } => self.cmp(CmpOp::Gt, left, right)?,
            Expr::PredicateGreaterequal { left, right } => self.cmp(CmpOp::Ge, left, right)?,
            Expr::PredicateIsNull { expression } => CExpr::IsNull(b(self.expr(expression)?)),
            Expr::PredicateIsNotNull { expression } => CExpr::IsNotNull(b(self.expr(expression)?)),
            Expr::PredicateBetween {
                expression,
                left,
                right,
            } => {
                let x = self.expr(expression)?;
                let lo = self.expr(left)?;
                CExpr::Between {
                    x: b(x),
                    lo: b(lo),
                    hi: b(self.expr(right)?),
                }
            }
            Expr::PredicateInConstlist {
                expression,
                arguments,
            } => {
                // S5: Exasol ignores NULL members (7 IN (NULL, 40) is FALSE), Cypher would answer NULL.
                let members: Vec<Expr> = arguments
                    .iter()
                    .filter(|a| !matches!(a, Expr::LiteralNull))
                    .cloned()
                    .collect();
                let items = self.exprs(&members)?;
                CExpr::In(b(self.expr(expression)?), items)
            }
            Expr::PredicateLike {
                expression,
                pattern,
                escape_char,
            } => {
                let Expr::LiteralString { value } = &**pattern else {
                    return Err(Unsupported("LIKE with a non-literal pattern".into()).into());
                };
                let regex = match escape_char.as_deref() {
                    None => Some(like_to_regex(value)),
                    Some(Expr::LiteralString { value: esc }) => match esc.chars().collect::<Vec<_>>()[..] {
                        [c] => like_escape_to_regex(value, c),
                        _ => None,
                    },
                    Some(_) => None,
                };
                let regex = regex.ok_or_else(|| Unsupported("LIKE with an escape Exasol rejects".into()))?;
                let x = self.expr(expression)?;
                CExpr::Regex(b(x), self.param_index(Param::Str(regex)))
            }
            Expr::FunctionAggregate {
                name,
                distinct,
                arguments,
            } => self.aggregate(name, distinct.unwrap_or(false), arguments.as_deref())?,
            Expr::FunctionScalar { name, arguments } => self.scalar(name, arguments)?,
            Expr::FunctionScalarCase {
                arguments,
                basis,
                results,
                ..
            } => self.case(e, arguments, basis.as_deref(), results)?,
        })
    }

    /// The kind of an expression's values.
    fn kind(&self, e: &Expr) -> Result<Kind, CompileError> {
        Ok(match e {
            Expr::Column { name, .. } => Kind::of(self.column_info(e.alias().unwrap_or_default(), name)?.1),
            Expr::LiteralNull => Kind::Null,
            Expr::LiteralString { .. } => Kind::Text,
            Expr::LiteralExactnumeric { value } if value.0.contains(['.', 'e', 'E']) => Kind::Other,
            Expr::LiteralExactnumeric { .. } => Kind::Int,
            Expr::LiteralDouble { .. } => Kind::Double,
            Expr::FunctionAggregate { name, arguments, .. } => {
                match (name.to_ascii_uppercase().as_str(), arguments.as_deref()) {
                    ("COUNT", _) => Kind::Int,
                    ("AVG", _) => Kind::Double,
                    // MIN, MAX and SUM: the kind of their one argument.
                    (_, args) => self
                        .kinds(args.unwrap_or_default())?
                        .into_iter()
                        .fold(Kind::Null, Kind::join),
                }
            }
            Expr::FunctionScalar { name, arguments } => match name.as_str() {
                "LOWER" | "UPPER" | "SUBSTR" | "CONCAT" => Kind::Text,
                "FLOAT_DIV" => Kind::Double,
                "ADD" | "SUB" | "MULT" | "NEG" => arguments
                    .iter()
                    .try_fold(Kind::Null, |k, a| Ok::<_, CompileError>(k.join(self.kind(a)?)))?,
                _ => Kind::Other,
            },
            Expr::FunctionScalarCase { results, .. } => results
                .iter()
                .try_fold(Kind::Null, |k, a| Ok::<_, CompileError>(k.join(self.kind(a)?)))?,
            _ => Kind::Other,
        })
    }

    fn kinds(&self, args: &[Expr]) -> Result<Vec<Kind>, CompileError> {
        args.iter().map(|a| self.kind(a)).collect()
    }

    /// A scalar function with Exasol's semantics, or `Unsupported` where Cypher's would differ.
    fn scalar(&mut self, name: &str, args: &[Expr]) -> Result<CExpr, CompileError> {
        let b = Box::new;
        let kinds = self.kinds(args)?;
        let text = kinds.iter().all(|k| matches!(k, Kind::Null | Kind::Text));
        let numeric = kinds.iter().all(|k| k.numeric());
        Ok(match (name, args) {
            // Case mapping: Neo4j maps the whole string with Java's full Unicode rules, Exasol character by
            // character; they differ for a few characters only (S13, documented).
            ("LOWER" | "UPPER", [x]) if text => {
                let f = if name == "LOWER" { "toLower" } else { "toUpper" };
                CExpr::Func(f, vec![self.expr(x)?])
            }
            // Exasol counts from 1 (0 counts as 1); Neo4j from 0. Both count code points. Past the end is ''
            // in Neo4j and NULL in Exasol, so the result is normalised (S1). Only literal, non-negative
            // integers: Exasol's negative positions count from the end, and Neo4j refuses negative lengths.
            ("SUBSTR", [x, rest @ ..])
                if matches!(kinds.first(), Some(Kind::Null | Kind::Text)) && matches!(rest.len(), 1 | 2) =>
            {
                let mut nums = Vec::new();
                for r in rest {
                    nums.push(literal_count(r).ok_or_else(|| {
                        Unsupported(
                            "SUBSTR with a position or length that is not a non-negative integer".into(),
                        )
                    })?);
                }
                let mut fargs = vec![self.expr(x)?];
                for (i, n) in nums.into_iter().enumerate() {
                    let n = if i == 0 { n.saturating_sub(1) } else { n };
                    fargs.push(self.param(Param::Num(n.to_string())));
                }
                CExpr::Normalised(Normalise::EmptyStringIsNull, b(CExpr::Func("substring", fargs)))
            }
            // Exasol's concatenation skips NULLs (`'a' || NULL` is 'a'), and all NULLs is NULL (S1).
            ("CONCAT", [first, rest @ ..]) if text => {
                let part = |c: &mut Self, x: &Expr| -> Result<CExpr, CompileError> {
                    Ok(CExpr::Func("coalesce", vec![c.expr(x)?, CExpr::EmptyString]))
                };
                let mut acc = part(self, first)?;
                for x in rest {
                    acc = CExpr::Arith(ArithOp::Add, b(acc), b(part(self, x)?));
                }
                CExpr::Normalised(Normalise::EmptyStringIsNull, b(acc))
            }
            // Integer arithmetic stays integer in both; an overflow of 64 bits fails in Neo4j, where Exasol
            // widens (a loud error, never a wrong value).
            ("ADD" | "SUB" | "MULT", [l, r]) if numeric => {
                let op = match name {
                    "ADD" => ArithOp::Add,
                    "SUB" => ArithOp::Sub,
                    _ => ArithOp::Mul,
                };
                let l = self.expr(l)?;
                CExpr::Arith(op, b(l), b(self.expr(r)?))
            }
            // Exasol divides integers exactly into a DECIMAL whose scale depends on the operands; Cypher
            // divides them as integers. Only a division with a DOUBLE operand is the same in both.
            ("FLOAT_DIV", [l, r]) if numeric && kinds.contains(&Kind::Double) => {
                let l = self.expr(l)?;
                CExpr::Arith(ArithOp::Div, b(l), b(self.expr(r)?))
            }
            ("NEG", [x]) if numeric => CExpr::Neg(b(self.expr(x)?)),
            _ => return Err(Unsupported(format!("function {name} with these arguments")).into()),
        })
    }

    /// `CASE`: a simple `CASE basis WHEN v` compares with `=`, so a NULL basis matches nothing, as in Exasol.
    fn case(
        &mut self,
        whole: &Expr,
        arguments: &[Expr],
        basis: Option<&Expr>,
        results: &[Expr],
    ) -> Result<CExpr, CompileError> {
        if results.len() != arguments.len() && results.len() != arguments.len() + 1 {
            return Err(Invalid::Request("CASE with a result count that fits no arm count".into()).into());
        }
        // A text result may be '' (a literal, or a value of another type's text): Exasol's '' is NULL (S1).
        let text = self.kind(whole)? == Kind::Text;
        let basis = basis.map(|x| self.expr(x)).transpose()?;
        let mut arms = Vec::new();
        for (a, r) in arguments.iter().zip(results) {
            let cond = self.expr(a)?;
            let cond = match &basis {
                Some(x) => CExpr::Cmp(CmpOp::Eq, Box::new(x.clone()), Box::new(cond)),
                None => cond,
            };
            arms.push((cond, self.expr(r)?));
        }
        let otherwise = results
            .get(arguments.len())
            .map(|r| self.expr(r).map(Box::new))
            .transpose()?;
        let case = CExpr::Case { arms, otherwise };
        Ok(if text {
            CExpr::Normalised(Normalise::EmptyStringIsNull, Box::new(case))
        } else {
            case
        })
    }

    fn exprs(&mut self, es: &[Expr]) -> Result<Vec<CExpr>, CompileError> {
        es.iter().map(|e| self.expr(e)).collect()
    }

    fn cmp(&mut self, op: CmpOp, l: &Expr, r: &Expr) -> Result<CExpr, CompileError> {
        let l = self.expr(l)?;
        Ok(CExpr::Cmp(op, Box::new(l), Box::new(self.expr(r)?)))
    }

    fn aggregate(
        &mut self,
        name: &str,
        distinct: bool,
        args: Option<&[Expr]>,
    ) -> Result<CExpr, CompileError> {
        let name = name.to_ascii_uppercase();
        let args = args.unwrap_or_default();
        if name == "COUNT" && args.is_empty() {
            return Ok(CExpr::CountStar);
        }
        let [arg] = args else {
            return Err(Unsupported(format!("aggregate {name} with {} arguments", args.len())).into());
        };
        if name == "AVG" && !self.kind(arg)?.numeric() {
            return Err(Unsupported("AVG of a value that is neither an integer nor a DOUBLE".into()).into());
        }
        let x = Box::new(self.expr(arg)?);
        Ok(match name.as_str() {
            "COUNT" => CExpr::Count(distinct, x),
            "SUM" => CExpr::Sum(distinct, x),
            "MIN" => CExpr::Min(x),
            "MAX" => CExpr::Max(x),
            "AVG" => CExpr::Avg(distinct, x),
            _ => return Err(Unsupported(format!("aggregate {name}")).into()),
        })
    }

    fn result_type(&self, e: &Expr) -> Result<DataType, CompileError> {
        match e {
            Expr::Column { name, .. } => Ok(self.column_info(e.alias().unwrap_or_default(), name)?.1.clone()),
            Expr::FunctionAggregate { name, arguments, .. } => {
                let name = name.to_ascii_uppercase();
                if name == "COUNT" {
                    return Ok(count_type());
                }
                let arg = arguments
                    .as_deref()
                    .and_then(<[Expr]>::first)
                    .ok_or_else(|| Unsupported(format!("{name} without argument")))?;
                if name == "AVG" {
                    return Ok(avg_type());
                }
                let t = self.result_type(arg)?;
                Ok(if name == "SUM" { sum_type(&t) } else { t })
            }
            Expr::PredicateAnd { .. }
            | Expr::PredicateOr { .. }
            | Expr::PredicateNot { .. }
            | Expr::PredicateEqual { .. }
            | Expr::PredicateNotequal { .. }
            | Expr::PredicateLess { .. }
            | Expr::PredicateLessequal { .. }
            | Expr::PredicateGreater { .. }
            | Expr::PredicateGreaterequal { .. }
            | Expr::PredicateIsNull { .. }
            | Expr::PredicateIsNotNull { .. }
            | Expr::PredicateBetween { .. }
            | Expr::PredicateInConstlist { .. }
            | Expr::PredicateLike { .. } => Ok(DataType::simple("BOOLEAN")),
            // Literals and scalar functions: the type Exasol gives in `selectListDataTypes`.
            _ => Err(Unsupported("a select-list expression without a type".into()).into()),
        }
    }

    // ------------------------------------------------------------------ clauses

    #[allow(clippy::too_many_lines)] // one arm per table kind
    fn fragment(
        &self,
        e: &Entry<'a>,
        bound: &BTreeSet<String>,
        on: Vec<CExpr>,
    ) -> Result<(Fragment, BTreeSet<String>), CompileError> {
        let optional = e.side == Side::Left;
        let alias = &e.alias;
        Ok(match &e.notes {
            TableNotes::Node { .. } | TableNotes::AnyNode => {
                let label = match &e.notes {
                    TableNotes::Node { label } => Some(label.clone()),
                    _ => None,
                };
                if let Some(l) = &label {
                    escape_identifier(l)?;
                }
                let var = self.vars.find(&self.var(alias, "n"));
                (
                    Fragment::Node {
                        optional,
                        var: var.clone(),
                        label,
                        on,
                    },
                    BTreeSet::from([var]),
                )
            }
            TableNotes::List { label, prop } => {
                if optional {
                    return Err(Unsupported("LEFT JOIN to a list table".into()).into());
                }
                escape_identifier(label)?;
                escape_identifier(prop)?;
                let var = self.vars.find(&self.var(alias, "n"));
                let index = self.var(alias, "i");
                (
                    Fragment::List {
                        var: var.clone(),
                        label: label.clone(),
                        prop: prop.clone(),
                        index: index.clone(),
                    },
                    BTreeSet::from([var, index]),
                )
            }
            TableNotes::Rel { .. } | TableNotes::AnyRel => {
                let (rel_type, undirected) = match &e.notes {
                    TableNotes::Rel { rel_type, undirected } => (Some(rel_type.clone()), *undirected),
                    _ => (None, false),
                };
                if let Some(t) = &rel_type {
                    escape_identifier(t)?;
                }
                let start = self.vars.find(&self.var(alias, "s"));
                let end = self.vars.find(&self.var(alias, "e"));
                let out = BTreeSet::from([start.clone(), end.clone()]);
                (
                    Fragment::Rel {
                        optional,
                        start,
                        rel: self.var(alias, "r"),
                        rel_type,
                        undirected,
                        end,
                        on,
                    },
                    out,
                )
            }
            TableNotes::Call {
                call,
                inputs,
                distinct,
            } => {
                if optional {
                    return Err(Unsupported("LEFT JOIN to a procedure table".into()).into());
                }
                self.call_fragment(e, call, inputs, *distinct, bound)?
            }
            TableNotes::Pattern {
                pattern,
                condition,
                distinct,
            } => {
                if optional {
                    return Err(Unsupported("LEFT JOIN to a pattern table".into()).into());
                }
                let bounded = self.bounded(e, pattern).unwrap_or_else(|| pattern.clone());
                let mut text = self.rename(alias, pattern, &bounded);
                if let Some(w) = condition.as_deref().filter(|w| !w.is_empty()) {
                    text = format!("{text} WHERE {}", self.rename(alias, pattern, w));
                }
                let notes: Vec<ColumnNotes> = e
                    .table
                    .columns
                    .iter()
                    .map(|c| column_notes(&e.table.name, c))
                    .collect::<Result<_, _>>()?;
                let has_expr = notes.iter().any(|n| matches!(n, ColumnNotes::Expr { .. }));
                // A set pattern returns only its exposed node variables: a hidden node variable would turn
                // one (src, dst) pair into one row per intermediate node.
                let locals: BTreeSet<String> = if *distinct {
                    notes
                        .into_iter()
                        .filter_map(|n| {
                            if let ColumnNotes::Id { var } = n {
                                Some(var)
                            } else {
                                None
                            }
                        })
                        .collect()
                } else {
                    pattern_vars(pattern)
                };
                let vars: Vec<(String, String)> = locals
                    .into_iter()
                    .map(|v| {
                        let r = self.vars.find(&self.var(alias, &v));
                        (v, r)
                    })
                    .collect();
                let out: BTreeSet<String> = vars.iter().map(|(_, r)| r.clone()).collect();
                // The catalog refuses such a pattern (parse_patterns): notes that say so contradict the columns,
                // and no strategy could read the table.
                if *distinct && has_expr {
                    return Err(Invalid::Notes(format!(
                        "{}: a distinct pattern table exposes only node ID columns",
                        e.table.name
                    ))
                    .into());
                }
                let fragment = if *distinct {
                    Fragment::DistinctPattern {
                        text,
                        vars,
                        imports: out.intersection(bound).cloned().collect(),
                        returns: out.difference(bound).cloned().collect(),
                    }
                } else {
                    Fragment::BagPattern { text, vars }
                };
                (fragment, out)
            }
        })
    }

    /// The pattern with its variable-length relationship bounded by the facts on its `length(path) ± c`
    /// columns (`HOPS <= 3`), or `None`.
    fn bounded(&self, e: &Entry<'a>, pattern: &str) -> Option<String> {
        let path = path_var(pattern)?;
        let offsets: BTreeMap<&str, i64> = e
            .table
            .columns
            .iter()
            .filter_map(|c| match column_notes(&e.table.name, c) {
                Ok(ColumnNotes::Expr { expr }) => length_offset(&expr, path).map(|o| (c.name.as_str(), o)),
                _ => None,
            })
            .collect();
        let (mut min, mut max): (Option<i64>, Option<i64>) = (None, None);
        for (column, lower, upper) in self.facts.iter().flat_map(|f| column_bounds(f)) {
            let Expr::Column { name, .. } = column else {
                continue;
            };
            let Some(offset) = offsets
                .get(name.as_str())
                .filter(|_| column.alias() == Some(e.alias.as_str()))
            else {
                continue;
            };
            if let Some(l) = lower {
                min = Some(min.map_or(l - offset, |m| m.max(l - offset)));
            }
            if let Some(u) = upper {
                max = Some(max.map_or(u - offset, |m| m.min(u - offset)));
            }
        }
        if min.is_none() && max.is_none() {
            return None;
        }
        bound_length(pattern, path, min, max)
    }

    /// A procedure table: inputs imported (matched first when unbound), output nodes returned into their
    /// variables (or into fresh ones checked against an earlier binding), expression columns returned into
    /// `<alias>_#<COLUMN>`.
    fn call_fragment(
        &self,
        e: &Entry<'a>,
        call: &str,
        inputs: &[String],
        distinct: bool,
        bound: &BTreeSet<String>,
    ) -> Result<(Fragment, BTreeSet<String>), CompileError> {
        let alias = e.alias.as_str();
        let target = |v: &str| self.vars.find(&self.var(alias, v));
        let locals: BTreeSet<String> = inputs.iter().cloned().collect();
        let rename = |text: &str| rename_vars(text, &locals, |v| target(v));
        let mut now: BTreeSet<String> = bound.clone();
        let mut matched = Vec::new();
        let mut nodes: Vec<(String, String)> = Vec::new();
        for v in &locals {
            let t = target(v);
            if now.insert(t.clone()) {
                matched.push(t.clone());
            }
            nodes.push((v.clone(), t));
        }
        let imports: BTreeSet<String> = nodes.iter().map(|(_, t)| t.clone()).collect();
        let (mut returns, mut checks, mut columns) = (Vec::new(), Vec::new(), Vec::new());
        for c in &e.table.columns {
            match column_notes(&e.table.name, c)? {
                ColumnNotes::Id { var } if locals.contains(&var) => {}
                ColumnNotes::Id { var } => {
                    let t = target(&var);
                    if now.insert(t.clone()) {
                        returns.push((var.clone(), t.clone()));
                    } else {
                        let fresh = self.var(alias, &format!("{var}#"));
                        returns.push((var.clone(), fresh.clone()));
                        checks.push((fresh, t.clone()));
                    }
                    nodes.push((var, t));
                }
                ColumnNotes::Expr { expr } => {
                    let v = self.var(alias, &format!("#{}", c.name));
                    returns.push((rename(&expr), v.clone()));
                    columns.push((c.name.clone(), v));
                }
                _ => {
                    return Err(Invalid::Notes(format!(
                        "{}: a procedure table has node ID and expression columns only",
                        e.table.name
                    ))
                    .into());
                }
            }
        }
        let out: BTreeSet<String> = nodes.iter().map(|(_, t)| t.clone()).collect();
        let fragment = Fragment::Call {
            body: rename(call),
            matched,
            imports: imports.into_iter().collect(),
            returns,
            checks,
            distinct,
            nodes,
            columns,
        };
        Ok((fragment, out))
    }

    fn compile(mut self) -> Result<CypherPlan, CompileError> {
        if self.aliases.iter().all(|e| e.side == Side::Inner) {
            // Inner joins commute: nodes and relationships first, so a pattern starts from bound, filtered nodes.
            // A procedure table without inputs comes before them: its call does not depend on any row, so
            // inside a node's scope it would run once per node (P6-01: 45 s for 140 suppliers, against 0.5 s
            // for one run). Run first, it binds its output nodes, and their node tables only check the label.
            self.aliases.sort_by_key(|e| match &e.notes {
                TableNotes::Call { inputs, .. } if inputs.is_empty() => 0,
                TableNotes::Node { .. } | TableNotes::AnyNode => 1,
                TableNotes::Rel { .. } | TableNotes::AnyRel => 2,
                TableNotes::List { .. } | TableNotes::Pattern { .. } | TableNotes::Call { .. } => 3,
            });
        }
        self.nullable = self
            .aliases
            .iter()
            .filter(|e| e.side == Side::Left)
            .map(|e| e.alias.clone())
            .collect();
        let residual = self.unify()?;
        self.defer_pattern_endpoints(&residual);
        let clauses = self.place(residual)?;
        self.finish(clauses)
    }

    /// In an all-inner join, a node table that only names a pattern table's endpoint (nothing but the unified ID
    /// equality refers to it) is matched after the pattern when another node table is joined to the same
    /// pattern. The pattern then binds the node by expanding from the other end, and the node's `MATCH` only
    /// checks the label. Matched first, every node of the label would be paired with the other end and the
    /// pattern checked once per pair (P7: 1.4 s for 39 rows on 200k units). A node table with a filter of its
    /// own stays first, so the pattern starts from it (lessons 9 and 10); so does the only node table joined to
    /// a pattern, which anchors it.
    fn defer_pattern_endpoints(&mut self, residual: &[&'a Expr]) {
        if self.aliases.iter().any(|e| e.side != Side::Inner) {
            return;
        }
        let referenced: BTreeSet<String> = residual.iter().flat_map(|c| c.aliases()).collect();
        let node_var = |e: &Entry| {
            matches!(e.notes, TableNotes::Node { .. } | TableNotes::AnyNode)
                .then(|| self.vars.find(&self.var(&e.alias, "n")))
        };
        let mut deferred: BTreeSet<String> = BTreeSet::new();
        for p in &self.aliases {
            let TableNotes::Pattern { pattern, .. } = &p.notes else {
                continue;
            };
            let ends: BTreeSet<String> = pattern_vars(pattern)
                .iter()
                .map(|v| self.vars.find(&self.var(&p.alias, v)))
                .collect();
            let joined: Vec<&Entry> = self
                .aliases
                .iter()
                .filter(|e| node_var(e).is_some_and(|v| ends.contains(&v)))
                .collect();
            if joined.len() > 1 {
                deferred.extend(
                    joined
                        .into_iter()
                        .filter(|e| !referenced.contains(&e.alias))
                        .map(|e| e.alias.clone()),
                );
            }
        }
        let (later, first): (Vec<_>, Vec<_>) = std::mem::take(&mut self.aliases)
            .into_iter()
            .partition(|e| deferred.contains(&e.alias));
        self.aliases = first.into_iter().chain(later).collect();
    }

    /// ID equalities that hold on non-nullable rows (inner ON conditions and WHERE) become shared variables.
    fn unify(&mut self) -> Result<Vec<&'a Expr>, CompileError> {
        let mut candidates: Vec<&'a Expr> = Vec::new();
        for e in &self.aliases {
            if e.side == Side::Inner {
                candidates.extend(e.cond.iter().flat_map(|c| Expr::conjuncts(Some(c))));
            }
        }
        candidates.extend(self.bushy.iter().flat_map(|c| Expr::conjuncts(Some(c))));
        candidates.extend(Expr::conjuncts(self.select.filter.as_ref()));
        let mut residual = Vec::new();
        self.facts = candidates
            .iter()
            .copied()
            .filter(|c| c.aliases().is_disjoint(&self.nullable))
            .collect();
        for c in candidates {
            match self.id_equality(c)? {
                Some((a, b)) if c.aliases().is_disjoint(&self.nullable) => self.vars.union(&a, &b),
                _ => residual.push(c),
            }
        }
        Ok(residual)
    }

    /// The table clauses, each followed by the filter conjuncts that just became evaluable.
    fn place(&mut self, residual: Vec<&'a Expr>) -> Result<Vec<Clause>, CompileError> {
        let mut pending: Vec<(&'a Expr, BTreeSet<String>)> =
            residual.into_iter().map(|c| (c, c.aliases())).collect();
        let mut emitted: BTreeSet<String> = BTreeSet::new();
        let mut bound: BTreeSet<String> = BTreeSet::new();
        let mut clauses = Vec::new();
        for e in self.aliases.clone() {
            let on = if e.side == Side::Left {
                self.left_on(&e)?
            } else {
                Vec::new()
            };
            let (fragment, out) = self.fragment(&e, &bound, on)?;
            clauses.push(Clause::Match {
                alias: e.alias.clone(),
                table: e.table.name.clone(),
                fragment,
            });
            bound.extend(out);
            emitted.insert(e.alias.clone());
            let (ready, rest): (Vec<_>, Vec<_>) = pending
                .into_iter()
                .partition(|(_, need)| need.is_subset(&emitted));
            pending = rest;
            if !ready.is_empty() {
                let xs = ready
                    .into_iter()
                    .map(|(c, _)| self.expr(c))
                    .collect::<Result<Vec<_>, _>>()?;
                clauses.push(Clause::Filter(xs));
            }
        }
        Ok(clauses)
    }

    /// A LEFT JOIN's ON condition: an ID equality to an already-bound variable joins the variables (keeping
    /// the bound one as representative); everything else filters the optional match.
    fn left_on(&mut self, e: &Entry<'a>) -> Result<Vec<CExpr>, CompileError> {
        let mine: BTreeSet<String> = ["n", "s", "e"].iter().map(|l| self.var(&e.alias, l)).collect();
        let mut rest = Vec::new();
        for c in e.cond.iter().flat_map(|c| Expr::conjuncts(Some(c))) {
            // Only a relationship shares the bound variable: its own relationship variable shows whether the
            // optional match succeeded. A node table keeps its own variable and the equality as a filter
            // (`elementId(b) = elementId(a)`, an element-ID seek), so a failed match makes it null.
            if let Some((a, b)) = self.id_equality(c)?
                && matches!(e.notes, TableNotes::Rel { .. })
                && mine.contains(&a) != mine.contains(&b)
            {
                // The other side belongs to an alias joined earlier, so its variable is bound. An endpoint is
                // attached once: a second equality on it stays a filter (attaching it again would merge the two
                // earlier variables, which a LEFT JOIN does not make equal). Nor is it attached to a guarded
                // endpoint, which is NULL when its own optional match failed although its variable is bound.
                let (own, other) = if mine.contains(&a) { (a, b) } else { (b, a) };
                if self.vars.find(&own) == own && !self.guarded.contains(&other) {
                    let root = self.vars.find(&other);
                    self.vars.attach(&own, &root);
                    self.guarded.insert(own);
                    continue;
                }
            }
            rest.push(c);
        }
        rest.into_iter().map(|c| self.expr(c)).collect()
    }

    /// The select list without aggregation. A bare column is projected as it is, which a text-shown
    /// non-string column allows (`only_projected`).
    fn projection(&mut self, select: &[Expr]) -> Result<Vec<CExpr>, CompileError> {
        select
            .iter()
            .map(|x| {
                self.projecting = matches!(x, Expr::Column { .. });
                let c = self.expr(x);
                self.projecting = false;
                c
            })
            .collect()
    }

    /// Projection, aggregation, ordering and limit.
    fn finish(mut self, mut clauses: Vec<Clause>) -> Result<CypherPlan, CompileError> {
        let select: Vec<Expr> = match &self.select.select_list {
            Some(list) => list.clone(),
            // `SELECT *` lists columns in FROM order, not in the (reordered) match order.
            None => self
                .select
                .from
                .aliases()
                .into_iter()
                .filter_map(|(alias, _)| self.aliases.iter().find(|e| e.alias == alias))
                .flat_map(|e| {
                    e.table
                        .columns
                        .iter()
                        .map(|c| Expr::column(&e.alias, &e.table.name, &c.name))
                })
                .collect(),
        };
        let given = self.select.select_list_data_types.as_deref().unwrap_or_default();
        let emits = if select.is_empty() {
            vec![DataType::simple("BOOLEAN")]
        } else {
            select
                .iter()
                .enumerate()
                .map(|(i, x)| match self.result_type(x) {
                    Err(CompileError::Unsupported(u)) => given.get(i).cloned().ok_or(u.into()),
                    t => t,
                })
                .collect::<Result<_, _>>()?
        };
        let order_by = self.select.order_by.clone().unwrap_or_default();
        let group_by = self.select.group_by.clone().unwrap_or_default();
        let aggregating = self.select.aggregation_type.is_some()
            || !group_by.is_empty()
            || select.iter().any(Expr::has_aggregate);
        let (mut projection, keys) = if aggregating {
            let mut items = Vec::new();
            let mut refs: Vec<(&Expr, String)> = Vec::new();
            for (i, k) in group_by.iter().enumerate() {
                items.push((self.expr(k)?, format!("g{i}")));
                refs.push((k, format!("g{i}")));
            }
            let mut aggs = Vec::new();
            for x in select
                .iter()
                .chain(order_by.iter().map(|o| &o.expression))
                .chain(self.select.having.iter())
            {
                x.collect_aggregates(&mut aggs);
            }
            // Aggregates are numbered by position, after the group keys (a group key is never an aggregate).
            for (i, a) in aggs.into_iter().enumerate() {
                items.push((self.expr(a)?, format!("a{i}")));
                refs.push((a, format!("a{i}")));
            }
            match two_phase(&items, group_by.len()) {
                Some((first, second)) => {
                    clauses.extend([Clause::Aggregate(first), Clause::Aggregate(second)]);
                }
                None => clauses.push(Clause::Aggregate(items)),
            }
            self.refs = Some(refs.into_iter().map(|(e, n)| (e.clone(), n)).collect());
            if let Some(h) = &self.select.having {
                let h = self.expr(h)?;
                clauses.push(Clause::Filter(vec![h]));
            }
            let projection = self.exprs(&select)?;
            let keys = order_by
                .iter()
                .map(|o| self.expr(&o.expression))
                .collect::<Result<Vec<_>, _>>()?;
            (projection, keys)
        } else {
            let projection = self.projection(&select)?;
            let keys = order_by
                .iter()
                .map(|o| self.expr(&o.expression))
                .collect::<Result<Vec<_>, _>>()?;
            (projection, keys)
        };
        if projection.is_empty() {
            projection.push(CExpr::Bool(true));
        }
        let order = keys
            .into_iter()
            .zip(&order_by)
            .map(|(key, o)| SortKey {
                key,
                ascending: o.is_ascending,
                nulls_last: o.nulls_last,
            })
            .collect();
        let limit = self.select.limit;
        Ok(CypherPlan {
            clauses,
            projection,
            order,
            skip: limit.and_then(|l| l.offset).filter(|o| *o > 0),
            limit: limit.map(|l| l.num_elements),
            params: self.params,
            emits,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::{Value, json};

    use super::*;
    use crate::catalog::{NodeTypeProperty, RelTypeProperty, build, parse_patterns};

    fn tables() -> Vec<TableMetadata> {
        let nodes = [NodeTypeProperty {
            labels: vec!["A".into()],
            property: Some("name".into()),
            types: vec!["String".into()],
        }];
        let rels = [RelTypeProperty {
            rel_type: ":R".into(),
            property: None,
            types: vec![],
        }];
        let patterns = parse_patterns(
            r#"{"P": {"match": "(a)-[:R]->(b)", "nodes": ["a", "b"]},
                "Q": {"match": "(a)", "nodes": ["a"], "distinct": false, "columns": {"V": {"expr": "a.v", "type": "DATE"}}},
                "C": {"call": "CALL x.y(a) YIELD node, w WITH node AS b, w", "inputs": ["a"], "nodes": ["a", "b"],
                      "distinct": false, "columns": {"W": {"expr": "w + a.k", "type": "DOUBLE"}}},
                "K": {"call": "CALL x.ok(a) YIELD ok WHERE ok", "inputs": ["a"], "nodes": ["a"]},
                "H": {"match": "p = (a)-[:R*1..]->(b)", "nodes": ["a", "b"], "distinct": false,
                      "columns": {"HOPS": {"expr": "length(p)", "type": "DECIMAL(9,0)"},
                                  "H2": {"expr": "length(p) + 1", "type": "DECIMAL(9,0)"},
                                  "V": {"expr": "a.v", "type": "DATE"}}},
                "N": {"call": "CALL db.labels() YIELD label MATCH (a:A) WHERE label IN labels(a)", "nodes": ["a"]}}"#,
        )
        .unwrap();
        let mut t = build(&nodes, &rels, &patterns, &BTreeMap::new()).unwrap().tables;
        // Hand-made metadata the catalog never produces: robustness of the compiler against odd notes.
        t.push(TableMetadata {
            comment: None,
            name: "ODD".into(),
            adapter_notes: Some(r#"{"kind": "node", "label": "A"}"#.into()),
            columns: vec![crate::request::ColumnMetadata {
                comment: None,
                name: "E".into(),
                data_type: DataType::simple("DATE"),
                adapter_notes: Some(r#"{"kind": "expr", "expr": "1"}"#.into()),
            }],
        });
        t.push(TableMetadata {
            comment: None,
            name: "DP".into(),
            adapter_notes: Some(r#"{"kind": "pattern", "match": "(a)", "distinct": true}"#.into()),
            columns: vec![
                crate::request::ColumnMetadata {
                    comment: None,
                    name: "A_ID".into(),
                    data_type: DataType::varchar(100),
                    adapter_notes: Some(r#"{"kind": "id", "var": "a"}"#.into()),
                },
                crate::request::ColumnMetadata {
                    comment: None,
                    name: "X".into(),
                    data_type: DataType::decimal(9, 0),
                    adapter_notes: Some(r#"{"kind": "prop", "var": "a", "prop": "x"}"#.into()),
                },
            ],
        });
        t.push(TableMetadata {
            comment: None,
            name: "DE".into(),
            adapter_notes: Some(r#"{"kind": "pattern", "match": "(a)", "distinct": true}"#.into()),
            columns: vec![crate::request::ColumnMetadata {
                comment: None,
                name: "E".into(),
                data_type: DataType::decimal(9, 0),
                adapter_notes: Some(r#"{"kind": "expr", "expr": "1"}"#.into()),
            }],
        });
        t.push(TableMetadata {
            comment: None,
            name: "BAD".into(),
            adapter_notes: Some(r#"{"kind": "node", "label": "x\\y"}"#.into()),
            columns: vec![crate::request::ColumnMetadata {
                comment: None,
                name: "P".into(),
                data_type: DataType::decimal(9, 0),
                adapter_notes: Some(r#"{"kind": "prop", "var": "n", "prop": "p\\q"}"#.into()),
            }],
        });
        let odd = |name: &str, notes: &str, column_notes: &str| TableMetadata {
            comment: None,
            name: name.into(),
            adapter_notes: Some(notes.into()),
            columns: vec![crate::request::ColumnMetadata {
                comment: None,
                name: "C".into(),
                data_type: DataType::decimal(9, 0),
                adapter_notes: Some(column_notes.into()),
            }],
        };
        let node = r#"{"kind": "node", "label": "A"}"#;
        t.push(odd("NOTES", "{", "{}"));
        t.push(odd("CNOTES", node, "{"));
        t.push(odd(
            "PNOTES",
            r#"{"kind": "pattern", "match": "(a)", "distinct": true}"#,
            "{",
        ));
        t.push(odd("BP", node, r#"{"kind": "prop", "var": "n", "prop": "p\\q"}"#));
        let call = r#"{"kind": "call", "call": "CALL x.y()", "inputs": []}"#;
        t.push(odd("CPROP", call, r#"{"kind": "prop", "var": "n", "prop": "p"}"#));
        t.push(odd("CBAD", call, "{"));
        t
    }

    fn col(alias: &str, table: &str, name: &str) -> Value {
        json!({"type": "column", "tableAlias": alias, "tableName": table, "name": name})
    }

    fn compile_json(v: &Value) -> Result<CypherPlan, CompileError> {
        let s: Select = serde_json::from_value(v.clone()).unwrap();
        compile(&s, &tables())
    }

    /// The reason for falling back (the message of `Unsupported`, without its prefix), or the error text.
    fn unsupported(v: &Value) -> String {
        let text = compile_json(v).err().map_or_default(|e| e.to_string());
        text.strip_prefix("not translatable to Cypher: ")
            .map_or(text.clone(), str::to_owned)
    }

    fn invalid(v: &Value) -> Option<CompileError> {
        compile_json(v).err()
    }

    #[allow(clippy::unnecessary_wraps, reason = "compared with `invalid`")]
    fn inv(e: Invalid) -> Option<CompileError> {
        Some(CompileError::Invalid(e))
    }

    fn table(name: &str, alias: &str) -> Value {
        json!({"type": "table", "name": name, "alias": alias})
    }

    fn join(jt: &str, l: &Value, r: &Value, cond: &Value) -> Value {
        json!({"type": "join", "join_type": jt, "left": l, "right": r, "condition": cond})
    }

    fn eq(l: &Value, r: &Value) -> Value {
        json!({"type": "predicate_equal", "left": l, "right": r})
    }

    /// `OFFSET 0` is no `SKIP`; an aggregate only in `HAVING` still makes the query one group (one row or none).
    #[test]
    fn offset_zero_and_an_aggregate_only_in_having() {
        let n = |v: &str| json!({"type": "literal_exactnumeric", "value": v});
        let plan = compile_json(
            &json!({"from": table("N_A", "a"), "selectList": [col("a", "N_A", "NAME")],
            "limit": {"numElements": 3, "offset": 0}}),
        )
        .unwrap();
        assert_eq!(
            plan.cypher(),
            "MATCH (a_n:`A`)\nWITH CASE WHEN a_n.`name` = '' THEN null ELSE a_n.`name` END AS c0\nRETURN c0 LIMIT 3"
        );
        let having = json!({"type": "predicate_greater", "left": {"type": "function_aggregate", "name": "COUNT"},
            "right": n("0")});
        let plan = compile_json(&json!({"from": table("N_A", "a"), "selectList": [n("1")],
            "selectListDataTypes": [{"type": "DECIMAL", "precision": 1, "scale": 0}],
            "aggregationType": "single_group", "having": having}))
        .unwrap();
        assert_eq!(
            plan.cypher(),
            "MATCH (a_n:`A`)\nWITH count(*) AS a0\nWITH * WHERE (a0 > $p0)\nWITH $p1 AS c0\nRETURN c0"
        );
        // An aggregate in the select list groups by itself, with or without Exasol's `aggregationType`.
        let count = json!({"from": table("N_A", "a"), "selectList": [{"type": "function_aggregate", "name": "COUNT"}]});
        let mut typed = count.clone();
        typed["aggregationType"] = json!("single_group");
        assert_eq!(
            compile_json(&count).unwrap().cypher(),
            compile_json(&typed).unwrap().cypher()
        );
        assert!(compile_json(&count).unwrap().cypher().contains("count(*)"));
    }

    #[test]
    fn aliases_differing_in_case_get_distinct_variables() {
        let from = join(
            "inner",
            &table("N_A", "A"),
            &table("N_A", "a"),
            &json!({"type": "literal_bool", "value": true}),
        );
        let plan = compile_json(&json!({"from": from, "selectList": [col("a", "N_A", "NODE_ID")]})).unwrap();
        assert_eq!(
            plan.cypher(),
            "MATCH (a_n:`A`)\nWITH * WHERE true\nMATCH (a_2_n:`A`)\nWITH elementId(a_2_n) AS c0\nRETURN c0"
        );
    }

    #[test]
    fn join_shapes_cypher_cannot_express() {
        let t = json!({"type": "literal_bool", "value": true});
        let bushy_left = join(
            "left_outer",
            &table("N_A", "X"),
            &join("inner", &table("N_A", "Y"), &table("N_A", "Z"), &t),
            &t,
        );
        assert_eq!(
            unsupported(&json!({"from": bushy_left})),
            "LEFT JOIN with a join on its right side"
        );
        let right = join("right_outer", &table("N_A", "X"), &table("N_A", "Y"), &t);
        assert_eq!(unsupported(&json!({"from": right})), "join type RIGHT OUTER");
        let left_pattern = join("left_outer", &table("N_A", "X"), &table("P", "Y"), &t);
        assert_eq!(
            unsupported(&json!({"from": left_pattern})),
            "LEFT JOIN to a pattern table"
        );
    }

    /// Every place the compiler reads an expression reports an unknown column there.
    #[test]
    fn every_error_exit_reports_the_problem() {
        let bad = col("X", "N_A", "NOPE");
        let ok = col("X", "N_A", "NAME");
        let s = json!({"type": "literal_string", "value": "a"});
        let n = |v: i64| json!({"type": "literal_exactnumeric", "value": v});
        let cmp = |t: &str, l: &Value, r: &Value| json!({"type": t, "left": l, "right": r});
        let count = |arg: &Value| json!({"type": "function_aggregate", "name": "COUNT", "arguments": [arg]});
        let from = json!({"type": "table", "name": "N_A", "alias": "X"});
        let mut filters = vec![
            json!({"type": "predicate_is_not_null", "expression": bad}),
            json!({"type": "predicate_between", "expression": bad, "left": s, "right": s}),
            json!({"type": "predicate_between", "expression": ok, "left": bad, "right": s}),
            json!({"type": "predicate_between", "expression": ok, "left": s, "right": bad}),
            json!({"type": "predicate_in_constlist", "expression": bad, "arguments": [s]}),
            json!({"type": "predicate_in_constlist", "expression": ok, "arguments": [bad]}),
            json!({"type": "predicate_like", "expression": bad, "pattern": s}),
        ];
        for t in [
            "equal",
            "notequal",
            "less",
            "lessequal",
            "greater",
            "greaterequal",
        ] {
            filters.push(cmp(&format!("predicate_{t}"), &bad, &s));
            filters.push(cmp(&format!("predicate_{t}"), &ok, &bad));
        }
        let mut selects: Vec<Value> = filters
            .into_iter()
            .map(|f| json!({"from": from, "filter": f}))
            .collect();
        let grouped = |extra: Value| {
            let mut v = json!({"from": from, "aggregationType": "group_by", "groupBy": [ok], "selectList": [count(&ok)]});
            for (k, x) in extra.as_object().into_iter().flatten() {
                v[k] = x.clone();
            }
            v
        };
        let order = |e: &Value| json!([{"type": "order_by_element", "expression": e, "isAscending": true, "nullsLast": true}]);
        selects.extend([
            json!({"from": from, "selectList": [count(&bad)], "aggregationType": "single_group"}),
            json!({"from": from, "selectList": [ok], "orderBy": order(&bad)}),
            grouped(json!({"groupBy": [bad]})),
            grouped(json!({"having": cmp("predicate_less", &count(&bad), &n(1))})),
            grouped(json!({"having": cmp("predicate_less", &n(1), &count(&bad))})),
            grouped(json!({"selectList": [cmp("predicate_less", &n(1), &bad)]})),
            grouped(json!({"orderBy": order(&cmp("predicate_less", &n(1), &bad))})),
            json!({"from": {"type": "join", "join_type": "inner", "left": from,
                "right": {"type": "table", "name": "N_A", "alias": "Y"},
                "condition": cmp("predicate_equal", &bad, &col("Y", "N_A", "NODE_ID"))}}),
            json!({"from": {"type": "join", "join_type": "inner", "left": from,
                "right": {"type": "table", "name": "N_A", "alias": "Y"},
                "condition": cmp("predicate_equal", &col("Y", "N_A", "NODE_ID"), &bad)}}),
            json!({"from": {"type": "join", "join_type": "left_outer", "left": from,
                "right": {"type": "table", "name": "R_R", "alias": "Y"},
                "condition": cmp("predicate_equal", &col("Y", "R_R", "START_ID"), &bad)}}),
            json!({"from": from, "filter": {"type": "predicate_not", "expression": cmp("predicate_equal", &bad, &s)}}),
            grouped(json!({"having": cmp("predicate_less", &col("X", "N_A", "NODE_ID"), &n(1))})),
            grouped(json!({"selectList": [{"type": "function_aggregate", "name": "MIN", "arguments": [bad]}]})),
            json!({"from": table("NOTES", "X")}),
            json!({"from": table("CNOTES", "X"), "selectList": [col("X", "CNOTES", "C")]}),
            json!({"from": table("PNOTES", "X")}),
            json!({"from": table("BP", "X"), "selectList": [col("X", "BP", "C")]}),
        ]);
        for v in &selects {
            assert!(compile_json(v).is_err(), "{v}");
        }
    }

    #[test]
    fn odd_metadata() {
        assert_eq!(
            invalid(&json!({"from": table("ODD", "O"), "selectList": [col("O", "ODD", "E")]})),
            inv(Invalid::Notes(
                "O.E: an expression column outside a pattern table".into()
            ))
        );
        // Found by the pushdown_parse fuzzer: once `Unsupported`, which left no strategy to fall back to.
        assert_eq!(
            invalid(&json!({"from": table("DE", "D")})),
            inv(Invalid::Notes(
                "DE: a distinct pattern table exposes only node ID columns".into()
            ))
        );
        // A property column on a set pattern is read from its node variable; it is not part of the DISTINCT.
        let plan = compile_json(&json!({"from": table("DP", "D")})).unwrap();
        assert_eq!(
            plan.cypher(),
            "CALL { MATCH (d_a) RETURN DISTINCT d_a }\nWITH elementId(d_a) AS c0, d_a.`x` AS c1\nRETURN c0, c1"
        );
        assert_eq!(
            invalid(&json!({"from": table("BAD", "B")})),
            inv(Invalid::BackslashInIdentifier("x\\y".into()))
        );
        let rel_bad: TableMetadata = TableMetadata {
            comment: None,
            name: "RB".into(),
            adapter_notes: Some(r#"{"kind": "rel", "type": "a\\b"}"#.into()),
            columns: vec![],
        };
        let s: Select = serde_json::from_value(json!({"from": table("RB", "R"), "selectList": []})).unwrap();
        assert!(
            compile(&s, &[rel_bad])
                .is_err_and(|e| matches!(e, CompileError::Invalid(Invalid::BackslashInIdentifier(_))))
        );
    }

    /// A list table: its fragment, its columns, and notes with names Cypher cannot quote.
    #[test]
    fn list_tables() {
        let list = |label: &str, prop: &str, item_prop: &str| TableMetadata {
            comment: None,
            name: "L".into(),
            adapter_notes: Some(json!({"kind": "list", "label": label, "prop": prop}).to_string()),
            columns: vec![
                crate::request::ColumnMetadata {
                    comment: None,
                    name: "NODE_ID".into(),
                    data_type: DataType::varchar(100),
                    adapter_notes: Some(r#"{"kind": "id", "var": "n"}"#.into()),
                },
                crate::request::ColumnMetadata {
                    comment: None,
                    name: "POS".into(),
                    data_type: DataType::decimal(10, 0),
                    adapter_notes: Some(r#"{"kind": "ordinal", "var": "i"}"#.into()),
                },
                crate::request::ColumnMetadata {
                    comment: None,
                    name: "ITEM".into(),
                    data_type: DataType::varchar(10),
                    adapter_notes: Some(
                        json!({"kind": "item", "var": "n", "prop": item_prop, "index": "i"}).to_string(),
                    ),
                },
            ],
        };
        let s: Select = serde_json::from_value(json!({"from": table("L", "T")})).unwrap();
        assert_eq!(
            compile(&s, &[list("A", "tags", "tags")]).unwrap().cypher(),
            "MATCH (t_n:`A`) WHERE t_n.`tags` IS NOT NULL UNWIND range(0, size(t_n.`tags`) - 1) AS t_i\n\
             WITH elementId(t_n) AS c0, (t_i + 1) AS c1, CASE WHEN t_n.`tags`[t_i] = '' THEN null ELSE t_n.`tags`[t_i] END AS c2\n\
             RETURN c0, c1, c2"
        );
        let backslash = |l: &str, p: &str, i: &str| {
            compile(&s, &[list(l, p, i)])
                .is_err_and(|e| matches!(e, CompileError::Invalid(Invalid::BackslashInIdentifier(_))))
        };
        assert!(backslash("a\\b", "tags", "tags"));
        assert!(backslash("A", "t\\s", "tags"));
        assert!(backslash("A", "tags", "t\\s"));
        // A LEFT JOIN to a list table falls back.
        let on = eq(&col("T", "L", "NODE_ID"), &col("X", "L", "NODE_ID"));
        let left: Select = serde_json::from_value(
            json!({"from": join("left_outer", &table("L", "X"), &table("L", "T"), &on)}),
        )
        .unwrap();
        assert_eq!(
            compile(&left, &[list("A", "tags", "tags")])
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("not translatable to Cypher: LEFT JOIN to a list table")
        );
    }

    /// A pattern table joined at both ends: an endpoint with no filter of its own is matched after the pattern,
    /// which binds it by expanding; a filtered endpoint stays first, so the pattern starts from it (P7).
    #[test]
    fn uncorrelated_calls_run_before_the_node_tables() {
        let cypher = |filter: Option<Value>| {
            let on = eq(&col("C", "N", "A_ID"), &col("X", "N_A", "NODE_ID"));
            let mut req = json!({"from": join("inner", &table("N_A", "X"), &table("N", "C"), &on)});
            if let Some(f) = filter {
                req["filter"] = f;
            }
            compile_json(&req).unwrap().cypher()
        };
        let head = "CALL { CALL db.labels() YIELD label MATCH (a:A) WHERE label IN labels(a) RETURN DISTINCT a AS c_a }\n\
                    MATCH (c_a:`A`)\n";
        // P6-01: the call runs once and binds the node; the node table only checks the label.
        let none = cypher(None);
        assert!(none.starts_with(head), "{none}");
        // A filter on the node table does not move the call into the node's scope either.
        let name = eq(
            &col("X", "N_A", "NAME"),
            &json!({"type": "literal_string", "value": "x"}),
        );
        let filtered = cypher(Some(name));
        assert!(filtered.starts_with(&format!("{head}WITH * WHERE")), "{filtered}");
        // A call with inputs still follows the node that supplies them.
        let on = eq(&col("C", "C", "A_ID"), &col("X", "N_A", "NODE_ID"));
        let correlated =
            compile_json(&json!({"from": join("inner", &table("C", "C"), &table("N_A", "X"), &on)}))
                .unwrap()
                .cypher();
        assert!(
            correlated.starts_with("MATCH (c_a:`A`)\nCALL { WITH c_a "),
            "{correlated}"
        );
    }

    #[test]
    fn unfiltered_pattern_endpoints_follow_the_pattern() {
        let cypher = |filter: Option<Value>| {
            let on_a = eq(&col("P", "P", "A_ID"), &col("X", "N_A", "NODE_ID"));
            let on_b = eq(&col("P", "P", "B_ID"), &col("Y", "N_A", "NODE_ID"));
            let from = join(
                "inner",
                &join("inner", &table("N_A", "X"), &table("P", "P"), &on_a),
                &table("N_A", "Y"),
                &on_b,
            );
            let mut req = json!({"from": from});
            if let Some(f) = filter {
                req["filter"] = f;
            }
            compile_json(&req).unwrap().cypher()
        };
        let name = |alias: &str| {
            eq(
                &col(alias, "N_A", "NAME"),
                &json!({"type": "literal_string", "value": "x"}),
            )
        };
        // Neither end filtered: the pattern runs once, the node tables only check the label.
        let none = cypher(None);
        assert!(
            none.starts_with(
                "CALL { MATCH (p_a)-[:R]->(p_b) RETURN DISTINCT p_a, p_b }\nMATCH (p_a:`A`)\nMATCH (p_b:`A`)"
            ),
            "{none}"
        );
        // The start filtered: it stays first and the pattern returns the end.
        let x = cypher(Some(name("X")));
        assert!(
            x.contains("CALL { WITH p_a MATCH (p_a)-[:R]->(p_b) RETURN DISTINCT p_b }\nMATCH (p_b:`A`)"),
            "{x}"
        );
        assert!(x.starts_with("MATCH (p_a:`A`)\nWITH * WHERE"), "{x}");
        // Both filtered: both first, the pattern checks the pair (the earlier behaviour).
        let both = cypher(Some(
            json!({"type": "predicate_and", "expressions": [name("X"), name("Y")]}),
        ));
        assert!(both.contains("RETURN DISTINCT true AS `_hit`"), "{both}");
    }

    /// Procedure tables: inputs matched when nothing binds them and imported when a join does; outputs
    /// returned into their variables, or checked against an earlier binding; expression columns returned.
    #[test]
    fn procedure_tables() {
        let cypher = |v: &Value| compile_json(v).map_or_else(|e| e.to_string(), |p| p.cypher());
        assert_eq!(
            cypher(&json!({"from": table("C", "T")})),
            "MATCH (t_a) CALL { WITH t_a CALL x.y(t_a) YIELD node, w WITH node AS b, w RETURN b AS t_b, w + t_a.k AS `t_#W` }\n\
             WITH elementId(t_a) AS c0, elementId(t_b) AS c1, CASE WHEN `t_#W` <> `t_#W` THEN null ELSE `t_#W` END AS c2\n\
             RETURN c0, c1, c2"
        );
        // Joined: the input is imported; an output bound before is returned fresh and checked.
        let on = eq(&col("K", "K", "A_ID"), &col("X", "N_A", "NODE_ID"));
        let k = cypher(&json!({"from": join("inner", &table("N_A", "X"), &table("K", "K"), &on)}));
        assert!(k.starts_with("MATCH (k_a:`A`)\nCALL { WITH k_a CALL x.ok(k_a) YIELD ok WHERE ok RETURN DISTINCT true AS `_hit` }"), "{k}");
        let on = eq(&col("T", "C", "B_ID"), &col("X", "N_A", "NODE_ID"));
        let c = cypher(&json!({"from": join("inner", &table("N_A", "X"), &table("C", "T"), &on)}));
        assert!(
            c.contains("RETURN b AS `t_b#`, w + t_a.k AS `t_#W` } WITH * WHERE `t_b#` = t_b"),
            "{c}"
        );
        let left = cypher(&json!({"from": join("left_outer", &table("N_A", "X"), &table("C", "T"), &on)}));
        assert_eq!(left, "not translatable to Cypher: LEFT JOIN to a procedure table");
        assert_eq!(
            invalid(&json!({"from": table("CPROP", "T")})),
            inv(Invalid::Notes(
                "CPROP: a procedure table has node ID and expression columns only".into()
            ))
        );
        assert!(
            invalid(&json!({"from": table("CBAD", "T")})).is_some_and(|e| e.to_string().contains("CBAD"))
        );
        // A body without inputs runs once.
        assert!(cypher(&json!({"from": table("N", "T")})).starts_with("CALL { CALL db.labels() YIELD label"));
    }

    /// Facts on `length(path)` columns bound the variable-length relationship; the filters stay.
    #[test]
    fn hops_bound_the_variable_length() {
        let h = |c: &str| col("T", "H", c);
        let n = |v: &str| json!({"type": "literal_exactnumeric", "value": v});
        let cmp = |t: &str, l: &Value, r: &Value| json!({"type": t, "left": l, "right": r});
        let first = |filter: Value| {
            compile_json(&json!({"from": table("H", "T"), "filter": filter}))
                .map_or_default(|p| p.cypher().lines().next().unwrap_or_default().to_owned())
        };
        let and = |xs: Vec<Value>| json!({"type": "predicate_and", "expressions": xs});
        assert_eq!(
            first(cmp("predicate_lessequal", &h("HOPS"), &n("3"))),
            "MATCH t_p = (t_a)-[:R*1..3]->(t_b)"
        );
        assert_eq!(
            first(cmp("predicate_less", &h("HOPS"), &n("3"))),
            "MATCH t_p = (t_a)-[:R*1..2]->(t_b)"
        );
        assert_eq!(
            first(cmp("predicate_less", &n("2"), &h("HOPS"))),
            "MATCH t_p = (t_a)-[:R*3..]->(t_b)"
        );
        assert_eq!(
            first(cmp("predicate_lessequal", &n("2"), &h("HOPS"))),
            "MATCH t_p = (t_a)-[:R*2..]->(t_b)"
        );
        assert_eq!(
            first(cmp("predicate_greater", &h("H2"), &n("3"))),
            "MATCH t_p = (t_a)-[:R*3..]->(t_b)"
        );
        assert_eq!(
            first(cmp("predicate_greaterequal", &h("HOPS"), &n("2"))),
            "MATCH t_p = (t_a)-[:R*2..]->(t_b)"
        );
        assert_eq!(
            first(cmp("predicate_greater", &n("4"), &h("HOPS"))),
            "MATCH t_p = (t_a)-[:R*1..3]->(t_b)"
        );
        assert_eq!(
            first(cmp("predicate_greaterequal", &n("4"), &h("HOPS"))),
            "MATCH t_p = (t_a)-[:R*1..4]->(t_b)"
        );
        assert_eq!(
            first(cmp("predicate_equal", &h("H2"), &n("3"))),
            "MATCH t_p = (t_a)-[:R*2..2]->(t_b)"
        );
        assert_eq!(
            first(and(vec![
                cmp("predicate_greaterequal", &h("H2"), &n("3")),
                cmp("predicate_greaterequal", &h("H2"), &n("5"))
            ])),
            "MATCH t_p = (t_a)-[:R*4..]->(t_b)"
        );
        let between =
            json!({"type": "predicate_between", "expression": h("HOPS"), "left": n("2"), "right": n("5")});
        assert_eq!(
            first(and(vec![
                between.clone(),
                cmp("predicate_lessequal", &h("H2"), &n("4"))
            ])),
            "MATCH t_p = (t_a)-[:R*2..3]->(t_b)"
        );
        assert_eq!(
            first(and(vec![
                between,
                cmp("predicate_greaterequal", &h("HOPS"), &n("3"))
            ])),
            "MATCH t_p = (t_a)-[:R*3..5]->(t_b)"
        );
        // Not a bound: another column, a non-integer, two columns, no literal, OR, a column of another alias.
        for f in [
            cmp("predicate_equal", &h("V"), &n("3")),
            cmp("predicate_lessequal", &h("HOPS"), &n("2.5")),
            cmp("predicate_equal", &h("HOPS"), &h("H2")),
            cmp("predicate_equal", &n("1"), &n("1")),
            cmp("predicate_less", &h("HOPS"), &h("H2")),
            cmp("predicate_greater", &h("HOPS"), &h("H2")),
            json!({"type": "predicate_or", "expressions": [cmp("predicate_equal", &h("HOPS"), &n("1"))]}),
        ] {
            assert_eq!(first(f.clone()), "MATCH t_p = (t_a)-[:R*1..]->(t_b)", "{f}");
        }
        // A fact on another alias bounds only that alias's pattern.
        let both = join(
            "inner",
            &table("H", "T"),
            &table("H", "U"),
            &json!({"type": "literal_bool", "value": true}),
        );
        let filter = cmp("predicate_equal", &col("U", "H", "HOPS"), &n("1"));
        let text = compile_json(&json!({"from": both, "filter": filter})).map_or_default(|p| p.cypher());
        assert!(
            text.contains("MATCH t_p = (t_a)-[:R*1..]->(t_b)")
                && text.contains("MATCH u_p = (u_a)-[:R*1..1]->(u_b)"),
            "{text}"
        );
        // The filter stays.
        let p = compile_json(
            &json!({"from": table("H", "T"), "filter": cmp("predicate_lessequal", &h("HOPS"), &n("3"))}),
        );
        assert!(p.is_ok_and(|p| p.cypher().contains("WITH * WHERE (length(t_p) <= $p0)")));
    }

    #[test]
    fn unknown_names_are_invalid() {
        assert_eq!(
            invalid(&json!({"from": table("NOPE", "X")})),
            inv(Invalid::Unknown("table NOPE".into()))
        );
        let e = invalid(&json!({"from": table("N_A", "X"), "selectList": [col("X", "N_A", "NOPE")]}));
        assert_eq!(e, inv(Invalid::Unknown("column N_A.NOPE".into())));
        let e = invalid(&json!({"from": table("N_A", "X"), "selectList": [col("Y", "N_A", "NAME")]}));
        assert_eq!(e, inv(Invalid::Unknown("alias Y".into())));
    }

    #[test]
    fn aggregates_and_select_items() {
        let x = col("X", "N_A", "NAME");
        let agg =
            |name: &str, args: Value| json!({"type": "function_aggregate", "name": name, "arguments": args});
        let from = table("N_A", "X");
        assert_eq!(
            unsupported(&json!({"from": from, "selectList": [agg("AVG", json!([x]))]})),
            "AVG of a value that is neither an integer nor a DOUBLE"
        );
        assert_eq!(
            unsupported(&json!({"from": from, "selectList": [agg("MEDIAN", json!([x]))]})),
            "aggregate MEDIAN"
        );
        assert_eq!(
            unsupported(&json!({"from": from, "selectList": [agg("SUM", json!([x, x]))]})),
            "aggregate SUM with 2 arguments"
        );
        assert_eq!(
            unsupported(&json!({"from": from, "selectList": [agg("max", json!([]))]})),
            "MAX without argument"
        );
        let lit = json!({"type": "literal_string", "value": "a"});
        assert_eq!(
            unsupported(&json!({"from": from, "selectList": [lit]})),
            "a select-list expression without a type"
        );
        let like = json!({"type": "predicate_like", "expression": x, "pattern": lit});
        let plan = compile_json(&json!({"from": from, "selectList": [like]})).unwrap();
        assert_eq!(plan.emits, vec![DataType::simple("BOOLEAN")]);
        let greater = json!({"type": "predicate_greater", "left": agg("COUNT", json!([x])), "right": json!({"type": "literal_exactnumeric", "value": "1"})});
        let having = json!({"from": from, "selectList": [agg("COUNT", json!([x]))], "aggregationType": "single_group", "having": greater});
        assert!(
            compile_json(&having)
                .unwrap()
                .cypher()
                .contains("WITH * WHERE (a0 > $p0)")
        );
        // A column that is not a group key is out of scope after the aggregation (Exasol never sends one).
        let stray = json!({"from": from, "selectList": [x], "aggregationType": "single_group"});
        assert_eq!(unsupported(&stray), "expression after aggregation");
        let truth = json!({"from": from, "selectList": [agg("COUNT", json!([x]))], "aggregationType": "single_group",
            "having": json!({"type": "predicate_or", "expressions": [json!({"type": "literal_bool", "value": "true"}), json!({"type": "literal_null"})]})});
        assert!(
            compile_json(&truth)
                .unwrap()
                .cypher()
                .contains("WITH * WHERE (true OR null)")
        );
    }

    #[test]
    fn left_join_of_a_relationship_guards_the_shared_variable() {
        let on = eq(&col("R", "R_R", "START_ID"), &col("A", "N_A", "NODE_ID"));
        let from = join("left_outer", &table("N_A", "A"), &table("R_R", "R"), &on);
        let plan = compile_json(
            &json!({"from": from, "selectList": [col("R", "R_R", "START_ID"), col("R", "R_R", "END_ID")]}),
        )
        .unwrap();
        assert_eq!(
            plan.cypher(),
            "MATCH (a_n:`A`)\nOPTIONAL MATCH (a_n)-[r_r:`R`]->(r_e)\n\
             WITH CASE WHEN r_r IS NULL THEN null ELSE elementId(a_n) END AS c0, elementId(r_e) AS c1\nRETURN c0, c1"
        );
    }
    /// Found by invariant 8: two ON equalities on one endpoint attached it twice, which merged the two
    /// earlier node variables, so `B`'s columns read `A`'s node.
    /// (Inside the OPTIONAL MATCH's own WHERE `r_r` is bound, so the guard there is just `elementId(b_n)`.)
    #[test]
    fn a_relationship_endpoint_is_attached_once() {
        let first = join(
            "left_outer",
            &table("N_A", "A"),
            &table("N_A", "B"),
            &eq(&col("B", "N_A", "NODE_ID"), &col("A", "N_A", "NODE_ID")),
        );
        let on = json!({"type": "predicate_and", "expressions": [
            eq(&col("B", "N_A", "NODE_ID"), &col("R", "R_R", "START_ID")),
            eq(&col("A", "N_A", "NODE_ID"), &col("R", "R_R", "START_ID")),
        ]});
        let from = join("left_outer", &first, &table("R_R", "R"), &on);
        let plan = compile_json(&json!({"from": from, "selectList": [col("B", "N_A", "NODE_ID")]})).unwrap();
        assert_eq!(
            plan.cypher(),
            "MATCH (a_n:`A`)\nOPTIONAL MATCH (b_n:`A`) WHERE (elementId(b_n) = elementId(a_n))\n\
             OPTIONAL MATCH (b_n)-[r_r:`R`]->(r_e) WHERE (elementId(a_n) = CASE WHEN r_r IS NULL THEN null ELSE elementId(b_n) END)\n\
             WITH elementId(b_n) AS c0\nRETURN c0"
        );
    }

    /// Found by invariant 8: an endpoint attached to a guarded endpoint matched through the shared
    /// variable even when the earlier optional match had failed (and its column was NULL).
    #[test]
    fn nothing_is_attached_to_a_guarded_endpoint() {
        let first = join(
            "left_outer",
            &table("N_A", "A"),
            &table("R_R", "R"),
            &eq(&col("A", "N_A", "NODE_ID"), &col("R", "R_R", "START_ID")),
        );
        let on = eq(&col("S", "R_R", "END_ID"), &col("R", "R_R", "START_ID"));
        let from = join("left_outer", &first, &table("R_R", "S"), &on);
        let plan = compile_json(&json!({"from": from, "selectList": [col("S", "R_R", "REL_ID")]})).unwrap();
        assert_eq!(
            plan.cypher(),
            "MATCH (a_n:`A`)\nOPTIONAL MATCH (a_n)-[r_r:`R`]->(r_e)\n\
             OPTIONAL MATCH (s_s)-[s_r:`R`]->(s_e) WHERE (elementId(s_e) = CASE WHEN r_r IS NULL THEN null ELSE elementId(a_n) END)\n\
             WITH elementId(s_r) AS c0\nRETURN c0"
        );
    }

    /// The typed test schema of P6: `N_T` with text, integer, double, scaled decimal, date and boolean
    /// properties.
    fn typed() -> Vec<TableMetadata> {
        let prop = |p: &str, t: &str| NodeTypeProperty {
            labels: vec!["T".into()],
            property: Some(p.into()),
            types: vec![t.into()],
        };
        let nodes = [
            prop("name", "String"),
            prop("k", "Long"),
            prop("x", "Double"),
            prop("d", "Long"),
            prop("f", "Date"),
            prop("b", "Boolean"),
        ];
        let over = BTreeMap::from([("N_T.D".to_owned(), DataType::decimal(9, 2))]);
        build(&nodes, &[], &BTreeMap::new(), &over).unwrap().tables
    }

    fn t(name: &str) -> Value {
        col("T", "N_T", name)
    }

    fn num(v: &str) -> Value {
        json!({"type": "literal_exactnumeric", "value": v})
    }

    fn text(v: &str) -> Value {
        json!({"type": "literal_string", "value": v})
    }

    fn f(name: &str, args: &[Value]) -> Value {
        json!({"type": "function_scalar", "name": name, "arguments": args})
    }

    /// Compiles `SELECT item FROM N_T` (typed `VARCHAR(10)` when no type is given) over the typed schema.
    fn item(e: &Value) -> Result<CypherPlan, CompileError> {
        let s: Select = serde_json::from_value(json!({"from": table("N_T", "T"), "selectList": [e],
            "selectListDataTypes": [{"type": "VARCHAR", "size": 10}]}))
        .unwrap();
        compile(&s, &typed())
    }

    /// The projected Cypher expression of `item(e)`, or the fallback reason.
    fn projected(e: &Value) -> String {
        match item(e) {
            Ok(p) => p.projection[0].render(),
            Err(e) => e.to_string(),
        }
    }

    /// Kinds decide what pushes: integer columns and mixed integer/double sums are numeric, the text functions
    /// return text, so nested arithmetic and nested text functions push as one expression.
    #[test]
    fn kinds_of_columns_and_functions() {
        assert_eq!(projected(&f("ADD", &[t("K"), num("1")])), "(t_n.`k` + $p0)");
        assert_eq!(
            projected(&f("MULT", &[f("ADD", &[t("K"), t("X")]), num("2")])),
            "((t_n.`k` + CASE WHEN t_n.`x` <> t_n.`x` THEN null ELSE t_n.`x` END) * $p0)"
        );
        assert_eq!(
            projected(&f("LOWER", &[f("UPPER", &[t("NAME")])])),
            format!("toLower(toUpper({NAME}))")
        );
    }

    const NAME: &str = "CASE WHEN t_n.`name` = '' THEN null ELSE t_n.`name` END";

    #[test]
    fn text_functions() {
        assert_eq!(projected(&f("LOWER", &[t("NAME")])), format!("toLower({NAME})"));
        assert_eq!(
            projected(&f("UPPER", &[json!({"type": "literal_null"})])),
            "toUpper(null)"
        );
        let p = item(&f("SUBSTR", &[t("NAME"), num("0"), num("2")])).unwrap();
        assert_eq!(
            p.projection[0].render(),
            format!(
                "CASE WHEN substring({NAME}, $p0, $p1) = '' THEN null ELSE substring({NAME}, $p0, $p1) END"
            )
        );
        assert_eq!(p.params, vec![Param::Num("0".into()), Param::Num("2".into())]);
        assert_eq!(p.emits[0].sql(), "VARCHAR(10) UTF8");
        let p = item(&f("SUBSTR", &[t("NAME"), num("3")])).unwrap();
        assert_eq!(p.params, vec![Param::Num("2".into())]);
        assert_eq!(
            projected(&f(
                "CONCAT",
                &[t("NAME"), text("-"), json!({"type": "literal_null"})]
            )),
            format!(
                "CASE WHEN ((coalesce({NAME}, '') + coalesce($p0, '')) + coalesce(null, '')) = '' THEN null \
                 ELSE ((coalesce({NAME}, '') + coalesce($p0, '')) + coalesce(null, '')) END"
            )
        );
        let refused = "not translatable to Cypher: ";
        for (e, why) in [
            (f("LOWER", &[t("K")]), "function LOWER with these arguments"),
            (
                f("UPPER", &[t("NAME"), t("NAME")]),
                "function UPPER with these arguments",
            ),
            (f("SUBSTR", &[t("NAME")]), "function SUBSTR with these arguments"),
            (
                f("SUBSTR", &[t("NAME"), num("1"), num("1"), num("1")]),
                "function SUBSTR with these arguments",
            ),
            (
                f("SUBSTR", &[t("NAME"), num("-1")]),
                "SUBSTR with a position or length that is not a non-negative integer",
            ),
            (
                f("SUBSTR", &[t("NAME"), num("1"), t("K")]),
                "SUBSTR with a position or length that is not a non-negative integer",
            ),
            (
                f("CONCAT", &[t("NAME"), t("K")]),
                "function CONCAT with these arguments",
            ),
            (f("CONCAT", &[]), "function CONCAT with these arguments"),
            (f("ABS", &[t("K")]), "function ABS with these arguments"),
        ] {
            assert_eq!(projected(&e), format!("{refused}{why}"), "{e}");
        }
    }

    #[test]
    fn arithmetic() {
        let k = "t_n.`k`";
        let x = "CASE WHEN t_n.`x` <> t_n.`x` THEN null ELSE t_n.`x` END";
        assert_eq!(projected(&f("ADD", &[t("K"), num("1")])), format!("({k} + $p0)"));
        assert_eq!(projected(&f("SUB", &[t("K"), t("X")])), format!("({k} - {x})"));
        assert_eq!(
            projected(&f("MULT", &[t("X"), json!({"type": "literal_null"})])),
            format!("({x} * null)")
        );
        assert_eq!(
            projected(&f(
                "FLOAT_DIV",
                &[t("K"), json!({"type": "literal_double", "value": "2"})]
            )),
            format!("({k} / $p0)")
        );
        assert_eq!(projected(&f("NEG", &[f("NEG", &[t("X")])])), format!("(-(-{x}))"));
        assert_eq!(
            projected(&f(
                "ADD",
                &[f("SUB", &[t("K"), num("1")]), f("FLOAT_DIV", &[t("X"), t("K")])]
            )),
            format!("(({k} - $p0) + ({x} / {k}))")
        );
        let refused =
            |name: &str| format!("not translatable to Cypher: function {name} with these arguments");
        for (e, name) in [
            (f("ADD", &[t("K"), t("D")]), "ADD"),
            (f("ADD", &[t("K"), num("1.5")]), "ADD"),
            (f("SUB", &[t("NAME"), num("1")]), "SUB"),
            (f("MULT", &[t("F"), num("1")]), "MULT"),
            (f("MULT", &[t("B"), num("1")]), "MULT"),
            (f("ADD", &[t("K")]), "ADD"),
            (f("FLOAT_DIV", &[t("K"), num("2")]), "FLOAT_DIV"),
            (f("FLOAT_DIV", &[t("X"), t("NAME")]), "FLOAT_DIV"),
            (f("NEG", &[t("NAME")]), "NEG"),
            // Kinds of nested expressions: a predicate, an unknown function, an aggregate of two arguments.
            (f("ADD", &[eq(&t("K"), &num("1")), num("1")]), "ADD"),
            (f("ADD", &[f("ABS", &[t("K")]), num("1")]), "ADD"),
            (f("ADD", &[f("CONCAT", &[t("NAME")]), num("1")]), "ADD"),
            (f("ADD", &[f("ADD", &[t("K"), t("NAME")]), num("1")]), "ADD"),
        ] {
            assert_eq!(projected(&e), refused(name), "{e}");
        }
    }

    #[test]
    fn case_expressions() {
        let gt = json!({"type": "predicate_less", "left": num("0"), "right": t("K")});
        let searched = json!({"type": "function_scalar_case", "name": "CASE", "arguments": [gt],
            "results": [text("pos"), text("")]});
        assert_eq!(
            projected(&searched),
            "CASE WHEN CASE WHEN ($p0 < t_n.`k`) THEN $p1 ELSE $p2 END = '' THEN null ELSE CASE WHEN ($p0 < t_n.`k`) THEN $p1 ELSE $p2 END END"
        );
        let simple = json!({"type": "function_scalar_case", "basis": t("K"), "arguments": [num("7"), num("9")],
            "results": [num("1"), num("2.5")]});
        let p = item(&simple).unwrap();
        assert_eq!(
            p.projection[0].render(),
            "CASE WHEN (t_n.`k` = $p0) THEN $p1 WHEN (t_n.`k` = $p2) THEN $p3 END"
        );
        assert_eq!(p.params.len(), 4);
        let mixed = json!({"type": "function_scalar_case", "arguments": [gt], "results": [t("K"), t("X")]});
        assert!(projected(&mixed).starts_with("CASE WHEN ($p0 < t_n.`k`) THEN t_n.`k` ELSE CASE WHEN"));
        let odd = json!({"type": "function_scalar_case", "arguments": [gt], "results": [t("K"), t("NAME")]});
        assert!(projected(&odd).starts_with("CASE WHEN"));
        let bad = json!({"type": "function_scalar_case", "arguments": [gt], "results": []});
        assert_eq!(
            item(&bad).err(),
            inv(Invalid::Request(
                "CASE with a result count that fits no arm count".into()
            ))
        );
        // Kinds through CASE: a CASE of text inside ADD is refused; of integers it is arithmetic.
        let text_case = json!({"type": "function_scalar_case", "arguments": [gt], "results": [text("a")]});
        assert!(projected(&f("ADD", &[text_case, num("1")])).contains("function ADD"));
        let int_case = json!({"type": "function_scalar_case", "arguments": [gt], "results": [num("1"), json!({"type": "literal_null"})]});
        assert!(projected(&f("ADD", &[int_case, num("1")])).starts_with("(CASE WHEN"));
        let exact_case =
            json!({"type": "function_scalar_case", "arguments": [gt], "results": [num("1"), t("D")]});
        assert!(projected(&f("ADD", &[exact_case, num("1")])).contains("function ADD"));
    }

    #[test]
    fn like_with_escape_and_avg() {
        let like = |pattern: &str, escape: Value| json!({"type": "predicate_like", "expression": t("NAME"), "pattern": text(pattern), "escapeChar": escape});
        let p = item(&like("a!%%", text("!"))).unwrap();
        assert_eq!(p.params, vec![Param::Str("(?s)a%.*".into())]);
        let refused = "not translatable to Cypher: LIKE with an escape Exasol rejects";
        assert_eq!(projected(&like("a!", text("!"))), refused);
        assert_eq!(projected(&like("a", text("!!"))), refused);
        assert_eq!(projected(&like("a", json!({"type": "literal_null"}))), refused);
        let column_pattern = json!({"type": "predicate_like", "expression": t("NAME"), "pattern": t("NAME")});
        assert_eq!(
            projected(&column_pattern),
            "not translatable to Cypher: LIKE with a non-literal pattern"
        );
        let avg = |arg: Value, distinct: bool| json!({"type": "function_aggregate", "name": "AVG", "distinct": distinct, "arguments": [arg]});
        let p = item(&avg(t("K"), true)).unwrap();
        assert!(
            p.cypher()
                .contains("toFloat(sum(DISTINCT t_n.`k`)) / count(DISTINCT t_n.`k`)")
        );
        assert_eq!(p.emits, vec![DataType::simple("DOUBLE")]);
        assert!(item(&avg(t("X"), false)).is_ok());
        assert!(item(&avg(t("D"), false)).is_err());
    }

    /// Every argument position reports the error of its argument: an unknown column where the kind is
    /// computed first, else an argument whose kind is known but which has no translation.
    #[test]
    fn argument_errors_propagate() {
        let nope = t("NOPE");
        let unknown = "the request refers to an unknown column N_T.NOPE";
        let agg =
            |name: &str, x: &Value| json!({"type": "function_aggregate", "name": name, "arguments": [x]});
        let case = |args: Vec<Value>, results: Vec<Value>| json!({"type": "function_scalar_case", "arguments": args, "results": results});
        let gt = json!({"type": "predicate_less", "left": num("0"), "right": t("K")});
        // Text, DOUBLE and boolean arguments that are refused.
        let bad_text = f("SUBSTR", &[t("NAME"), num("-1")]);
        let bad_double = f("FLOAT_DIV", &[t("K"), t("K")]);
        let bad_bool = json!({"type": "predicate_like", "expression": t("NAME"), "pattern": t("NAME")});
        for e in [
            f("ADD", &[nope.clone(), num("1")]),
            f("ADD", &[agg("MIN", &nope), num("1")]),
            f("ADD", &[f("ADD", &[nope.clone(), num("1")]), num("1")]),
            f("ADD", &[case(vec![gt.clone()], vec![nope.clone()]), num("1")]),
            agg("AVG", &nope),
            case(vec![gt.clone()], vec![nope.clone()]),
        ] {
            assert_eq!(projected(&e), unknown, "{e}");
        }
        // AND and OR inside NOT, so the filter is not split into conjuncts.
        let or = json!({"type": "predicate_or", "expressions": [{"type": "predicate_and", "expressions": [bad_bool]}]});
        let filtered: Select = serde_json::from_value(
            json!({"from": table("N_T", "T"), "filter": {"type": "predicate_not", "expression": or}}),
        )
        .unwrap();
        assert_eq!(
            compile(&filtered, &typed())
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("not translatable to Cypher: LIKE with a non-literal pattern")
        );
        for e in [
            f("LOWER", std::slice::from_ref(&bad_text)),
            f("SUBSTR", &[bad_text.clone(), num("1")]),
            f("CONCAT", std::slice::from_ref(&bad_text)),
            f("CONCAT", &[t("NAME"), bad_text.clone()]),
            f("ADD", &[bad_double.clone(), num("1")]),
            f("ADD", &[num("1"), bad_double.clone()]),
            f("FLOAT_DIV", &[bad_double.clone(), t("X")]),
            f("FLOAT_DIV", &[t("X"), bad_double.clone()]),
            f("NEG", std::slice::from_ref(&bad_double)),
            json!({"type": "function_scalar_case", "basis": bad_text, "arguments": [text("a")], "results": [num("1")]}),
            case(vec![bad_bool], vec![num("1")]),
            case(vec![gt.clone()], vec![bad_double.clone()]),
            case(vec![gt.clone()], vec![num("1"), bad_double]),
        ] {
            assert!(projected(&e).starts_with("not translatable to Cypher: "), "{e}");
        }
        // MIN inside arithmetic has its argument's kind; inside AVG its argument's error.
        assert!(item(&f("ADD", &[agg("MIN", &t("K")), num("1")])).is_ok());
        assert_eq!(
            projected(&agg("AVG", &f("ADD", &[agg("MIN", &nope), num("1")]))),
            unknown
        );
        // An AVG inside arithmetic is a DOUBLE.
        let avg = json!({"type": "literal_double", "value": "2"});
        assert!(
            item(&f("FLOAT_DIV", &[agg("AVG", &t("K")), avg]))
                .unwrap()
                .cypher()
                .contains("toFloat(sum(")
        );
        // SUBSTR of a number.
        assert!(projected(&f("SUBSTR", &[t("K"), num("1")])).contains("function SUBSTR"));
    }

    #[test]
    fn grouping_on_a_normalised_key_takes_two_phases() {
        let agg = |name: &str, x: Option<Value>, distinct: bool| match x {
            Some(x) => {
                json!({"type": "function_aggregate", "name": name, "distinct": distinct, "arguments": [x]})
            }
            None => json!({"type": "function_aggregate", "name": name}),
        };
        let grouped = |aggs: Vec<Value>| -> String {
            let mut list = vec![t("NAME"), t("K")];
            list.extend(aggs);
            let s: Select =
                serde_json::from_value(json!({"from": table("N_T", "T"), "aggregationType": "group_by",
                "groupBy": [t("NAME"), t("K")], "selectList": list}))
                .unwrap();
            compile(&s, &typed()).unwrap().cypher()
        };
        let all = grouped(vec![
            agg("COUNT", None, false),
            agg("COUNT", Some(t("X")), false),
            agg("SUM", Some(t("K")), false),
            agg("MIN", Some(t("X")), false),
            agg("MAX", Some(t("NAME")), false),
            agg("AVG", Some(t("K")), false),
        ]);
        assert_eq!(
            all,
            format!(
                "MATCH (t_n:`T`)\n\
                 WITH t_n.`name` AS k0, t_n.`k` AS k1, count(*) AS m0, count({x}) AS m1, \
                 CASE WHEN count(t_n.`k`) = 0 THEN null ELSE sum(t_n.`k`) END AS m2, min({x}) AS m3, max({NAME}) AS m4, \
                 count(t_n.`k`) AS n5, CASE WHEN count(t_n.`k`) = 0 THEN null ELSE sum(t_n.`k`) END AS m5\n\
                 WITH CASE WHEN k0 = '' THEN null ELSE k0 END AS g0, k1 AS g1, \
                 CASE WHEN count(m0) = 0 THEN null ELSE sum(m0) END AS a0, CASE WHEN count(m1) = 0 THEN null ELSE sum(m1) END AS a1, \
                 CASE WHEN count(m2) = 0 THEN null ELSE sum(m2) END AS a2, min(m3) AS a3, max(m4) AS a4, \
                 CASE WHEN count(m5) = 0 THEN null ELSE toFloat(sum(m5)) / sum(n5) END AS a5\n\
                 WITH g0 AS c0, g1 AS c1, a0 AS c2, a1 AS c3, a2 AS c4, a3 AS c5, a4 AS c6, a5 AS c7\n\
                 RETURN c0, c1, c2, c3, c4, c5, c6, c7",
                x = "CASE WHEN t_n.`x` <> t_n.`x` THEN null ELSE t_n.`x` END"
            )
        );
        // A DISTINCT aggregate cannot be merged: one phase.
        assert!(!grouped(vec![agg("COUNT", Some(t("K")), true)]).contains(" AS k0"));
        assert!(!grouped(vec![agg("AVG", Some(t("K")), true)]).contains(" AS k0"));
    }

    #[test]
    fn expressions_over_groups_and_aggregates() {
        let count = json!({"type": "function_aggregate", "name": "COUNT"});
        let lower = f("LOWER", &[t("NAME")]);
        let s: Select = serde_json::from_value(json!({
            "from": table("N_T", "T"), "aggregationType": "group_by", "groupBy": [lower.clone()],
            "selectList": [lower, f("ADD", &[count.clone(), num("1")]),
                json!({"type": "function_scalar_case", "arguments": [json!({"type": "predicate_less", "left": num("2"), "right": count.clone()})], "results": [text("many")]})],
            "selectListDataTypes": [{"type": "VARCHAR", "size": 2000}, {"type": "DECIMAL", "precision": 19, "scale": 0}, {"type": "CHAR", "size": 4}],
            "having": {"type": "predicate_between", "expression": {"type": "function_aggregate", "name": "max", "arguments": [t("K")]}, "left": num("1"), "right": num("50")},
            "orderBy": [{"expression": f("NEG", &[count])}]
        }))
        .unwrap();
        let p = compile(&s, &typed()).unwrap();
        assert_eq!(
            p.cypher(),
            format!(
                "MATCH (t_n:`T`)\nWITH toLower({NAME}) AS g0, count(*) AS a0, max(t_n.`k`) AS a1\n\
                 WITH * WHERE ($p0 <= a1 AND a1 <= $p1)\n\
                 WITH g0 AS c0, (a0 + $p2) AS c1, CASE WHEN CASE WHEN ($p3 < a0) THEN $p4 END = '' THEN null ELSE \
                 CASE WHEN ($p3 < a0) THEN $p4 END END AS c2, (-a0) AS o0\n\
                 RETURN c0, c1, c2 ORDER BY o0 IS NULL ASC, o0 ASC"
            )
        );
        assert_eq!(p.emits[2].sql(), "CHAR(4) UTF8");
    }
}
