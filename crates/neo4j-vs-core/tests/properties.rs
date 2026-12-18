//! The nine property invariants of the pushdown compiler (plan §5.2). Not compiled under coverage
//! instrumentation (§5.3). Cases come from seeds: `neo4j_vs_testkit::equivalence::case` builds a random graph
//! and a random request over the test schema; `PROPTEST_CASES` raises the count (nightly: 100 000).
#![cfg(not(coverage))]
#![allow(clippy::expect_used, clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};

use neo4j_vs_core::catalog::{
    ColumnNotes, NodeTypeProperty, RelTypeProperty, TableNotes, build, column_notes, table_notes,
};
use neo4j_vs_core::cypher::{CExpr, escape_identifier};
use neo4j_vs_core::fallback::{Strategy, pushdown};
use neo4j_vs_core::plan::{Clause, CypherPlan, Fragment, compile};
use neo4j_vs_core::request::{
    DataType, Expr, From, JoinType, NumText, PushdownCall, SchemaMetadataInfo, Select, TableMetadata,
};
use neo4j_vs_core::semantics::{count_type, sum_type};
use neo4j_vs_core::{CompileError, Invalid};
use neo4j_vs_testkit::equivalence::{Case, case, check};
use neo4j_vs_testkit::model::Rng;
use neo4j_vs_testkit::{identifier, parse_quoted_identifier};
use proptest::prelude::*;

fn call(c: &Case) -> PushdownCall {
    let properties = BTreeMap::from([("CONNECTION_NAME".to_owned(), "NEO4J".to_owned())]);
    PushdownCall {
        schema_metadata_info: SchemaMetadataInfo {
            name: "VS".into(),
            properties,
        },
        involved_tables: c.tables.clone(),
        pushdown_request: c.select.clone(),
    }
}

fn the_case(seed: u64) -> Case {
    case(seed).expect("the test schema builds")
}

/// Every literal of the request, rewritten by `f`.
fn map_literals(e: &mut Expr, f: &mut impl FnMut(&mut Expr)) {
    match e {
        Expr::LiteralString { .. } | Expr::LiteralExactnumeric { .. } | Expr::LiteralDouble { .. } => f(e),
        Expr::PredicateAnd { expressions } | Expr::PredicateOr { expressions } => {
            for x in expressions {
                map_literals(x, f);
            }
        }
        Expr::PredicateNot { expression }
        | Expr::PredicateIsNull { expression }
        | Expr::PredicateIsNotNull { expression } => {
            map_literals(expression, f);
        }
        Expr::PredicateEqual { left, right }
        | Expr::PredicateNotequal { left, right }
        | Expr::PredicateLess { left, right }
        | Expr::PredicateLessequal { left, right }
        | Expr::PredicateGreater { left, right }
        | Expr::PredicateGreaterequal { left, right } => {
            map_literals(left, f);
            map_literals(right, f);
        }
        Expr::PredicateBetween {
            expression,
            left,
            right,
        } => {
            map_literals(expression, f);
            map_literals(left, f);
            map_literals(right, f);
        }
        Expr::PredicateInConstlist {
            expression,
            arguments,
        } => {
            map_literals(expression, f);
            for x in arguments {
                map_literals(x, f);
            }
        }
        Expr::PredicateLike {
            expression, pattern, ..
        } => {
            map_literals(expression, f);
            map_literals(pattern, f);
        }
        Expr::FunctionAggregate { arguments, .. } => {
            for x in arguments.iter_mut().flatten() {
                map_literals(x, f);
            }
        }
        Expr::FunctionScalar { arguments, .. } => {
            for x in arguments {
                map_literals(x, f);
            }
        }
        Expr::FunctionScalarCase {
            arguments,
            basis,
            results,
            ..
        } => {
            for x in arguments
                .iter_mut()
                .chain(basis.iter_mut().map(AsMut::as_mut))
                .chain(results)
            {
                map_literals(x, f);
            }
        }
        Expr::Column { .. } | Expr::LiteralNull | Expr::LiteralBool { .. } => {}
    }
}

fn exprs_mut(s: &mut Select) -> Vec<&mut Expr> {
    let mut v: Vec<&mut Expr> = Vec::new();
    v.extend(s.filter.iter_mut());
    v.extend(s.having.iter_mut());
    v.extend(s.select_list.iter_mut().flatten());
    v.extend(s.group_by.iter_mut().flatten());
    v.extend(s.order_by.iter_mut().flatten().map(|o| &mut o.expression));
    v
}

