// A canonical description of the loaded graph: two graphs with the same output hold the same data.
// Small graph: one row per node and per property, nodes named by iri or name.
MATCH (n) WHERE NOT n:Unit AND NOT n:Bulk WITH n, coalesce(n.iri, n.name) AS id UNWIND [k IN keys(n) | k] + ['(labels)'] AS k RETURN 'node' AS kind, id, k, CASE k WHEN '(labels)' THEN labels(n) ELSE n[k] END AS v ORDER BY id, k;
MATCH (s)-[r]->(e) WHERE NOT s:Unit WITH r, type(r) + ' ' + coalesce(s.iri, s.name) + ' -> ' + coalesce(e.iri, e.name) + ' ' + coalesce(r.dep_key, r.assertion, '') AS id UNWIND keys(r) + ['(rel)'] AS k RETURN 'rel' AS kind, id, k, CASE k WHEN '(rel)' THEN 1 ELSE r[k] END AS v ORDER BY id, k;
MATCH (u:Unit) RETURN 'units' AS kind, count(*) AS n, sum(u.uid) AS s, count(DISTINCT u.plant) AS p, sum(size(u.name)) AS l;
MATCH (a:Unit)-[r:FEEDS]->(b:Unit) RETURN 'feeds' AS kind, count(*) AS n, sum(r.w) AS w, sum((a.uid * 31 + b.uid * r.w) % 1000003) AS h;
MATCH (b:Bulk) RETURN 'bulk' AS kind, count(*) AS n, sum(b.k) AS s, sum(b.v) AS v, sum(size(b.name)) AS l;
SHOW INDEXES YIELD name, labelsOrTypes, properties, type WHERE type = 'RANGE' RETURN name, labelsOrTypes, properties ORDER BY name;
