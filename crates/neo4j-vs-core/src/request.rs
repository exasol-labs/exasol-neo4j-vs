//! The pushdown request: a strict, typed model of the JSON Exasol sends (step 1 of P2).
//!
//! Exasol writes object keys in alphabetical order. Where the compiler walks children (aggregate collection),
//! it walks them in that same order, so numbering is stable and matches the prototype.
//! Unknown fields are ignored (for example `filter_expr_string_for_debug`); an unknown expression type is a
//! parse error, because Exasol only sends what the adapter advertised.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Invalid;

/// A whole `pushdown` adapter call.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushdownCall {
    /// The virtual schema's name and properties.
    pub schema_metadata_info: SchemaMetadataInfo,
    /// Metadata of every table the request mentions, with the adapter notes written at create/refresh time.
    pub involved_tables: Vec<TableMetadata>,
    /// The statement to push down.
    pub pushdown_request: Select,
}

impl PushdownCall {
    /// Parses the adapter call and fills missing table aliases (see [`Select::fill_aliases`]).
    ///
    /// # Errors
    ///
    /// [`Invalid::Request`] when the JSON does not match the model.
    pub fn parse(json: &str) -> Result<Self, Invalid> {
        let mut call: Self = serde_json::from_str(json).map_err(|e| Invalid::Request(e.to_string()))?;
        call.pushdown_request.fill_aliases();
        Ok(call)
    }
}

/// `schemaMetadataInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SchemaMetadataInfo {
    /// Virtual schema name.
    pub name: String,
    /// Virtual schema properties (`CONNECTION_NAME`, `PATTERNS`, …).
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

/// One entry of `involvedTables`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableMetadata {
    /// Table name in the virtual schema.
    pub name: String,
    /// The adapter's notes for the table (JSON text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_notes: Option<String>,
    /// The table's comment (`EXA_ALL_TABLES.TABLE_COMMENT`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Columns in table order.
    pub columns: Vec<ColumnMetadata>,
}

/// One column of a table.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnMetadata {
    /// Column name.
    pub name: String,
    /// Exasol data type.
    pub data_type: DataType,
    /// The adapter's notes for the column (JSON text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_notes: Option<String>,
    /// The column's comment (`EXA_ALL_COLUMNS.COLUMN_COMMENT`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// An Exasol data type as the adapter protocol writes it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataType {
    /// `VARCHAR`, `CHAR`, `DECIMAL`, `DOUBLE`, `BOOLEAN`, `DATE`, `TIMESTAMP`, …
    #[serde(rename = "type")]
    pub kind: String,
    /// Length of `VARCHAR`/`CHAR`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    /// Precision of `DECIMAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<u32>,
    /// Scale of `DECIMAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
    /// `UTF8` or `ASCII`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character_set: Option<String>,
    /// Any other attribute (`withLocalTimeZone`, `fraction`, …), kept for round trips.
    #[serde(flatten)]
    pub other: BTreeMap<String, serde_json::Value>,
}

/// The `pushdownRequest`: one `SELECT`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Select {
    /// The `FROM` tree.
    pub from: From,
    /// `WHERE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Expr>,
    /// The select list; `None` means every column of every table (`SELECT *`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select_list: Option<Vec<Expr>>,
    /// The result types Exasol expects for the select list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select_list_data_types: Option<Vec<DataType>>,
    /// `single_group` or `group_by` when the statement aggregates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregation_type: Option<String>,
    /// `GROUP BY` keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<Vec<Expr>>,
    /// `HAVING`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub having: Option<Expr>,
    /// `ORDER BY`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_by: Option<Vec<OrderBy>>,
    /// `LIMIT … OFFSET …`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<Limit>,
}

