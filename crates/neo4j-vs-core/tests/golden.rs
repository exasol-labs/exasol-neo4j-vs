//! Golden tests: the Cypher text is reviewed as a snapshot diff (`cargo insta review`).

use neo4j_vs_core::cypher::escape_identifier;

#[test]
fn identifier_escaping() {
    let names = [
        "Person",
        "ACTED_IN",
        "first name",
        "a`b",
        "``",
        "é 😀",
        "日本",
        "x\ty",
        "",
        r"x\u0060y",
    ];
    let rendered: Vec<String> = names
        .iter()
        .map(|n| match escape_identifier(n) {
            Ok(t) => format!("{n:?} => {t}"),
            Err(e) => format!("{n:?} => error: {e}"),
        })
        .collect();
    insta::assert_snapshot!(rendered.join("\n"));
}
