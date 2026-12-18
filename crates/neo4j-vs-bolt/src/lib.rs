//! Neo4j access for the virtual schema.
//!
//! * [`options`](ConnectionOptions): driver options travel in the query string of the Exasol CONNECTION
//!   address, which only an administrator can change;
//! * [`Driver`]: one read query, rows handed over one at a time; [`Neo4rs`] is the real driver;
//! * [`Param`]: query parameters from SQL values; [`Value`]: result values;
//! * [`convert()`]: a value into the type of its EMITS column, VARCHAR text by [`column_text`] (S11).
#![forbid(unsafe_code)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

mod convert;
mod driver;
mod neo4rs_driver;
mod options;
mod param;
mod text;
mod value;

pub use convert::{Cell, ColumnType, ConvertError, convert, kind};
pub use driver::{Driver, Scan, ScanError, redact, row_values};
pub use neo4rs_driver::Neo4rs;
pub use options::{ConnectionOptions, DEFAULT_FETCH, DEFAULT_TIMEOUT, OptionError};
pub use param::{Param, ParamError};
pub use text::{column_text, java_double, text};
pub use value::{Step, Value, ValueError};

/// The Neo4j driver this build uses, for version reports.
pub const DRIVER: &str = "neo4rs 0.9.0-rc.12";
