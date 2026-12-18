//! Oracle (invariant 1, totality): every generated request over the test schema compiles to Cypher or is
//! `Unsupported`, never `Invalid`; the per-table plan always applies. The seed drives the testkit generator.
#![no_main]

use libfuzzer_sys::fuzz_target;
use neo4j_vs_core::CompileError;
use neo4j_vs_core::fallback::{split_plan, table_scans};
use neo4j_vs_core::plan::compile;
use neo4j_vs_testkit::model::{Rng, tables};
use neo4j_vs_testkit::requests::request;

fuzz_target!(|seed: u64| {
    let Ok(tables) = tables() else { return };
    let select = request(&mut Rng::new(seed), &tables);
    assert!(!matches!(
        compile(&select, &tables),
        Err(CompileError::Invalid(_))
    ));
    assert!(!matches!(
        split_plan(&select, &tables),
        Err(CompileError::Invalid(_))
    ));
    assert!(table_scans(&select, &tables).is_ok());
});
