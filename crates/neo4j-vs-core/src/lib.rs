//! The Neo4j virtual schema's pushdown compiler.
//!
//! Pure by construction: no I/O, no async, no `unsafe`. Everything that decides what Cypher is sent lives
//! here, so that all of it is testable in-process (unit, golden, property and fuzz tests).
//!
//! * [`request`]: the typed pushdown request;
//! * [`catalog`]: tables, adapter notes, `PATTERNS`, type overrides;
//! * [`semantics`]: the rules that make a Cypher answer equal Exasol's;
//! * [`cypher`]: identifiers, expressions and their text;
//! * [`plan`]: the join compiler;
//! * [`fallback`]: the pushdown answer and the split / per-table plans;
//! * [`capabilities`]: what the adapter advertises;
//! * [`adapter`]: the adapter calls, property validation and responses.
#![forbid(unsafe_code)]

pub mod adapter;
pub mod capabilities;
pub mod catalog;
pub mod comments;
pub mod cypher;
mod error;
pub mod fallback;
pub mod plan;
pub mod request;
pub mod reserved;
pub mod semantics;

pub use error::{CompileError, Invalid, Unsupported};
