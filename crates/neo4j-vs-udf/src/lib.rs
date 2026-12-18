//! `libneo4j_vs.so`: the Exasol entry points of the Neo4j virtual schema.
//!
//! Glue only. Each entry point is one call into a covered function:
//! * `NEO4J_VS_VERSION`, which installers call first: a library built for another language container is
//!   refused with `Fingerprint mismatch: expected …, found …` (behind the container's generic
//!   `F-UDF-CL-RUST-9001` prefix, which every Rust UDF error carries);
//! * `NEO4J_SCAN`, the scan the pushdown SQL calls ([`scan`]);
//! * `NEO4J_ADAPTER`, the virtual schema's adapter script ([`adapter`]).
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

pub mod adapter;
pub mod scan;

/// The entry points. `#[exasol_udf]` generates `extern "C"` shims, which need `unsafe`: allowed here only.
/// Excluded from coverage (docs/coverage-exclusions.md): the shims are only callable by Exasol; each entry
/// body is one call into a covered function.
#[allow(unsafe_code)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod entry {
    use exasol_udf_macros::exasol_udf;
    use exasol_udf_sdk::{UdfContext, UdfError};

    /// `SELECT NEO4J_VS_VERSION()`: the library and driver version.
    #[exasol_udf(name = "NEO4J_VS_VERSION")]
    #[allow(clippy::unnecessary_wraps)] // the SDK's RETURNS signature is fixed
    pub(crate) fn version(_ctx: &mut dyn UdfContext) -> Result<Option<String>, UdfError> {
        Ok(Some(super::version_text()))
    }

    /// `NEO4J_SCAN(connection, cypher, name, value, …) EMITS (…)`: one Cypher statement, its rows.
    #[exasol_udf(name = "NEO4J_SCAN")]
    pub(crate) fn scan(ctx: &mut dyn UdfContext) -> Result<(), UdfError> {
        super::scan::run(ctx, &neo4j_vs_bolt::Neo4rs)
    }

    /// `CREATE RUST ADAPTER SCRIPT NEO4J_ADAPTER`: Exasol calls only the adapter hook, never the body.
    #[exasol_udf(name = "NEO4J_ADAPTER", vs_adapter(adapter_call))]
    #[allow(clippy::unnecessary_wraps)] // the SDK's run signature is fixed
    pub(crate) fn adapter(_ctx: &mut dyn UdfContext) -> Result<(), UdfError> {
        Ok(())
    }

    /// One adapter request (JSON) and its response.
    fn adapter_call(ctx: &mut dyn UdfContext, json: &str) -> Result<String, UdfError> {
        super::adapter::call(ctx, json, &neo4j_vs_bolt::Neo4rs)
    }
}

fn version_text() -> String {
    format!(
        "neo4j-vs {} ({})",
        env!("CARGO_PKG_VERSION"),
        neo4j_vs_bolt::DRIVER
    )
}

#[cfg(test)]
mod tests {
    use exasol_udf_sdk::test_support::TestContext;

    #[test]
    fn version_names_library_and_driver() {
        let mut ctx = TestContext::scalar(vec![]);
        let v = super::entry::version(&mut ctx).unwrap();
        assert_eq!(
            v.as_deref(),
            Some(concat!(
                "neo4j-vs ",
                env!("CARGO_PKG_VERSION"),
                " (neo4rs 0.9.0-rc.12)"
            ))
        );
    }
}
