# Cross-System Graph Benchmark Results

**Date:** 2026-05-03
**Issue:** #28

## Methodology

### Systems under test

| System | Interface | Notes |
|--------|-----------|-------|
| SpacetimeDB | Reducers + SQL over HTTP (Docker) | graph-module WASM; queries via traversal result tables |
| SpacetimeDB (optimized) | Procedures over HTTP (Docker) | Runs outside tx lock; short tx for edge snapshot, BFS/traversal with no lock held; return values via HTTP response |
| Neo4j | Bolt protocol via neo4rs (Cypher) | Community Edition, baseline configuration |
| Neo4j (optimized) | Bolt + APOC (Cypher) | Larger batches, index-first load, warm-up, APOC subgraphNodes |
| Apache AGE | Direct SQL + recursive CTE (Docker) | AGE extension on PostgreSQL 18; load via direct table INSERT, queries via recursive CTE on internal tables |

### Datasets (SNAP)

| Dataset | Vertices | Edges | Source |
|---------|----------|-------|--------|
| ego-Facebook | ~4K | ~88K | snap.stanford.edu |
| com-DBLP | ~317K | ~1.05M | snap.stanford.edu |
| com-LiveJournal | ~4M | ~34.7M | snap.stanford.edu |

### Workload

1. **Load** — bulk-insert all vertices and edges
2. **Neighbor count** — count 1-hop outgoing neighbors; averaged over 5 evenly-spaced sample vertices (reported count is from vertex 0)
3. **BFS full** — breadth-first traversal from vertex 0 visiting all reachable vertices
4. **Shortest path** — shortest path; averaged over 5 diverse (src, dst) pairs (reported hops are from vertex 0 → highest-ID vertex)

## Hardware and toolchain

| Item | Value |
|------|-------|
| CPU | (not specified) |
| RAM | (not specified) |
| OS | (not specified) |

## Results

### ego-Facebook

| Metric | SpacetimeDB (optimized) | 
|--------|--------|
| Load | 546.5ms | 
| Neighbor count (avg 5 samples) | 1.9ms (347 neighbors) | 
| BFS full | 19.0ms (3829 visited) | 
| Shortest path (avg 5 samples) | 15.4ms (5 hops) | 

### com-DBLP

| Metric | SpacetimeDB (optimized) | 
|--------|--------|
| Load | 5.21s | 
| Neighbor count (avg 5 samples) | 1.7ms (16 neighbors) | 
| BFS full | 351.9ms (234991 visited) | 
| Shortest path (avg 5 samples) | 244.5ms (7 hops) | 

### com-LiveJournal

| Metric | SpacetimeDB (optimized) | 
|--------|--------|
| Load | 175.32s | 
| Neighbor count (avg 5 samples) | 2.8ms (23 neighbors) | 
| BFS full | 14.88s (3995057 visited) | 
| Shortest path (avg 5 samples) | 8.11s (2 hops) | 

## Notes

- SpacetimeDB numbers include HTTP round-trip and reducer execution inside the Docker STDB instance (graph-module WASM).
- Neo4j numbers include Cypher query parsing, planning, and execution over Bolt.
- Apache AGE uses **direct SQL with recursive CTEs** for BFS and shortest path queries.
  AGE's Cypher path expansion (`-[*]->`) is combinatorially explosive on dense graphs
  and does not terminate in reasonable time. The recursive CTE approach queries AGE's
  internal edge/vertex tables directly and represents AGE's actual storage-layer performance.
- AGE data loading also uses direct SQL INSERT into internal tables (bypassing Cypher)
  following the approach from [apache-age-benchmark](https://github.com/jsell-rh/apache-age-benchmark).
- All systems were run locally in Docker; network latency is negligible.
- The benchmark harness can be re-run with `just bench-xsys`.
