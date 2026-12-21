//! The text of a value in a VARCHAR column (S11): what the Neo4j Java driver's `Value.toString()` gives, the
//! rule of the prototype's Java scan UDF, so results do not change when the Rust UDF replaces it.
//!
//! One exception: floats take the shortest digits that read back as the same double, as Java 19 and later
//! print them. Exasol's JVM is older and now and then prints one or two digits more (`8.409999999999999E21`
//! for `8.41E21`).

use std::fmt::Write as _;

use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, Timelike};

use crate::value::{Step, Value};

/// The text of `v` in a VARCHAR column: a string as it is, anything else as [`text`].
#[must_use]
pub fn column_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => text(other),
    }
}

/// Java's `Value.toString()`: strings quoted, `NULL`, `TRUE`, lists `[a, b]`, maps `{k: v}`, and so on.
#[must_use]
pub fn text(v: &Value) -> String {
    let mut out = String::new();
    write_text(&mut out, v);
    out
}

fn write_text(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("NULL"),
        Value::Bool(b) => out.push_str(if *b { "TRUE" } else { "FALSE" }),
        Value::Int(i) => {
            let _ = write!(out, "{i}");
        }
        Value::Float(f) => out.push_str(&java_double(*f)),
        Value::String(s) => {
            out.push('"');
            out.push_str(&s.replace('"', "\\\""));
            out.push('"');
        }
        Value::Bytes(b) => java_bytes(out, b),
        Value::List(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_text(out, item);
            }
            out.push(']');
        }
        Value::Map(entries) => {
            out.push('{');
            for (i, (k, v)) in java_map_order(entries).into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(k);
                out.push_str(": ");
                write_text(out, v);
            }
            out.push('}');
        }
        Value::Node(id) => {
            let _ = write!(out, "node<{id}>");
        }
        Value::Relationship(id) => {
            let _ = write!(out, "relationship<{id}>");
        }
        Value::Path { start, steps } => java_path(out, *start, steps),
        Value::Point { srid, x, y, z } => {
            let _ = write!(
                out,
                "Point{{srid={srid}, x={}, y={}",
                java_double(*x),
                java_double(*y)
            );
            if let Some(z) = z {
                let _ = write!(out, ", z={}", java_double(*z));
            }
            out.push('}');
        }
        Value::Date(d) => java_date(out, *d),
        Value::LocalTime(t) => java_time(out, *t),
        Value::Time { time, offset } => {
            java_time(out, *time);
            java_offset(out, *offset);
        }
        Value::LocalDateTime(t) => java_local_date_time(out, *t),
        Value::DateTime { local, offset, zone } => {
            java_local_date_time(out, *local);
            if let Some(offset) = offset {
                java_offset(out, *offset);
            }
            if let Some(zone) = zone {
                let _ = write!(out, "[{zone}]");
            }
        }
        Value::Duration {
            months,
            days,
            seconds,
            nanos,
        } => java_duration(out, *months, *days, *seconds, *nanos),
    }
}

/// `Double.toString(d)` with the shortest digits (Java 19 and later).
#[must_use]
pub fn java_double(d: f64) -> String {
    if d.is_nan() {
        return "NaN".into();
    }
    if d.is_infinite() {
        return if d.is_sign_positive() {
            "Infinity"
        } else {
            "-Infinity"
        }
        .into();
    }
    let sign = if d.is_sign_negative() { "-" } else { "" };
    if d == 0.0 {
        return format!("{sign}0.0");
    }
    let a = d.abs();
    let (digits, exp) = shortest(a);
    if (1e-3..1e7).contains(&a) {
        // Plain notation: the digits around a decimal point, at least one digit on each side.
        let (int, frac) = match usize::try_from(exp + 1) {
            Ok(point) if point > 0 => {
                let padded = format!("{digits:0<point$}");
                let (int, frac) = padded.split_at(point);
                (int.to_owned(), frac.to_owned())
            }
            // 0.00ddd: −exp − 1 zeros after the point.
            _ => {
                let zeros = usize::try_from(-(exp + 1)).unwrap_or(0);
                ("0".to_owned(), format!("{}{digits}", "0".repeat(zeros)))
            }
        };
        let frac = frac.trim_end_matches('0');
        let frac = if frac.is_empty() { "0" } else { frac };
        format!("{sign}{int}.{frac}")
    } else {
        // Computerized scientific notation: one digit, the point, at least one more digit, `E`, exponent.
        // When the shortest form has one digit, Java prints the two-digit decimal closest to the double
        // (`4.9E-324`, not `5.0E-324`).
        let (digits, exp) = if digits.len() == 1 {
            split_exp(&format!("{a:.1e}"))
        } else {
            (digits, exp)
        };
        let (first, rest) = digits.split_at(1);
        let rest = rest.trim_end_matches('0');
        let rest = if rest.is_empty() { "0" } else { rest };
        format!("{sign}{first}.{rest}E{exp}")
    }
}

