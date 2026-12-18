-- Neo4j virtual schema: installation. ${BUCKET_PATH} is the BucketFS directory holding libneo4j_vs.so,
-- e.g. /buckets/bfsdefault/default/neo4j-vs. ${LANGUAGE} is the alias SCRIPT_LANGUAGES gives the Rust
-- language container that matches rust-udf-fingerprint.txt: usually RUST; another alias when the database
-- runs a second Rust container next to the one other libraries need. One library holds every script; each
-- script name must equal its entry point in the library.
CREATE SCHEMA IF NOT EXISTS NEO4J_VS;

-- Call this first: a library built for another language container fails here with
-- "Fingerprint mismatch: expected <fingerprint>, found <fingerprint>". (F-UDF-CL-RUST-9001 alone is the
-- container's prefix for every Rust UDF error, not a mismatch.) The script name must equal the library's entry point.
CREATE OR REPLACE ${LANGUAGE} SCALAR SCRIPT NEO4J_VS.NEO4J_VS_VERSION() RETURNS VARCHAR(200) AS
%udf_object ${BUCKET_PATH}/libneo4j_vs.so;
/

-- The scan the pushdown SQL calls: NEO4J_SCAN('<connection>', '<cypher>', '<name>', <value>, ...) EMITS (...).
-- Users of the virtual schema need only SELECT on the virtual schema: Exasol runs the pushdown with the
-- schema owner's rights. Do not grant EXECUTE on this script together with ACCESS on the CONNECTION to
-- users: with both, a user can run any read-only Cypher with the CONNECTION's credentials (P7 review).
CREATE OR REPLACE ${LANGUAGE} SET SCRIPT NEO4J_VS.NEO4J_SCAN(...) EMITS (...) AS
%udf_object ${BUCKET_PATH}/libneo4j_vs.so;
/

-- The adapter. Unless SCAN_UDF says otherwise, pushdown SQL calls the NEO4J_SCAN in this script's schema.
--   CREATE VIRTUAL SCHEMA NEO USING NEO4J_VS.NEO4J_ADAPTER WITH CONNECTION_NAME = 'NEO4J'
--     [PATTERNS = '{...}'] [TYPE_OVERRIDES = '{"N_ASSET.TAGS": "VARCHAR(20000) UTF8"}']
--     [UNDIRECTED_TABLES = 'DEPENDS_ON,FEEDS']
--     [JOIN_PUSHDOWN = 'OFF'] [SCAN_UDF = 'OTHER_SCHEMA.NEO4J_SCAN'];
-- The adapter reads the CONNECTION at CREATE and REFRESH; the scan reads it at every query.
CREATE OR REPLACE ${LANGUAGE} ADAPTER SCRIPT NEO4J_VS.NEO4J_ADAPTER AS
%udf_object ${BUCKET_PATH}/libneo4j_vs.so;
/
