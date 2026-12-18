-- ESV example, step 2: the semantic model NEO4J_DEMO, published as SEM_NEO4J_DEMO.
-- Facts come from the local spine; the asset dimension comes from the graph. Semantic SQL is already on in
-- every session of the starter kit: do not switch the session's SQL preprocessor.
EXECUTE SCRIPT SEMANTIC_ADMIN.CREATE_MODEL('neo4j_demo', 'SEM_NEO4J_DEMO',
    'Maintenance cost by asset, with asset attributes read live from Neo4j', NULL);

EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_ENTITY('neo4j_demo', 'work_order', 'NEO4J_DEMO_SRC', 'WORK_ORDERS', 'wo',
    'wo.ORDER_ID', 'One row per work order', 'Maintenance work orders (local)');
EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_ENTITY('neo4j_demo', 'asset', 'NEO4J_DEMO_SRC', 'ASSET_GRAPH', 'ag',
    'ag.ASSET_KEY', 'One row per Asset node', 'Assets read live from Neo4j through the NEO4J_CAT virtual schema');

EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_UNIQUE_KEY('neo4j_demo', 'work_order', 'work_order_pk', 'PRIMARY',
    'Work-order grain', 'NATIVE');
EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_UNIQUE_KEY_COLUMN('neo4j_demo', 'work_order', 'work_order_pk', 'ORDER_ID', NULL, 1);
EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_UNIQUE_KEY('neo4j_demo', 'asset', 'asset_pk', 'PRIMARY',
    'Asset grain: Asset.key is unique in the graph', 'NATIVE');
EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_UNIQUE_KEY_COLUMN('neo4j_demo', 'asset', 'asset_pk', 'ASSET_KEY', NULL, 1);

EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_SEMANTIC_OBJECT('neo4j_demo', 'MAINTENANCE', 'work_order',
    'Maintenance cost, by graph-derived asset attributes');

EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_RELATIONSHIP('neo4j_demo', 'work_order_to_asset', 'work_order', 'asset',
    'wo.ASSET_KEY = ag.ASSET_KEY', 'MANY_TO_ONE', 'INNER', NULL);
EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_RELATIONSHIP_KEY_MAPPING('neo4j_demo', 'work_order_to_asset',
    'ASSET_KEY', NULL, 'ASSET_KEY', NULL, 1);

EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_FACT('neo4j_demo', 'work_order', 'cost_eur', 'wo.COST_EUR', 'DECIMAL(12,2)',
    'ADDITIVE', 'Cost (EUR)', 'Labour and parts of one work order, EUR', FALSE, TRUE);

EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_DIMENSION('neo4j_demo', 'MAINTENANCE', 'asset', 'asset_name', 'ag.ASSET_NAME',
    'VARCHAR(2000) UTF8', 'Asset', 'Asset name from the graph (NULL when the node has none)', NULL, TRUE);
EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_DIMENSION('neo4j_demo', 'MAINTENANCE', 'asset', 'dependency_count',
    'ag.DEPENDENCY_COUNT', 'DECIMAL(18,0)', 'Dependencies',
    'Outgoing DEPENDS_ON relationships of the asset in the graph, at query time', NULL, TRUE);
EXECUTE SCRIPT SEMANTIC_ADMIN.ADD_DIMENSION('neo4j_demo', 'MAINTENANCE', 'work_order', 'order_month',
    'DATE_TRUNC(''MONTH'', wo.ORDER_DATE)', 'DATE', 'Month', 'Month the work order was opened', NULL, TRUE);

EXECUTE SCRIPT SEMANTIC_ADMIN.APPLY_SEMANTIC_DEFINITION('ALTER SEMANTIC VIEW neo4j_demo.MAINTENANCE
ADD OR REPLACE METRIC total_cost_eur AS SUM(cost_eur) ON ENTITY work_order RETURNS DECIMAL(18,2)
FORMAT ''currency'' DISPLAY ''Maintenance cost (EUR)'' COMMENT ''Sum of work-order cost, EUR'' ADDITIVE PUBLIC CERTIFIED', FALSE);
EXECUTE SCRIPT SEMANTIC_ADMIN.APPLY_SEMANTIC_DEFINITION('ALTER SEMANTIC VIEW neo4j_demo.MAINTENANCE
ADD OR REPLACE METRIC work_orders AS COUNT(cost_eur) ON ENTITY work_order RETURNS DECIMAL(18,0)
FORMAT ''number'' DISPLAY ''Work orders'' COMMENT ''Number of work orders'' ADDITIVE PUBLIC CERTIFIED', FALSE);

EXECUTE SCRIPT SEMANTIC_ADMIN.VALIDATE_MODEL('neo4j_demo');
EXECUTE SCRIPT SEMANTIC_ADMIN.PUBLISH_MODEL('neo4j_demo');