/// The shortest digits that read back as `a` (> 0), and the exponent of the first digit. Of several such
/// decimals, the one closest to `a` (ties to the even digit), as Java chooses.
fn shortest(a: f64) -> (String, i32) {
    let (digits, exp) = split_exp(&format!("{a:e}"));
    let closest = format!("{a:.prec$e}", prec = digits.len().saturating_sub(1));
    // Next to a power of two the interval below is half as wide: the closest may then not read back.
    if closest.parse::<f64>() == Ok(a) {
        split_exp(&closest)
    } else {
        (digits, exp)
    }
}

/// `"1.2345e-5"` → (`"12345"`, −5).
fn split_exp(s: &str) -> (String, i32) {
    let (mantissa, exp) = s.split_once('e').unwrap_or((s, "0"));
    (mantissa.replace('.', ""), exp.parse().unwrap_or(0))
}

/// `BytesValue.toString()`: `#` and each byte as Java's `Integer.toHexString` of the signed byte, after a
/// `0` when the byte is below 16. Negative bytes therefore print as `0ffffff80`: the driver's own rendering.
fn java_bytes(out: &mut String, bytes: &[u8]) {
    out.push('#');
    for &b in bytes {
        let signed = i32::from(i8::from_ne_bytes([b]));
        if signed < 0x10 {
            out.push('0');
        }
        let _ = write!(out, "{:x}", signed.cast_unsigned());
    }
}

/// The order a `java.util.HashMap` built by the driver (`Iterables.newHashMapWithSize(n)`) iterates: by
/// bucket of the key's `String.hashCode()`. Keys in one bucket follow the order Neo4j sent them in, which
/// the Rust driver does not keep; they are taken in key order.
fn java_map_order(entries: &[(String, Value)]) -> Vec<(&str, &Value)> {
    let n = entries.len();
    let capacity = if n < 3 { n + 1 } else { 4 * n / 3 + 1 };
    let mask = u32::try_from(capacity.next_power_of_two() - 1).unwrap_or(u32::MAX);
    let bucket = |k: &str| {
        let h = k
            .encode_utf16()
            .fold(0u32, |h, c| h.wrapping_mul(31).wrapping_add(u32::from(c)));
        (h ^ (h >> 16)) & mask
    };
    let mut sorted: Vec<(&str, &Value)> = entries.iter().map(|(k, v)| (k.as_str(), v)).collect();
    sorted.sort_by(|a, b| (bucket(a.0), a.0).cmp(&(bucket(b.0), b.0)));
    sorted
}

/// `path[(4)-[0:T]->(5), (5)<-[1:T]-(6)]`.
fn java_path(out: &mut String, start: i64, steps: &[Step]) {
    out.push_str("path[");
    let mut from = start;
    for (i, s) in steps.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = if s.forward {
            write!(out, "({from})-[{}:{}]->({})", s.rel, s.typ, s.node)
        } else {
            write!(out, "({from})<-[{}:{}]-({})", s.rel, s.typ, s.node)
        };
        from = s.node;
    }
    out.push(']');
}

/// `LocalDate.toString()`: four-digit years, a sign and more digits outside 0000 to 9999.
fn java_date(out: &mut String, d: NaiveDate) {
    let y = d.year();
    let _ = if y > 9999 {
        write!(out, "+{y}")
    } else if y < 0 {
        write!(out, "-{:04}", y.unsigned_abs())
    } else {
        write!(out, "{y:04}")
    };
    let _ = write!(out, "-{:02}-{:02}", d.month(), d.day());
}