impl Select {
    /// `SELECT * FROM <table>`.
    #[must_use]
    pub fn all(table: &str) -> Self {
        Select {
            from: From::Table {
                name: table.to_owned(),
                alias: Some(table.to_owned()),
            },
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

    /// Exasol omits `tableAlias` on a column when its table has no alias; the table name is the alias then.
    pub fn fill_aliases(&mut self) {
        let mut fill = |e: &mut Expr| e.fill_aliases();
        self.from.for_each_condition(&mut fill);
        for e in self.filter.iter_mut().chain(self.having.iter_mut()) {
            fill(e);
        }
        for list in [&mut self.select_list, &mut self.group_by].into_iter().flatten() {
            list.iter_mut().for_each(&mut fill);
        }
        for o in self.order_by.iter_mut().flatten() {
            fill(&mut o.expression);
        }
    }
}

/// The `FROM` tree.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum From {
    /// A virtual table.
    Table {
        /// Table name.
        name: String,
        /// Alias; absent when the statement gives none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<String>,
    },
    /// A join of two subtrees.
    Join {
        /// The join type.
        join_type: JoinType,
        /// Left input.
        left: Box<From>,
        /// Right input.
        right: Box<From>,
        /// The `ON` condition.
        condition: Expr,
    },
}

impl From {
    /// `(alias, table)` of every table, left to right.
    #[must_use]
    pub fn aliases(&self) -> Vec<(String, String)> {
        match self {
            From::Table { name, alias } => {
                vec![(alias.clone().unwrap_or_else(|| name.clone()), name.clone())]
            }
            From::Join { left, right, .. } => {
                let mut v = left.aliases();
                v.extend(right.aliases());
                v
            }
        }
    }

    fn for_each_condition(&mut self, f: &mut impl FnMut(&mut Expr)) {
        if let From::Join {
            left,
            right,
            condition,
            ..
        } = self
        {
            left.for_each_condition(f);
            right.for_each_condition(f);
            f(condition);
        }
    }
}

/// Join types Exasol pushes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinType {
    /// `INNER JOIN`.
    Inner,
    /// `LEFT OUTER JOIN`.
    LeftOuter,
    /// `RIGHT OUTER JOIN`.
    RightOuter,
    /// `FULL OUTER JOIN`.
    FullOuter,
}

impl JoinType {
    /// The SQL keywords, e.g. `LEFT OUTER`.
    #[must_use]
    pub fn sql(self) -> &'static str {
        match self {
            JoinType::Inner => "INNER",
            JoinType::LeftOuter => "LEFT OUTER",
            JoinType::RightOuter => "RIGHT OUTER",
            JoinType::FullOuter => "FULL OUTER",
        }
    }
}

/// One `ORDER BY` element.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderBy {
    /// The sort key.
    pub expression: Expr,
    /// `ASC` (default) or `DESC`.
    #[serde(default = "yes")]
    pub is_ascending: bool,
    /// `NULLS LAST` (default) or `NULLS FIRST`.
    #[serde(default = "yes")]
    pub nulls_last: bool,
}

fn yes() -> bool {
    true
}

/// `LIMIT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
    /// Number of rows.
    pub num_elements: u64,
    /// Rows to skip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
}

