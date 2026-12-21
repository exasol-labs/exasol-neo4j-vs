//! Neo4j values as the scan sees them: the driver's values, reduced to what the conversion rules need.

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use neo4rs::BoltType;
use thiserror::Error;

/// One value of a result column.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `null`.
    Null,
    /// A boolean.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A float.
    Float(f64),
    /// A string.
    String(String),
    /// A byte array.
    Bytes(Vec<u8>),
    /// A list.
    List(Vec<Value>),
    /// A map. The driver keeps maps unordered, so the entries are in no particular order.
    Map(Vec<(String, Value)>),
    /// A node, by its legacy numeric id.
    Node(i64),
    /// A relationship, by its legacy numeric id.
    Relationship(i64),
    /// A path: the first node's id, then each step.
    Path {
        /// Id of the first node.
        start: i64,
        /// The steps, in order.
        steps: Vec<Step>,
    },
    /// A point. `z` is set for a 3D point.
    Point {
        /// Coordinate reference system.
        srid: i64,
        /// x (longitude).
        x: f64,
        /// y (latitude).
        y: f64,
        /// z (height), 3D points only.
        z: Option<f64>,
    },
    /// A `date`.
    Date(NaiveDate),
    /// A `localtime`.
    LocalTime(NaiveTime),
    /// A `time`: wall-clock time and its offset in seconds east of UTC.
    Time {
        /// The wall-clock time.
        time: NaiveTime,
        /// Offset in seconds east of UTC.
        offset: i32,
    },
    /// A `localdatetime`.
    LocalDateTime(NaiveDateTime),
    /// A `datetime`: wall-clock time, its offset, and the zone when Neo4j sent a zone id.
    DateTime {
        /// The wall-clock time.
        local: NaiveDateTime,
        /// Offset in seconds east of UTC; `None` when the zone does not give a single offset at `local`.
        offset: Option<i32>,
        /// Zone id such as `Europe/Berlin`, when the value has one.
        zone: Option<String>,
    },
    /// A `duration`, in Neo4j's four parts.
    Duration {
        /// Months.
        months: i64,
        /// Days.
        days: i64,
        /// Seconds.
        seconds: i64,
        /// Nanoseconds, 0 to 999 999 999.
        nanos: i64,
    },
}

/// One step of a path: the relationship and the node it leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Relationship id.
    pub rel: i64,
    /// Relationship type.
    pub typ: String,
    /// Whether the relationship points from the previous node to `node`.
    pub forward: bool,
    /// Id of the node the step leads to.
    pub node: i64,
}

/// A value the driver received but the scan cannot represent.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ValueError {
    /// A temporal value outside the range the scan supports (years −262 143 to 262 142).
    #[error("a Neo4j {0} value is out of the supported range")]
    Range(&'static str),
    /// A path whose indices do not match its nodes and relationships.
    #[error("Neo4j sent a malformed path")]
    Path,
}

impl TryFrom<BoltType> for Value {
    type Error = ValueError;

