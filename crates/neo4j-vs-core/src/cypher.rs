//! Cypher text: identifier escaping, the expression tree the compiler builds, and its rendering.
//! Only this module turns names and expressions into Cypher text.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::Invalid;

/// Renders a label, relationship type, property name or alias as one quoted Cypher identifier.
///
/// The name is wrapped in backticks and every backtick inside it is doubled, so any name maps to exactly
/// one identifier. Two kinds of names are refused:
///
/// * the empty name, which Cypher cannot express;
/// * any name containing `\`: Neo4j 4.4, 5.26 and 2026.11 expand the escape sequence `\u0060` into a
///   backtick *before* tokenising, even inside a quoted identifier, so a backslash could end the name early (rule S12).
///
/// # Errors
///
/// [`Invalid::EmptyIdentifier`] or [`Invalid::BackslashInIdentifier`].
pub fn escape_identifier(name: &str) -> Result<String, Invalid> {
    if name.is_empty() {
        return Err(Invalid::EmptyIdentifier);
    }
    if name.contains('\\') {
        return Err(Invalid::BackslashInIdentifier(name.to_owned()));
    }
    Ok(quote(name))
}

/// Backtick-quotes `name`, doubling inner backticks, without checking it: for names
/// [`escape_identifier`] has already accepted (the compiler checks every name before it builds a clause).
#[must_use]
pub fn quote(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 2);
    out.push('`');
    for c in name.chars() {
        if c == '`' {
            out.push('`');
        }
        out.push(c);
    }
    out.push('`');
    out
}