/// An expression of the pushdown vocabulary.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(missing_docs)] // the variant fields carry the protocol's own names
pub enum Expr {
    /// A column reference.
    Column {
        name: String,
        #[serde(rename = "tableName")]
        table_name: String,
        #[serde(rename = "tableAlias", default, skip_serializing_if = "Option::is_none")]
        table_alias: Option<String>,
        #[serde(rename = "columnNr", default, skip_serializing_if = "Option::is_none")]
        column_nr: Option<u64>,
    },
    /// `NULL`.
    LiteralNull,
    /// `TRUE`/`FALSE`.
    LiteralBool {
        value: Flag,
    },
    /// A string literal.
    LiteralString {
        value: String,
    },
    /// An exact number, as text (`"7"`, `"1.5"`).
    LiteralExactnumeric {
        value: NumText,
    },
    /// A double, as text.
    LiteralDouble {
        value: NumText,
    },
    PredicateAnd {
        expressions: Vec<Expr>,
    },
    PredicateOr {
        expressions: Vec<Expr>,
    },
    PredicateNot {
        expression: Box<Expr>,
    },
    PredicateEqual {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    PredicateNotequal {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    PredicateLess {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    PredicateLessequal {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    PredicateGreater {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    PredicateGreaterequal {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    PredicateIsNull {
        expression: Box<Expr>,
    },
    PredicateIsNotNull {
        expression: Box<Expr>,
    },
    /// `expression BETWEEN left AND right`.
    PredicateBetween {
        expression: Box<Expr>,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// `expression IN (arguments)`.
    PredicateInConstlist {
        expression: Box<Expr>,
        arguments: Vec<Expr>,
    },
    /// `expression LIKE pattern [ESCAPE escapeChar]`.
    PredicateLike {
        expression: Box<Expr>,
        pattern: Box<Expr>,
        #[serde(rename = "escapeChar", default, skip_serializing_if = "Option::is_none")]
        escape_char: Option<Box<Expr>>,
    },
    /// `COUNT`, `SUM`, `MIN`, `MAX`, `AVG`, … (Exasol sends some names in lower case).
    FunctionAggregate {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        distinct: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arguments: Option<Vec<Expr>>,
    },
    /// A scalar function: `LOWER`, `UPPER`, `SUBSTR`, `CONCAT` (also `||`), `ADD`, `SUB`, `MULT`,
    /// `FLOAT_DIV`, `NEG`, … (P6). Exasol may add `numArgs` and `infix`, which are ignored.
    FunctionScalar {
        name: String,
        #[serde(default)]
        arguments: Vec<Expr>,
    },
    /// `CASE`: searched (`WHEN arguments[i] THEN results[i]`) or, with `basis`, simple (`CASE basis WHEN
    /// arguments[i] …`); one more result than arguments is the `ELSE`. Exasol sends `COALESCE` and `NVL`
    /// as searched `CASE … IS NOT NULL` (captured live, P6).
    FunctionScalarCase {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default)]
        arguments: Vec<Expr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        basis: Option<Box<Expr>>,
        #[serde(default)]
        results: Vec<Expr>,
    },
}

impl Expr {
    /// A column reference with an alias (tests and planners build these).
    #[must_use]
    pub fn column(alias: &str, table: &str, name: &str) -> Self {
        Expr::Column {
            name: name.to_owned(),
            table_name: table.to_owned(),
            table_alias: Some(alias.to_owned()),
            column_nr: None,
        }
    }

    /// The alias of a column reference (after [`Select::fill_aliases`]).
    #[must_use]
    pub fn alias(&self) -> Option<&str> {
        match self {
            Expr::Column {
                table_alias,
                table_name,
                ..
            } => Some(table_alias.as_deref().unwrap_or(table_name)),
            _ => None,
        }
    }

    /// Direct children in Exasol's (alphabetical) key order.
    #[must_use]
    pub fn children(&self) -> Vec<&Expr> {
        match self {
            Expr::Column { .. }
            | Expr::LiteralNull
            | Expr::LiteralBool { .. }
            | Expr::LiteralString { .. }
            | Expr::LiteralExactnumeric { .. }
            | Expr::LiteralDouble { .. } => vec![],
            Expr::PredicateAnd { expressions } | Expr::PredicateOr { expressions } => {
                expressions.iter().collect()
            }
            Expr::PredicateNot { expression }
            | Expr::PredicateIsNull { expression }
            | Expr::PredicateIsNotNull { expression } => vec![expression],
            Expr::PredicateEqual { left, right }
            | Expr::PredicateNotequal { left, right }
            | Expr::PredicateLess { left, right }
            | Expr::PredicateLessequal { left, right }
            | Expr::PredicateGreater { left, right }
            | Expr::PredicateGreaterequal { left, right } => vec![left, right],
            Expr::PredicateBetween {
                expression,
                left,
                right,
            } => vec![expression, left, right],
            Expr::PredicateInConstlist {
                expression,
                arguments,
            } => {
                let mut v: Vec<&Expr> = arguments.iter().collect();
                v.push(expression);
                v
            }
            Expr::PredicateLike {
                expression,
                pattern,
                escape_char,
            } => escape_char
                .iter()
                .map(AsRef::as_ref)
                .chain([&**expression, &**pattern])
                .collect(),
            Expr::FunctionAggregate { arguments, .. } => arguments.iter().flatten().collect(),
            Expr::FunctionScalar { arguments, .. } => arguments.iter().collect(),
            // Exasol's key order: arguments, basis, results.
            Expr::FunctionScalarCase {
                arguments,
                basis,
                results,
                ..
            } => arguments
                .iter()
                .chain(basis.iter().map(AsRef::as_ref))
                .chain(results)
                .collect(),
        }
    }

    fn children_mut(&mut self) -> Vec<&mut Expr> {
        match self {
            Expr::Column { .. }
            | Expr::LiteralNull
            | Expr::LiteralBool { .. }
            | Expr::LiteralString { .. }
            | Expr::LiteralExactnumeric { .. }
            | Expr::LiteralDouble { .. } => vec![],
            Expr::PredicateAnd { expressions } | Expr::PredicateOr { expressions } => {
                expressions.iter_mut().collect()
            }
            Expr::PredicateNot { expression }
            | Expr::PredicateIsNull { expression }
            | Expr::PredicateIsNotNull { expression } => vec![expression],
            Expr::PredicateEqual { left, right }
            | Expr::PredicateNotequal { left, right }
            | Expr::PredicateLess { left, right }
            | Expr::PredicateLessequal { left, right }
            | Expr::PredicateGreater { left, right }
            | Expr::PredicateGreaterequal { left, right } => vec![left, right],
            Expr::PredicateBetween {
                expression,
                left,
                right,
            } => vec![expression, left, right],
            Expr::PredicateInConstlist {
                expression,
                arguments,
            } => {
                let mut v: Vec<&mut Expr> = arguments.iter_mut().collect();
                v.push(expression);
                v
            }
            Expr::PredicateLike {
                expression,
                pattern,
                escape_char,
            } => escape_char
                .iter_mut()
                .map(AsMut::as_mut)
                .chain([&mut **expression, &mut **pattern])
                .collect(),
            Expr::FunctionAggregate { arguments, .. } => arguments.iter_mut().flatten().collect(),
            Expr::FunctionScalar { arguments, .. } => arguments.iter_mut().collect(),
            Expr::FunctionScalarCase {
                arguments,
                basis,
                results,
                ..
            } => arguments
                .iter_mut()
                .chain(basis.iter_mut().map(AsMut::as_mut))
                .chain(results)
                .collect(),
        }
    }

    fn fill_aliases(&mut self) {
        if let Expr::Column {
            table_alias: alias @ None,
            table_name,
            ..
        } = self
        {
            *alias = Some(table_name.clone());
        }
        for c in self.children_mut() {
            c.fill_aliases();
        }
    }

    /// Whether the expression is or contains an aggregate.
    #[must_use]
    pub fn has_aggregate(&self) -> bool {
        matches!(self, Expr::FunctionAggregate { .. }) || self.children().iter().any(|c| c.has_aggregate())
    }

    /// Appends every outermost aggregate, in key order, once each.
    pub fn collect_aggregates<'a>(&'a self, out: &mut Vec<&'a Expr>) {
        if matches!(self, Expr::FunctionAggregate { .. }) {
            if !out.contains(&self) {
                out.push(self);
            }
            return;
        }
        for c in self.children() {
            c.collect_aggregates(out);
        }
    }

    /// Every `(alias, column)` the expression references.
    pub fn collect_columns(&self, out: &mut std::collections::BTreeSet<(String, String)>) {
        if let Expr::Column { name, .. } = self {
            out.insert((self.alias().unwrap_or_default().to_owned(), name.clone()));
        }
        for c in self.children() {
            c.collect_columns(out);
        }
    }

    /// The aliases the expression references.
    #[must_use]
    pub fn aliases(&self) -> std::collections::BTreeSet<String> {
        let mut cols = std::collections::BTreeSet::new();
        self.collect_columns(&mut cols);
        cols.into_iter().map(|(a, _)| a).collect()
    }

    /// The conjuncts of a filter: nested `AND`s flattened, in order.
    #[must_use]
    pub fn conjuncts(e: Option<&Expr>) -> Vec<&Expr> {
        match e {
            None => vec![],
            Some(Expr::PredicateAnd { expressions }) => expressions
                .iter()
                .flat_map(|x| Expr::conjuncts(Some(x)))
                .collect(),
            Some(x) => vec![x],
        }
    }
}

/// A boolean the protocol may write as `true` or `"true"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flag(pub bool);

impl<'de> Deserialize<'de> for Flag {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            B(bool),
            S(String),
        }
        Ok(Flag(match Raw::deserialize(d)? {
            Raw::B(b) => b,
            Raw::S(s) => s.eq_ignore_ascii_case("true"),
        }))
    }
}

impl Serialize for Flag {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bool(self.0)
    }
}

/// Whether `text` is `-?digits[.digits][(e|E)[+-]digits]`.
#[must_use]
pub fn is_number(text: &str) -> bool {
    let t = text.strip_prefix('-').unwrap_or(text);
    let (mantissa, exponent) = t.split_once(['e', 'E']).map_or((t, None), |(m, e)| (m, Some(e)));
    let (int, frac) = mantissa
        .split_once('.')
        .map_or((mantissa, None), |(i, f)| (i, Some(f)));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(int)
        && frac.is_none_or(digits)
        && exponent.is_none_or(|e| digits(e.strip_prefix(['+', '-']).unwrap_or(e)))
}

/// A number kept as the text Exasol wrote; accepts a JSON string or number, and only number syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumText(pub String);

impl<'de> Deserialize<'de> for NumText {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            S(String),
            N(serde_json::Number),
        }
        let text = match Raw::deserialize(d)? {
            Raw::S(s) => s,
            Raw::N(n) => n.to_string(),
        };
        // The text is inlined into SQL, so only number syntax passes.
        if is_number(&text) {
            Ok(NumText(text))
        } else {
            Err(serde::de::Error::custom(format!("{text:?} is not a number")))
        }
    }
}

