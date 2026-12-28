//! Oracle: a `PATTERNS` text is refused, or names a generated table, or it builds a catalog whose every table and column note reads
//! back, and whose every table compiles as `SELECT *` without an `Invalid` error.
#![no_main]

use std::collections::BTreeMap;

use libfuzzer_sys::fuzz_target;
use neo4j_vs_core::CompileError;
use neo4j_vs_core::catalog::{build, column_notes, parse_patterns, table_notes};
use neo4j_vs_core::plan::compile;
use neo4j_vs_core::request::{From, Select};

fuzz_target!(|text: &str| {
    let Ok(patterns) = parse_patterns(text) else {
        return;
    };
    let catalog = match build(&[], &[], &patterns, &BTreeMap::new()) {
        Ok(catalog) => catalog,
        // With no labels or types the generated tables are N_ANY and R_ANY: a pattern of either name is
        // refused when the catalog is built, since only then are the generated names known.
        Err(e) => {
            assert!(patterns.keys().any(|n| n == "N_ANY" || n == "R_ANY"), "{e:?}");
            return;
        }
    };
    for t in &catalog.tables {
        table_notes(t).expect("table notes read back");
        for c in &t.columns {
            column_notes(&t.name, c).expect("column notes read back");
        }
        let select = Select {
            from: From::Table {
                name: t.name.clone(),
                alias: Some("T".into()),
            },
            filter: None,
            select_list: None,
            select_list_data_types: None,
            aggregation_type: None,
            group_by: None,
            having: None,
            order_by: None,
            limit: None,
        };
        assert!(!matches!(
            compile(&select, &catalog.tables),
            Err(CompileError::Invalid(_))
        ));
    }
});