/// Whether `name` is `[A-Za-z_][A-Za-z0-9_]*`, usable without quoting.
#[must_use]
pub fn is_plain_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A variable as written in Cypher: plain when possible, else backtick-quoted (never fails: the compiler
/// derives variable names from SQL aliases, which cannot contain a backslash-free empty name).
#[must_use]
pub fn variable(name: &str) -> String {
    if is_plain_identifier(name) {
        name.to_owned()
    } else {
        escape_identifier(&name.replace('\\', "_")).unwrap_or_else(|_| "`_`".to_owned())
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_var_start(c: char) -> bool {
    c.is_ascii_lowercase() || c == '_'
}

fn is_var_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The longest `[a-z_][A-Za-z0-9_]*` at the start of `s`.
fn var_token(s: &str) -> Option<&str> {
    let first = s.chars().next().filter(|c| is_var_start(*c))?;
    let len = s
        .char_indices()
        .skip(1)
        .find(|(_, c)| !is_var_char(*c))
        .map_or(s.len(), |(i, _)| i);
    Some(&s[..len.max(first.len_utf8())])
}

/// The length of the string, quoted name or comment at the start of `rest` (whose first character is `c`).
fn quoted_or_comment(rest: &str, c: char) -> Option<usize> {
    if matches!(c, '\'' | '"' | '`') {
        Some(rest[1..].find(c).map_or(rest.len(), |i| i + 2))
    } else if rest.starts_with("//") {
        Some(rest.find('\n').unwrap_or(rest.len()))
    } else {
        // The closing `*/` comes after the opening `/*`: in `/*/`, the `*` belongs to the opening.
        rest.strip_prefix("/*")
            .map(|body| body.find("*/").map_or(rest.len(), |i| i + 4))
    }
}

/// Node variables of a pattern, sorted: every `(` followed by optional space and a variable.
#[must_use]
pub fn pattern_vars(pattern: &str) -> BTreeSet<String> {
    after(pattern, '(')
}

fn after(text: &str, open: char) -> BTreeSet<String> {
    text.match_indices(open)
        .filter_map(|(i, _)| var_token(text[i + 1..].trim_start()))
        .map(str::to_owned)
        .collect()
}

/// Every variable a pattern binds: node and relationship variables and a leading path variable (`p = …`).
#[must_use]
pub fn local_vars(pattern: &str) -> BTreeSet<String> {
    let mut v = pattern_vars(pattern);
    v.extend(after(pattern, '['));
    v.extend(path_var(pattern).map(str::to_owned));
    v
}

/// The path variable of `p = …`.
#[must_use]
pub fn path_var(pattern: &str) -> Option<&str> {
    let t = pattern.trim_start();
    var_token(t).filter(|tok| t[tok.len()..].trim_start().starts_with('='))
}

/// Rewrites the free-standing variables of pattern text that are in `locals` through `rename`.
///
/// A token is renamed when it is `[a-z_][A-Za-z0-9_]*`, is not preceded by `:`, `.`, `` ` ``, `$` or a word
/// character, is not followed by a word character, and is not a function call (`name(`). Text inside
/// quotes and backticks is left alone.
pub fn rename_vars(text: &str, locals: &BTreeSet<String>, mut rename: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut prev: Option<char> = None;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if matches!(c, '\'' | '"' | '`') {
            let end = rest[1..].find(c).map_or(rest.len(), |i| i + 2);
            out.push_str(&rest[..end]);
            prev = rest[..end].chars().last();
            rest = &rest[end..];
            continue;
        }
        let free = !prev.is_some_and(|p| is_word(p) || matches!(p, ':' | '.' | '$'));
        if let Some(tok) = var_token(rest).filter(|_| free) {
            let after_tok = &rest[tok.len()..];
            let ends = !after_tok.chars().next().is_some_and(is_word);
            let call = after_tok.trim_start().starts_with('(');
            if ends && !call && locals.contains(tok) {
                out.push_str(&rename(tok));
            } else {
                out.push_str(tok);
            }
            prev = tok.chars().last();
            rest = after_tok;
            continue;
        }
        out.push(c);
        prev = Some(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// The clauses that change the graph (and `LOAD CSV`, which reads files): a pattern table only reads.
const UPDATING: &[&str] = &[
    "CREATE",
    "DELETE",
    "DETACH",
    "FOREACH",
    "LOAD",
    "MERGE",
    "REMOVE",
    "SET",
    "TRANSACTIONS",
];

/// The first keyword of an updating clause in `text`, upper case (P4-01). A word inside a string, a quoted
/// name or a comment, after `:` (a label or type), `.` (a property) or `$` (a parameter), or before `:` (a
/// map key) is not a keyword. A procedure that writes is not found here: the scan's read transaction
/// refuses it.
#[must_use]
pub fn updating_clause(text: &str) -> Option<String> {
    let mut prev: Option<char> = None;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some(skip) = quoted_or_comment(rest, c) {
            prev = Some(' ');
            rest = &rest[skip..];
            continue;
        }
        if c.is_alphabetic() {
            // A word is at least the letter it starts with.
            let len = rest
                .find(|x: char| !is_word(x))
                .unwrap_or(rest.len())
                .max(c.len_utf8());
            let (word, after) = rest.split_at(len);
            let free = !prev.is_some_and(|p| matches!(p, ':' | '.' | '$'));
            let key = after.trim_start().starts_with(':');
            let upper = word.to_ascii_uppercase();
            if free && !key && UPDATING.contains(&upper.as_str()) {
                return Some(upper);
            }
            prev = word.chars().last();
            rest = after;
            continue;
        }
        if !c.is_whitespace() {
            prev = Some(c);
        }
        rest = &rest[c.len_utf8()..];
    }
    None
}

/// `c` when `expr` is `length(path)`, `length(path) + c` or `length(path) - c` (spaces free).
#[must_use]
pub fn length_offset(expr: &str, path: &str) -> Option<i64> {
    let e: String = expr.chars().filter(|c| !c.is_whitespace()).collect();
    let rest = e.strip_prefix(&format!("length({path})"))?;
    // The sign is a character, not a byte: `rest` may start with a multibyte one.
    let mut chars = rest.chars();
    let Some(sign) = chars.next() else {
        return Some(0);
    };
    let digits = chars.as_str();
    let n: i64 = digits
        .parse()
        .ok()
        .filter(|_| digits.bytes().all(|b| b.is_ascii_digit()))?;
    match sign {
        '+' => Some(n),
        '-' => Some(-n),
        _ => None,
    }
}

/// `pattern` with its one variable-length relationship bounded so that `length(path)` stays in
/// `[min, max]` (each optional), where `pattern` is `path = …` with exactly one `*` relationship.
///
/// `None` when the pattern is not that simple: no leading `path =`, quotes or backticks, an inline
/// `WHERE`, a comma (two paths), a quantified path or relationship (`{1,3}`, `+`), nested brackets, or not exactly one `*`. Inside
/// `shortestPath` and `allShortestPaths` only the upper bound moves (Neo4j allows a lower bound of 0 or 1).
/// A range that comes out empty is kept as `*lo..lo`: the filter, which stays, removes those rows.
#[must_use]
pub fn bound_length(pattern: &str, path: &str, min: Option<i64>, max: Option<i64>) -> Option<String> {
    if pattern.contains(['\'', '"', '`', ',']) || pattern.to_ascii_uppercase().contains("WHERE") {
        return None;
    }
    let t = pattern.trim_start();
    let tok = path_var(t).filter(|v| *v == path)?;
    // After `path` comes `=` (path_var checked it).
    let body = t
        .get(tok.len()..)
        .unwrap_or_default()
        .trim_start()
        .get(1..)
        .unwrap_or_default();
    let shortest = ["shortestPath(", "allShortestPaths("]
        .iter()
        .any(|f| body.trim_start().starts_with(f));
    let squeezed: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let quantified = squeezed
        .as_bytes()
        .windows(2)
        .any(|w| matches!(w, [b')' | b']' | b'>' | b'-', b'{' | b'+' | b'*']));
    // A relationship starts where a node pattern ends, outside property maps.
    let mut maps = 0;
    let mut rels: i64 = 0;
    let bytes = squeezed.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        match b {
            b'{' => maps += 1,
            b'}' => maps -= 1,
            b')' if maps == 0 && matches!(bytes.get(i + 1), Some(b'-' | b'<')) => rels += 1,
            _ => {}
        }
    }
    let (mut star, mut stars, mut depth) = (None, 0, 0);
    for (i, c) in pattern.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            '*' if depth == 1 => {
                stars += 1;
                star = Some(i);
            }
            _ => {}
        }
        if depth > 1 {
            return None;
        }
    }
    let (Some(star), 1, false, 1..) = (star, stars, quantified, rels) else {
        return None;
    };
    let at = star + 1;
    let tail = &pattern[at..];
    let len = tail
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(tail.len());
    let spec = &pattern[at..at + len];
    if !pattern[at + len..].starts_with([']', ' ', '{']) {
        return None;
    }
    let num = |s: &str| {
        if s.is_empty() {
            Ok(None)
        } else {
            s.parse::<i64>().map(Some)
        }
    };
    let (lo, hi) = match spec.split_once("..") {
        Some((l, h)) => (num(l).ok()?.unwrap_or(1), num(h).ok()?),
        None => num(spec).ok()?.map_or((1, None), |n| (n, Some(n))),
    };
    // length(path) = the other relationships (one hop each) + the variable-length one.
    let fixed = rels - 1;
    let lo = match min {
        Some(m) if !shortest => lo.max(m - fixed),
        _ => lo,
    };
    let hi = match (hi, max.map(|m| m - fixed)) {
        (Some(h), Some(m)) => Some(h.min(m)),
        (h, m) => h.or(m),
    }
    .map(|h| h.max(lo));
    let range = hi.map_or_else(|| format!("{lo}.."), |h| format!("{lo}..{h}"));
    Some(format!("{}{range}{}", &pattern[..at], &pattern[at + len..]))
}

/// Comparison operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    /// `=`
    Eq,
    /// `<>`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

impl CmpOp {
    /// The operator text, shared by Cypher and SQL.
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            CmpOp::Eq => "=",
            CmpOp::Ne => "<>",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
    }
}

