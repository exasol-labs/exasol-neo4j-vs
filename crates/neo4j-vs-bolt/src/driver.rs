//! The driver interface: one read query, its rows handed over one at a time.
//!
//! The UDF talks to Neo4j only through [`Driver`], so its tests run with a fake driver; [`crate::Neo4rs`]
//! is the real one.

use thiserror::Error;

use crate::options::ConnectionOptions;
use crate::param::Param;
use crate::value::{Value, ValueError};

/// One scan: where, as whom, and what to run. Has no `Debug`: it holds the password.
pub struct Scan<'a> {
    /// Address and driver options, from the CONNECTION.
    pub options: ConnectionOptions,
    /// The CONNECTION's user.
    pub user: &'a str,
    /// The CONNECTION's password. Never part of a message.
    pub password: &'a str,
    /// The Cypher statement; its result columns are named `c0`, `c1`, ….
    pub cypher: &'a str,
    /// Named parameters.
    pub params: Vec<(String, Param)>,
    /// How many columns each row has.
    pub columns: usize,
}

/// Why a scan failed. No message holds the password, and none repeats the address's options.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScanError {
    /// The scan could not set up its async runtime.
    #[error("the scan cannot start its runtime: {0}")]
    Runtime(String),
    /// Neo4j or the driver reported an error.
    #[error("Neo4j: {0}")]
    Neo4j(String),
    /// The deadline (`timeout_ms` in the CONNECTION address) passed.
    #[error(
        "the scan did not finish within {0} ms (CONNECTION option timeout_ms). The driver retries a refused \
         connection for 60 s, so a wrong address, password or TLS option also ends here"
    )]
    Timeout(u128),
    /// The query's rows lack a column the scan expects.
    #[error("the query returns no column {0}")]
    Column(String),
    /// A value the scan cannot represent.
    #[error("column {column}: {source}")]
    Value {
        /// The column, `c0`, `c1`, ….
        column: String,
        /// What is wrong with the value.
        source: ValueError,
    },
}

impl ScanError {
    /// A driver error, with every occurrence of the `secrets` replaced.
    #[must_use]
    pub fn neo4j(error: &dyn std::fmt::Display, secrets: &[&str]) -> Self {
        ScanError::Neo4j(redact(&error.to_string(), secrets))
    }
}

/// `message` with every occurrence of each non-empty secret replaced by `***`, longest secret first (an
/// address may contain the URI).
#[must_use]
pub fn redact(message: &str, secrets: &[&str]) -> String {
    let mut sorted: Vec<&str> = secrets.iter().copied().filter(|s| !s.is_empty()).collect();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
    sorted
        .into_iter()
        .fold(message.to_owned(), |m, secret| m.replace(secret, "***"))
}

/// Runs scans.
pub trait Driver {
    /// Runs `scan` in a read transaction and calls `emit` with each row, in order.
    ///
    /// # Errors
    ///
    /// [`ScanError`] (converted into `E`) when the scan fails, or the first error `emit` returns.
    fn scan<E: From<ScanError>>(
        &self,
        scan: &Scan<'_>,
        emit: &mut dyn FnMut(Vec<Value>) -> Result<(), E>,
    ) -> Result<(), E>;
}

/// The values of columns `c0` to `c{columns − 1}` of `row`.
///
/// # Errors
///
/// [`ScanError::Column`] when a column is missing, [`ScanError::Value`] for a value the scan cannot hold.
pub fn row_values(row: &neo4rs::Row, columns: usize) -> Result<Vec<Value>, ScanError> {
    (0..columns)
        .map(|i| {
            let column = format!("c{i}");
            let Ok(v) = row.get::<neo4rs::BoltType>(&column) else {
                return Err(ScanError::Column(column));
            };
            Value::try_from(v).map_err(|source| ScanError::Value { column, source })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use neo4rs::{BoltList, BoltPath, BoltType, Row};

    fn row(fields: &[&str], values: Vec<BoltType>) -> Row {
        Row::new(
            BoltList::from(fields.iter().map(|f| BoltType::from(*f)).collect::<Vec<_>>()),
            BoltList::from(values),
        )
    }

    #[test]
    fn rows_are_read_by_column_name() {
        let r = row(
            &["c1", "c0", "extra"],
            vec![BoltType::from(2i64), BoltType::from("a"), BoltType::from(true)],
        );
        assert_eq!(
            row_values(&r, 2),
            Ok(vec![Value::String("a".into()), Value::Int(2)])
        );
        assert_eq!(row_values(&r, 0), Ok(vec![]));
        assert_eq!(row_values(&r, 4), Err(ScanError::Column("c2".into())));
        let bad = row(
            &["c0"],
            vec![BoltType::Path(BoltPath {
                nodes: BoltList::new(),
                rels: BoltList::new(),
                indices: BoltList::new(),
            })],
        );
        let err = row_values(&bad, 1).unwrap_err();
        assert_eq!(err.to_string(), "column c0: Neo4j sent a malformed path");
    }

    #[test]
    fn messages_never_hold_the_password() {
        let e = ScanError::neo4j(&"auth failed for s3cret (s3cret)", &["s3cret", ""]);
        assert_eq!(e.to_string(), "Neo4j: auth failed for *** (***)");
        assert_eq!(redact("nothing to hide", &[""]), "nothing to hide");
        assert_eq!(
            redact(
                "no route to bolt://h:7687 (bolt://h:7687?fetch=9)",
                &["bolt://h:7687", "bolt://h:7687?fetch=9"]
            ),
            "no route to *** (***)"
        );
        assert_eq!(
            ScanError::Timeout(5000).to_string(),
            "the scan did not finish within 5000 ms (CONNECTION option timeout_ms). The driver retries a \
             refused connection for 60 s, so a wrong address, password or TLS option also ends here"
        );
        assert_eq!(
            ScanError::Runtime("no threads".into()).to_string(),
            "the scan cannot start its runtime: no threads"
        );
        assert_eq!(
            ScanError::Column("c3".into()).to_string(),
            "the query returns no column c3"
        );
    }
}
