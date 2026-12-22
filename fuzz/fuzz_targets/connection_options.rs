//! Oracle: the CONNECTION address parser never panics; an accepted address keeps its URI as a prefix; and an
//! error message repeats nothing of the address but an unknown option's name, taken from the query string.
//! The URI before `?` (which may hold credentials) never reaches a message.
#![no_main]

use libfuzzer_sys::fuzz_target;
use neo4j_vs_bolt::{ConnectionOptions, OptionError};

fuzz_target!(|address: &str| {
    match ConnectionOptions::parse(address) {
        Ok(o) => {
            assert!(address.starts_with(&o.uri));
            assert!(!o.uri.contains('?'));
        }
        // The other variants carry no text of the address: their messages are fixed. (An address may still
        // occur inside that fixed text, as "unsupported scheme in the CONNECTION" does.)
        Err(OptionError::Unknown(name)) => {
            let query = address.split_once('?').map_or("", |(_, q)| q);
            assert!(
                query
                    .split('&')
                    .any(|p| p.split_once('=').map_or(p, |(k, _)| k) == name)
            );
        }
        Err(OptionError::Scheme | OptionError::Value(_) | OptionError::Duplicate(_)) => {}
    }
});
