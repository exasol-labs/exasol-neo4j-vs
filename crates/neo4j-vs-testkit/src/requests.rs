//! A generator of pushdown requests over the test schema ([`crate::model::tables`]): joins of every type,
//! ID equalities and arbitrary ON conditions, filters with every predicate, aggregation, HAVING,
//! ordering and limits, scalar functions and `CASE` (in filters, select lists, group keys and over
//! aggregates). Driven by a seed so that property tests and fuzz targets share it.

use neo4j_vs_core::catalog::{ColumnNotes, column_notes};
use neo4j_vs_core::request::{
    DataType, Expr, Flag, From, JoinType, Limit, NumText, OrderBy, Select, TableMetadata,
};

use crate::model::Rng;

#[derive(Debug, Clone)]
struct Column {
    alias: String,
    table: String,
    name: String,
    id: bool,
    data_type: DataType,
}

impl Column {
    fn expr(&self) -> Expr {
        Expr::column(&self.alias, &self.table, &self.name)
    }

    fn kind(&self) -> char {
        if self.data_type.is_text() {
            'S'
        } else if self.data_type.kind == "DOUBLE" {
            'D'
        } else {
            'N'
        }
    }
}

struct Gen<'a> {
    rng: &'a mut Rng,
    cols: Vec<Column>,
}

#[allow(clippy::unnecessary_box_returns)] // the request model boxes sub-expressions
fn b(e: Expr) -> Box<Expr> {
    Box::new(e)
}

fn and(mut xs: Vec<Expr>) -> Option<Expr> {
    match xs.len() {
        0 => None,
        1 => xs.pop(),
        _ => Some(Expr::PredicateAnd { expressions: xs }),
    }
}

