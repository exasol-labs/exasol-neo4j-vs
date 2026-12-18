//! Oracle: any bytes either fail to parse as a pushdown call (`Invalid`), or give a pushdown or a
//! compile error. Never a panic, and never `Unsupported`: the per-table plan accepts every valid request.
#![no_main]

use libfuzzer_sys::fuzz_target;
use neo4j_vs_core::CompileError;
use neo4j_vs_core::fallback::pushdown;
use neo4j_vs_core::request::PushdownCall;

fuzz_target!(|text: &str| {
    if let Ok(call) = PushdownCall::parse(text) {
        assert!(!matches!(pushdown(&call), Err(CompileError::Unsupported(_))));
    }
});