/// Arithmetic operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithOp {
    /// `+` (also string concatenation).
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
}

impl ArithOp {
    /// The operator text, shared by Cypher and SQL.
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            ArithOp::Add => "+",
            ArithOp::Sub => "-",
            ArithOp::Mul => "*",
            ArithOp::Div => "/",
        }
    }
}

/// How a value is given Exasol semantics (rules S1, S2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Normalise {
    /// `''` becomes NULL.
    EmptyStringIsNull,
    /// NaN becomes NULL.
    NanIsNull,
}

/// A Cypher expression, as the compiler builds it. Variables are already resolved through unification.
#[derive(Debug, Clone, PartialEq)]
pub enum CExpr {
    /// `elementId(var)`.
    ElementId(String),
    /// `var.prop`, the property name quoted.
    Prop {
        /// Variable.
        var: String,
        /// Property name (escaped when rendered).
        prop: String,
    },
    /// A pattern table's expression column, already renamed; `alias`/`column` identify it for evaluators.
    PatternExpr {
        /// Alias of the pattern table.
        alias: String,
        /// Column name.
        column: String,
        /// Renamed Cypher text.
        text: String,
    },
    /// Rules S1/S2 applied to the inner expression.
    Normalised(Normalise, Box<CExpr>),
    /// `null`.
    Null,
    /// `true` / `false`.
    Bool(bool),
    /// `$p<n>`.
    Param(usize),
    /// `(a AND b …)`.
    And(Vec<CExpr>),
    /// `(a OR b …)`.
    Or(Vec<CExpr>),
    /// `(NOT a)`.
    Not(Box<CExpr>),
    /// `(l op r)`.
    Cmp(CmpOp, Box<CExpr>, Box<CExpr>),
    /// `(x IS NULL)`.
    IsNull(Box<CExpr>),
    /// `(x IS NOT NULL)`.
    IsNotNull(Box<CExpr>),
    /// `(lo <= x AND x <= hi)`.
    Between {
        /// Tested value.
        x: Box<CExpr>,
        /// Lower bound.
        lo: Box<CExpr>,
        /// Upper bound.
        hi: Box<CExpr>,
    },
    /// `(x IN [items])`, NULL members already dropped (S5).
    In(Box<CExpr>, Vec<CExpr>),
    /// `(x =~ $p<n>)`: LIKE as an anchored regex (S7).
    Regex(Box<CExpr>, usize),
    /// `count(*)`.
    CountStar,
    /// `count([DISTINCT] x)`.
    Count(bool, Box<CExpr>),
    /// `CASE WHEN count(x) = 0 THEN null ELSE sum([DISTINCT] x) END` (S3).
    Sum(bool, Box<CExpr>),
    /// `min(x)`.
    Min(Box<CExpr>),
    /// `max(x)`.
    Max(Box<CExpr>),
    /// A name bound by an earlier `WITH` (`g0`, `a1`, …).
    Ref(String),
    /// `''`.
    EmptyString,
    /// A built-in function call `name(args)`: `toLower`, `toUpper`, `substring`, `coalesce`.
    Func(&'static str, Vec<CExpr>),
    /// `(a op b)`.
    Arith(ArithOp, Box<CExpr>, Box<CExpr>),
    /// `(-x)`.
    Neg(Box<CExpr>),
    /// `CASE WHEN c THEN r … [ELSE e] END`.
    Case {
        /// `(condition, result)` arms.
        arms: Vec<(CExpr, CExpr)>,
        /// The `ELSE` result.
        otherwise: Option<Box<CExpr>>,
    },
    /// `CASE WHEN count(x) = 0 THEN null ELSE toFloat(sum([DISTINCT] x)) / count([DISTINCT] x) END`: Exasol's
    /// `AVG` is a DOUBLE, the exact sum divided once (P6).
    Avg(bool, Box<CExpr>),
    /// A node's labels as the text the scan writes for a list of strings (Java's `["A", "B"]`, `"` escaped):
    /// `` '[' + reduce(`#t` = '', `#l` IN labels(var) | …) + ']' ``. Text, so a filter compares what Exasol
    /// sees.
    Labels(String),
    /// `type(var)`.
    RelType(String),
    /// A list element: `` var.`prop`[index] ``.
    Item {
        /// The node variable.
        var: String,
        /// The list property.
        prop: String,
        /// The index variable.
        index: String,
    },
    /// A 1-based position: `(index + 1)`.
    Ordinal(String),
    /// The average of partial sums and counts (the second phase of a two-phase aggregation):
    /// `CASE WHEN count(s) = 0 THEN null ELSE toFloat(sum(s)) / sum(n) END`.
    AvgOf(Box<CExpr>, Box<CExpr>),
    /// `CASE WHEN witness IS NULL THEN null ELSE value END`: a column of a LEFT JOIN's table that reads a
    /// variable bound before the optional match, NULL when the optional match found nothing.
    Guard {
        /// A variable the optional match binds (null when it failed).
        witness: String,
        /// The value.
        value: Box<CExpr>,
    },
}

impl CExpr {
    /// The Cypher text.
    #[must_use]
    pub fn render(&self) -> String {
        let mut s = String::new();
        self.write(&mut s);
        s
    }

