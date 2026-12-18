//! Against a real Neo4j: set `NEO4J_TEST_URI` (and `NEO4J_TEST_PASSWORD`; user `neo4j`). Skipped when unset, so
//! `cargo test` stays hermetic; the `neo4j-integration` CI job sets it for every server in the Gate 0 matrix.
#![cfg(not(coverage))]
// Test code: helpers outside #[test] functions may unwrap too.
#![allow(clippy::unwrap_used)]

use neo4j_vs_bolt::ConnectionOptions;
use neo4j_vs_core::cypher::escape_identifier;
use neo4rs::{Graph, query};
use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::TestRunner;

fn graph() -> Option<Graph> {
    let address = std::env::var("NEO4J_TEST_URI").ok()?;
    let password = std::env::var("NEO4J_TEST_PASSWORD").unwrap_or_default();
    let config = ConnectionOptions::parse(&address)
        .unwrap()
        .driver_config("neo4j", &password)
        .build()
        .unwrap();
    Some(Graph::connect(config).unwrap())
}

/// The name Neo4j gives a column that was written as `RETURN 1 AS <text>`, or the server's error.
async fn column_name(g: &Graph, text: &str) -> Result<String, String> {
    let mut rows = g
        .execute_read(query(&format!("RETURN 1 AS {text}")))
        .await
        .map_err(|e| e.to_string())?;
    let row = rows.next().await.map_err(|e| e.to_string())?.ok_or("no row")?;
    Ok(row.keys().first().map(|k| k.value.clone()).unwrap_or_default())
}

#[tokio::test(flavor = "current_thread")]
async fn escaped_identifiers_round_trip_through_the_server() {
    let Some(g) = graph() else { return };
    let mut names: Vec<String> = ["a`b", "``", "é 😀", "x\ty", "new\nline", "nul\0byte", "  "]
        .iter()
        .map(ToString::to_string)
        .collect();
    let mut runner = TestRunner::deterministic();
    let strategy = neo4j_vs_testkit::identifier();
    names.extend((0..300).map(|_| strategy.new_tree(&mut runner).unwrap().current()));
    for name in names {
        if let Ok(text) = escape_identifier(&name) {
            assert_eq!(column_name(&g, &text).await, Ok(name.clone()), "{text}");
        }
    }
}

/// Why rule S12 refuses backslashes: the server expands `\u0060` to a backtick before tokenising.
#[tokio::test(flavor = "current_thread")]
async fn server_expands_unicode_escapes_inside_backticks() {
    let Some(g) = graph() else { return };
    let r = column_name(&g, r"`x\u0060y`").await;
    assert!(
        r.is_err(),
        "the escape was not expanded; S12 may be relaxed for this server: {r:?}"
    );
}

// --- The scan driver (P3) -------------------------------------------------------------------------------

use std::time::{Duration, Instant};

use chrono::NaiveDate;
use neo4j_vs_bolt::{Driver, Neo4rs, Param, Scan, ScanError, Value, text};

/// The test server's address with `extra` options appended, and its password.
fn server(extra: &str) -> Option<(String, String)> {
    let address = std::env::var("NEO4J_TEST_URI").ok()?;
    let password = std::env::var("NEO4J_TEST_PASSWORD").unwrap_or_default();
    let joined = match (address.contains('?'), extra.is_empty()) {
        (_, true) => address,
        (true, false) => format!("{address}&{extra}"),
        (false, false) => format!("{address}?{extra}"),
    };
    Some((joined, password))
}

fn run_scan(
    extra: &str,
    password: Option<&str>,
    cypher: &str,
    params: Vec<(String, Param)>,
    columns: usize,
) -> Option<Result<Vec<Vec<Value>>, ScanError>> {
    let (address, pw) = server(extra)?;
    let scan = Scan {
        options: ConnectionOptions::parse(&address).unwrap(),
        user: "neo4j",
        password: password.unwrap_or(&pw),
        cypher,
        params,
        columns,
    };
    let mut rows = Vec::new();
    let r = Neo4rs.scan(&scan, &mut |row: Vec<Value>| -> Result<(), ScanError> {
        rows.push(row);
        Ok(())
    });
    Some(r.map(|()| rows))
}

#[test]
fn parameters_reach_neo4j_with_their_types() {
    let date = NaiveDate::from_ymd_opt(2024, 1, 2).unwrap();
    let ts = date.and_hms_micro_opt(3, 4, 5, 123_456).unwrap();
    let params: Vec<(String, Param)> = [
        Param::Null,
        Param::Bool(true),
        Param::Int(-7),
        Param::Float(1.5),
        Param::String("é 😀 'x'".into()),
        Param::Date(date),
        Param::LocalDateTime(ts),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, p)| (format!("p{i}"), p))
    .collect();
    let cypher = "RETURN $p0 AS c0, $p1 AS c1, $p2 AS c2, $p3 AS c3, $p4 AS c4, $p5 AS c5, $p6 AS c6";
    let Some(r) = run_scan("", None, cypher, params, 7) else {
        return;
    };
    assert_eq!(
        r.unwrap(),
        vec![vec![
            Value::Null,
            Value::Bool(true),
            Value::Int(-7),
            Value::Float(1.5),
            Value::String("é 😀 'x'".into()),
            Value::Date(date),
            Value::LocalDateTime(ts),
        ]]
    );
}

