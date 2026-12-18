-- ESV example, step 3: a semantic query. Maintenance cost by the graph's dependency count: the metric comes
-- from the local spine, the grouping from Neo4j, read live through the virtual schema.
SELECT dependency_count, total_cost_eur, work_orders
FROM SEM_NEO4J_DEMO.MAINTENANCE
GROUP BY dependency_count
ORDER BY dependency_count;