fn map_join_conditions(f: &mut From, g: &mut impl FnMut(&mut Expr)) {
    if let From::Join {
        left,
        right,
        condition,
        ..
    } = f
    {
        map_join_conditions(left, g);
        map_join_conditions(right, g);
        g(condition);
    }
}

fn map_all_literals(s: &mut Select, f: &mut impl FnMut(&mut Expr)) {
    map_join_conditions(&mut s.from, &mut |c| map_literals(c, f));
    for e in exprs_mut(s) {
        map_literals(e, f);
    }
}

/// Variables bound by a match clause.
fn bound_by(f: &Fragment) -> Vec<String> {
    match f {
        Fragment::Node { var, .. } => vec![var.clone()],
        Fragment::List { var, index, .. } => vec![var.clone(), index.clone()],
        Fragment::Rel { start, rel, end, .. } => vec![start.clone(), rel.clone(), end.clone()],
        Fragment::BagPattern { vars, .. } => vars.iter().map(|(_, v)| v.clone()).collect(),
        Fragment::DistinctPattern { returns, .. } => returns.clone(),
        Fragment::Call {
            matched,
            returns,
            nodes,
            ..
        } => matched
            .iter()
            .chain(returns.iter().map(|(_, v)| v))
            .chain(nodes.iter().map(|(_, v)| v))
            .cloned()
            .collect(),
    }
}

fn reads(e: &CExpr) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    e.variables(&mut out);
    out
}

fn on_of(f: &Fragment) -> &[CExpr] {
    match f {
        Fragment::Node { on, .. } | Fragment::Rel { on, .. } => on,
        _ => &[],
    }
}

/// Invariant 4: every variable is read after a clause binds it; filters sit directly after a match.
fn placement(plan: &CypherPlan) -> Result<(), String> {
    let mut bound: BTreeSet<String> = BTreeSet::new();
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut previous_was_match = false;
    let mut aggregated = false;
    for c in &plan.clauses {
        match c {
            Clause::Match { fragment, .. } => {
                if let Fragment::DistinctPattern { imports, .. } = fragment
                    && let Some(v) = imports.iter().find(|v| !bound.contains(*v))
                {
                    return Err(format!("CALL imports unbound {v}"));
                }
                bound.extend(bound_by(fragment));
                for x in on_of(fragment) {
                    if let Some(v) = reads(x).difference(&bound).next() {
                        return Err(format!("ON reads {v} before it is bound"));
                    }
                }
                previous_was_match = true;
            }
            Clause::Filter(xs) => {
                if !aggregated && !previous_was_match {
                    return Err("a filter does not follow the match that makes it evaluable".into());
                }
                for x in xs {
                    if let Some(v) = reads(x).difference(&bound).next() {
                        return Err(format!("filter reads {v} before it is bound"));
                    }
                }
                previous_was_match = false;
            }
            Clause::Aggregate(items) => {
                for (x, n) in items {
                    if let Some(v) = reads(x).difference(&bound).next() {
                        return Err(format!("aggregation reads {v} before it is bound"));
                    }
                    names.insert(n.clone());
                }
                aggregated = true;
                previous_was_match = false;
            }
        }
    }
    for x in plan.projection.iter().chain(plan.order.iter().map(|o| &o.key)) {
        let scope = if aggregated { &names } else { &bound };
        if let Some(v) = reads(x).difference(scope).next() {
            return Err(format!("projection reads {v} out of scope"));
        }
    }
    Ok(())
}

fn alias_table<'a>(s: &Select, tables: &'a [TableMetadata], alias: &str) -> Option<&'a TableMetadata> {
    let (_, table) = s.from.aliases().into_iter().find(|(a, _)| a == alias)?;
    tables.iter().find(|t| t.name == table)
}

fn column_type(s: &Select, tables: &[TableMetadata], e: &Expr) -> Option<DataType> {
    let Expr::Column { name, .. } = e else { return None };
    alias_table(s, tables, e.alias()?)?
        .columns
        .iter()
        .find(|c| c.name == *name)
        .map(|c| c.data_type.clone())
}