    #[allow(clippy::too_many_lines)] // one arm per construct
    fn write(&self, s: &mut String) {
        let r = |e: &CExpr| e.render();
        match self {
            CExpr::ElementId(v) => {
                let _ = write!(s, "elementId({v})");
            }
            CExpr::Prop { var, prop } => {
                let _ = write!(s, "{var}.{}", quote(prop));
            }
            CExpr::PatternExpr { text, .. } => s.push_str(text),
            CExpr::Normalised(Normalise::EmptyStringIsNull, x) => {
                let x = r(x);
                let _ = write!(s, "CASE WHEN {x} = '' THEN null ELSE {x} END");
            }
            CExpr::Normalised(Normalise::NanIsNull, x) => {
                let x = r(x);
                let _ = write!(s, "CASE WHEN {x} <> {x} THEN null ELSE {x} END");
            }
            CExpr::Null => s.push_str("null"),
            CExpr::Bool(b) => s.push_str(if *b { "true" } else { "false" }),
            CExpr::Param(i) => {
                let _ = write!(s, "$p{i}");
            }
            CExpr::And(xs) | CExpr::Or(xs) => {
                let op = if matches!(self, CExpr::And(_)) {
                    " AND "
                } else {
                    " OR "
                };
                let _ = write!(s, "({})", xs.iter().map(r).collect::<Vec<_>>().join(op));
            }
            CExpr::Not(x) => {
                let _ = write!(s, "(NOT {})", r(x));
            }
            CExpr::Cmp(op, a, b) => {
                let _ = write!(s, "({} {} {})", r(a), op.text(), r(b));
            }
            CExpr::IsNull(x) => {
                let _ = write!(s, "({} IS NULL)", r(x));
            }
            CExpr::IsNotNull(x) => {
                let _ = write!(s, "({} IS NOT NULL)", r(x));
            }
            CExpr::Between { x, lo, hi } => {
                let x = r(x);
                let _ = write!(s, "({} <= {x} AND {x} <= {})", r(lo), r(hi));
            }
            CExpr::In(x, items) => {
                let _ = write!(
                    s,
                    "({} IN [{}])",
                    r(x),
                    items.iter().map(r).collect::<Vec<_>>().join(", ")
                );
            }
            CExpr::Regex(x, p) => {
                let _ = write!(s, "({} =~ $p{p})", r(x));
            }
            CExpr::CountStar => s.push_str("count(*)"),
            CExpr::Count(d, x) => {
                let _ = write!(s, "count({}{})", distinct(*d), r(x));
            }
            CExpr::Sum(d, x) => {
                let x = r(x);
                let _ = write!(
                    s,
                    "CASE WHEN count({x}) = 0 THEN null ELSE sum({}{x}) END",
                    distinct(*d)
                );
            }
            CExpr::Min(x) => {
                let _ = write!(s, "min({})", r(x));
            }
            CExpr::Max(x) => {
                let _ = write!(s, "max({})", r(x));
            }
            CExpr::Ref(n) => s.push_str(n),
            CExpr::Guard { witness, value } => {
                let _ = write!(s, "CASE WHEN {witness} IS NULL THEN null ELSE {} END", r(value));
            }
            CExpr::EmptyString => s.push_str("''"),
            CExpr::Func(name, args) => {
                let _ = write!(s, "{name}({})", args.iter().map(r).collect::<Vec<_>>().join(", "));
            }
            CExpr::Arith(op, a, b) => {
                let _ = write!(s, "({} {} {})", r(a), op.text(), r(b));
            }
            CExpr::Neg(x) => {
                let _ = write!(s, "(-{})", r(x));
            }
            CExpr::Case { arms, otherwise } => write_case(s, arms, otherwise.as_deref()),
            CExpr::Item { var, prop, index } => {
                let _ = write!(s, "{var}.{}[{index}]", quote(prop));
            }
            CExpr::Labels(var) => {
                let _ = write!(
                    s,
                    "'[' + reduce(`#t` = '', `#l` IN labels({var}) | `#t` + CASE `#t` WHEN '' THEN '' ELSE ', ' END + '\"' + replace(`#l`, '\"', '\\\\\"') + '\"') + ']'"
                );
            }
            CExpr::RelType(var) => {
                let _ = write!(s, "type({var})");
            }
            CExpr::Ordinal(index) => {
                let _ = write!(s, "({index} + 1)");
            }
            CExpr::AvgOf(sums, counts) => {
                let (sums, counts) = (r(sums), r(counts));
                write_avg(s, &sums, &format!("sum({sums})"), &format!("sum({counts})"));
            }
            CExpr::Avg(d, x) => {
                let (x, d) = (r(x), distinct(*d));
                write_avg(s, &x, &format!("sum({d}{x})"), &format!("count({d}{x})"));
            }
        }
    }

