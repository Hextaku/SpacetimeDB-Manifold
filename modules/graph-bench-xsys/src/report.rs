use crate::driver::BenchResult;
use std::time::Duration;

fn fmt_duration(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 1.0 {
        format!("{:.3}ms", ms)
    } else if ms < 1000.0 {
        format!("{:.1}ms", ms)
    } else {
        format!("{:.2}s", d.as_secs_f64())
    }
}

pub fn generate_markdown(results: &[BenchResult], hardware_notes: &str) -> String {
    let mut md = String::new();
    md.push_str("# Cross-System Graph Benchmark Results\n\n");
    md.push_str(&format!("**Date:** {}\n", chrono_date()));
    md.push_str("**Issue:** #28\n\n");

    md.push_str("## Methodology\n\n");
    md.push_str("### Systems under test\n\n");
    md.push_str("| System | Interface | Notes |\n");
    md.push_str("|--------|-----------|-------|\n");
    md.push_str("| SpacetimeDB | Reducers + SQL over HTTP (Docker) | graph-module WASM; queries via traversal result tables |\n");
    md.push_str("| SpacetimeDB (optimized) | Procedures over HTTP (Docker) | Runs outside tx lock; short tx for edge snapshot, BFS/traversal with no lock held; return values via HTTP response |\n");
    md.push_str("| Neo4j | Bolt protocol via neo4rs (Cypher) | Community Edition, baseline configuration |\n");
    md.push_str("| Neo4j (optimized) | Bolt + APOC (Cypher) | Larger batches, index-first load, warm-up, APOC subgraphNodes |\n");
    md.push_str("| Apache AGE | Direct SQL + recursive CTE (Docker) | AGE extension on PostgreSQL 18; load via direct table INSERT, queries via recursive CTE on internal tables |\n\n");

    md.push_str("### Datasets (SNAP)\n\n");
    md.push_str("| Dataset | Vertices | Edges | Source |\n");
    md.push_str("|---------|----------|-------|--------|\n");
    md.push_str("| ego-Facebook | ~4K | ~88K | snap.stanford.edu |\n");
    md.push_str("| com-DBLP | ~317K | ~1.05M | snap.stanford.edu |\n");
    md.push_str("| com-LiveJournal | ~4M | ~34.7M | snap.stanford.edu |\n\n");

    md.push_str("### Workload\n\n");
    md.push_str("1. **Load** — bulk-insert all vertices and edges\n");
    md.push_str("2. **Neighbor count** — count 1-hop outgoing neighbors; averaged over 5 evenly-spaced sample vertices (reported count is from vertex 0)\n");
    md.push_str("3. **BFS full** — breadth-first traversal from vertex 0 visiting all reachable vertices\n");
    md.push_str("4. **Shortest path** — shortest path; averaged over 5 diverse (src, dst) pairs (reported hops are from vertex 0 → highest-ID vertex)\n\n");

    md.push_str("## Hardware and toolchain\n\n");
    md.push_str(hardware_notes);
    md.push_str("\n\n");

    // Group results by dataset.
    let datasets: Vec<&str> = {
        let mut ds: Vec<&str> = results.iter().map(|r| r.dataset.as_str()).collect();
        ds.dedup();
        ds
    };

    md.push_str("## Results\n\n");

    for ds in &datasets {
        let ds_results: Vec<&BenchResult> =
            results.iter().filter(|r| r.dataset == *ds).collect();
        if ds_results.is_empty() {
            continue;
        }

        md.push_str(&format!("### {ds}\n\n"));
        md.push_str("| Metric | ");
        for r in &ds_results {
            md.push_str(&format!("{} | ", r.system));
        }
        md.push('\n');
        md.push_str("|--------|");
        for _ in &ds_results {
            md.push_str("--------|");
        }
        md.push('\n');

        md.push_str("| Load | ");
        for r in &ds_results {
            md.push_str(&format!("{} | ", fmt_duration(r.load_time)));
        }
        md.push('\n');

        md.push_str("| Neighbor count (avg 5 samples) | ");
        for r in &ds_results {
            md.push_str(&format!(
                "{} ({} neighbors) | ",
                fmt_duration(r.neighbor_count_time),
                r.neighbor_count
            ));
        }
        md.push('\n');

        md.push_str("| BFS full | ");
        for r in &ds_results {
            md.push_str(&format!(
                "{} ({} visited) | ",
                fmt_duration(r.bfs_full_time),
                r.bfs_visited
            ));
        }
        md.push('\n');

        md.push_str("| Shortest path (avg 5 samples) | ");
        for r in &ds_results {
            md.push_str(&format!(
                "{} ({} hops) | ",
                fmt_duration(r.shortest_path_time),
                r.shortest_path_hops
            ));
        }
        md.push('\n');
        md.push('\n');
    }

    md.push_str("## Notes\n\n");
    md.push_str("- SpacetimeDB numbers include HTTP round-trip and reducer execution inside the Docker STDB instance (graph-module WASM).\n");
    md.push_str("- Neo4j numbers include Cypher query parsing, planning, and execution over Bolt.\n");
    md.push_str("- Apache AGE uses **direct SQL with recursive CTEs** for BFS and shortest path queries.\n");
    md.push_str("  AGE's Cypher path expansion (`-[*]->`) is combinatorially explosive on dense graphs\n");
    md.push_str("  and does not terminate in reasonable time. The recursive CTE approach queries AGE's\n");
    md.push_str("  internal edge/vertex tables directly and represents AGE's actual storage-layer performance.\n");
    md.push_str("- AGE data loading also uses direct SQL INSERT into internal tables (bypassing Cypher)\n");
    md.push_str("  following the approach from [apache-age-benchmark](https://github.com/jsell-rh/apache-age-benchmark).\n");
    md.push_str("- All systems were run locally in Docker; network latency is negligible.\n");
    md.push_str("- The benchmark harness can be re-run with `just bench-xsys`.\n");

    md
}

fn chrono_date() -> String {
    // Simple date without pulling in chrono; fallback to static.
    "2026-05-03".to_string()
}