/// Invariant 3: the types of the emitted columns, computed independently of the compiler.
fn expected_types(s: &Select, tables: &[TableMetadata]) -> Option<Vec<String>> {
    let types = match &s.select_list {
        None => s
            .from
            .aliases()
            .iter()
            .filter_map(|(_, t)| tables.iter().find(|x| x.name == *t))
            .flat_map(|t| t.columns.iter().map(|c| c.data_type.clone()))
            .collect(),
        Some(l) if l.is_empty() => vec![DataType::simple("BOOLEAN")],
        Some(l) => l
            .iter()
            .enumerate()
            .map(|(i, e)| match e {
                Expr::Column { .. } => column_type(s, tables, e),
                Expr::FunctionAggregate { name, arguments, .. } => {
                    let arg = arguments.as_ref().and_then(|a| a.first());
                    match (name.to_ascii_uppercase().as_str(), arg) {
                        ("COUNT", _) => Some(count_type()),
                        ("AVG", _) => Some(DataType::simple("DOUBLE")),
                        // An aggregate of a scalar function: the type Exasol gives.
                        (_, Some(a)) if !matches!(a, Expr::Column { .. }) => {
                            s.select_list_data_types.as_ref()?.get(i).cloned()
                        }
                        ("SUM", a) => column_type(s, tables, a?).map(|t| sum_type(&t)),
                        (_, a) => column_type(s, tables, a?),
                    }
                }
                // Scalar functions and literals: the type Exasol gives.
                Expr::FunctionScalar { .. }
                | Expr::FunctionScalarCase { .. }
                | Expr::LiteralNull
                | Expr::LiteralBool { .. }
                | Expr::LiteralString { .. }
                | Expr::LiteralExactnumeric { .. }
                | Expr::LiteralDouble { .. } => s.select_list_data_types.as_ref()?.get(i).cloned(),
                _ => Some(DataType::simple("BOOLEAN")),
            })
            .collect::<Option<Vec<_>>>()?,
    };
    Some(types.iter().map(DataType::sql).collect())
}

fn is_id_equality(s: &Select, tables: &[TableMetadata], e: &Expr) -> bool {
    let is_id = |x: &Expr| {
        let Expr::Column { name, .. } = x else {
            return false;
        };
        x.alias()
            .and_then(|a| alias_table(s, tables, a))
            .and_then(|t| {
                t.columns
                    .iter()
                    .find(|c| c.name == *name)
                    .map(|c| column_notes(&t.name, c))
            })
            .is_some_and(|n| matches!(n, Ok(ColumnNotes::Id { .. })))
    };
    matches!(e, Expr::PredicateEqual { left, right } if is_id(left) && is_id(right))
}

/// Invariant 5: the same request with its ID equalities reordered and their operands swapped.
fn shuffle_equalities(s: &Select, tables: &[TableMetadata], rng: &mut Rng) -> Select {
    let mut out = s.clone();
    let flip = |e: &mut Expr, rng: &mut Rng| {
        if let Expr::PredicateEqual { left, right } = e
            && rng.chance(50)
        {
            std::mem::swap(left, right);
        }
    };
    let reorder = |e: &mut Expr, rng: &mut Rng| {
        let Expr::PredicateAnd { expressions } = e else {
            if is_id_equality(s, tables, e) {
                flip(e, rng);
            }
            return;
        };
        let slots: Vec<usize> = (0..expressions.len())
            .filter(|i| expressions.get(*i).is_some_and(|x| is_id_equality(s, tables, x)))
            .collect();
        let mut eqs: Vec<Expr> = slots
            .iter()
            .filter_map(|i| expressions.get(*i).cloned())
            .collect();
        for i in (1..eqs.len()).rev() {
            eqs.swap(i, rng.below(i + 1));
        }
        for (slot, mut e) in slots.into_iter().zip(eqs) {
            flip(&mut e, rng);
            if let Some(x) = expressions.get_mut(slot) {
                *x = e;
            }
        }
    };
    if let Some(f) = out.filter.as_mut() {
        reorder(f, rng);
    }
    map_join_conditions(&mut out.from, &mut |c| reorder(c, rng));
    out
}