    fn try_from(v: BoltType) -> Result<Self, ValueError> {
        // Each arm gives a Result: the fallible ones map the driver's own conversion.
        match v {
            BoltType::Null(_) => Ok(Value::Null),
            BoltType::Boolean(b) => Ok(Value::Bool(b.value)),
            BoltType::Integer(i) => Ok(Value::Int(i.value)),
            BoltType::Float(f) => Ok(Value::Float(f.value)),
            BoltType::String(s) => Ok(Value::String(s.value)),
            BoltType::Bytes(b) => Ok(Value::Bytes(b.value.to_vec())),
            BoltType::List(l) => l
                .value
                .into_iter()
                .map(Value::try_from)
                .collect::<Result<_, _>>()
                .map(Value::List),
            BoltType::Map(m) => m
                .value
                .into_iter()
                .map(|(k, v)| Value::try_from(v).map(|v| (k.value, v)))
                .collect::<Result<_, _>>()
                .map(Value::Map),
            BoltType::Node(n) => Ok(Value::Node(n.id.value)),
            BoltType::Relation(r) => Ok(Value::Relationship(r.id.value)),
            BoltType::UnboundedRelation(r) => Ok(Value::Relationship(r.id.value)),
            BoltType::Path(p) => path(&p),
            BoltType::Point2D(p) => Ok(Value::Point {
                srid: p.sr_id.value,
                x: p.x.value,
                y: p.y.value,
                z: None,
            }),
            BoltType::Point3D(p) => Ok(Value::Point {
                srid: p.sr_id.value,
                x: p.x.value,
                y: p.y.value,
                z: Some(p.z.value),
            }),
            BoltType::Date(d) => range(NaiveDate::try_from(&d), "date").map(Value::Date),
            BoltType::LocalTime(t) => Ok(Value::LocalTime(NaiveTime::from(&t))),
            BoltType::Time(t) => {
                let (time, offset) = <(NaiveTime, FixedOffset)>::from(&t);
                Ok(Value::Time {
                    time,
                    offset: offset.local_minus_utc(),
                })
            }
            BoltType::LocalDateTime(t) => {
                range(NaiveDateTime::try_from(&t), "localdatetime").map(Value::LocalDateTime)
            }
            BoltType::DateTime(t) => {
                range(DateTime::<FixedOffset>::try_from(&t), "datetime").map(|at| Value::DateTime {
                    local: at.naive_local(),
                    offset: Some(at.offset().local_minus_utc()),
                    zone: None,
                })
            }
            BoltType::DateTimeZoneId(t) => {
                // Bolt 4.4 (the protocol neo4rs speaks) sends the wall-clock time, not the instant.
                let offset = DateTime::<FixedOffset>::try_from(&t)
                    .ok()
                    .map(|at| at.offset().local_minus_utc());
                range(NaiveDateTime::try_from(&t), "datetime").map(|local| Value::DateTime {
                    local,
                    offset,
                    zone: Some(t.tz_id().to_owned()),
                })
            }
            BoltType::Duration(d) => {
                // The four parts are private in neo4rs; its deserializer hands them out as a 4-tuple.
                let mut wrap = neo4rs::BoltMap::with_capacity(1);
                wrap.put("d".into(), BoltType::Duration(d));
                range(wrap.get::<(i64, i64, i64, i64)>("d"), "duration").map(
                    |(months, days, seconds, nanos)| Value::Duration {
                        months,
                        days,
                        seconds,
                        nanos,
                    },
                )
            }
        }
    }
}

/// A conversion the driver refused: Neo4j's temporal types reach further than chrono's.
fn range<T, E>(r: Result<T, E>, what: &'static str) -> Result<T, ValueError> {
    r.map_err(|_| ValueError::Range(what))
}

