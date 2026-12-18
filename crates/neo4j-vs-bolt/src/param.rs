//! Query parameters, from the SQL values the scan UDF receives.

use chrono::{NaiveDate, NaiveDateTime};
use neo4rs::{BoltDate, BoltLocalDateTime, BoltNull, BoltType};
use thiserror::Error;

/// One parameter value.
#[derive(Debug, Clone, PartialEq)]
pub enum Param {
    /// NULL.
    Null,
    /// A boolean.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A float.
    Float(f64),
    /// A string.
    String(String),
    /// A `date`.
    Date(NaiveDate),
    /// A `localdatetime`.
    LocalDateTime(NaiveDateTime),
}

/// A DECIMAL that no Neo4j parameter can carry.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("parameter {0}: a whole number beyond the range of a Neo4j integer")]
pub struct ParamError(pub String);

impl Param {
    /// A DECIMAL: an integer when it has no fraction (`7.00` too), otherwise the nearest double.
    ///
    /// # Errors
    ///
    /// [`ParamError`] for a whole number outside the i64 range: Neo4j has no wider integer, and a double
    /// would compare wrongly with stored integers.
    pub fn decimal(name: &str, unscaled: i128, scale: u8) -> Result<Self, ParamError> {
        let whole = 10i128
            .checked_pow(u32::from(scale))
            .filter(|p| unscaled % p == 0)
            .map(|p| unscaled / p);
        match whole {
            Some(w) => i64::try_from(w)
                .map(Param::Int)
                .map_err(|_| ParamError(name.to_owned())),
            // Correctly rounded: the decimal text parses to the nearest double.
            None => Ok(Param::Float(
                format!("{unscaled}e-{scale}").parse().unwrap_or(f64::NAN),
            )),
        }
    }

    /// The parameter as the driver sends it.
    #[must_use]
    pub fn to_bolt(&self) -> BoltType {
        match self {
            Param::Null => BoltType::Null(BoltNull),
            Param::Bool(b) => BoltType::from(*b),
            Param::Int(i) => BoltType::from(*i),
            Param::Float(f) => BoltType::from(*f),
            Param::String(s) => BoltType::from(s.as_str()),
            Param::Date(d) => BoltType::Date(BoltDate::from(*d)),
            Param::LocalDateTime(t) => BoltType::LocalDateTime(BoltLocalDateTime::from(*t)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_become_integers_when_whole() {
        for (unscaled, scale, want) in [
            (7, 0, Param::Int(7)),
            (700, 2, Param::Int(7)),
            (-1_200, 3, Param::Float(-1.2)),
            (15, 1, Param::Float(1.5)),
            (1, 30, Param::Float(1e-30)),
            (i128::from(i64::MIN), 0, Param::Int(i64::MIN)),
            // 10^39 does not fit an i128: the value cannot be whole at that scale.
            (5, 39, Param::Float(5e-39)),
        ] {
            assert_eq!(
                Param::decimal("p0", unscaled, scale),
                Ok(want),
                "{unscaled}e-{scale}"
            );
        }
        let err = Param::decimal("p3", i128::from(i64::MAX) + 1, 0).unwrap_err();
        assert_eq!(
            err.to_string(),
            "parameter p3: a whole number beyond the range of a Neo4j integer"
        );
    }

    #[test]
    fn parameters_reach_the_driver_typed() {
        let date = NaiveDate::from_ymd_opt(2024, 1, 2).unwrap();
        let ts = date.and_hms_opt(3, 4, 5).unwrap();
        assert_eq!(Param::Null.to_bolt(), BoltType::Null(BoltNull));
        assert_eq!(Param::Bool(true).to_bolt(), BoltType::from(true));
        assert_eq!(Param::Int(-7).to_bolt(), BoltType::from(-7i64));
        assert_eq!(Param::Float(1.5).to_bolt(), BoltType::from(1.5f64));
        assert_eq!(Param::String("x".into()).to_bolt(), BoltType::from("x"));
        assert_eq!(Param::Date(date).to_bolt(), BoltType::Date(BoltDate::from(date)));
        assert_eq!(
            Param::LocalDateTime(ts).to_bolt(),
            BoltType::LocalDateTime(BoltLocalDateTime::from(ts))
        );
    }
}
