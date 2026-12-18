//! A deterministic sweep of invariant 8 over seeds `0..3000`: reproducible (unlike the property tests'
//! random seeds), so it also runs under coverage and as a regression suite for the bugs it found
//! (LEFT JOIN of a node table on a bound ID; conditions of bushy inner joins).
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;

use neo4j_vs_core::fallback::{Strategy, pushdown};
use neo4j_vs_core::request::{PushdownCall, SchemaMetadataInfo};
use neo4j_vs_testkit::equivalence::{case, check};

#[test]
fn seeds_0_to_3000_agree_with_exasol_semantics() {
    let (mut cypher, mut split) = (0, 0);
    for seed in 0..3000 {
        let c = case(seed).expect("the test schema builds");
        match check(&c) {
            Ok(a) => {
                cypher += usize::from(a.cypher);
                split += usize::from(a.split);
                // The rendered answer uses the best strategy that applied.
                let call = PushdownCall {
                    schema_metadata_info: SchemaMetadataInfo {
                        name: "VS".into(),
                        properties: BTreeMap::from([("CONNECTION_NAME".into(), "C".into())]),
                    },
                    involved_tables: c.tables.clone(),
                    pushdown_request: c.select.clone(),
                };
                let p = pushdown(&call).expect("an answer");
                let want = if a.cypher {
                    Strategy::Cypher
                } else if a.split {
                    Strategy::Split
                } else {
                    Strategy::Tables
                };
                assert_eq!(p.strategy, want, "seed {seed}");
                assert!(p.sql.starts_with("SELECT "), "seed {seed}");
            }
            Err(e) => panic!("seed {seed}: {e}"),
        }
    }
    // Both fallbacks are exercised, and most requests compile to one statement.
    assert!(cypher > 1500 && split > 1800, "cypher {cypher}, split {split}");
}