/// `LocalTime.toString()`: `HH:mm`, then `:ss` unless seconds and nanoseconds are zero, then the fraction
/// in groups of three digits.
fn java_time(out: &mut String, t: NaiveTime) {
    let _ = write!(out, "{:02}:{:02}", t.hour(), t.minute());
    let (s, n) = (t.second(), t.nanosecond());
    if s > 0 || n > 0 {
        let _ = write!(out, ":{s:02}");
        let _ = if n == 0 {
            Ok(())
        } else if n % 1_000_000 == 0 {
            write!(out, ".{:03}", n / 1_000_000)
        } else if n % 1000 == 0 {
            write!(out, ".{:06}", n / 1000)
        } else {
            write!(out, ".{n:09}")
        };
    }
}

fn java_local_date_time(out: &mut String, t: NaiveDateTime) {
    java_date(out, t.date());
    out.push('T');
    java_time(out, t.time());
}

/// `ZoneOffset.getId()`: `Z`, or `±HH:MM`, with `:SS` when there are seconds.
fn java_offset(out: &mut String, offset: i32) {
    if offset == 0 {
        out.push('Z');
        return;
    }
    let a = offset.unsigned_abs();
    let sign = if offset.is_negative() { '-' } else { '+' };
    let _ = write!(out, "{sign}{:02}:{:02}", a / 3600, a / 60 % 60);
    if !a.is_multiple_of(60) {
        let _ = write!(out, ":{:02}", a % 60);
    }
}