impl Gen<'_> {
    fn pick_col(&mut self, pred: impl Fn(&Column) -> bool) -> Option<Column> {
        let c: Vec<&Column> = self.cols.iter().filter(|c| pred(c)).collect();
        self.rng.pick(&c).map(|c| (*c).clone())
    }

    fn literal(&mut self, c: &Column) -> Expr {
        let r = &mut *self.rng;
        match c.kind() {
            'S' if c.id => Expr::LiteralString {
                value: format!("{}{}", if r.chance(80) { "n" } else { "r" }, r.below(6)),
            },
            'S' => Expr::LiteralString {
                value: ["ab", "b", "Ab%", "x_y", "zz", "5", "05"]
                    .get(r.below(7))
                    .copied()
                    .unwrap_or("b")
                    .to_owned(),
            },
            'D' if r.chance(50) => Expr::LiteralDouble {
                value: NumText(
                    ["0.5", "-1.5", "2", "1E0"]
                        .get(r.below(4))
                        .copied()
                        .unwrap_or("0")
                        .to_owned(),
                ),
            },
            _ => Expr::LiteralExactnumeric {
                value: NumText(
                    ["0", "1", "2", "-1", "1.5"]
                        .get(r.below(5))
                        .copied()
                        .unwrap_or("0")
                        .to_owned(),
                ),
            },
        }
    }

    /// A scalar function or `CASE` over one column, and the type Exasol would give it.
    fn scalar(&mut self) -> Option<(Expr, DataType)> {
        let col = self.pick_col(|c| !c.id)?;
        let x = col.expr();
        let call = |name: &str, arguments: Vec<Expr>| Expr::FunctionScalar {
            name: name.into(),
            arguments,
        };
        let num = |v: &str| Expr::LiteralExactnumeric {
            value: NumText(v.into()),
        };
        let text = |v: &str| Expr::LiteralString { value: v.into() };
        let rng = &mut *self.rng;
        let pick = |rng: &mut Rng, items: &[&str]| {
            items
                .get(rng.below(items.len()))
                .copied()
                .unwrap_or("1")
                .to_owned()
        };
        Some(match col.kind() {
            'S' => {
                let e = match rng.below(6) {
                    0 => call("LOWER", vec![x]),
                    1 => call("UPPER", vec![x]),
                    2 => {
                        let mut args = vec![x, num(&pick(rng, &["0", "1", "2", "4"]))];
                        if rng.chance(60) {
                            args.push(num(&pick(rng, &["0", "1", "3"])));
                        }
                        call("SUBSTR", args)
                    }
                    3 => {
                        let other = match rng.below(3) {
                            0 => Expr::LiteralNull,
                            1 => text(&pick(rng, &["-", "", "b"])),
                            _ => x.clone(),
                        };
                        call("CONCAT", vec![x, other, text("!")])
                    }
                    4 => Expr::FunctionScalarCase {
                        name: Some("CASE".into()),
                        arguments: vec![text("ab"), text("b")],
                        basis: Some(b(x)),
                        results: vec![text("one"), text("")],
                    },
                    _ => Expr::FunctionScalarCase {
                        name: Some("CASE".into()),
                        arguments: vec![Expr::PredicateIsNotNull {
                            expression: b(x.clone()),
                        }],
                        results: vec![x, text("zz")],
                        basis: None,
                    },
                };
                (e, DataType::varchar(2000))
            }
            'D' => {
                let e = match rng.below(4) {
                    0 => call(
                        "FLOAT_DIV",
                        vec![
                            x,
                            Expr::LiteralDouble {
                                value: NumText(pick(rng, &["2", "0.5"])),
                            },
                        ],
                    ),
                    1 => call("ADD", vec![x, num(&pick(rng, &["1", "-2"]))]),
                    2 => call("NEG", vec![x]),
                    // A DOUBLE times an exact decimal literal: refused, so the fallback plans answer it.
                    _ => call("MULT", vec![x, num("1.5")]),
                };
                (e, DataType::simple("DOUBLE"))
            }
            _ => {
                let e = match rng.below(5) {
                    0 => call("ADD", vec![x, num(&pick(rng, &["1", "-2"]))]),
                    1 => call("SUB", vec![num("10"), x]),
                    2 => call("MULT", vec![x, num(&pick(rng, &["3", "0"]))]),
                    3 => call("NEG", vec![x]),
                    _ => Expr::FunctionScalarCase {
                        name: Some("CASE".into()),
                        arguments: vec![Expr::PredicateLess {
                            left: b(num("0")),
                            right: b(x.clone()),
                        }],
                        results: vec![x, num("-7")],
                        basis: None,
                    },
                };
                (e, DataType::decimal(20, 0))
            }
        })
    }

    /// A literal comparable with a scalar of `dt`.
    fn literal_for(&mut self, dt: &DataType) -> Expr {
        let r = &mut *self.rng;
        if dt.is_text() {
            Expr::LiteralString {
                value: ["ab", "b", "one", "zz", "a!", "Ab"]
                    .get(r.below(6))
                    .copied()
                    .unwrap_or("b")
                    .to_owned(),
            }
        } else {
            Expr::LiteralExactnumeric {
                value: NumText(
                    ["0", "1", "-1", "3"]
                        .get(r.below(4))
                        .copied()
                        .unwrap_or("0")
                        .to_owned(),
                ),
            }
        }
    }

    /// A comparison of a scalar function with a literal.
    fn scalar_predicate(&mut self) -> Option<Expr> {
        let (e, dt) = self.scalar()?;
        let l = self.literal_for(&dt);
        Some(if self.rng.chance(50) {
            Expr::PredicateEqual {
                left: b(e),
                right: b(l),
            }
        } else {
            Expr::PredicateLess {
                left: b(l),
                right: b(e),
            }
        })
    }

    /// Up to `n` items, each a scalar function with probability `scalar` percent, else a column `pick`
    /// gives; with their types.
    fn typed_items(
        &mut self,
        n: usize,
        scalar: usize,
        pick: fn(&mut Self) -> Option<Column>,
    ) -> (Vec<Expr>, Vec<DataType>) {
        let mut items = Vec::new();
        let mut types = Vec::new();
        for _ in 0..n {
            let item = if self.rng.chance(scalar) {
                self.scalar()
            } else {
                pick(self).map(|c| (c.expr(), c.data_type))
            };
            if let Some((e, t)) = item {
                items.push(e);
                types.push(t);
            }
        }
        (items, types)
    }

    /// A select-list aggregate, or arithmetic or a `CASE` over `COUNT(*)` (Exasol pushes both after
    /// the aggregation; `COUNT` is a number whatever it counts); with its type.
    fn aggregate_item(&mut self) -> (Expr, DataType) {
        let a = self.aggregate();
        let count = Expr::FunctionAggregate {
            name: "COUNT".into(),
            distinct: None,
            arguments: None,
        };
        let one = Expr::LiteralExactnumeric {
            value: NumText("1".into()),
        };
        match self.rng.below(8) {
            0 => (
                Expr::FunctionScalar {
                    name: "ADD".into(),
                    arguments: vec![count, one],
                },
                DataType::decimal(19, 0),
            ),
            1 => (
                Expr::FunctionScalarCase {
                    name: Some("CASE".into()),
                    arguments: vec![Expr::PredicateLess {
                        left: b(one),
                        right: b(count),
                    }],
                    results: vec![Expr::LiteralString { value: "many".into() }],
                    basis: None,
                },
                DataType::varchar(4),
            ),
            _ => (a, DataType::decimal(18, 0)),
        }
    }

    /// A `LIKE` on a text column (with an `ESCAPE` sometimes), or `x IS NULL` when there is none.
    fn like(&mut self, x: Expr) -> Expr {
        match self.pick_col(|o| o.kind() == 'S' && !o.id) {
            Some(s) => {
                let pattern = ["a%", "%b", "_b", "%", "x\\_y", "A%%"]
                    .get(self.rng.below(6))
                    .copied()
                    .unwrap_or("%");
                let escape_char = self
                    .rng
                    .chance(30)
                    .then(|| b(Expr::LiteralString { value: "\\".into() }));
                Expr::PredicateLike {
                    expression: b(s.expr()),
                    pattern: b(Expr::LiteralString {
                        value: pattern.into(),
                    }),
                    escape_char,
                }
            }
            None => Expr::PredicateIsNull { expression: b(x) },
        }
    }

    fn predicate(&mut self, depth: usize) -> Option<Expr> {
        let c = self.pick_col(|_| true)?;
        let x = c.expr();
        if self.rng.chance(12) {
            return self
                .scalar_predicate()
                .or(Some(Expr::PredicateIsNull { expression: b(x) }));
        }
        Some(match self.rng.below(if depth > 1 { 9 } else { 11 }) {
            0 | 1 => {
                let l = match self.rng.below(20) {
                    0 => Expr::LiteralNull,
                    _ => self.literal(&c),
                };
                let (l, r) = if self.rng.chance(30) { (l, x) } else { (x, l) };
                match self.rng.below(6) {
                    0 => Expr::PredicateEqual {
                        left: b(l),
                        right: b(r),
                    },
                    1 => Expr::PredicateNotequal {
                        left: b(l),
                        right: b(r),
                    },
                    2 => Expr::PredicateLess {
                        left: b(l),
                        right: b(r),
                    },
                    3 => Expr::PredicateLessequal {
                        left: b(l),
                        right: b(r),
                    },
                    4 => Expr::PredicateGreater {
                        left: b(l),
                        right: b(r),
                    },
                    _ => Expr::PredicateGreaterequal {
                        left: b(l),
                        right: b(r),
                    },
                }
            }
            2 => {
                let kind = c.kind();
                let other = self
                    .pick_col(|o| o.kind() == kind || (kind != 'S' && o.kind() != 'S'))
                    .map_or(x.clone(), |o| o.expr());
                Expr::PredicateEqual {
                    left: b(x),
                    right: b(other),
                }
            }
            3 => Expr::PredicateIsNull { expression: b(x) },
            4 => Expr::PredicateIsNotNull { expression: b(x) },
            5 => Expr::PredicateBetween {
                expression: b(x),
                left: b(self.literal(&c)),
                right: b(self.literal(&c)),
            },
            6 => {
                let mut arguments: Vec<Expr> = (0..=self.rng.below(3)).map(|_| self.literal(&c)).collect();
                if self.rng.chance(30) {
                    arguments.push(Expr::LiteralNull);
                }
                Expr::PredicateInConstlist {
                    expression: b(x),
                    arguments,
                }
            }
            7 | 8 => self.like(x),
            9 => Expr::PredicateNot {
                // A nested predicate exists whenever this one does (both need only a column).
                expression: b(self
                    .predicate(depth + 1)
                    .unwrap_or(Expr::PredicateIsNull { expression: b(x) })),
            },
            _ => {
                let expressions = (0..2).filter_map(|_| self.predicate(depth + 1)).collect();
                if self.rng.chance(50) {
                    Expr::PredicateOr { expressions }
                } else {
                    Expr::PredicateAnd { expressions }
                }
            }
        })
    }

    /// A select-list column, biased towards the ID columns of the last joined alias (the columns whose
    /// NULLs depend on how an outer join's variables are shared).
    fn select_col(&mut self) -> Option<Column> {
        let last = self.cols.last().map(|c| c.alias.clone()).unwrap_or_default();
        if self.rng.chance(30)
            && let Some(c) = self.pick_col(|c| c.id && c.alias == last)
        {
            return Some(c);
        }
        self.pick_col(|_| true)
    }

    /// A HAVING condition over aggregates and group keys.
    fn having(&mut self, keys: &[Expr]) -> Expr {
        let lit = |g: &mut Self| Expr::LiteralExactnumeric {
            value: NumText(g.rng.below(3).to_string()),
        };
        match self.rng.below(7) {
            0 => {
                let (a, l) = (self.aggregate(), lit(self));
                Expr::PredicateLess {
                    left: b(l),
                    right: b(a),
                }
            }
            1 => {
                let (a, l) = (self.aggregate(), lit(self));
                Expr::PredicateEqual {
                    left: b(a),
                    right: b(l),
                }
            }
            2 => {
                let (a, l) = (self.aggregate(), lit(self));
                Expr::PredicateNotequal {
                    left: b(a),
                    right: b(l),
                }
            }
            3 => {
                let (a, l) = (self.aggregate(), lit(self));
                Expr::PredicateLessequal {
                    left: b(a),
                    right: b(l),
                }
            }
            4 => Expr::PredicateNot {
                expression: b(self.having(keys)),
            },
            5 => {
                let expressions = vec![self.having(keys), self.having(keys)];
                if self.rng.chance(50) {
                    Expr::PredicateAnd { expressions }
                } else {
                    Expr::PredicateOr { expressions }
                }
            }
            _ => match self.rng.pick(keys).cloned() {
                // A group key compared with NULL or TRUE: never true, but a valid request.
                Some(k) if self.rng.chance(50) => Expr::PredicateEqual {
                    left: b(k),
                    right: b(Expr::LiteralNull),
                },
                Some(k) => Expr::PredicateOr {
                    expressions: vec![
                        Expr::PredicateIsNull { expression: b(k) },
                        Expr::LiteralBool { value: Flag(true) },
                    ],
                },
                None => Expr::PredicateLess {
                    left: b(lit(self)),
                    right: b(self.aggregate()),
                },
            },
        }
    }

    /// An ID equality between a column of the new alias and an earlier one, when both have ID columns.
    fn id_equality(&mut self, new_alias: &str) -> Option<Expr> {
        let mine = self.pick_col(|c| c.id && c.alias == new_alias);
        let (mine, other) = mine.zip(self.pick_col(|c| c.id && c.alias != new_alias))?;
        let (l, r) = if self.rng.chance(50) {
            (mine, other)
        } else {
            (other, mine)
        };
        Some(Expr::PredicateEqual {
            left: b(l.expr()),
            right: b(r.expr()),
        })
    }

    fn aggregate(&mut self) -> Expr {
        let c = self.pick_col(|_| true);
        let name = ["COUNT", "sum", "min", "max", "AVG", "COUNT"]
            .get(self.rng.below(6))
            .copied()
            .unwrap_or("COUNT");
        match c {
            Some(c) if !(name == "COUNT" && self.rng.chance(30)) => {
                let numeric = self.pick_col(|c| c.kind() != 'S');
                let arg = if matches!(name, "sum" | "AVG") {
                    numeric.unwrap_or(c)
                } else {
                    c
                };
                let distinct = matches!(name, "COUNT" | "sum")
                    .then(|| self.rng.chance(30))
                    .filter(|d| *d);
                Expr::FunctionAggregate {
                    name: name.to_owned(),
                    distinct,
                    arguments: Some(vec![arg.expr()]),
                }
            }
            _ => Expr::FunctionAggregate {
                name: "COUNT".into(),
                distinct: None,
                arguments: None,
            },
        }
    }
}

