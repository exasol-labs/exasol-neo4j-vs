//! Oracle (plan §5.4 `bolt_to_exasol`): turning a Neo4j value into a cell of a declared type never panics. Every float's Java text reads back as the
//! same double; a DECIMAL cell has at most its column's digits; a VARCHAR cell is never longer than its
//! column; and errors name the value's kind, never the value.
#![no_main]

use libfuzzer_sys::fuzz_target;
use neo4j_vs_bolt::{Cell, ColumnType, Value, convert, java_double, text};

fn next8(bytes: &mut impl Iterator<Item = u8>) -> [u8; 8] {
    let mut b = [0u8; 8];
    for x in &mut b {
        *x = bytes.next().unwrap_or(0);
    }
    b
}

/// A value tree from the input bytes: each byte picks a kind, the following bytes fill it.
fn value(bytes: &mut impl Iterator<Item = u8>, depth: u8) -> Value {
    match bytes.next().unwrap_or(0) % 9 {
        0 => Value::Null,
        1 => Value::Bool(next8(bytes)[0] & 1 == 1),
        2 => Value::Int(i64::from_le_bytes(next8(bytes))),
        3 => Value::Float(f64::from_le_bytes(next8(bytes))),
        4 => Value::String(String::from_utf8_lossy(&next8(bytes)).into_owned()),
        5 => Value::Bytes(next8(bytes).to_vec()),
        6 if depth < 4 => Value::List((0..bytes.next().unwrap_or(0) % 4).map(|_| value(bytes, depth + 1)).collect()),
        7 if depth < 4 => Value::Map(
            (0..bytes.next().unwrap_or(0) % 4)
                .map(|i| (format!("k{i}{}", bytes.next().unwrap_or(0)), value(bytes, depth + 1)))
                .collect(),
        ),
        _ => Value::Duration {
            months: i64::from(next8(bytes)[0]),
            days: i64::from(next8(bytes)[1]) - 128,
            seconds: i64::from_le_bytes(next8(bytes)) >> 8,
            nanos: i64::from(u32::from_le_bytes(next8(bytes)[..4].try_into().unwrap_or([0; 4])) % 1_000_000_000),
        },
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&pick, rest)) = data.split_first() else { return };
    let column = match pick % 6 {
        0 => ColumnType::Text { size: usize::from(pick) * 4 },
        1 => ColumnType::Decimal { precision: pick % 40, scale: (pick / 40) % 40 },
        2 => ColumnType::Double,
        3 => ColumnType::Boolean,
        4 => ColumnType::Date,
        _ => ColumnType::Timestamp { precision: pick % 12 },
    };
    let mut bytes = rest.iter().copied();
    let v = value(&mut bytes, 0);
    let _ = text(&v);
    if let Value::Float(f) = v {
        let t = java_double(f);
        if f.is_finite() {
            assert_eq!(t.parse::<f64>().map(f64::to_bits), Ok(f.to_bits()), "{t}");
        }
    }
    match convert(&v, column) {
        Ok(Cell::Decimal { unscaled, scale }) => {
            let ColumnType::Decimal { precision, scale: s } = column else { panic!("{column}") };
            assert_eq!(scale, s);
            assert!(unscaled.unsigned_abs().to_string().len() <= usize::from(precision.max(1)));
        }
        Ok(Cell::Text(t)) => {
            let ColumnType::Text { size } = column else { panic!("{column}") };
            assert!(t.chars().count() <= size);
        }
        Ok(_) => {}
        Err(e) => {
            // The message does not depend on the text: another string of as many characters gets the same
            // one. (Checking that the message does not contain the text fails when the text is part of
            // the fixed wording, such as "in a TIM".)
            if let Value::String(s) = &v {
                let other = Value::String(s.chars().map(|_| '\u{1}').collect());
                assert_eq!(convert(&other, column).map_err(|e| e.to_string()), Err(e.to_string()));
            }
        }
    }
});