impl Serialize for NumText {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALL: &str = r#"{"type": "pushdown",
        "schemaMetadataInfo": {"name": "VS", "properties": {"CONNECTION_NAME": "C"}},
        "involvedTables": [{"name": "N_A", "columns": [{"name": "K", "dataType": {"type": "TIMESTAMP", "withLocalTimeZone": false}}]}],
        "pushdownRequest": {"type": "select", "from": {"type": "table", "name": "N_A"},
            "filter": {"type": "predicate_and", "expressions": [
                {"type": "predicate_equal", "left": {"type": "column", "name": "K", "tableName": "N_A", "columnNr": 0},
                 "right": {"type": "literal_exactnumeric", "value": 7}},
                {"type": "predicate_not", "expression": {"type": "literal_bool", "value": "TRUE"}},
                {"type": "predicate_greater", "left": {"type": "literal_double", "value": "1.5e-3"},
                 "right": {"type": "literal_bool", "value": false}}]},
            "orderBy": [{"type": "order_by_element", "expression": {"type": "column", "name": "K", "tableName": "N_A"}}]}}"#;

    #[test]
    fn fills_aliases_inside_functions_and_case() {
        let col = |n: &str| serde_json::json!({"type": "column", "name": n, "tableName": "N_A"});
        let mut s: Select = serde_json::from_value(serde_json::json!({
            "from": {"type": "table", "name": "N_A"},
            "selectList": [
                {"type": "function_scalar", "name": "LOWER", "arguments": [col("A")]},
                {"type": "function_scalar_case", "basis": col("B"), "arguments": [col("C")], "results": [col("D")]}
            ]
        }))
        .unwrap();
        s.fill_aliases();
        let mut cols = std::collections::BTreeSet::new();
        for e in s.select_list.iter().flatten() {
            e.collect_columns(&mut cols);
        }
        let want: std::collections::BTreeSet<_> = ["A", "B", "C", "D"]
            .map(|c| ("N_A".to_owned(), c.to_owned()))
            .into();
        assert_eq!(cols, want);
    }

    #[test]
    fn parses_the_protocol_and_fills_aliases() {
        let call = PushdownCall::parse(CALL).unwrap();
        let s = &call.pushdown_request;
        let conj = Expr::conjuncts(s.filter.as_ref());
        assert_eq!(conj.len(), 3);
        let k = Expr::Column {
            name: "K".into(),
            table_name: "N_A".into(),
            table_alias: Some("N_A".into()),
            column_nr: Some(0),
        };
        let seven = Expr::LiteralExactnumeric {
            value: NumText("7".into()),
        };
        assert_eq!(
            conj[0],
            &Expr::PredicateEqual {
                left: Box::new(k.clone()),
                right: Box::new(seven.clone())
            }
        );
        let (left, right) = (&k, &seven);
        assert_eq!(left.alias(), Some("N_A"));
        assert_eq!(
            *right,
            Expr::LiteralExactnumeric {
                value: NumText("7".into())
            }
        );
        assert_eq!(
            conj[1],
            &Expr::PredicateNot {
                expression: Box::new(Expr::LiteralBool { value: Flag(true) })
            }
        );
        assert_eq!(right.alias(), None);
        let o = &s.order_by.as_ref().unwrap()[0];
        assert!(o.is_ascending && o.nulls_last && o.expression.alias() == Some("N_A"));
        assert_eq!(
            call.involved_tables[0].columns[0].data_type.other["withLocalTimeZone"],
            false
        );
        // Round trip: written back, it parses to the same model.
        let text = serde_json::to_string(&call).unwrap();
        assert_eq!(PushdownCall::parse(&text), Ok(call));
    }

    #[test]
    fn rejects_what_does_not_fit_the_model() {
        for (bad, why) in [
            (
                CALL.replace(r#""value": 7"#, r#""value": "7; DROP""#),
                "is not a number",
            ),
            (CALL.replace(r#""value": 7"#, r#""value": [7]"#), "did not match"),
            (
                CALL.replace(r#""value": "TRUE""#, r#""value": 1"#),
                "did not match",
            ),
            (CALL.replace("predicate_not", "predicate_xor"), "unknown variant"),
            ("{".to_owned(), "EOF"),
        ] {
            let e = PushdownCall::parse(&bad).err();
            assert!(
                matches!(&e, Some(Invalid::Request(m)) if m.contains(why)),
                "{e:?}"
            );
        }
    }

    #[test]
    fn numbers() {
        for ok in ["0", "-1", "1.5", "12e3", "1E-2", "-0.0e+1"] {
            assert!(is_number(ok), "{ok}");
        }
        for bad in ["", "-", ".5", "1.", "1e", "e1", "1.5.6", "0x1", "1 ", "+1", "1e+"] {
            assert!(!is_number(bad), "{bad}");
        }
    }

    #[test]
    fn walking_expressions() {
        let col = Expr::column("A", "T", "X");
        let count = Expr::FunctionAggregate {
            name: "COUNT".into(),
            distinct: None,
            arguments: Some(vec![col.clone()]),
        };
        let e = Expr::PredicateGreaterequal {
            left: Box::new(count.clone()),
            right: Box::new(Expr::PredicateGreater {
                left: Box::new(count.clone()),
                right: Box::new(col.clone()),
            }),
        };
        assert!(e.has_aggregate() && !col.has_aggregate());
        assert_eq!(e.children().len(), 2);
        let mut filled = e.clone();
        filled.fill_aliases();
        assert_eq!(filled, e);
        let mut aggs = Vec::new();
        e.collect_aggregates(&mut aggs);
        assert_eq!(aggs, vec![&count]);
        assert_eq!(e.aliases().into_iter().collect::<Vec<_>>(), ["A"]);
        let like = Expr::PredicateLike {
            expression: Box::new(col.clone()),
            pattern: Box::new(col.clone()),
            escape_char: Some(Box::new(Expr::LiteralNull)),
        };
        assert_eq!(like.children().len(), 3);
        let mut s: Select = serde_json::from_str(r#"{"from": {"type": "join", "join_type": "inner",
            "left": {"type": "table", "name": "T"}, "right": {"type": "table", "name": "U", "alias": "B"},
            "condition": {"type": "predicate_like", "expression": {"type": "column", "name": "X", "tableName": "T"},
                "pattern": {"type": "column", "name": "Y", "tableName": "U", "tableAlias": "B"},
                "escapeChar": {"type": "column", "name": "Z", "tableName": "T"}}},
            "groupBy": [{"type": "column", "name": "X", "tableName": "T"}],
            "having": {"type": "predicate_between", "expression": {"type": "column", "name": "X", "tableName": "T"},
                "left": {"type": "literal_null"}, "right": {"type": "literal_null"}}}"#).unwrap();
        s.fill_aliases();
        // The join condition, taken without a match (a test has no use for the impossible arm).
        let condition: Expr =
            serde_json::from_value(serde_json::to_value(&s.from).unwrap()["condition"].clone()).unwrap();
        assert_eq!(condition.aliases().into_iter().collect::<Vec<_>>(), ["B", "T"]);
        // Filled in, not only read through the table name: the column inside the condition carries the alias.
        assert_eq!(
            serde_json::to_value(&s.from).unwrap()["condition"]["expression"]["tableAlias"],
            "T"
        );
        assert_eq!(
            s.from.aliases(),
            [("T".to_owned(), "T".to_owned()), ("B".to_owned(), "U".to_owned())]
        );
    }
}