fn columns(alias: &str, t: &TableMetadata) -> Vec<Column> {
    t.columns
        .iter()
        .map(|c| Column {
            alias: alias.to_owned(),
            table: t.name.clone(),
            name: c.name.clone(),
            id: matches!(
                column_notes(&t.name, c),
                Ok(ColumnNotes::Id { .. } | ColumnNotes::Relid { .. })
            ),
            data_type: c.data_type.clone(),
        })
        .collect()
}

/// A left-deep join tree of one to three aliases (rarely bushy).
fn join_tree(g: &mut Gen<'_>, tables: &[TableMetadata]) -> Option<From> {
    let n = 1 + g.rng.below(3);
    let mut from: Option<From> = None;
    for i in 0..n {
        let t = g.rng.pick(tables).cloned()?;
        let alias = format!("T{i}");
        g.cols.extend(columns(&alias, &t));
        let table = From::Table {
            name: t.name.clone(),
            alias: Some(alias.clone()),
        };
        from = Some(match from {
            None => table,
            Some(left) => {
                let join_type = match g.rng.below(20) {
                    0..=9 => JoinType::Inner,
                    10..=15 => JoinType::LeftOuter,
                    16 | 17 => JoinType::RightOuter,
                    _ => JoinType::FullOuter,
                };
                let mut conds = Vec::new();
                if g.rng.chance(85) {
                    conds.extend(g.id_equality(&alias));
                }
                if g.rng.chance(25) || conds.is_empty() {
                    conds.extend(g.predicate(0));
                }
                let condition = and(conds).unwrap_or(Expr::LiteralBool { value: Flag(true) });
                // Rarely bushy: (left) JOIN (table) becomes table JOIN (left), an inner join with a join on its right.
                if join_type == JoinType::Inner && g.rng.chance(5) {
                    From::Join {
                        join_type,
                        left: Box::new(table),
                        right: Box::new(left),
                        condition,
                    }
                } else {
                    From::Join {
                        join_type,
                        left: Box::new(left),
                        right: Box::new(table),
                        condition,
                    }
                }
            }
        });
    }
    from
}

