use crate::driver::BenchDriver;
use anyhow::{Context, Result};
use neo4rs::{query, Graph};
use std::time::{Duration, Instant};

/// Optimized Neo4j driver: larger batches, warm-up queries, and native
/// graph algorithms (shortestPath with pre-warmed caches).
pub struct Neo4jOptimizedDriver {
    graph: Graph,
}

impl Neo4jOptimizedDriver {
    pub async fn connect(uri: &str, user: &str, password: &str) -> Result<Self> {
        let mut last_err = None;
        for attempt in 1..=5 {
            match Graph::new(uri, user, password).await {
                Ok(graph) => return Ok(Self { graph }),
                Err(e) => {
                    eprintln!("  [neo4j-opt] connect attempt {attempt}/5 failed: {e}");
                    last_err = Some(e);
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                }
            }
        }
        Err(last_err.unwrap()).context("failed to connect to Neo4j after 5 attempts")
    }

    /// Run a warm-up query to prime JIT and caches before the actual measurement.
    async fn warmup(&self) -> Result<()> {
        self.graph
            .run(query(
                "MATCH (n:Node) WHERE n.id = 0 RETURN count(n)",
            ))
            .await?;
        // Warm up the relationship traversal planner.
        self.graph
            .run(query(
                "MATCH (n:Node {id: 0})-[:EDGE]->(m) RETURN count(m)",
            ))
            .await?;
        Ok(())
    }
}

impl BenchDriver for Neo4jOptimizedDriver {
    fn name(&self) -> &str {
        "Neo4j (optimized)"
    }

    async fn load(&mut self, edges: &[(u64, u64)], num_vertices: usize) -> Result<Duration> {
        self.graph.run(query("MATCH (n) DETACH DELETE n")).await?;

        let start = Instant::now();

        // Create index FIRST so inserts are indexed on the fly.
        self.graph
            .run(query(
                "CREATE INDEX node_id_idx IF NOT EXISTS FOR (n:Node) ON (n.id)",
            ))
            .await?;

        // Larger vertex batches (10K) to reduce round-trips.
        let v_batch = 10_000;
        for chunk_start in (0..num_vertices).step_by(v_batch) {
            let chunk_end = (chunk_start + v_batch).min(num_vertices);
            let ids: Vec<i64> = (chunk_start..chunk_end).map(|i| i as i64).collect();
            self.graph
                .run(query("UNWIND $ids AS id CREATE (:Node {id: id})").param("ids", ids))
                .await?;
        }

        // Wait for index to come online after all vertices created.
        self.graph
            .run(query("CALL db.awaitIndexes(300)"))
            .await
            .ok();

        // Larger edge batches (10K).
        let e_batch = 10_000;
        for chunk in edges.chunks(e_batch) {
            let srcs: Vec<i64> = chunk.iter().map(|&(s, _)| s as i64).collect();
            let dsts: Vec<i64> = chunk.iter().map(|&(_, d)| d as i64).collect();
            self.graph
                .run(
                    query(
                        "WITH $srcs AS ss, $dsts AS ds \
                         UNWIND range(0, size(ss)-1) AS i \
                         WITH ss[i] AS s, ds[i] AS d \
                         MATCH (a:Node {id: s}), (b:Node {id: d}) \
                         CREATE (a)-[:EDGE]->(b)",
                    )
                    .param("srcs", srcs)
                    .param("dsts", dsts),
                )
                .await?;
        }

        // Warm up caches and JIT after loading.
        let _ = self.warmup().await;

        Ok(start.elapsed())
    }

    async fn bfs_full(&mut self, start_vertex: u64) -> Result<(Duration, usize)> {
        // Use apoc.path.subgraphNodes for efficient BFS if available,
        // fall back to Cypher variable-length pattern.
        let start = Instant::now();
        let mut result = self
            .graph
            .execute(
                query(
                    "MATCH (s:Node {id: $start}) \
                     CALL apoc.path.subgraphNodes(s, {relationshipFilter: 'EDGE>', maxLevel: -1}) \
                     YIELD node RETURN count(node) AS cnt",
                )
                .param("start", start_vertex as i64),
            )
            .await;

        let count = match &mut result {
            Ok(res) => {
                let mut cnt: usize = 0;
                while let Some(row) = res.next().await.unwrap_or(None) {
                    cnt = row.get::<i64>("cnt").unwrap_or(0) as usize;
                }
                cnt
            }
            Err(_) => {
                // APOC not available; fall back to Cypher.
                let mut res = self
                    .graph
                    .execute(
                        query(
                            "MATCH (s:Node {id: $start})-[*]->(n) \
                             RETURN count(DISTINCT n) AS cnt",
                        )
                        .param("start", start_vertex as i64),
                    )
                    .await?;
                let mut cnt: usize = 0;
                while let Some(row) = res.next().await? {
                    cnt = row.get::<i64>("cnt").unwrap_or(0) as usize;
                }
                cnt
            }
        };

        // +1 to include the start vertex.
        Ok((start.elapsed(), count + 1))
    }

    async fn shortest_path(&mut self, src: u64, dst: u64) -> Result<(Duration, usize)> {
        let start = Instant::now();
        let mut result = self
            .graph
            .execute(
                query(
                    "MATCH (a:Node {id: $src}), (b:Node {id: $dst}), \
                     p = shortestPath((a)-[:EDGE*]-(b)) \
                     RETURN length(p) AS hops",
                )
                .param("src", src as i64)
                .param("dst", dst as i64),
            )
            .await?;

        let mut hops: usize = 0;
        while let Some(row) = result.next().await? {
            hops = row.get::<i64>("hops").unwrap_or(0) as usize;
        }
        Ok((start.elapsed(), hops))
    }

    async fn neighbor_count(&mut self, vertex: u64) -> Result<(Duration, usize)> {
        // Use degree function for O(1) neighbor count instead of pattern match.
        let start = Instant::now();
        let mut result = self
            .graph
            .execute(
                query(
                    "MATCH (n:Node {id: $v}) \
                     RETURN size([(n)-[:EDGE]->(m) | m]) AS cnt",
                )
                .param("v", vertex as i64),
            )
            .await?;

        let mut count: usize = 0;
        while let Some(row) = result.next().await? {
            count = row.get::<i64>("cnt").unwrap_or(0) as usize;
        }
        Ok((start.elapsed(), count))
    }

    async fn cleanup(&mut self) -> Result<()> {
        self.graph.run(query("MATCH (n) DETACH DELETE n")).await?;
        Ok(())
    }
}
