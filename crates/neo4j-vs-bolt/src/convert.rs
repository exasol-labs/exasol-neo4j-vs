//! Neo4j values into Exasol columns: the type of each EMITS column decides (plan §S11).
//!
//! | Column | Accepts | Rule |
//! |---|---|---|
//! | VARCHAR, CHAR | anything | strings as they are, other values as their Java text ([`crate::text()`]) |
//! | DECIMAL(p, s) | integer, float | floats round half away from zero at `s`, from their shortest decimal digits |
//! | DOUBLE | float, integer | integers only when the double holds them exactly; NaN becomes NULL |
//! | BOOLEAN | boolean | |
//! | DATE | date | |
//! | TIMESTAMP(p) | localdatetime | fraction cut to `p` digits |
//!
//! `null` is NULL in every column. Anything else is an error naming the column, never the value.

use chrono::{NaiveDate, NaiveDateTime, Timelike};
use thiserror::Error;

use crate::text::column_text;
use crate::value::Value;

/// The type of an EMITS column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnType {
    /// `VARCHAR(size)` or `CHAR(size)`: size in characters.
    Text {
        /// Most characters a value may have.
        size: usize,
    },
    /// `DECIMAL(precision, scale)`.
    Decimal {
        /// Total digits.
        precision: u8,
        /// Digits after the point.
        scale: u8,
    },
    /// `DOUBLE`.
    Double,
    /// `BOOLEAN`.
    Boolean,
    /// `DATE`.
    Date,
    /// `TIMESTAMP(precision)`: digits of the fraction of a second.
    Timestamp {
        /// Fraction digits, 0 to 9.
        precision: u8,
    },
}

impl std::fmt::Display for ColumnType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ColumnType::Text { size } => write!(f, "VARCHAR({size})"),
            ColumnType::Decimal { precision, scale } => write!(f, "DECIMAL({precision},{scale})"),
            ColumnType::Double => f.write_str("DOUBLE"),
            ColumnType::Boolean => f.write_str("BOOLEAN"),
            ColumnType::Date => f.write_str("DATE"),
            ColumnType::Timestamp { precision } => write!(f, "TIMESTAMP({precision})"),
        }
    }
}

/// One output value, in the shapes Exasol columns take.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    /// NULL.
    Null,
    /// Text.
    Text(String),
    /// An exact number: `unscaled × 10^-scale`.
    Decimal {
        /// The digits.
        unscaled: i128,
        /// Digits after the point.
        scale: u8,
    },
    /// A double.
    Double(f64),
    /// A boolean.
    Bool(bool),
    /// A date.
    Date(NaiveDate),
    /// A timestamp.
    Timestamp(NaiveDateTime),
}

/// A value that does not fit its column. Messages name the value's kind, never the value.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConvertError {
    /// The column does not take this kind of value.
    #[error("a Neo4j {kind} cannot be stored in a {column} column")]
    Kind {
        /// The value's Neo4j type.
        kind: &'static str,
        /// The column's type.
        column: ColumnType,
    },
    /// The value has more characters than the column.
    #[error("a text of {chars} characters does not fit a {column} column")]
    Length {
        /// Characters in the value.
        chars: usize,
        /// The column's type.
        column: ColumnType,
    },
    /// The number needs more digits than the column has.
    #[error("a number does not fit a {column} column")]
    Overflow {
        /// The column's type.
        column: ColumnType,
    },
    /// Infinity, which Exasol's DOUBLE and DECIMAL cannot hold.
    #[error("a Neo4j float infinity cannot be stored in a {column} column")]
    Infinite {
        /// The column's type.
        column: ColumnType,
    },
}

/// The Neo4j type name of `v`, for messages.
#[must_use]
pub fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Int(_) => "integer",
        Value::Float(_) => "float",
        Value::String(_) => "string",
        Value::Bytes(_) => "byte array",
        Value::List(_) => "list",
        Value::Map(_) => "map",
        Value::Node(_) => "node",
        Value::Relationship(_) => "relationship",
        Value::Path { .. } => "path",
        Value::Point { .. } => "point",
        Value::Date(_) => "date",
        Value::LocalTime(_) => "localtime",
        Value::Time { .. } => "time",
        Value::LocalDateTime(_) => "localdatetime",
        Value::DateTime { .. } => "datetime",
        Value::Duration { .. } => "duration",
    }
}