/// A random request over `tables`.
#[must_use]
pub fn request(rng: &mut Rng, tables: &[TableMetadata]) -> Select {
    let mut g = Gen { rng, cols: vec![] };
    let from = join_tree(&mut g, tables);
    let from = from.unwrap_or(From::Table {
        name: "N_A".into(),
        alias: None,
    });
    let mut conjuncts = Vec::new();
    for _ in 0..g.rng.below(4) {
        let p = if g.rng.chance(20) {
            g.id_equality("T1").or_else(|| g.predicate(0))
        } else {
            g.predicate(0)
        };
        conjuncts.extend(p);
    }
    let filter = and(conjuncts);
    let mut select = Select {
        from,
        filter,
        select_list: None,
        select_list_data_types: None,
        aggregation_type: None,
        group_by: None,
        having: None,
        order_by: None,
        limit: None,
    };
    match g.rng.below(10) {
        0 => {}
        1 => select.select_list = Some(vec![]),
        2..=5 => {
            let n = g.rng.below(3) + 1;
            let (items, types) = g.typed_items(n, 25, Gen::select_col);
            select.select_list = Some(items);
            select.select_list_data_types = Some(types);
        }
        _ => {
            let n = g.rng.below(3);
            let (keys, mut types) = g.typed_items(n, 20, |g| g.pick_col(|_| true));
            let mut items = keys.clone();
            for _ in 0..=g.rng.below(2) {
                let (e, t) = g.aggregate_item();
                items.push(e);
                types.push(t);
            }
            if g.rng.chance(40) {
                select.having = Some(g.having(&keys));
            }
            select.select_list_data_types = Some(types);
            select.aggregation_type = Some(
                if keys.is_empty() {
                    "single_group"
                } else {
                    "group_by"
                }
                .to_owned(),
            );
            select.group_by = (!keys.is_empty()).then_some(keys);
            select.select_list = Some(items);
        }
    }
    // Ordering covers the whole select list, so ties are identical rows and a LIMIT is deterministic.
    if let Some(items) = select.select_list.as_ref().filter(|l| !l.is_empty())
        && g.rng.chance(50)
    {
        {
            let order = items
                .iter()
                .map(|e| OrderBy {
                    expression: e.clone(),
                    is_ascending: g.rng.chance(50),
                    nulls_last: g.rng.chance(50),
                })
                .collect();
            select.order_by = Some(order);
            if g.rng.chance(50) {
                let offset = g.rng.below(3) as u64;
                select.limit = Some(Limit {
                    num_elements: g.rng.below(5) as u64,
                    offset: (offset > 0).then_some(offset),
                });
            }
        }
    }
    select
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without tables, or without columns, the generator still returns a request (over `N_A`).
    #[test]
    fn an_empty_schema_still_gives_requests() {
        let bare = TableMetadata {
            comment: None,
            name: "T".into(),
            adapter_notes: None,
            columns: vec![],
        };
        for seed in 0..200 {
            let mut rng = Rng::new(seed);
            assert!(request(&mut rng, &[]).filter.is_none());
            assert!(request(&mut rng, std::slice::from_ref(&bare)).filter.is_none());
        }
    }
}
