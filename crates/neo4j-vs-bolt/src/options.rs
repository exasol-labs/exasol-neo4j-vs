use std::time::Duration;

use thiserror::Error;

/// Default deadline for one scan when the CONNECTION sets none. Exasol's `QUERY_TIMEOUT` cannot interrupt
/// a UDF that waits for Neo4j (Gate 0), so every scan carries its own deadline.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
/// Default number of records per Bolt PULL.
pub const DEFAULT_FETCH: usize = 2000;

/// Driver options taken from a CONNECTION address such as
/// `neo4j+s://host:7687?ca=/buckets/bfsdefault/default/neo4j/ca.crt&timeout_ms=60000&fetch=2000&ssc=1&max_rows=1000000`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionOptions {
    /// The address without its query string, as handed to the driver.
    pub uri: String,
    /// PEM file of the CA that signed the server certificate (a BucketFS path).
    pub ca: Option<String>,
    /// Accept any server certificate (`ssc=1`).
    pub skip_verification: bool,
    /// Deadline for one scan, enforced by the scan itself: neo4rs 0.9 cannot send a transaction timeout
    /// with a read transaction. At the deadline the scan closes its connection, and Neo4j stops the query.
    pub timeout: Duration,
    /// Records per PULL.
    pub fetch: usize,
    /// The most rows one scan may return (`max_rows`); a scan that would return more fails. None: no cap.
    pub max_rows: Option<u64>,
}

/// An address the scan cannot use. The message never repeats the address: it may hold credentials.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OptionError {
    /// The scheme is not one Neo4j drivers accept.
    #[error(
        "unsupported scheme in the CONNECTION address: use bolt, bolt+s, bolt+ssc, neo4j, neo4j+s or neo4j+ssc"
    )]
    Scheme,
    /// An option name is not known.
    #[error("unknown option '{0}' in the CONNECTION address (known: ca, ssc, timeout_ms, fetch, max_rows)")]
    Unknown(String),
    /// An option value does not parse or is out of range.
    #[error("invalid value for option '{0}' in the CONNECTION address")]
    Value(&'static str),
    /// The same option appears twice.
    #[error("option '{0}' appears twice in the CONNECTION address")]
    Duplicate(&'static str),
}

const SCHEMES: [&str; 6] = [
    "bolt://",
    "bolt+s://",
    "bolt+ssc://",
    "neo4j://",
    "neo4j+s://",
    "neo4j+ssc://",
];

impl ConnectionOptions {
    /// Splits `address` into the driver URI and the options in its query string.
    ///
    /// # Errors
    ///
    /// [`OptionError`] for an unknown scheme, an unknown or repeated option, or a bad value.
    pub fn parse(address: &str) -> Result<Self, OptionError> {
        let (uri, query) = address.split_once('?').unwrap_or((address, ""));
        if !SCHEMES.iter().any(|s| uri.starts_with(s)) {
            return Err(OptionError::Scheme);
        }
        let mut ca = None;
        let mut ssc = None;
        let mut timeout = None;
        let mut fetch = None;
        let mut max_rows = None;
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match key {
                "ca" => set(&mut ca, "ca", non_empty(value, "ca")?)?,
                "ssc" => set(&mut ssc, "ssc", flag(value)?)?,
                "timeout_ms" => set(
                    &mut timeout,
                    "timeout_ms",
                    Duration::from_millis(positive(value, "timeout_ms")?),
                )?,
                "fetch" => set(&mut fetch, "fetch", positive(value, "fetch")?)?,
                "max_rows" => set(&mut max_rows, "max_rows", positive(value, "max_rows")?)?,
                other => return Err(OptionError::Unknown(other.to_owned())),
            }
        }
        Ok(Self {
            uri: uri.to_owned(),
            ca,
            skip_verification: ssc.unwrap_or(false),
            timeout: timeout.unwrap_or(DEFAULT_TIMEOUT),
            fetch: fetch.unwrap_or(DEFAULT_FETCH),
            max_rows,
        })
    }

    /// The neo4rs configuration for one scan: a single connection, these TLS settings and fetch size, and
    /// the deadline as the connection timeout (neo4rs applies it to the wait for the first record too).
    #[must_use]
    pub fn driver_config(&self, user: &str, password: &str) -> neo4rs::ConfigBuilder {
        let mut b = neo4rs::ConfigBuilder::default()
            .uri(self.uri.as_str())
            .user(user)
            .password(password)
            .max_connections(1)
            .fetch_size(self.fetch)
            .connection_timeout(self.timeout);
        if let Some(ca) = &self.ca {
            b = b.with_client_certificate(ca);
        }
        if self.skip_verification {
            b = b.skip_ssl_validation();
        }
        b
    }
}

