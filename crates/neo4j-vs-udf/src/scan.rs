//! `NEO4J_VS.NEO4J_SCAN(connection, cypher, name, value, …) EMITS (…)`: runs one Cypher statement and
//! emits its rows, converted to the EMITS column types.
//!
//! The pushdown SQL calls it with constant arguments, one input row; several input rows run one scan each.
//! The statement's columns are named `c0`, `c1`, … in EMITS order.

use exasol_udf_sdk::value::Decimal;
use exasol_udf_sdk::{ColumnInfo, ConnectionObject, ExaType, UdfContext, UdfError, Value as SqlValue};
use neo4j_vs_bolt::{Cell, ColumnType, ConnectionOptions, Driver, Param, Scan, ScanError, Value, convert};

/// The scan UDF's body, with the driver as a parameter so tests can fake Neo4j.
///
/// # Errors
///
/// A [`UdfError::User`] for bad arguments, an unknown or unusable CONNECTION, a failed scan, or a value
/// that does not fit its column.
pub fn run<D: Driver>(ctx: &mut dyn UdfContext, driver: &D) -> Result<(), UdfError> {
    let columns = output_columns(ctx)?;
    // A SET call starts before its first row. (The host answers `get` there with the first row too, which
    // made a `get`-first loop scan that row twice: found live in P3.)
    while ctx.next()? {
        scan_row(ctx, driver, &columns)?;
    }
    Ok(())
}

/// An EMITS column: its name, its SDK type (which decides the shape of an integer), and its rule.
struct Column {
    name: String,
    exa: ExaType,
    rule: ColumnType,
}

fn user(message: impl Into<String>) -> UdfError {
    UdfError::User(message.into())
}

fn output_columns(ctx: &dyn UdfContext) -> Result<Vec<Column>, UdfError> {
    (0..ctx.output_column_count())
        .map(|i| {
            ctx.output_column(i).and_then(|info| {
                Ok(Column {
                    name: info.name.clone(),
                    exa: info.typ.clone(),
                    rule: column_type(info)?,
                })
            })
        })
        .collect()
}

/// The conversion rule for an EMITS column.
fn column_type(info: &ColumnInfo) -> Result<ColumnType, UdfError> {
    let digits = |default: u8| {
        info.precision
            .and_then(|p| u8::try_from(p).ok())
            .unwrap_or(default)
    };
    Ok(match &info.typ {
        ExaType::String { size } | ExaType::Char { size } => ColumnType::Text {
            size: usize::try_from(*size).unwrap_or(usize::MAX),
        },
        ExaType::Int32 => ColumnType::Decimal {
            precision: digits(9),
            scale: 0,
        },
        ExaType::Int64 => ColumnType::Decimal {
            precision: digits(18),
            scale: 0,
        },
        ExaType::Numeric { precision, scale } => ColumnType::Decimal {
            precision: u8::try_from(*precision).unwrap_or(u8::MAX),
            scale: u8::try_from(*scale).unwrap_or(u8::MAX),
        },
        ExaType::Double => ColumnType::Double,
        ExaType::Boolean => ColumnType::Boolean,
        ExaType::Date => ColumnType::Date,
        ExaType::Timestamp { precision } => ColumnType::Timestamp {
            precision: u8::try_from(*precision).unwrap_or(9),
        },
        ExaType::Unsupported => {
            return Err(user(format!(
                "NEO4J_SCAN cannot emit column {} of type {}",
                info.name, info.type_name
            )));
        }
    })
}