/// `v` as a value of a `column` column.
///
/// # Errors
///
/// [`ConvertError`] when the column cannot hold the value.
pub fn convert(v: &Value, column: ColumnType) -> Result<Cell, ConvertError> {
    let wrong = || ConvertError::Kind {
        kind: kind(v),
        column,
    };
    Ok(match (column, v) {
        (_, Value::Null) => Cell::Null,
        (ColumnType::Text { size }, v) => {
            let text = column_text(v);
            let chars = text.chars().count();
            if chars > size {
                return Err(ConvertError::Length { chars, column });
            }
            Cell::Text(text)
        }
        (ColumnType::Decimal { precision, scale }, Value::Int(i)) => {
            let unscaled = pow10(scale).and_then(|p| i128::from(*i).checked_mul(p));
            fit(unscaled, precision, scale, column)?
        }
        (ColumnType::Decimal { precision, scale }, Value::Float(f)) => {
            if f.is_infinite() {
                return Err(ConvertError::Infinite { column });
            }
            if f.is_nan() {
                return Err(wrong());
            }
            fit(round_decimal(*f, scale), precision, scale, column)?
        }
        (ColumnType::Double, Value::Float(f)) if f.is_nan() => Cell::Null,
        (ColumnType::Double, Value::Float(f)) if f.is_infinite() => {
            return Err(ConvertError::Infinite { column });
        }
        (ColumnType::Double, Value::Float(f)) => Cell::Double(*f),
        (ColumnType::Double, Value::Int(i)) => {
            let d = exact_double(*i).ok_or(ConvertError::Overflow { column })?;
            Cell::Double(d)
        }
        (ColumnType::Boolean, Value::Bool(b)) => Cell::Bool(*b),
        (ColumnType::Date, Value::Date(d)) => Cell::Date(*d),
        (ColumnType::Timestamp { precision }, Value::LocalDateTime(t)) => {
            Cell::Timestamp(truncate(*t, precision))
        }
        _ => return Err(wrong()),
    })
}

/// `10^n`, when an i128 holds it.
fn pow10(n: u8) -> Option<i128> {
    10i128.checked_pow(u32::from(n))
}

/// A DECIMAL cell, if `unscaled` has at most `precision` digits.
fn fit(unscaled: Option<i128>, precision: u8, scale: u8, column: ColumnType) -> Result<Cell, ConvertError> {
    match (unscaled, pow10(precision)) {
        (Some(u), Some(limit)) if u.abs() < limit => Ok(Cell::Decimal { unscaled: u, scale }),
        _ => Err(ConvertError::Overflow { column }),
    }
}

/// `f × 10^scale`, rounded half away from zero, from the shortest decimal digits of `f` (what Java's
/// `BigDecimal.valueOf(double)` starts from): `1.005` gives `1.01` at scale 2, though the double is a hair
/// below 1.005. `None` when the result does not fit an i128.
fn round_decimal(f: f64, scale: u8) -> Option<i128> {
    if f == 0.0 {
        return Some(0);
    }
    let (digits, exp) = shortest_decimal(f.abs());
    // f = digits × 10^exp; scaled: digits × 10^shift.
    let shift = exp + i32::from(scale);
    let power = 10i128.checked_pow(shift.unsigned_abs());
    let magnitude = if shift >= 0 {
        power.and_then(|p| digits.checked_mul(p))?
    } else {
        match power {
            Some(p) => {
                let (q, r) = (digits / p, digits % p);
                if r * 2 >= p { q + 1 } else { q }
            }
            // At least 10^39 below one unit: rounds to zero.
            None => 0,
        }
    };
    Some(if f.is_sign_negative() {
        -magnitude
    } else {
        magnitude
    })
}

/// The shortest decimal that reads back as `a` (> 0): `digits × 10^exp`.
fn shortest_decimal(a: f64) -> (i128, i32) {
    let text = format!("{a:e}");
    let (mantissa, exp) = text.split_once('e').unwrap_or((&text, "0"));
    let fraction = mantissa.split_once('.').map_or(0, |(_, f)| f.len());
    let digits = mantissa.replace('.', "").parse().unwrap_or(0);
    let fraction = i32::try_from(fraction).unwrap_or(0);
    (digits, exp.parse::<i32>().unwrap_or(0) - fraction)
}

/// `i` as a double, when the double holds it exactly.
fn exact_double(i: i64) -> Option<f64> {
    // 2^53: every integer up to here is exact; beyond, the conversion must round-trip.
    #[allow(clippy::cast_precision_loss, reason = "checked to be exact below")]
    let d = i as f64;
    #[allow(clippy::cast_possible_truncation, reason = "d is integral and within i128")]
    let back = d as i128;
    (back == i128::from(i)).then_some(d)
}