#[test]
fn every_kind_of_value_reads_as_the_java_driver_writes_it() {
    // The Java driver's text of each value, from the live fixture (crates/neo4j-vs-udf/tests/fixtures).
    let cases = [
        ("[1, 'a', null, 1.5, true]", r#"[1, "a", NULL, 1.5, TRUE]"#),
        ("{z: 1, a: 2, m: [1]}", "{a: 2, z: 1, m: [1]}"),
        ("-7", "-7"),
        ("1.0e23", "1.0E23"),
        ("date('-0001-01-01')", "-0001-01-01"),
        ("localtime('03:04:05.123456789')", "03:04:05.123456789"),
        ("time('03:04:05+02:00')", "03:04:05+02:00"),
        ("localdatetime('2024-01-02T03:04')", "2024-01-02T03:04"),
        (
            "datetime('2024-01-02T03:04:05+01:00')",
            "2024-01-02T03:04:05+01:00",
        ),
        (
            "datetime('2024-01-02T03:04:05[Europe/Berlin]')",
            "2024-01-02T03:04:05+01:00[Europe/Berlin]",
        ),
        (
            "datetime('2024-07-02T03:04:05.000000001[Europe/Berlin]')",
            "2024-07-02T03:04:05.000000001+02:00[Europe/Berlin]",
        ),
        ("duration('-PT1.5S')", "P0M0DT-1.500000000S"),
        ("duration('P1Y2M3DT4H5M6.5S')", "P14M3DT14706.500000000S"),
        ("point({x: 1.0, y: 2.0})", "Point{srid=7203, x=1.0, y=2.0}"),
        (
            "point({longitude: 1.5, latitude: 2.5, height: 3})",
            "Point{srid=4979, x=1.5, y=2.5, z=3.0}",
        ),
    ];
    for (expr, want) in cases {
        let Some(r) = run_scan("", None, &format!("RETURN {expr} AS c0"), vec![], 1) else {
            return;
        };
        let rows = r.unwrap();
        assert_eq!(text(&rows[0][0]), want, "{expr}");
    }
}

#[test]
fn rows_stream_in_order_with_a_small_fetch_size() {
    let Some(r) = run_scan(
        "fetch=2",
        None,
        "UNWIND range(1, 25) AS x RETURN x AS c0",
        vec![],
        1,
    ) else {
        return;
    };
    let got: Vec<Vec<Value>> = r.unwrap();
    let want: Vec<Vec<Value>> = (1..=25).map(|i| vec![Value::Int(i)]).collect();
    assert_eq!(got, want);
}

#[test]
fn a_missing_column_is_reported() {
    let Some(r) = run_scan("", None, "RETURN 1 AS x", vec![], 1) else {
        return;
    };
    assert_eq!(r, Err(ScanError::Column("c0".into())));
}

#[test]
fn the_deadline_stops_a_long_query() {
    let start = Instant::now();
    let Some(r) = run_scan(
        "timeout_ms=500",
        None,
        "UNWIND range(1, 2000000000) AS x WITH x WHERE x = -1 RETURN x AS c0",
        vec![],
        1,
    ) else {
        return;
    };
    assert_eq!(r, Err(ScanError::Timeout(500)));
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

/// neo4rs retries a failed connect (a refused login too) for 60 s before it reports the error: below that
/// the deadline ends the scan first. `NEO4J_TEST_SLOW=1` waits the 60 s out and expects Neo4j's own error.
#[test]
fn a_wrong_password_is_reported_without_it() {
    let secret = "not-the-password-4711";
    let slow = std::env::var("NEO4J_TEST_SLOW").is_ok_and(|v| v == "1");
    let options = if slow {
        "timeout_ms=90000"
    } else {
        "timeout_ms=3000"
    };
    let Some(r) = run_scan(options, Some(secret), "RETURN 1 AS c0", vec![], 1) else {
        return;
    };
    let e = r.unwrap_err();
    if slow {
        assert!(
            matches!(&e, ScanError::Neo4j(m) if m.contains("nauthorized") || m.contains("uthentication")),
            "{e:?}"
        );
    } else {
        assert_eq!(e, ScanError::Timeout(3000));
    }
    assert!(!e.to_string().contains(secret), "{e}");
}

#[test]
fn cypher_errors_are_reported() {
    let Some(r) = run_scan("", None, "RETURN nope( AS c0", vec![], 1) else {
        return;
    };
    assert!(matches!(r, Err(ScanError::Neo4j(_))), "{r:?}");
}

#[test]
fn an_emit_error_stops_the_scan() {
    let Some((address, password)) = server("fetch=1") else {
        return;
    };
    let scan = Scan {
        options: ConnectionOptions::parse(&address).unwrap(),
        user: "neo4j",
        password: &password,
        cypher: "UNWIND range(1, 1000) AS x RETURN x AS c0",
        params: vec![],
        columns: 1,
    };
    let mut seen = 0;
    let r = Neo4rs.scan(&scan, &mut |_row: Vec<Value>| -> Result<(), ScanError> {
        seen += 1;
        if seen == 3 {
            Err(ScanError::Column("stop".into()))
        } else {
            Ok(())
        }
    });
    assert_eq!((r, seen), (Err(ScanError::Column("stop".into())), 3));
}