    /// Every variable the expression reads (for placement checks).
    pub fn variables(&self, out: &mut BTreeSet<String>) {
        match self {
            CExpr::ElementId(v)
            | CExpr::Prop { var: v, .. }
            | CExpr::Ordinal(v)
            | CExpr::Labels(v)
            | CExpr::RelType(v) => {
                out.insert(v.clone());
            }
            CExpr::Item { var, index, .. } => {
                out.extend([var.clone(), index.clone()]);
            }
            CExpr::Normalised(_, x)
            | CExpr::Not(x)
            | CExpr::IsNull(x)
            | CExpr::IsNotNull(x)
            | CExpr::Regex(x, _)
            | CExpr::Count(_, x)
            | CExpr::Sum(_, x)
            | CExpr::Min(x)
            | CExpr::Max(x)
            | CExpr::Neg(x)
            | CExpr::Avg(_, x) => x.variables(out),
            CExpr::Func(_, xs) => xs.iter().for_each(|x| x.variables(out)),
            CExpr::Case { arms, otherwise } => {
                for (c, v) in arms {
                    c.variables(out);
                    v.variables(out);
                }
                if let Some(e) = otherwise {
                    e.variables(out);
                }
            }
            CExpr::And(xs) | CExpr::Or(xs) => xs.iter().for_each(|x| x.variables(out)),
            CExpr::Cmp(_, a, b) | CExpr::Arith(_, a, b) | CExpr::AvgOf(a, b) => {
                a.variables(out);
                b.variables(out);
            }
            CExpr::Between { x, lo, hi } => [x, lo, hi].iter().for_each(|x| x.variables(out)),
            CExpr::Guard { witness, value } => {
                out.insert(witness.clone());
                value.variables(out);
            }
            CExpr::In(x, items) => {
                x.variables(out);
                for i in items {
                    i.variables(out);
                }
            }
            CExpr::PatternExpr { .. }
            | CExpr::Null
            | CExpr::Bool(_)
            | CExpr::Param(_)
            | CExpr::CountStar
            | CExpr::Ref(_)
            | CExpr::EmptyString => {}
        }
    }
}

/// An average that is NULL over no values: `CASE WHEN count(values) = 0 THEN null ELSE toFloat(total) / count END`.
fn write_avg(s: &mut String, values: &str, total: &str, count: &str) {
    let _ = write!(
        s,
        "CASE WHEN count({values}) = 0 THEN null ELSE toFloat({total}) / {count} END"
    );
}

/// `CASE WHEN c THEN v … [ELSE e] END`.
fn write_case(s: &mut String, arms: &[(CExpr, CExpr)], otherwise: Option<&CExpr>) {
    s.push_str("CASE");
    for (c, v) in arms {
        let _ = write!(s, " WHEN {} THEN {}", c.render(), v.render());
    }
    if let Some(e) = otherwise {
        let _ = write!(s, " ELSE {}", e.render());
    }
    s.push_str(" END");
}

fn distinct(d: bool) -> &'static str {
    if d { "DISTINCT " } else { "" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updating_clauses_are_found_and_nothing_else() {
        for (text, want) in [
            ("(a:Asset) SET a.hacked = true", Some("SET")),
            ("(a) WITH a create (b)", Some("CREATE")),
            ("(a) DETACH DELETE a", Some("DETACH")),
            ("(a) CALL { WITH a MERGE (x:X) } IN TRANSACTIONS", Some("MERGE")),
            ("(a) FOREACH (x IN [1] | REMOVE a.k)", Some("FOREACH")),
            ("LOAD CSV FROM 'file:///x' AS r", Some("LOAD")),
            // Not keywords: labels, types, properties, parameters, map keys, strings, names, comments.
            ("(a:Create)-[:SET]->(b:Merge)", None),
            ("(a) WHERE a.set = 1 AND a.delete IS NULL AND $remove", None),
            ("(a {merge: 1, `create`: 2})", None),
            ("(a) WHERE a.name = 'SET me' OR a.x = \"create\"", None),
            ("(a) // SET a.x = 1\n WHERE a.k > 0 /* CREATE */", None),
            // `/*/` opens a comment; it does not close it.
            ("(a) /*/ SET a.x = 1 */ RETURN a", None),
            ("(a) /* x */ SET a.k = 1", Some("SET")),
            ("(settlement)-[:R]->(createdBy)", None),
        ] {
            assert_eq!(updating_clause(text).as_deref(), want, "{text}");
        }
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn plain_names_are_quoted() {
        assert_eq!(escape_identifier("Person").unwrap(), "`Person`");
    }

    #[test]
    fn backticks_are_doubled() {
        assert_eq!(escape_identifier("a`b").unwrap(), "`a``b`");
        assert_eq!(escape_identifier("`").unwrap(), "````");
    }

    #[test]
    fn unicode_and_whitespace_pass_through() {
        assert_eq!(escape_identifier("é 😀\n").unwrap(), "`é 😀\n`");
    }

    #[test]
    fn empty_is_refused() {
        assert_eq!(escape_identifier(""), Err(Invalid::EmptyIdentifier));
    }

    #[test]
    fn length_offsets() {
        assert_eq!(length_offset("length(p)", "p"), Some(0));
        assert_eq!(length_offset("length( w ) - 1", "w"), Some(-1));
        assert_eq!(length_offset("length(p)+2", "p"), Some(2));
        for no in [
            "length(q)",
            "length(p) * 2",
            "length(p) - x",
            "length(p) - +1",
            "size(p)",
            "length(p)-",
            "length(p)\u{555}1",
            "length(p)\u{8888}",
        ] {
            assert_eq!(length_offset(no, "p"), None, "{no}");
        }
    }

    /// The variable-length bound narrows to what the filter keeps; patterns it cannot read stay as they are.
    #[test]
    fn length_bounds() {
        let b = |p: &str, min: Option<i64>, max: Option<i64>| bound_length(p, "p", min, max);
        let open = "p = (a)-[:R*1..]->(b)";
        assert_eq!(b(open, None, Some(2)).as_deref(), Some("p = (a)-[:R*1..2]->(b)"));
        assert_eq!(b(open, Some(3), None).as_deref(), Some("p = (a)-[:R*3..]->(b)"));
        assert_eq!(
            b(open, Some(2), Some(2)).as_deref(),
            Some("p = (a)-[:R*2..2]->(b)")
        );
        // Empty ranges keep a valid bound (the filter removes the rows).
        assert_eq!(
            b(open, Some(4), Some(2)).as_deref(),
            Some("p = (a)-[:R*4..4]->(b)")
        );
        assert_eq!(b(open, None, Some(-3)).as_deref(), Some("p = (a)-[:R*1..1]->(b)"));
        // Another hop before the variable-length one: length(p) = 1 + its length.
        let two = "p = (a)-[:H]->(:C)<-[:S*0..]-(c {k: 1})";
        assert_eq!(
            b(two, Some(1), Some(3)).as_deref(),
            Some("p = (a)-[:H]->(:C)<-[:S*0..2]-(c {k: 1})")
        );
        // Bounded already; plain `*`; fixed `*n`.
        assert_eq!(
            b("p = (a)-[*..5]->(b)", None, Some(9)).as_deref(),
            Some("p = (a)-[*1..5]->(b)")
        );
        assert_eq!(
            b("p = (a)-[*]->(b)", None, Some(3)).as_deref(),
            Some("p = (a)-[*1..3]->(b)")
        );
        assert_eq!(
            b("p = (a)-[*2]->(b)", None, Some(1)).as_deref(),
            Some("p = (a)-[*2..2]->(b)")
        );
        assert_eq!(
            b("p = (a)-[*2..4 {x: 1}]->(b)", Some(3), None).as_deref(),
            Some("p = (a)-[*3..4 {x: 1}]->(b)")
        );
        // Property maps: a `)` or `*` inside one is neither a hop nor the variable-length star.
        assert_eq!(
            b("p = (a {k: 2*3})-[:R*]->(b)", None, Some(2)).as_deref(),
            Some("p = (a {k: 2*3})-[:R*1..2]->(b)")
        );
        // shortestPath: the lower bound stays.
        assert_eq!(
            b("p = shortestPath((a)-[:R*1..]->(b))", Some(3), Some(4)).as_deref(),
            Some("p = shortestPath((a)-[:R*1..4]->(b))")
        );
        for no in [
            "q = (a)-[*]->(b)",
            "(a)-[*]->(b)",
            "p = (a)-[:`R`*]->(b)",
            "p = (a)-[*]->(b), (c)",
            "p = (a WHERE a.k > 0)-[*]->(b)",
            "p = (a) (()-[]->()){1,3} (b)",
            "p = (a)-[]->+(b)",
            "p = (a)-[r]->(b)",
            "p = (a)-[*]->()-[*]->(b)",
            "p = (a)-[*2",
            "p = (a)-[r [*]]->(b)",
            "p = (a)-[*x]->(b)",
            "p = (a)-[*1..x]->(b)",
            "p = (a)-[*1...3]->(b)",
            "p = (a)-[*.1..3]->(b)",
            "p = (a)-[*.5]->(b)",
            "p = (a)",
        ] {
            assert_eq!(b(no, None, Some(2)), None, "{no}");
        }
    }

    #[test]
    fn backslash_is_refused() {
        for name in [r"x\u0060y", r"\", r"a\nb"] {
            assert_eq!(
                escape_identifier(name),
                Err(Invalid::BackslashInIdentifier(name.into()))
            );
        }
    }

    #[test]
    fn variables_are_plain_or_quoted() {
        assert!(is_plain_identifier("a_1") && is_plain_identifier("_") && is_plain_identifier("A"));
        assert!(!is_plain_identifier("") && !is_plain_identifier("1a") && !is_plain_identifier("a-b"));
        assert_eq!(variable("a_n"), "a_n");
        assert_eq!(variable("my alias_n"), "`my alias_n`");
        assert_eq!(variable(r"x\y"), "`x_y`");
        assert_eq!(variable(""), "`_`");
    }

    #[test]
    fn pattern_variables() {
        assert_eq!(
            pattern_vars("(asset:Asset)-[:HAS_TYPE]->(:Class)-[:S*0..]->(class:Class)"),
            set(&["asset", "class"])
        );
        assert_eq!(
            pattern_vars("p = shortestPath((src:Asset)-[:D*1..]->( dst))"),
            set(&["dst", "src"])
        );
        assert_eq!(
            pattern_vars("(src:Unit) (()-[r:FEEDS WHERE r.w >= 2]->()){1,3} (dst:Unit)"),
            set(&["dst", "src"])
        );
        assert_eq!(pattern_vars("(A)"), set(&[]));
        assert_eq!(local_vars("w = (a)-[ r:R]->(b)"), set(&["a", "b", "r", "w"]));
        assert_eq!(local_vars("(a)-[:R]->(b)"), set(&["a", "b"]));
        assert_eq!(local_vars("x == (a)"), set(&["a", "x"]));
        assert_eq!(local_vars("(a)"), set(&["a"]));
    }

    #[test]
    fn renaming_follows_the_prototype_rules() {
        let locals = set(&["w", "x", "src", "r", "p"]);
        let up = |v: &str| format!("T_{v}");
        let cases = [
            (
                "reduce(t = '', x IN nodes(w)[1..] | t + '/' + x.iri)",
                "reduce(t = '', T_x IN nodes(T_w)[1..] | t + '/' + T_x.iri)",
            ),
            ("length(w) - 1", "length(T_w) - 1"),
            (
                "(src:Unit) (()-[r:FEEDS WHERE r.w >= 2]->())",
                "(T_src:Unit) (()-[T_r:FEEDS WHERE T_r.w >= 2]->())",
            ),
            (
                "p = shortestPath((src)-->(x))",
                "T_p = shortestPath((T_src)-->(T_x))",
            ),
            (
                "w(1) + w (2) + $w + `w` + 'w' + \"w\" + wx + w2 + xé + srcé",
                "w(1) + w (2) + $w + `w` + 'w' + \"w\" + wx + w2 + xé + srcé",
            ),
            ("Wx + _w + x:w", "Wx + _w + T_x:w"),
            ("'unterminated w", "'unterminated w"),
        ];
        for (text, want) in cases {
            assert_eq!(rename_vars(text, &locals, up), want, "{text}");
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one table of every construct
    fn rendering() {
        let v = || {
            Box::new(CExpr::Prop {
                var: "a_n".into(),
                prop: "name".into(),
            })
        };
        let p = |i| Box::new(CExpr::Param(i));
        let cases: Vec<(CExpr, &str)> = vec![
            (CExpr::ElementId("a_n".into()), "elementId(a_n)"),
            (
                CExpr::Normalised(Normalise::EmptyStringIsNull, v()),
                "CASE WHEN a_n.`name` = '' THEN null ELSE a_n.`name` END",
            ),
            (
                CExpr::Normalised(Normalise::NanIsNull, v()),
                "CASE WHEN a_n.`name` <> a_n.`name` THEN null ELSE a_n.`name` END",
            ),
            (
                CExpr::PatternExpr {
                    alias: "W".into(),
                    column: "H".into(),
                    text: "length(w_w)".into(),
                },
                "length(w_w)",
            ),
            (
                CExpr::And(vec![CExpr::Null, CExpr::Bool(true), CExpr::Bool(false)]),
                "(null AND true AND false)",
            ),
            (
                CExpr::Or(vec![
                    CExpr::Not(p(0)),
                    CExpr::IsNull(p(1)),
                    CExpr::IsNotNull(p(2)),
                ]),
                "((NOT $p0) OR ($p1 IS NULL) OR ($p2 IS NOT NULL))",
            ),
            (
                CExpr::Between {
                    x: v(),
                    lo: p(0),
                    hi: p(1),
                },
                "($p0 <= a_n.`name` AND a_n.`name` <= $p1)",
            ),
            (
                CExpr::In(v(), vec![CExpr::Param(0), CExpr::Param(1)]),
                "(a_n.`name` IN [$p0, $p1])",
            ),
            (CExpr::Regex(v(), 3), "(a_n.`name` =~ $p3)"),
            (CExpr::CountStar, "count(*)"),
            (CExpr::Count(true, v()), "count(DISTINCT a_n.`name`)"),
            (
                CExpr::Sum(false, v()),
                "CASE WHEN count(a_n.`name`) = 0 THEN null ELSE sum(a_n.`name`) END",
            ),
            (
                CExpr::Sum(true, v()),
                "CASE WHEN count(a_n.`name`) = 0 THEN null ELSE sum(DISTINCT a_n.`name`) END",
            ),
            (CExpr::Min(v()), "min(a_n.`name`)"),
            (CExpr::Max(v()), "max(a_n.`name`)"),
            (CExpr::Ref("g0".into()), "g0"),
            (CExpr::EmptyString, "''"),
            (
                CExpr::Func("substring", vec![*v(), CExpr::Param(0)]),
                "substring(a_n.`name`, $p0)",
            ),
            (
                CExpr::Arith(ArithOp::Add, p(0), Box::new(CExpr::Neg(p(1)))),
                "($p0 + (-$p1))",
            ),
            (
                CExpr::Case {
                    arms: vec![(CExpr::Bool(true), CExpr::Param(0))],
                    otherwise: None,
                },
                "CASE WHEN true THEN $p0 END",
            ),
            (
                CExpr::Case {
                    arms: vec![(CExpr::Bool(true), CExpr::Param(0)), (CExpr::Null, CExpr::Null)],
                    otherwise: Some(p(1)),
                },
                "CASE WHEN true THEN $p0 WHEN null THEN null ELSE $p1 END",
            ),
            (
                CExpr::Avg(false, v()),
                "CASE WHEN count(a_n.`name`) = 0 THEN null ELSE toFloat(sum(a_n.`name`)) / count(a_n.`name`) END",
            ),
            (
                CExpr::Avg(true, v()),
                "CASE WHEN count(a_n.`name`) = 0 THEN null ELSE toFloat(sum(DISTINCT a_n.`name`)) / count(DISTINCT a_n.`name`) END",
            ),
            (
                CExpr::AvgOf(
                    Box::new(CExpr::Ref("m0".into())),
                    Box::new(CExpr::Ref("n0".into())),
                ),
                "CASE WHEN count(m0) = 0 THEN null ELSE toFloat(sum(m0)) / sum(n0) END",
            ),
            (
                CExpr::Prop {
                    var: "x".into(),
                    prop: "a`b".into(),
                },
                "x.`a``b`",
            ),
        ];
        for (e, want) in cases {
            assert_eq!(e.render(), want);
        }
        let ops = [CmpOp::Eq, CmpOp::Ne, CmpOp::Lt, CmpOp::Le, CmpOp::Gt, CmpOp::Ge];
        let texts: Vec<String> = ops.iter().map(|o| CExpr::Cmp(*o, p(0), p(1)).render()).collect();
        let arith: Vec<String> = [ArithOp::Add, ArithOp::Sub, ArithOp::Mul, ArithOp::Div]
            .iter()
            .map(|o| CExpr::Arith(*o, p(0), p(1)).render())
            .collect();
        assert_eq!(
            arith,
            ["($p0 + $p1)", "($p0 - $p1)", "($p0 * $p1)", "($p0 / $p1)"]
        );
        assert_eq!(
            texts,
            [
                "($p0 = $p1)",
                "($p0 <> $p1)",
                "($p0 < $p1)",
                "($p0 <= $p1)",
                "($p0 > $p1)",
                "($p0 >= $p1)"
            ]
        );
        // Rendering quotes without checking: the compiler has refused such a name before.
        assert_eq!(
            CExpr::Prop {
                var: "x".into(),
                prop: String::new()
            }
            .render(),
            "x.``"
        );
    }

    #[test]
    fn variables_read() {
        let e = CExpr::And(vec![
            CExpr::Cmp(
                CmpOp::Eq,
                Box::new(CExpr::ElementId("a".into())),
                Box::new(CExpr::Prop {
                    var: "b".into(),
                    prop: "x".into(),
                }),
            ),
            CExpr::Between {
                x: Box::new(CExpr::Normalised(
                    Normalise::NanIsNull,
                    Box::new(CExpr::ElementId("c".into())),
                )),
                lo: Box::new(CExpr::Null),
                hi: Box::new(CExpr::Bool(true)),
            },
            CExpr::In(
                Box::new(CExpr::Count(false, Box::new(CExpr::ElementId("d".into())))),
                vec![CExpr::ElementId("e".into())],
            ),
            CExpr::Or(vec![
                CExpr::Not(Box::new(CExpr::Ref("g0".into()))),
                CExpr::CountStar,
                CExpr::Param(0),
            ]),
            CExpr::IsNull(Box::new(CExpr::Sum(
                false,
                Box::new(CExpr::Min(Box::new(CExpr::Max(Box::new(CExpr::ElementId(
                    "f".into(),
                )))))),
            ))),
            CExpr::IsNotNull(Box::new(CExpr::Regex(
                Box::new(CExpr::PatternExpr {
                    alias: "p".into(),
                    column: "c".into(),
                    text: "t".into(),
                }),
                0,
            ))),
            CExpr::Guard {
                witness: "w".into(),
                value: Box::new(CExpr::ElementId("g".into())),
            },
            CExpr::Func("coalesce", vec![CExpr::ElementId("h".into()), CExpr::EmptyString]),
            CExpr::Arith(
                ArithOp::Sub,
                Box::new(CExpr::Neg(Box::new(CExpr::ElementId("i".into())))),
                Box::new(CExpr::Avg(true, Box::new(CExpr::ElementId("j".into())))),
            ),
            CExpr::Case {
                arms: vec![(CExpr::ElementId("k".into()), CExpr::ElementId("l".into()))],
                otherwise: Some(Box::new(CExpr::ElementId("m".into()))),
            },
            CExpr::Case {
                arms: vec![],
                otherwise: None,
            },
            CExpr::AvgOf(
                Box::new(CExpr::Ref("n".into())),
                Box::new(CExpr::ElementId("o".into())),
            ),
            CExpr::Item {
                var: "x".into(),
                prop: "p".into(),
                index: "y".into(),
            },
            CExpr::Ordinal("z".into()),
            CExpr::Labels("v".into()),
            CExpr::RelType("u".into()),
        ]);
        let mut out = BTreeSet::new();
        e.variables(&mut out);
        assert_eq!(
            out,
            set(&[
                "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "o", "u", "v", "w", "x",
                "y", "z"
            ])
        );
    }
}