fn all_inner(f: &From) -> bool {
    match f {
        From::Table { .. } => true,
        From::Join {
            join_type,
            left,
            right,
            ..
        } => *join_type == JoinType::Inner && all_inner(left) && all_inner(right),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(neo4j_vs_testkit::cases(2_000)))]

    /// 1. Total: every generated request gets an answer, and the strategy is `cypher` exactly when one
    /// Cypher statement compiles.
    #[test]
    fn total(seed in any::<u64>()) {
        let c = the_case(seed);
        let answer = pushdown(&call(&c));
        prop_assert!(answer.is_ok(), "{answer:?}");
        let compiled = compile(&c.select, &c.tables);
        prop_assert!(!matches!(compiled, Err(CompileError::Invalid(_))), "{compiled:?}");
        prop_assert_eq!(answer.map(|a| a.strategy == Strategy::Cypher).ok(), Some(compiled.is_ok()));
    }

    /// 2. Parameterised: the Cypher text depends on the request's shape only; literal values are parameters.
    #[test]
    fn parameterised(seed in any::<u64>()) {
        let c = the_case(seed);
        let Ok(plan) = compile(&c.select, &c.tables) else { return Ok(()) };
        let mut marked = c.select.clone();
        // Equal literals get equal marks: a group key and its occurrence in the select list stay equal.
        let mut marks: BTreeMap<String, usize> = BTreeMap::new();
        map_all_literals(&mut marked, &mut |e| {
            let next = marks.len() + 1;
            let n = *marks.entry(serde_json::to_string(e).unwrap_or_default()).or_insert(next);
            *e = match e {
                Expr::LiteralString { .. } => Expr::LiteralString { value: format!("§{n}'`\"§") },
                Expr::LiteralDouble { .. } => Expr::LiteralDouble { value: NumText(format!("{n}.25")) },
                _ => Expr::LiteralExactnumeric { value: NumText(format!("{}", 900_000 + n)) },
            };
        });
        let marked_plan = compile(&marked, &c.tables);
        prop_assert!(marked_plan.is_ok());
        let text = marked_plan.map(|p| p.cypher()).unwrap_or_default();
        prop_assert_eq!(&text, &plan.cypher());
        prop_assert!(!text.contains('§') && !text.contains("900"), "{}", text);
    }

    /// 3. Shape: one emitted column per select-list item, with the S6 types.
    #[test]
    fn shape(seed in any::<u64>()) {
        let c = the_case(seed);
        let Ok(plan) = compile(&c.select, &c.tables) else { return Ok(()) };
        prop_assert_eq!(plan.emits.len(), plan.projection.len());
        let got: Vec<String> = plan.emits.iter().map(DataType::sql).collect();
        prop_assert_eq!(Some(got), expected_types(&c.select, &c.tables));
    }

    /// 4. Placement: no variable is read before it is bound, and each filter directly follows the match
    /// that completes its tables.
    #[test]
    fn placement_holds(seed in any::<u64>()) {
        let c = the_case(seed);
        if let Ok(plan) = compile(&c.select, &c.tables) {
            prop_assert_eq!(placement(&plan), Ok(()), "{}", plan.cypher());
        }
    }

    /// 5. Unification does not depend on the order of the ID equalities or of their operands. (In a LEFT
    /// JOIN's ON condition an equality may stay a filter of the optional match, kept in request order.)
    #[test]
    fn unification_is_order_independent(seed in any::<u64>(), shuffle in any::<u64>()) {
        let c = the_case(seed);
        if !all_inner(&c.select.from) {
            return Ok(());
        }
        let other = shuffle_equalities(&c.select, &c.tables, &mut Rng::new(shuffle));
        let a = compile(&c.select, &c.tables).map(|p| p.cypher());
        let b = compile(&other, &c.tables).map(|p| p.cypher());
        prop_assert_eq!(a, b);
    }

    /// 6. Ordering: in an all-inner join, no pattern, procedure or list table is matched before a node or
    /// relationship table, except a node table whose variable an earlier pattern table bound: an unfiltered
    /// endpoint is matched after the pattern, which binds it by expanding (P7). A procedure table without
    /// inputs is the exception the other way: it comes before every node and relationship table, so its
    /// call runs once, not once per row (P6-01).
    #[test]
    fn patterns_follow_nodes_and_relationships(seed in any::<u64>()) {
        let c = the_case(seed);
        let Ok(plan) = compile(&c.select, &c.tables) else { return Ok(()) };
        if !all_inner(&c.select.from) {
            return Ok(());
        }
        let mut after = false;
        let mut started = false;
        let mut bound_by_patterns: BTreeSet<String> = BTreeSet::new();
        for cl in &plan.clauses {
            let Clause::Match { fragment, .. } = cl else { continue };
            if let Fragment::Call { matched, imports, .. } = fragment
                && matched.is_empty()
                && imports.is_empty()
            {
                prop_assert!(!started, "an uncorrelated call follows another table: {}", plan.cypher());
                continue;
            }
            started = true;
            match fragment {
                Fragment::BagPattern { vars, .. } | Fragment::DistinctPattern { vars, .. } => {
                    after = true;
                    bound_by_patterns.extend(vars.iter().map(|(_, v)| v.clone()));
                }
                Fragment::List { .. } | Fragment::Call { .. } => after = true,
                Fragment::Node { var, .. } => prop_assert!(!after || bound_by_patterns.contains(var), "{}", plan.cypher()),
                Fragment::Rel { .. } => prop_assert!(!after, "{}", plan.cypher()),
            }
        }
    }

    /// 7. Escaping: every accepted name round-trips through a reference parser of one quoted identifier.
    #[test]
    fn escaped_names_parse_as_exactly_one_identifier(name in identifier()) {
        match escape_identifier(&name) {
            Ok(text) => prop_assert_eq!(parse_quoted_identifier(&text), Some(name)),
            Err(Invalid::EmptyIdentifier) => prop_assert!(name.is_empty()),
            Err(e) => prop_assert_eq!(e, Invalid::BackslashInIdentifier(name.clone())),
        }
    }

    /// 7. Escaping, end to end: a catalog built from arbitrary label, type and property names compiles each
    /// table's scan with those names quoted exactly once; names Neo4j could rewrite are skipped.
    #[test]
    fn catalog_names_are_escaped_in_cypher(label in identifier(), rel in identifier(), prop in identifier()) {
        let nodes = [NodeTypeProperty { labels: vec![label.clone()], property: Some(prop.clone()), types: vec!["String".into()] }];
        let rels = [RelTypeProperty { rel_type: format!(":`{rel}`"), property: Some(prop.clone()), types: vec!["Long".into()] }];
        let cat = build(&nodes, &rels, &BTreeMap::new(), &BTreeMap::new());
        prop_assert!(cat.is_ok());
        for t in cat.map(|c| c.tables).unwrap_or_default() {
            let select = Select {
                from: From::Table { name: t.name.clone(), alias: Some("T".into()) },
                filter: None, select_list: None, select_list_data_types: None, aggregation_type: None,
                group_by: None, having: None, order_by: None, limit: None,
            };
            let plan = compile(&select, std::slice::from_ref(&t));
            prop_assert!(plan.is_ok(), "{plan:?}");
            let text = plan.map(|p| p.cypher()).unwrap_or_default();
            let name = match table_notes(&t) {
                // The catalogue tables name no label or type.
                Ok(TableNotes::AnyNode | TableNotes::AnyRel) => continue,
                Ok(TableNotes::Node { label }) => label,
                Ok(TableNotes::Rel { rel_type, .. }) => {
                    prop_assert_eq!(&rel_type, &rel);
                    rel_type
                }
                other => return Err(TestCaseError::fail(format!("{other:?}"))),
            };
            let quoted = escape_identifier(&name).unwrap_or_default();
            prop_assert!(text.contains(&format!(":{quoted}")), "{}", text);
            if t.columns.iter().any(|c| matches!(column_notes(&t.name, c), Ok(ColumnNotes::Prop { .. }))) {
                prop_assert!(text.contains(&format!(".{}", escape_identifier(&prop).unwrap_or_default())), "{}", text);
            }
        }
    }

    /// 8. Equivalence: cypher, split and per-table plans each return what Exasol returns for the request.
    #[test]
    fn strategies_agree_with_exasol_semantics(seed in any::<u64>()) {
        let c = the_case(seed);
        let r = check(&c);
        prop_assert!(r.is_ok(), "{}\n{}", r.err().map(|e| e.to_string()).unwrap_or_default(), serde_json::to_string(&c.select).unwrap_or_default());
    }

    /// 9. The request model round-trips through JSON.
    #[test]
    fn request_json_round_trip(seed in any::<u64>()) {
        let original = call(&the_case(seed));
        let text = serde_json::to_string(&original).unwrap_or_default();
        prop_assert_eq!(PushdownCall::parse(&text), Ok(original));
    }
}
