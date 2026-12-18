-- ESV example, step 1: the physical sources. A local spine of maintenance work orders (keyed by the asset's
-- business key) and a graph-derived asset dimension: a view over the Neo4j virtual schema NEO4J_CAT.
-- The view joins on NODE_ID only inside itself (one pushed query); it exposes the business key ASSET_KEY,
-- never NODE_ID, so the model joins on a key that is stable across statements (user guide, "Element IDs").
CREATE SCHEMA IF NOT EXISTS NEO4J_DEMO_SRC;

CREATE OR REPLACE TABLE NEO4J_DEMO_SRC.WORK_ORDERS (
    ORDER_ID   DECIMAL(9,0)  NOT NULL COMMENT IS 'Work order number',
    ASSET_KEY  DECIMAL(19,0) NOT NULL COMMENT IS 'Business key of the asset (Neo4j property Asset.key)',
    ORDER_DATE DATE          NOT NULL COMMENT IS 'Day the work order was opened',
    COST_EUR   DECIMAL(12,2) NOT NULL COMMENT IS 'Labour and parts, EUR',
    CONSTRAINT WORK_ORDERS_PK PRIMARY KEY (ORDER_ID)
) COMMENT IS 'Maintenance work orders: one row per order (local ERP extract)';

INSERT INTO NEO4J_DEMO_SRC.WORK_ORDERS VALUES
    (1001,  7, DATE '2026-10-02', 1200.00),
    (1002,  7, DATE '2026-10-19',  340.50),
    (1003,  9, DATE '2026-10-21',  980.00),
    (1004, 11, DATE '2026-11-03',   75.00),
    (1005, 17, DATE '2026-11-04',  410.00),
    (1006, 40, DATE '2026-11-15', 2150.00),
    (1007, 41, DATE '2026-11-28',  130.00),
    (1008, 42, DATE '2026-12-01',  560.25),
    (1009,  9, DATE '2026-12-09',  220.00);

-- One row per asset, read live from Neo4j at query time: name and number of outgoing DEPENDS_ON edges.
CREATE OR REPLACE VIEW NEO4J_DEMO_SRC.ASSET_GRAPH (ASSET_KEY, ASSET_NAME, DEPENDENCY_COUNT) AS
SELECT a.KEY, a.NAME, COUNT(d.REL_ID)
FROM NEO4J_CAT.N_ASSET a
LEFT JOIN NEO4J_CAT.R_DEPENDS_ON d ON d.START_ID = a.NODE_ID
GROUP BY a.KEY, a.NAME
COMMENT IS 'Assets from the Neo4j graph (live): one row per Asset node, keyed by its business key';