fn set<T>(slot: &mut Option<T>, name: &'static str, value: T) -> Result<(), OptionError> {
    if slot.replace(value).is_some() {
        return Err(OptionError::Duplicate(name));
    }
    Ok(())
}

fn non_empty(value: &str, name: &'static str) -> Result<String, OptionError> {
    if value.is_empty() {
        Err(OptionError::Value(name))
    } else {
        Ok(value.to_owned())
    }
}

fn flag(value: &str) -> Result<bool, OptionError> {
    match value {
        "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        _ => Err(OptionError::Value("ssc")),
    }
}

fn positive<T: std::str::FromStr + Default + PartialEq>(
    value: &str,
    name: &'static str,
) -> Result<T, OptionError> {
    match value.parse::<T>() {
        Ok(n) if n != T::default() => Ok(n),
        _ => Err(OptionError::Value(name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_address_gets_defaults() {
        let o = ConnectionOptions::parse("bolt://10.0.0.1:7687").unwrap();
        assert_eq!(
            o,
            ConnectionOptions {
                uri: "bolt://10.0.0.1:7687".into(),
                ca: None,
                skip_verification: false,
                timeout: DEFAULT_TIMEOUT,
                fetch: DEFAULT_FETCH,
                max_rows: None,
            }
        );
    }

    #[test]
    fn all_options() {
        let o = ConnectionOptions::parse(
            "neo4j+s://h:7687?ca=/buckets/b/ca.crt&ssc=true&timeout_ms=1500&fetch=500&max_rows=7&",
        )
        .unwrap();
        assert_eq!(o.uri, "neo4j+s://h:7687");
        assert_eq!(o.ca.as_deref(), Some("/buckets/b/ca.crt"));
        assert!(o.skip_verification);
        assert_eq!(o.timeout, Duration::from_millis(1500));
        assert_eq!(o.fetch, 500);
        assert_eq!(o.max_rows, Some(7));
        assert!(
            !ConnectionOptions::parse("bolt://h?ssc=0")
                .unwrap()
                .skip_verification
        );
        assert!(
            !ConnectionOptions::parse("bolt://h?ssc=false")
                .unwrap()
                .skip_verification
        );
        assert!(
            ConnectionOptions::parse("bolt://h?ssc=1")
                .unwrap()
                .skip_verification
        );
    }

    #[test]
    fn driver_config_builds_for_every_option_combination() {
        for address in [
            "bolt://h:7687",
            "bolt+s://h?ca=/tmp/ca.crt",
            "bolt+s://h?ssc=1&timeout_ms=5&fetch=7",
        ] {
            let o = ConnectionOptions::parse(address).unwrap();
            assert!(o.driver_config("u", "p").build().is_ok(), "{address}");
        }
    }

    #[test]
    fn every_scheme_is_accepted() {
        for s in SCHEMES {
            assert!(ConnectionOptions::parse(&format!("{s}h:7687")).is_ok(), "{s}");
        }
    }

    #[test]
    fn errors() {
        let cases = [
            ("http://h", OptionError::Scheme),
            ("h:7687", OptionError::Scheme),
            ("bolt://h?user=x", OptionError::Unknown("user".into())),
            ("bolt://h?ca", OptionError::Value("ca")),
            ("bolt://h?ssc=yes", OptionError::Value("ssc")),
            ("bolt://h?timeout_ms=0", OptionError::Value("timeout_ms")),
            ("bolt://h?timeout_ms=-1", OptionError::Value("timeout_ms")),
            ("bolt://h?fetch=x", OptionError::Value("fetch")),
            ("bolt://h?fetch=1&fetch=2", OptionError::Duplicate("fetch")),
            ("bolt://h?ca=/a&ca=/b", OptionError::Duplicate("ca")),
            ("bolt://h?ssc=1&ssc=0", OptionError::Duplicate("ssc")),
            ("bolt://h?max_rows=0", OptionError::Value("max_rows")),
            (
                "bolt://h?max_rows=1&max_rows=2",
                OptionError::Duplicate("max_rows"),
            ),
            (
                "bolt://h?timeout_ms=1&timeout_ms=2",
                OptionError::Duplicate("timeout_ms"),
            ),
        ];
        for (address, want) in cases {
            assert_eq!(ConnectionOptions::parse(address), Err(want), "{address}");
        }
    }

    #[test]
    fn messages_never_repeat_the_address() {
        let secret = "s3cr3t-host";
        for address in [
            format!("http://{secret}"),
            format!("bolt://{secret}?zz=1"),
            format!("bolt://{secret}?fetch=x"),
            format!("bolt://{secret}?ssc=1&ssc=1"),
        ] {
            let msg = ConnectionOptions::parse(&address).unwrap_err().to_string();
            assert!(!msg.contains(secret), "{msg}");
        }
    }
}
