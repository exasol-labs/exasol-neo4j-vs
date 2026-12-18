//! Property tests for the CONNECTION address parser and the scan values. Not compiled under coverage
//! instrumentation (§5.3).
#![cfg(not(coverage))]
// Test code: helpers outside #[test] functions may unwrap too.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use neo4j_vs_bolt::ConnectionOptions;
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(neo4j_vs_testkit::cases(2_000)))]

    /// Options rendered into an address parse back to the same options.
    #[test]
    fn options_round_trip(
        scheme in prop::sample::select(vec!["bolt", "bolt+s", "bolt+ssc", "neo4j", "neo4j+s", "neo4j+ssc"]),
        host in "[a-z0-9.-]{1,20}(:[0-9]{1,5})?",
        ca in prop::option::of("/[A-Za-z0-9_./-]{1,30}"),
        ssc in any::<bool>(),
        timeout_ms in 1u64..10_000_000,
        fetch in 1usize..1_000_000,
        max_rows in prop::option::of(1u64..u64::MAX),
    ) {
        let mut query = vec![format!("timeout_ms={timeout_ms}"), format!("fetch={fetch}"), format!("ssc={}", u8::from(ssc))];
        if let Some(ca) = &ca { query.push(format!("ca={ca}")); }
        if let Some(m) = max_rows { query.push(format!("max_rows={m}")); }
        let uri = format!("{scheme}://{host}");
        let o = ConnectionOptions::parse(&format!("{uri}?{}", query.join("&"))).unwrap();
        prop_assert_eq!(o, ConnectionOptions { uri, ca, skip_verification: ssc, timeout: Duration::from_millis(timeout_ms), fetch, max_rows });
    }

    /// Arbitrary text never panics, and errors never repeat the address.
    #[test]
    fn never_panics_and_never_leaks(address in "(bolt|neo4j)?(\\+s|\\+ssc)?(://)?[ -~]{0,40}") {
        if let Err(e) = ConnectionOptions::parse(&address)
            && address.len() > 12
        {
            prop_assert!(!e.to_string().contains(&address));
        }
    }
}

// --- Scan values (P3) -------------------------------------------------------------------------------------

use neo4j_vs_bolt::{Cell, ColumnType, Param, Value, convert, java_double};

/// The shortest decimal text of `f` as an exact fraction: (digits, power of ten).
fn exact(f: f64) -> (i128, i32) {
    let s = format!("{:e}", f.abs());
    let (m, e) = s.split_once('e').unwrap();
    let frac = i32::try_from(m.len().saturating_sub(2)).unwrap();
    let digits: i128 = m.replace('.', "").parse().unwrap();
    (
        if f < 0.0 { -digits } else { digits },
        e.parse::<i32>().unwrap() - frac,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(neo4j_vs_testkit::cases(20_000)))]

    /// Java's text of a double reads back as the same double, with the fewest significant digits that do.
    #[test]
    fn double_text_reads_back(bits in any::<u64>()) {
        let f = f64::from_bits(bits);
        let text = java_double(f);
        if f.is_finite() {
            let back: f64 = text.parse().unwrap();
            prop_assert_eq!(back.to_bits(), f.to_bits(), "{}", text);
            let mantissa = text.trim_start_matches('-').split('E').next().unwrap();
            let significant = mantissa.replace('.', "").trim_start_matches('0').trim_end_matches('0').len();
            let shortest = format!("{:e}", f.abs()).split('e').next().unwrap().replace('.', "").len();
            prop_assert!(significant <= shortest.max(2), "{} has {} digits, shortest {}", text, significant, shortest);
        }
    }

    /// A float in a DECIMAL column is its shortest decimal rounded half away from zero, never further off.
    #[test]
    fn decimal_cells_round_the_shortest_decimal(f in -1e12f64..1e12, scale in 0u8..12) {
        let column = ColumnType::Decimal { precision: 36, scale };
        let Ok(Cell::Decimal { unscaled, scale: s }) = convert(&Value::Float(f), column) else {
            return Err(TestCaseError::fail("no decimal"));
        };
        prop_assert_eq!(s, scale);
        // |shortest × 10^scale − unscaled| ≤ ½, compared exactly in integers.
        let (digits, exp) = exact(f);
        let shift = exp + i32::from(scale);
        let (a, b) = if shift >= 0 {
            (digits * 10i128.pow(shift.unsigned_abs()), unscaled)
        } else {
            (digits, unscaled * 10i128.pow(shift.unsigned_abs()))
        };
        let unit = if shift >= 0 { 1 } else { 10i128.pow(shift.unsigned_abs()) };
        prop_assert!(2 * (a - b).abs() <= unit, "{} at scale {} gave {}", f, scale, unscaled);
        if 2 * (a - b).abs() == unit {
            // A tie: away from zero.
            prop_assert!(b.abs() > a.abs(), "{} at scale {} gave {}", f, scale, unscaled);
        }
    }

    /// A DECIMAL parameter keeps its value: whole numbers exactly, others as the nearest double.
    #[test]
    fn decimal_parameters_keep_their_value(unscaled in -(10i128.pow(30))..10i128.pow(30), scale in 0u8..20) {
        match Param::decimal("p", unscaled, scale) {
            Ok(Param::Int(i)) => prop_assert_eq!(i128::from(i) * 10i128.pow(u32::from(scale)), unscaled),
            Ok(Param::Float(f)) => {
                let want: f64 = format!("{unscaled}e-{scale}").parse().unwrap();
                prop_assert_eq!(f.to_bits(), want.to_bits());
                prop_assert!(unscaled % 10i128.pow(u32::from(scale)) != 0);
            }
            Err(_) => prop_assert!(i64::try_from(unscaled / 10i128.pow(u32::from(scale))).is_err()),
            Ok(other) => return Err(TestCaseError::fail(format!("{other:?}"))),
        }
    }
}
