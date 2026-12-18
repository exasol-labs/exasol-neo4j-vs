//! [`Driver`] on neo4rs: the network part of a scan.
//!
//! Excluded from coverage (docs/coverage-exclusions.md): it needs a Neo4j server. `make neo4j-it` runs it
//! against every server of the Gate 0 matrix (`tests/neo4j_live.rs`); everything it calls is covered.
//!
//! A scan runs on its own current-thread tokio runtime, in a read transaction (`execute_read`, so a
//! cluster routes it to a reader) with the CONNECTION's fetch size. The deadline is enforced on the client:
//! neo4rs 0.9 cannot combine read mode with a server transaction timeout, and dropping the stream at the
//! deadline closes the connection, which makes Neo4j stop the query (Gate 0).

use neo4rs::{Graph, query};

use crate::driver::{Driver, Scan, ScanError, row_values};
use crate::value::Value;

/// The neo4rs driver.
#[derive(Debug, Clone, Copy, Default)]
pub struct Neo4rs;

impl Driver for Neo4rs {
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn scan<E: From<ScanError>>(
        &self,
        scan: &Scan<'_>,
        emit: &mut dyn FnMut(Vec<Value>) -> Result<(), E>,
    ) -> Result<(), E> {
        // Messages never repeat the password or the address.
        let secrets = [scan.password, scan.options.uri.as_str()];
        let secret = &secrets[..];
        let config = scan
            .options
            .driver_config(scan.user, scan.password)
            .build()
            .map_err(|e| ScanError::neo4j(&e, secret))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| ScanError::Runtime(e.to_string()))?;
        let mut q = query(scan.cypher);
        for (name, p) in &scan.params {
            q = q.param(name, p.to_bolt());
        }
        let deadline = scan.options.timeout;
        runtime.block_on(async {
            let work = async {
                let graph = Graph::connect(config).map_err(|e| ScanError::neo4j(&e, secret))?;
                let mut rows = graph
                    .execute_read(q)
                    .await
                    .map_err(|e| ScanError::neo4j(&e, secret))?;
                while let Some(row) = rows.next().await.map_err(|e| ScanError::neo4j(&e, secret))? {
                    emit(row_values(&row, scan.columns)?)?;
                }
                Ok::<(), E>(())
            };
            tokio::time::timeout(deadline, work)
                .await
                .map_err(|_| ScanError::Timeout(deadline.as_millis()))?
        })
    }
}