/// `t` with its fraction cut to `precision` digits.
fn truncate(t: NaiveDateTime, precision: u8) -> NaiveDateTime {
    let unit = 10u32.pow(9u32.saturating_sub(u32::from(precision.min(9))));
    let nanos = t.nanosecond() / unit * unit;
    t.with_nanosecond(nanos).unwrap_or(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    const TEXT: ColumnType = ColumnType::Text { size: 2000 };

    fn dec(precision: u8, scale: u8) -> ColumnType {
        ColumnType::Decimal { precision, scale }
    }

    fn d(unscaled: i128, scale: u8) -> Cell {
        Cell::Decimal { unscaled, scale }
    }

    #[test]
    fn decimals_from_integers_and_floats() {
        for (v, column, want) in [
            (Value::Int(7), dec(18, 2), d(700, 2)),
            (Value::Int(-1), dec(18, 0), d(-1, 0)),
            (Value::Float(1.0), dec(18, 0), d(1, 0)),
            (Value::Float(1.4), dec(18, 0), d(1, 0)),
            (Value::Float(1.5), dec(18, 0), d(2, 0)),
            (Value::Float(2.5), dec(18, 0), d(3, 0)),
            (Value::Float(-1.5), dec(18, 0), d(-2, 0)),
            (Value::Float(1.005), dec(18, 2), d(101, 2)),
            (Value::Float(-0.125), dec(18, 2), d(-13, 2)),
            (Value::Float(0.1 + 0.2), dec(18, 2), d(30, 2)),
            (Value::Float(1e20), dec(36, 0), d(100_000_000_000_000_000_000, 0)),
            (Value::Float(1.5), dec(36, 3), d(1500, 3)),
            (Value::Float(0.05), dec(18, 0), d(0, 0)),
            (Value::Float(0.5), dec(18, 0), d(1, 0)),
            (Value::Float(-0.0), dec(18, 0), d(0, 0)),
            (Value::Float(1e-300), dec(18, 2), d(0, 2)),
            (Value::Float(4.9e-324), dec(36, 36), d(0, 36)),
        ] {
            assert_eq!(convert(&v, column), Ok(want), "{v:?} {column}");
        }
    }

    #[test]
    fn numbers_that_do_not_fit() {
        for (v, column) in [
            (Value::Int(1_234_567_890_123_456_789), dec(18, 0)),
            (Value::Int(i64::MAX), dec(36, 36)),
            (Value::Float(1e30), dec(18, 0)),
            (Value::Float(1e300), dec(36, 0)),
            (Value::Float(f64::MAX), dec(36, 0)),
            (Value::Float(99.995), dec(4, 2)),
            (Value::Int(9_007_199_254_740_993), ColumnType::Double),
            (Value::Int(i64::MAX), ColumnType::Double),
        ] {
            assert_eq!(
                convert(&v, column),
                Err(ConvertError::Overflow { column }),
                "{v:?} {column}"
            );
        }
        assert_eq!(
            convert(&Value::Int(1), dec(40, 0)),
            Err(ConvertError::Overflow { column: dec(40, 0) })
        );
        assert_eq!(
            convert(&Value::Int(1), dec(36, 40)),
            Err(ConvertError::Overflow { column: dec(36, 40) })
        );
        for column in [dec(18, 0), ColumnType::Double] {
            assert_eq!(
                convert(&Value::Float(f64::NEG_INFINITY), column),
                Err(ConvertError::Infinite { column })
            );
        }
        assert_eq!(
            convert(&Value::Float(f64::NAN), dec(18, 0))
                .unwrap_err()
                .to_string(),
            "a Neo4j float cannot be stored in a DECIMAL(18,0) column"
        );
    }

    #[test]
    fn doubles_booleans_and_temporals() {
        let date = NaiveDate::from_ymd_opt(2024, 1, 2).unwrap();
        let t = date.and_hms_nano_opt(3, 4, 5, 123_456_789).unwrap();
        let cut = |n| date.and_hms_nano_opt(3, 4, 5, n).unwrap();
        for (v, column, want) in [
            (Value::Float(1.5), ColumnType::Double, Cell::Double(1.5)),
            (Value::Float(f64::NAN), ColumnType::Double, Cell::Null),
            (Value::Int(-3), ColumnType::Double, Cell::Double(-3.0)),
            (
                Value::Int(1 << 60),
                ColumnType::Double,
                Cell::Double(2f64.powi(60)),
            ),
            (Value::Bool(false), ColumnType::Boolean, Cell::Bool(false)),
            (Value::Date(date), ColumnType::Date, Cell::Date(date)),
            (
                Value::LocalDateTime(t),
                ColumnType::Timestamp { precision: 3 },
                Cell::Timestamp(cut(123_000_000)),
            ),
            (
                Value::LocalDateTime(t),
                ColumnType::Timestamp { precision: 9 },
                Cell::Timestamp(t),
            ),
            (
                Value::LocalDateTime(t),
                ColumnType::Timestamp { precision: 0 },
                Cell::Timestamp(cut(0)),
            ),
            (Value::Null, ColumnType::Date, Cell::Null),
        ] {
            assert_eq!(convert(&v, column), Ok(want), "{v:?} {column}");
        }
    }

    #[test]
    fn text_columns_take_anything_that_fits() {
        assert_eq!(
            convert(&Value::String("abc".into()), TEXT),
            Ok(Cell::Text("abc".into()))
        );
        assert_eq!(convert(&Value::Bool(true), TEXT), Ok(Cell::Text("TRUE".into())));
        assert_eq!(
            convert(&Value::String("é😀x".into()), ColumnType::Text { size: 3 }),
            Ok(Cell::Text("é😀x".into()))
        );
        let err = convert(&Value::String("abcdef".into()), ColumnType::Text { size: 3 }).unwrap_err();
        assert_eq!(
            err.to_string(),
            "a text of 6 characters does not fit a VARCHAR(3) column"
        );
    }

    #[test]
    fn other_kinds_are_refused_by_name() {
        let date = NaiveDate::from_ymd_opt(2024, 1, 2).unwrap();
        let time = chrono::NaiveTime::from_hms_opt(1, 2, 3).unwrap();
        let values = [
            Value::Null,
            Value::Bool(true),
            Value::Int(1),
            Value::Float(1.5),
            Value::String("1".into()),
            Value::Bytes(vec![]),
            Value::List(vec![]),
            Value::Map(vec![]),
            Value::Node(1),
            Value::Relationship(1),
            Value::Path {
                start: 1,
                steps: vec![],
            },
            Value::Point {
                srid: 1,
                x: 0.0,
                y: 0.0,
                z: None,
            },
            Value::Date(date),
            Value::LocalTime(time),
            Value::Time { time, offset: 0 },
            Value::LocalDateTime(date.and_time(time)),
            Value::DateTime {
                local: date.and_time(time),
                offset: Some(0),
                zone: None,
            },
            Value::Duration {
                months: 0,
                days: 0,
                seconds: 0,
                nanos: 0,
            },
        ];
        let columns = [
            dec(18, 0),
            ColumnType::Double,
            ColumnType::Boolean,
            ColumnType::Date,
            ColumnType::Timestamp { precision: 3 },
        ];
        let mut refused = 0;
        for v in &values {
            for column in columns {
                if let Err(ConvertError::Kind { kind: k, column: c }) = convert(v, column) {
                    assert_eq!((k, c), (kind(v), column));
                    refused += 1;
                }
            }
        }
        // Accepted: Int and Float into DECIMAL and DOUBLE, one each for BOOLEAN, DATE and TIMESTAMP;
        // null everywhere.
        assert_eq!(refused, values.len() * columns.len() - 4 - 3 - columns.len());
        assert_eq!(
            ConvertError::Kind {
                kind: "string",
                column: ColumnType::Boolean
            }
            .to_string(),
            "a Neo4j string cannot be stored in a BOOLEAN column"
        );
        assert_eq!(
            ConvertError::Kind {
                kind: "path",
                column: ColumnType::Date
            }
            .to_string(),
            "a Neo4j path cannot be stored in a DATE column"
        );
    }

    #[test]
    fn column_types_print_as_sql() {
        let all = [
            TEXT,
            dec(18, 2),
            ColumnType::Double,
            ColumnType::Boolean,
            ColumnType::Date,
            ColumnType::Timestamp { precision: 3 },
        ];
        let names: Vec<String> = all.iter().map(ToString::to_string).collect();
        assert_eq!(
            names,
            [
                "VARCHAR(2000)",
                "DECIMAL(18,2)",
                "DOUBLE",
                "BOOLEAN",
                "DATE",
                "TIMESTAMP(3)"
            ]
        );
        assert_eq!(kind(&Value::Null), "null");
    }

    #[test]
    fn round_decimal_handles_every_magnitude() {
        assert_eq!(round_decimal(1.0, 0), Some(1));
        assert_eq!(
            round_decimal(1e38, 0),
            Some(100_000_000_000_000_000_000_000_000_000_000_000_000)
        );
        assert_eq!(round_decimal(1e39, 0), None);
        assert_eq!(round_decimal(1.5e-40, 0), Some(0));
        assert_eq!(exact_double(1 << 53), Some(9_007_199_254_740_992.0));
        assert_eq!(shortest_decimal(0.5), (5, -1));
        assert_eq!(shortest_decimal(1.25e10), (125, 8));
    }
}
