//! Oracle: the CONNECTION address parser never panics; an accepted address keeps its URI as a prefix, and
//! no error message repeats the address (it may contain credentials).
#![no_main]

use libfuzzer_sys::fuzz_target;
use neo4j_vs_bolt::ConnectionOptions;

fuzz_target!(|address: &str| {
    match ConnectionOptions::parse(address) {
        Ok(o) => {
            assert!(address.starts_with(&o.uri));
            assert!(!o.uri.contains('?'));
        }
        Err(e) => {
            let msg = e.to_string();
            if address.len() > 12 {
                assert!(!msg.contains(address));
            }
        }
    }
});
