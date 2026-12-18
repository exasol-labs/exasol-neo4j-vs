use thiserror::Error;

/// A request, catalog entry or property that can never be compiled. Reported to the user; never retried.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Invalid {
    /// Cypher has no empty identifier.
    #[error("empty name: a Neo4j label, relationship type or property name cannot be empty")]
    EmptyIdentifier,
    /// Neo4j expands `\uXXXX` escapes before it tokenises a statement, even inside backticks, so a backslash
    /// could end the quoted name. Such names are refused rather than escaped (semantic rule S12).
    #[error(
        "name {0:?} contains a backslash, which Neo4j may expand into other characters; it cannot be mapped"
    )]
    BackslashInIdentifier(String),
    /// The adapter call is not valid JSON of the expected shape.
    #[error("malformed adapter request: {0}")]
    Request(String),
    /// The request names a table, alias or column that its own metadata does not contain.
    #[error("the request refers to an unknown {0}")]
    Unknown(String),
    /// A table's or column's adapter notes are missing or malformed (refresh the virtual schema).
    #[error("adapter notes of {0} are missing or malformed; refresh the virtual schema")]
    Notes(String),
    /// `PATTERNS` or another JSON property is invalid.
    #[error("{0}")]
    Patterns(String),
    /// A virtual schema property is unknown, missing or malformed.
    #[error("{0}")]
    Property(String),
    /// A data type text is not valid.
    #[error("invalid data type {0:?}")]
    Type(String),
}

/// The request is valid but cannot be compiled to one Cypher statement; the adapter falls back to a
/// simpler plan (split, then per-table scans).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("not translatable to Cypher: {0}")]
pub struct Unsupported(pub String);

/// Why compiling a request to one Cypher statement failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CompileError {
    /// Fall back.
    #[error(transparent)]
    Unsupported(#[from] Unsupported),
    /// Report.
    #[error(transparent)]
    Invalid(#[from] Invalid),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_name_the_problem() {
        assert!(Invalid::EmptyIdentifier.to_string().contains("empty"));
        let e = Invalid::BackslashInIdentifier(r"a\u0060".into());
        assert!(e.to_string().contains(r#""a\\u0060""#), "{e}");
        assert!(Invalid::Request("x".into()).to_string().contains("malformed"));
        assert!(
            Invalid::Unknown("alias X".into())
                .to_string()
                .contains("unknown alias X")
        );
        assert!(Invalid::Notes("T".into()).to_string().contains("refresh"));
        assert_eq!(Invalid::Patterns("p".into()).to_string(), "p");
        assert_eq!(Invalid::Property("q".into()).to_string(), "q");
        assert!(Invalid::Type("BLOB".into()).to_string().contains("BLOB"));
        let u: CompileError = Unsupported("join type".into()).into();
        assert_eq!(u.to_string(), "not translatable to Cypher: join type");
        let i: CompileError = Invalid::EmptyIdentifier.into();
        assert!(i.to_string().contains("empty"));
    }
}
