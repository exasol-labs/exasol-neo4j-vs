//! Oracle (invariant 8): every strategy that applies returns what Exasol would return, on a generated graph
//! and request (the reference evaluators of neo4j-vs-testkit).
#![no_main]

use libfuzzer_sys::fuzz_target;
use neo4j_vs_testkit::equivalence::{case, check};

fuzz_target!(|seed: u64| {
    if let Ok(c) = case(seed)
        && let Err(e) = check(&c)
    {
        panic!("seed {seed}: {e}");
    }
});
