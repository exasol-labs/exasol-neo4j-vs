//! The text rendering against the Neo4j Java driver itself: `tests/fixtures/java_text.tsv` holds
//! `Value.toString()` of 22 000 values, written by `tests/e2e/JavaText.java` (neo4j-java-driver 5.28.5 on
//! Java 26). Every line must match byte for byte.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use chrono::{DateTime, NaiveDate, NaiveTime};
use neo4j_vs_bolt::{Value, java_double, text};

fn double(hex: &str) -> f64 {
    f64::from_bits(u64::from_str_radix(hex, 16).unwrap())
}

fn unescape(s: &str) -> String {
    s.replace("\\t", "\t").replace("\\n", "\n").replace("\\\\", "\\")
}

fn value(kind: &str, input: &str) -> Option<Value> {
    let f: Vec<&str> = input.split(' ').collect();
    let int = |i: usize| f[i].parse::<i64>().unwrap();
    let local = |sec: i64, nano: i64| {
        DateTime::from_timestamp(sec, u32::try_from(nano).unwrap())
            .unwrap()
            .naive_utc()
    };
    let time = |nod: i64| {
        NaiveTime::from_num_seconds_from_midnight_opt(
            u32::try_from(nod / 1_000_000_000).unwrap(),
            u32::try_from(nod % 1_000_000_000).unwrap(),
        )
        .unwrap()
    };
    Some(match kind {
        "double" => Value::Float(double(input)),
        "bytes" => Value::Bytes(
            (0..input.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&input[i..i + 2], 16).unwrap())
                .collect(),
        ),
        "duration" => Value::Duration {
            months: int(0),
            days: int(1),
            seconds: int(2),
            nanos: int(3),
        },
        "point" => Value::Point {
            srid: int(0),
            x: double(f[1]),
            y: double(f[2]),
            z: f.get(3).map(|z| double(z)),
        },
        // Java's LocalDate reaches further than chrono's: such dates are refused (ValueError::Range).
        "date" => Value::Date(i32::try_from(int(0)).ok().and_then(NaiveDate::from_epoch_days)?),
        "localtime" => Value::LocalTime(time(int(0))),
        "time" => Value::Time {
            time: time(int(0)),
            offset: i32::try_from(int(1)).unwrap(),
        },
        "localdatetime" => Value::LocalDateTime(local(int(0), int(1))),
        "datetime" => Value::DateTime {
            local: local(int(0), int(1)),
            offset: Some(i32::try_from(int(2)).unwrap()),
            zone: None,
        },
        "zoned" => Value::DateTime {
            local: local(int(0), 0),
            offset: Some(i32::try_from(int(1)).unwrap()),
            zone: Some(f[2].to_owned()),
        },
        // Keys in reverse: the text must not depend on the order the driver hands them over.
        "map" => Value::Map(
            f.iter()
                .enumerate()
                .filter(|(_, k)| !k.is_empty())
                .map(|(i, k)| ((*k).to_owned(), Value::Int(i64::try_from(i).unwrap())))
                .rev()
                .collect(),
        ),
        other => panic!("unknown kind {other}"),
    })
}

#[test]
fn every_value_reads_as_the_java_driver_writes_it() {
    let corpus = include_str!("fixtures/java_text.tsv");
    let mut seen = std::collections::BTreeMap::<&str, usize>::new();
    let mut wrong = Vec::new();
    for line in corpus.lines() {
        let mut cols = line.splitn(3, '\t');
        let (kind, input, want) = (cols.next().unwrap(), cols.next().unwrap(), cols.next().unwrap());
        let Some(v) = value(kind, input) else {
            continue;
        };
        *seen.entry(kind).or_default() += 1;
        let got = text(&v);
        if got != unescape(want) {
            wrong.push(format!("{kind} {input}: java {want}, rust {got}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(30)].join("\n")
    );
    assert!(seen.len() >= 11 && seen["double"] > 20_000, "{seen:?}");
}

#[test]
fn doubles_alone() {
    assert_eq!(java_double(double("1")), "4.9E-324");
}