/// `IsoDuration.toString()`: `P<months>M<days>DT<seconds>S`, seconds with nine decimals when there are
/// nanoseconds, written as one signed decimal (`-2 s + 0.5 s` is `-1.500000000`).
fn java_duration(out: &mut String, months: i64, days: i64, seconds: i64, nanos: i64) {
    let _ = write!(out, "P{months}M{days}DT");
    if seconds < 0 && nanos > 0 {
        if seconds == -1 {
            out.push_str("-0");
        } else {
            let _ = write!(out, "{}", seconds + 1);
        }
    } else {
        let _ = write!(out, "{seconds}");
    }
    if nanos > 0 {
        let fraction = if seconds < 0 {
            2_000_000_000 - nanos
        } else {
            1_000_000_000 + nanos
        };
        // The fraction's leading digit (always 1) becomes the decimal point.
        let digits = fraction.to_string();
        let _ = write!(out, ".{}", digits.get(1..).unwrap_or(""));
    }
    out.push('S');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_follow_java() {
        for (d, want) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0, "1.0"),
            (1.5, "1.5"),
            (-7.25, "-7.25"),
            (100.0, "100.0"),
            (0.001, "0.001"),
            (0.000_99, "9.9E-4"),
            (1e-4, "1.0E-4"),
            (1e7, "1.0E7"),
            (9_999_999.999_999_998, "9999999.999999998"),
            (12_345_678.9, "1.23456789E7"),
            (0.1 + 0.2, "0.30000000000000004"),
            (8.41e21, "8.41E21"),
            (1e23, "1.0E23"),
            (5e-324, "4.9E-324"),
            (1.23e-5, "1.23E-5"),
            (f64::MAX, "1.7976931348623157E308"),
            (f64::from_bits(0x430F_9141_5E79_472A), "1.1106792777423092E15"),
            (f64::from_bits(0x0060_0000_0000_0000), "7.120236347223045E-307"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
        ] {
            assert_eq!(java_double(d), want, "{d:e}");
        }
        assert_eq!(split_exp("12"), ("12".to_owned(), 0));
        assert_eq!(split_exp("1.5ex"), ("15".to_owned(), 0));
    }

    #[test]
    #[allow(clippy::too_many_lines, reason = "one table of cases")]
    fn values_follow_java() {
        let s = |x: &str| Value::String(x.into());
        let date = NaiveDate::from_ymd_opt(2024, 1, 2).unwrap();
        let time = NaiveTime::from_hms_opt(3, 4, 5).unwrap();
        for (v, want) in [
            (Value::Null, "NULL"),
            (Value::Bool(true), "TRUE"),
            (Value::Bool(false), "FALSE"),
            (Value::Int(-7), "-7"),
            (s("say \"hi\""), r#""say \"hi\"""#),
            (
                Value::List(vec![Value::Int(1), s("a"), Value::Null, Value::Float(1.5)]),
                r#"[1, "a", NULL, 1.5]"#,
            ),
            (Value::List(vec![]), "[]"),
            (
                Value::Map(vec![
                    ("z".into(), Value::Int(1)),
                    ("a".into(), Value::Int(2)),
                    ("m".into(), Value::List(vec![Value::Int(1)])),
                ]),
                "{a: 2, z: 1, m: [1]}",
            ),
            (Value::Map(vec![]), "{}"),
            (Value::Node(0), "node<0>"),
            (Value::Relationship(13), "relationship<13>"),
            (
                Value::Path {
                    start: 5,
                    steps: vec![
                        Step {
                            rel: 0,
                            typ: "SUBCLASS_OF".into(),
                            forward: false,
                            node: 4,
                        },
                        Step {
                            rel: 1,
                            typ: "SUBCLASS_OF".into(),
                            forward: true,
                            node: 6,
                        },
                    ],
                },
                "path[(5)<-[0:SUBCLASS_OF]-(4), (4)-[1:SUBCLASS_OF]->(6)]",
            ),
            (
                Value::Point {
                    srid: 7203,
                    x: 1.0,
                    y: 2.0,
                    z: None,
                },
                "Point{srid=7203, x=1.0, y=2.0}",
            ),
            (
                Value::Point {
                    srid: 9157,
                    x: 1.0,
                    y: 2.0,
                    z: Some(3.0),
                },
                "Point{srid=9157, x=1.0, y=2.0, z=3.0}",
            ),
            (Value::Date(date), "2024-01-02"),
            (
                Value::Date(NaiveDate::from_ymd_opt(-1, 1, 1).unwrap()),
                "-0001-01-01",
            ),
            (
                Value::Date(NaiveDate::from_ymd_opt(10000, 1, 1).unwrap()),
                "+10000-01-01",
            ),
            (Value::LocalTime(time), "03:04:05"),
            // Zero seconds are written when a fraction follows.
            (
                Value::LocalTime(NaiveTime::from_hms_milli_opt(3, 4, 0, 500).unwrap()),
                "03:04:00.500",
            ),
            (
                Value::LocalTime(NaiveTime::from_hms_micro_opt(3, 4, 5, 123_456).unwrap()),
                "03:04:05.123456",
            ),
            (
                Value::Time {
                    time,
                    offset: -(2 * 3600 + 30 * 60 + 7),
                },
                "03:04:05-02:30:07",
            ),
            (
                Value::LocalDateTime(date.and_hms_opt(3, 4, 0).unwrap()),
                "2024-01-02T03:04",
            ),
            (
                Value::DateTime {
                    local: date.and_time(time),
                    offset: Some(0),
                    zone: None,
                },
                "2024-01-02T03:04:05Z",
            ),
            (
                Value::DateTime {
                    local: date.and_time(time),
                    offset: Some(3600),
                    zone: Some("Europe/Berlin".into()),
                },
                "2024-01-02T03:04:05+01:00[Europe/Berlin]",
            ),
            (
                Value::DateTime {
                    local: date.and_time(time),
                    offset: None,
                    zone: Some("Europe/Berlin".into()),
                },
                "2024-01-02T03:04:05[Europe/Berlin]",
            ),
            (
                Value::Duration {
                    months: 0,
                    days: 0,
                    seconds: -2,
                    nanos: 500_000_000,
                },
                "P0M0DT-1.500000000S",
            ),
            (Value::Bytes(vec![1, 0x80]), "#010ffffff80"),
        ] {
            assert_eq!(text(&v), want, "{v:?}");
        }
        assert_eq!(column_text(&s("as is \"")), "as is \"");
        assert_eq!(column_text(&Value::Int(1)), "1");
    }
}