/// Arguments of the current row: connection name, Cypher, then name/value pairs.
fn scan_row<D: Driver>(ctx: &mut dyn UdfContext, driver: &D, columns: &[Column]) -> Result<(), UdfError> {
    let n = ctx.input_column_count();
    if n < 2 || !n.is_multiple_of(2) {
        return Err(user(
            "NEO4J_SCAN takes a connection name, a Cypher statement, then name/value pairs",
        ));
    }
    let text = |ctx: &dyn UdfContext, i: usize, what: &str| -> Result<String, UdfError> {
        match ctx.get(i) {
            Ok(SqlValue::String(s)) => Ok(s.clone()),
            _ => Err(user(format!("NEO4J_SCAN: the {what} must be a string"))),
        }
    };
    let connection = text(ctx, 0, "connection name")?;
    let cypher = text(ctx, 1, "Cypher statement")?;
    let params = (2..n)
        .step_by(2)
        .map(|i| {
            let name = text(ctx, i, "parameter name")?;
            let value = ctx.get(i + 1).and_then(|v| param(&name, v))?;
            Ok((name, value))
        })
        .collect::<Result<Vec<_>, UdfError>>()?;
    let (object, options) = open(ctx, &connection, "NEO4J_SCAN").map_err(user)?;
    let scan = Scan {
        options,
        user: &object.user,
        password: &object.password,
        cypher: &cypher,
        params,
        columns: columns.len(),
    };
    let cap = scan.options.max_rows;
    let mut emitted: u64 = 0;
    let mut emit = |values: Vec<Value>| -> Result<(), Failure> {
        if cap.is_some_and(|m| emitted >= m) {
            return Err(user(format!(
                "NEO4J_SCAN: the query returns more than {} rows, the cap the CONNECTION sets (option \
                 max_rows). Narrow the query, or raise max_rows",
                cap.unwrap_or_default()
            ))
            .into());
        }
        emitted += 1;
        let row = values
            .iter()
            .zip(columns)
            .map(|(v, c)| {
                convert(v, c.rule)
                    .map(|cell| sql_value(cell, &c.exa))
                    .map_err(|e| user(format!("NEO4J_SCAN column {}: {e}", c.name)))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ctx.emit(row)?)
    };
    driver
        .scan(&scan, &mut emit)
        .map_err(|f| f.into_udf_error(&[&object.password, &object.address]))
}

/// A SQL argument as a Cypher parameter.
fn param(name: &str, v: &SqlValue) -> Result<Param, UdfError> {
    Ok(match v {
        SqlValue::Null => Param::Null,
        SqlValue::Bool(b) => Param::Bool(*b),
        SqlValue::Int32(i) => Param::Int(i64::from(*i)),
        SqlValue::Int64(i) => Param::Int(*i),
        SqlValue::Double(d) => Param::Float(*d),
        SqlValue::Numeric(d) => Param::decimal(name, d.unscaled, d.scale).map_err(|e| user(e.to_string()))?,
        SqlValue::String(s) => Param::String(s.clone()),
        SqlValue::Date(d) => Param::Date(*d),
        SqlValue::Timestamp(t) => Param::LocalDateTime(*t),
    })
}

/// A converted cell in the shape its column takes: integers as Int32 or Int64 where the SDK maps the
/// column so.
fn sql_value(cell: Cell, exa: &ExaType) -> SqlValue {
    match cell {
        Cell::Null => SqlValue::Null,
        Cell::Text(s) => SqlValue::String(s),
        Cell::Decimal { unscaled, scale } => match exa {
            // `convert` checked the column's precision, so the narrow forms hold the value.
            ExaType::Int32 if let Ok(i) = i32::try_from(unscaled) => SqlValue::Int32(i),
            ExaType::Int64 if let Ok(i) = i64::try_from(unscaled) => SqlValue::Int64(i),
            _ => SqlValue::Numeric(Decimal { unscaled, scale }),
        },
        Cell::Double(d) => SqlValue::Double(d),
        Cell::Bool(b) => SqlValue::Bool(b),
        Cell::Date(d) => SqlValue::Date(d),
        Cell::Timestamp(t) => SqlValue::Timestamp(t),
    }
}

/// Reads a CONNECTION and its address options. The message names `who` and the CONNECTION, never its
/// address or credentials.
pub(crate) fn open(
    ctx: &dyn UdfContext,
    connection: &str,
    who: &str,
) -> Result<(ConnectionObject, ConnectionOptions), String> {
    let object = ctx.connection(connection).map_err(|_| {
        format!(
            "{who} cannot read CONNECTION {connection}: it does not exist, or this user may not access it"
        )
    })?;
    let options =
        ConnectionOptions::parse(&object.address).map_err(|e| format!("CONNECTION {connection}: {e}"))?;
    Ok((object, options))
}

/// What can stop a scan: the driver, or the UDF side (a conversion, or `emit`).
#[derive(Debug)]
enum Failure {
    Scan(ScanError),
    Udf(UdfError),
}

impl From<ScanError> for Failure {
    fn from(e: ScanError) -> Self {
        Failure::Scan(e)
    }
}

impl From<UdfError> for Failure {
    fn from(e: UdfError) -> Self {
        Failure::Udf(e)
    }
}

impl Failure {
    /// The error for Exasol; a driver message loses every occurrence of the `secrets`.
    fn into_udf_error(self, secrets: &[&str]) -> UdfError {
        match self {
            Failure::Scan(e) => user(neo4j_vs_bolt::redact(&format!("NEO4J_SCAN: {e}"), secrets)),
            Failure::Udf(e) => e,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use chrono::NaiveDate;
    use exasol_udf_sdk::test_support::{EmitPolicy, NextPolicy, TestContext};

    use super::*;

    /// What the fake saw of one scan.
    #[derive(Debug, PartialEq)]
    struct Seen {
        cypher: String,
        params: Vec<(String, Param)>,
        uri: String,
        user: String,
        columns: usize,
    }

    /// A driver that returns canned rows, or fails.
    #[derive(Default)]
    struct Fake {
        rows: Vec<Vec<Value>>,
        fail: Option<ScanError>,
        seen: RefCell<Vec<Seen>>,
    }

    impl Driver for Fake {
        fn scan<E: From<ScanError>>(
            &self,
            scan: &Scan<'_>,
            emit: &mut dyn FnMut(Vec<Value>) -> Result<(), E>,
        ) -> Result<(), E> {
            self.seen.borrow_mut().push(Seen {
                cypher: scan.cypher.to_owned(),
                params: scan.params.clone(),
                uri: scan.options.uri.clone(),
                user: scan.user.to_owned(),
                columns: scan.columns,
            });
            if let Some(e) = &self.fail {
                return Err(e.clone().into());
            }
            for row in &self.rows {
                emit(row.clone())?;
            }
            Ok(())
        }
    }

    fn col(name: &str, typ: ExaType, precision: Option<u32>) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            type_name: format!("{typ:?}"),
            typ,
            size: None,
            precision,
            scale: None,
        }
    }

    fn s(x: &str) -> SqlValue {
        SqlValue::String(x.into())
    }

    fn connection(address: &str) -> ConnectionObject {
        ConnectionObject {
            kind: "PASSWORD".into(),
            address: address.into(),
            user: "reader".into(),
            password: "s3cret".into(),
        }
    }

    fn context(rows: Vec<Vec<SqlValue>>, columns: Vec<ColumnInfo>) -> TestContext {
        TestContext::set(rows)
            .with_output_columns(columns)
            .with_connection("neo", connection("bolt://h:7687?fetch=10"))
    }

    fn args(cypher: &str, params: Vec<SqlValue>) -> Vec<SqlValue> {
        let mut row = vec![s("NEO"), s(cypher)];
        row.extend(params);
        row
    }

    fn date() -> NaiveDate {
        NaiveDate::from_ymd_opt(2024, 1, 2).unwrap()
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one call with every column and parameter type"
    )]
    fn rows_are_converted_to_the_emits_types() {
        let t = date().and_hms_nano_opt(3, 4, 5, 123_456_789).unwrap();
        let columns = vec![
            col("NAME", ExaType::String { size: 20 }, None),
            col("CODE", ExaType::Char { size: 2 }, None),
            col("BIG", ExaType::Int64, Some(18)),
            col("SMALL", ExaType::Int32, None),
            col(
                "PRICE",
                ExaType::Numeric {
                    precision: 18,
                    scale: 2,
                },
                None,
            ),
            col("RATIO", ExaType::Double, None),
            col("OK", ExaType::Boolean, None),
            col("DAY", ExaType::Date, None),
            col("AT", ExaType::Timestamp { precision: 3 }, None),
        ];
        let fake = Fake {
            rows: vec![
                vec![
                    Value::String("a".into()),
                    Value::Int(1),
                    Value::Int(-7),
                    Value::Int(3),
                    Value::Float(1.005),
                    Value::Int(2),
                    Value::Bool(true),
                    Value::Date(date()),
                    Value::LocalDateTime(t),
                ],
                vec![Value::Null; 9],
            ],
            ..Fake::default()
        };
        let params = vec![
            s("p0"),
            SqlValue::Numeric(Decimal {
                unscaled: 700,
                scale: 2,
            }),
            s("p1"),
            SqlValue::Numeric(Decimal {
                unscaled: 15,
                scale: 1,
            }),
            s("p2"),
            SqlValue::Int32(4),
            s("p3"),
            SqlValue::Int64(5),
            s("p4"),
            SqlValue::Double(0.5),
            s("p5"),
            SqlValue::Bool(false),
            s("p6"),
            s("x"),
            s("p7"),
            SqlValue::Date(date()),
            s("p8"),
            SqlValue::Timestamp(t),
            s("p9"),
            SqlValue::Null,
        ];
        let mut ctx = context(vec![args("RETURN 1", params)], columns);
        run(&mut ctx, &fake).unwrap();
        assert_eq!(
            ctx.emitted(),
            &[
                vec![
                    s("a"),
                    s("1"),
                    SqlValue::Int64(-7),
                    SqlValue::Int32(3),
                    SqlValue::Numeric(Decimal {
                        unscaled: 101,
                        scale: 2
                    }),
                    SqlValue::Double(2.0),
                    SqlValue::Bool(true),
                    SqlValue::Date(date()),
                    SqlValue::Timestamp(date().and_hms_milli_opt(3, 4, 5, 123).unwrap()),
                ],
                vec![SqlValue::Null; 9],
            ]
        );
        let p = |n: &str, v: Param| (n.to_owned(), v);
        assert_eq!(
            fake.seen.into_inner(),
            vec![Seen {
                cypher: "RETURN 1".into(),
                params: vec![
                    p("p0", Param::Int(7)),
                    p("p1", Param::Float(1.5)),
                    p("p2", Param::Int(4)),
                    p("p3", Param::Int(5)),
                    p("p4", Param::Float(0.5)),
                    p("p5", Param::Bool(false)),
                    p("p6", Param::String("x".into())),
                    p("p7", Param::Date(date())),
                    p("p8", Param::LocalDateTime(t)),
                    p("p9", Param::Null),
                ],
                uri: "bolt://h:7687".into(),
                user: "reader".into(),
                columns: 9,
            }]
        );
    }

    #[test]
    fn every_input_row_is_one_scan() {
        let fake = Fake {
            rows: vec![vec![Value::Int(1)]],
            ..Fake::default()
        };
        let columns = || vec![col("N", ExaType::Int64, None)];
        let mut ctx = context(vec![args("A", vec![]), args("B", vec![])], columns());
        run(&mut ctx, &fake).unwrap();
        assert_eq!(ctx.emitted().len(), 2);
        let cyphers: Vec<String> = fake.seen.borrow().iter().map(|s| s.cypher.clone()).collect();
        assert_eq!(cyphers, ["A", "B"]);
        // A context already past its only row (a scalar call): nothing to scan.
        let mut scalar = TestContext::scalar(args("C", vec![]))
            .with_output_columns(columns())
            .with_connection("NEO", connection("neo4j://h"));
        run(&mut scalar, &fake).unwrap();
        assert_eq!(scalar.emitted().len(), 0);
        // No input rows: no scan.
        let mut empty = context(vec![], columns());
        run(&mut empty, &fake).unwrap();
        assert_eq!(fake.seen.borrow().len(), 2);
    }

    /// The message of a failed run.
    fn failure(ctx: &mut TestContext, fake: &Fake) -> String {
        run(ctx, fake).unwrap_err().to_string()
    }

    #[test]
    fn bad_calls_are_explained() {
        let fake = Fake::default();
        let one = || vec![col("N", ExaType::Int64, None)];
        let usage = "NEO4J_SCAN takes a connection name, a Cypher statement, then name/value pairs";
        for (row, want) in [
            (vec![s("NEO")], usage.to_owned()),
            (args("A", vec![s("p0")]), usage.to_owned()),
            (
                vec![SqlValue::Null, s("A")],
                "NEO4J_SCAN: the connection name must be a string".to_owned(),
            ),
            (
                vec![s("NEO"), SqlValue::Int32(1)],
                "NEO4J_SCAN: the Cypher statement must be a string".to_owned(),
            ),
            (
                args("A", vec![SqlValue::Int32(1), SqlValue::Int32(2)]),
                "NEO4J_SCAN: the parameter name must be a string".to_owned(),
            ),
            (
                args(
                    "A",
                    vec![
                        s("p0"),
                        SqlValue::Numeric(Decimal {
                            unscaled: i128::from(i64::MAX) + 1,
                            scale: 0,
                        }),
                    ],
                ),
                "parameter p0: a whole number beyond the range of a Neo4j integer".to_owned(),
            ),
            (
                vec![s("OTHER"), s("A")],
                "NEO4J_SCAN cannot read CONNECTION OTHER: it does not exist, or this user may not access it"
                    .to_owned(),
            ),
        ] {
            let mut ctx = context(vec![row], one());
            assert_eq!(failure(&mut ctx, &fake), want);
        }
        assert!(fake.seen.borrow().is_empty());
        let mut unsupported = context(
            vec![args("A", vec![])],
            vec![col("G", ExaType::Unsupported, None)],
        );
        assert_eq!(
            failure(&mut unsupported, &fake),
            "NEO4J_SCAN cannot emit column G of type Unsupported"
        );
        let mut missing_column = context(vec![args("A", vec![])], vec![]);
        missing_column = missing_column.with_output_columns(vec![]);
        assert!(run(&mut missing_column, &fake).is_ok());
    }

    #[test]
    fn a_bad_address_is_reported_without_the_address() {
        let fake = Fake::default();
        let mut ctx = TestContext::set(vec![args("A", vec![])])
            .with_output_columns(vec![col("N", ExaType::Int64, None)])
            .with_connection("NEO", connection("http://user:pw@h"));
        let m = failure(&mut ctx, &fake);
        assert!(m.starts_with("CONNECTION NEO: unsupported scheme"), "{m}");
        assert!(!m.contains("pw@h"), "{m}");
    }

    #[test]
    fn scan_failures_never_show_the_password() {
        let fake = Fake {
            fail: Some(ScanError::Neo4j(
                "auth failed: s3cret, reader at bolt://h:7687?fetch=10".into(),
            )),
            ..Fake::default()
        };
        let mut ctx = context(vec![args("A", vec![])], vec![col("N", ExaType::Int64, None)]);
        assert_eq!(
            failure(&mut ctx, &fake),
            "NEO4J_SCAN: Neo4j: auth failed: ***, reader at ***"
        );
    }

    #[test]
    fn values_that_do_not_fit_name_their_column() {
        let fake = Fake {
            rows: vec![vec![Value::String("abc".into())]],
            ..Fake::default()
        };
        let mut ctx = context(vec![args("A", vec![])], vec![col("FLAG", ExaType::Boolean, None)]);
        assert_eq!(
            failure(&mut ctx, &fake),
            "NEO4J_SCAN column FLAG: a Neo4j string cannot be stored in a BOOLEAN column"
        );
    }

    #[test]
    fn next_errors_stop_the_call() {
        let mut ctx = context(vec![args("A", vec![])], vec![col("N", ExaType::Int64, None)])
            .with_next_policy(NextPolicy::Reject(UdfError::Type("no rows".into())));
        assert_eq!(failure(&mut ctx, &Fake::default()), "Type error: no rows");
    }

    /// `max_rows`: a scan may return that many rows; one more fails it, loudly.
    #[test]
    fn the_row_cap_fails_a_scan_that_exceeds_it() {
        let fake = Fake {
            rows: vec![vec![Value::Int(1)], vec![Value::Int(2)]],
            ..Fake::default()
        };
        let capped = |cap: u32| {
            let mut ctx = TestContext::set(vec![args("A", vec![])])
                .with_output_columns(vec![col("N", ExaType::Int64, None)])
                .with_connection("neo", connection(&format!("bolt://h:7687?max_rows={cap}")));
            run(&mut ctx, &fake).map(|()| ctx.emitted().len())
        };
        assert_eq!(capped(2).ok(), Some(2));
        let e = capped(1).unwrap_err().to_string();
        assert!(e.contains("more than 1 rows") && e.contains("max_rows"), "{e}");
    }

    #[test]
    fn emit_errors_stop_the_scan() {
        let fake = Fake {
            rows: vec![vec![Value::Int(1)], vec![Value::Int(2)]],
            ..Fake::default()
        };
        let mut ctx = context(vec![args("A", vec![])], vec![col("N", ExaType::Int64, None)])
            .with_emit_policy(EmitPolicy::Reject(UdfError::Type("full".into())));
        assert!(matches!(run(&mut ctx, &fake), Err(UdfError::Type(m)) if m == "full"));
    }

    #[test]
    fn wide_integers_fall_back_to_numeric() {
        assert_eq!(
            sql_value(
                Cell::Decimal {
                    unscaled: 1 << 40,
                    scale: 0
                },
                &ExaType::Int32
            ),
            SqlValue::Numeric(Decimal {
                unscaled: 1 << 40,
                scale: 0
            })
        );
        assert_eq!(
            sql_value(
                Cell::Decimal {
                    unscaled: 1 << 70,
                    scale: 0
                },
                &ExaType::Int64
            ),
            SqlValue::Numeric(Decimal {
                unscaled: 1 << 70,
                scale: 0
            })
        );
        let wide = col("W", ExaType::Int32, Some(300));
        assert_eq!(
            column_type(&wide).unwrap(),
            ColumnType::Decimal {
                precision: 9,
                scale: 0
            }
        );
        let odd = col(
            "X",
            ExaType::Numeric {
                precision: 300,
                scale: 300,
            },
            None,
        );
        assert_eq!(
            column_type(&odd).unwrap(),
            ColumnType::Decimal {
                precision: 255,
                scale: 255
            }
        );
        let ts = col("T", ExaType::Timestamp { precision: 300 }, None);
        assert_eq!(column_type(&ts).unwrap(), ColumnType::Timestamp { precision: 9 });
    }
}