fn path(p: &neo4rs::BoltPath) -> Result<Value, ValueError> {
    let nodes = p.nodes();
    let rels = p.rels();
    let indices = p.indices();
    let start = nodes.first().ok_or(ValueError::Path)?.id.value;
    let steps = indices
        .chunks(2)
        .map(|pair| {
            let [rel, node] = pair else {
                return Err(ValueError::Path);
            };
            let forward = rel.value.is_positive();
            let r = rel
                .value
                .unsigned_abs()
                .checked_sub(1)
                .and_then(|i| usize::try_from(i).ok())
                .and_then(|i| rels.get(i))
                .ok_or(ValueError::Path)?;
            let n = usize::try_from(node.value)
                .ok()
                .and_then(|i| nodes.get(i))
                .ok_or(ValueError::Path)?;
            Ok(Step {
                rel: r.id.value,
                typ: r.typ.value.clone(),
                forward,
                node: n.id.value,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(Value::Path { start, steps })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Timelike};
    use neo4rs::{
        BoltBoolean, BoltBytes, BoltDate, BoltDateTime, BoltDateTimeZoneId, BoltDuration, BoltFloat,
        BoltInteger, BoltList, BoltLocalDateTime, BoltLocalTime, BoltMap, BoltNode, BoltNull, BoltPath,
        BoltPoint2D, BoltPoint3D, BoltRelation, BoltString, BoltTime, BoltUnboundedRelation,
    };

    fn int(i: i64) -> BoltInteger {
        BoltInteger::new(i)
    }

    fn node(id: i64) -> BoltType {
        BoltType::Node(BoltNode::new(int(id), BoltList::new(), BoltMap::new()))
    }

    fn urel(id: i64, typ: &str) -> BoltType {
        BoltType::UnboundedRelation(BoltUnboundedRelation::new(
            int(id),
            BoltString::new(typ),
            BoltMap::new(),
        ))
    }

    fn bolt_path(nodes: Vec<BoltType>, rels: Vec<BoltType>, indices: &[i64]) -> BoltType {
        BoltType::Path(BoltPath {
            nodes: BoltList::from(nodes),
            rels: BoltList::from(rels),
            indices: BoltList::from(
                indices
                    .iter()
                    .map(|i| BoltType::Integer(int(*i)))
                    .collect::<Vec<_>>(),
            ),
        })
    }

    fn of(v: BoltType) -> Value {
        Value::try_from(v).unwrap()
    }

    #[test]
    fn scalars_and_containers() {
        assert_eq!(of(BoltType::Null(BoltNull)), Value::Null);
        assert_eq!(of(BoltType::Boolean(BoltBoolean::new(true))), Value::Bool(true));
        assert_eq!(of(BoltType::Integer(int(-7))), Value::Int(-7));
        assert_eq!(of(BoltType::Float(BoltFloat::new(1.5))), Value::Float(1.5));
        assert_eq!(of(BoltType::String("é".into())), Value::String("é".into()));
        assert_eq!(
            of(BoltType::Bytes(BoltBytes::new(vec![1u8, 255].into()))),
            Value::Bytes(vec![1, 255])
        );
        assert_eq!(
            of(BoltType::List(BoltList::from(vec![
                BoltType::Integer(int(1)),
                BoltType::Null(BoltNull)
            ]))),
            Value::List(vec![Value::Int(1), Value::Null])
        );
        let mut m = BoltMap::new();
        m.put("k".into(), BoltType::Integer(int(2)));
        assert_eq!(
            of(BoltType::Map(m)),
            Value::Map(vec![("k".into(), Value::Int(2))])
        );
    }

    #[test]
    fn graph_values() {
        assert_eq!(of(node(4)), Value::Node(4));
        assert_eq!(
            of(BoltType::Relation(BoltRelation {
                id: int(9),
                start_node_id: int(1),
                end_node_id: int(2),
                typ: "T".into(),
                properties: BoltMap::new(),
            })),
            Value::Relationship(9)
        );
        assert_eq!(of(urel(3, "T")), Value::Relationship(3));
        // (5)<-[0:S]-(4)-[1:S]->(6), as Neo4j encodes it.
        let p = bolt_path(
            vec![node(5), node(4), node(6)],
            vec![urel(0, "S"), urel(1, "S")],
            &[-1, 1, 2, 2],
        );
        assert_eq!(
            of(p),
            Value::Path {
                start: 5,
                steps: vec![
                    Step {
                        rel: 0,
                        typ: "S".into(),
                        forward: false,
                        node: 4
                    },
                    Step {
                        rel: 1,
                        typ: "S".into(),
                        forward: true,
                        node: 6
                    },
                ],
            }
        );
        assert_eq!(
            of(bolt_path(vec![node(1)], vec![], &[])),
            Value::Path {
                start: 1,
                steps: vec![]
            }
        );
    }

    #[test]
    fn errors_inside_lists_and_maps_propagate() {
        let bad = || bolt_path(vec![], vec![], &[]);
        assert_eq!(
            Value::try_from(BoltType::List(BoltList::from(vec![bad()]))),
            Err(ValueError::Path)
        );
        let mut m = BoltMap::new();
        m.put("k".into(), bad());
        assert_eq!(Value::try_from(BoltType::Map(m)), Err(ValueError::Path));
    }

    #[test]
    fn malformed_paths_are_refused() {
        for (nodes, rels, indices) in [
            (vec![], vec![], vec![]),
            (vec![node(1)], vec![urel(0, "S")], vec![1]),
            (vec![node(1)], vec![urel(0, "S")], vec![2, 0]),
            (vec![node(1)], vec![urel(0, "S")], vec![0, 0]),
            (vec![node(1)], vec![urel(0, "S")], vec![1, 1]),
            (vec![node(1)], vec![urel(0, "S")], vec![1, -1]),
        ] {
            assert_eq!(
                Value::try_from(bolt_path(nodes, rels, &indices)),
                Err(ValueError::Path),
                "{indices:?}"
            );
        }
    }

    #[test]
    fn spatial_values() {
        assert_eq!(
            of(BoltType::Point2D(BoltPoint2D {
                sr_id: int(7203),
                x: BoltFloat::new(1.0),
                y: BoltFloat::new(2.0),
            })),
            Value::Point {
                srid: 7203,
                x: 1.0,
                y: 2.0,
                z: None
            }
        );
        assert_eq!(
            of(BoltType::Point3D(BoltPoint3D {
                sr_id: int(9157),
                x: BoltFloat::new(1.0),
                y: BoltFloat::new(2.0),
                z: BoltFloat::new(3.0),
            })),
            Value::Point {
                srid: 9157,
                x: 1.0,
                y: 2.0,
                z: Some(3.0)
            }
        );
    }

    #[test]
    fn temporal_values() {
        let date = NaiveDate::from_ymd_opt(2024, 1, 2).unwrap();
        let time = NaiveTime::from_hms_nano_opt(3, 4, 5, 120_000_000).unwrap();
        let local = date.and_time(time);
        assert_eq!(of(BoltType::Date(BoltDate::from(date))), Value::Date(date));
        assert_eq!(
            of(BoltType::LocalTime(BoltLocalTime::from(time))),
            Value::LocalTime(time)
        );
        let plus_one = FixedOffset::east_opt(3600).unwrap();
        assert_eq!(
            of(BoltType::Time(BoltTime::from((time, plus_one)))),
            Value::Time { time, offset: 3600 }
        );
        assert_eq!(
            of(BoltType::LocalDateTime(BoltLocalDateTime::from(local))),
            Value::LocalDateTime(local)
        );
        let at = plus_one.from_local_datetime(&local).unwrap();
        assert_eq!(
            of(BoltType::DateTime(BoltDateTime::from(at))),
            Value::DateTime {
                local,
                offset: Some(3600),
                zone: None
            }
        );
        assert_eq!(
            of(BoltType::DateTimeZoneId(BoltDateTimeZoneId::from((
                local,
                "Europe/Berlin"
            )))),
            Value::DateTime {
                local,
                offset: Some(3600),
                zone: Some("Europe/Berlin".into())
            }
        );
        // 02:30 on 31 March 2024 does not exist in Berlin: no single offset, the zone is kept.
        let gap = NaiveDate::from_ymd_opt(2024, 3, 31)
            .unwrap()
            .and_hms_opt(2, 30, 0)
            .unwrap();
        assert_eq!(
            of(BoltType::DateTimeZoneId(BoltDateTimeZoneId::from((
                gap,
                "Europe/Berlin"
            )))),
            Value::DateTime {
                local: gap,
                offset: None,
                zone: Some("Europe/Berlin".into())
            }
        );
        assert_eq!(
            of(BoltType::Duration(BoltDuration::new(
                int(14),
                int(3),
                int(-2),
                int(500_000_000)
            ))),
            Value::Duration {
                months: 14,
                days: 3,
                seconds: -2,
                nanos: 500_000_000
            }
        );
        assert_eq!(time.nanosecond(), 120_000_000);
    }

    #[test]
    fn values_beyond_chrono_are_refused() {
        // Neo4j's dates reach year 999 999 999, chrono's 262 142; neo4rs reports those as errors.
        assert_eq!(range::<(), ()>(Err(()), "date"), Err(ValueError::Range("date")));
        assert_eq!(
            ValueError::Range("date").to_string(),
            "a Neo4j date value is out of the supported range"
        );
        assert_eq!(range::<u8, ()>(Ok(1), "date"), Ok(1));
    }
}
