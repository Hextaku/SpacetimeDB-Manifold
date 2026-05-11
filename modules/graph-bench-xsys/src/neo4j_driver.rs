use crate::driver::BenchDriver;
use anyhow::{Context, Result};
use neo4rs::{query, Graph};
use std::time::{Duration, Instant};

/// Neo4j driver using the Bolt protocol via neo4rs.
pub struct Neo4jDriver {
    graph: Graph,
}

impl Neo4jDriver {
    pub async fn connect(uri: &str, user: &str, password: &str) -> Result<Self> {
        let mut last_err = None;
        for attempt in 1..=5 {
            match Graph::new(uri, user, password).await {
                Ok(graph) => return Ok(Self { graph }),
                Err(e) => {
                    eprintln!("  [neo4j] connect attempt {attempt}/5 failed: {e}");
                    last_err = Some(e);
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                }
            }
        }
        Err(last_err.unwrap()).context("failed to connect to Neo4j after 5 attempts")
    }
}

impl BenchDriver for Neo4jDriver {
    fn name(&self) -> &str {
        "Neo4j"
    }

    async fn load(&mut self, edges: &[(u64, u64)], num_vertices: usize) -> Result<Duration> {
        self.graph.run(query("MATCH (n) DETACH DELETE n")).await?;

        let start = Instant::now();

        // Batch-create vertices with UNWIND over a flat list of IDs.
        let batch_size = 5000;
        for chunk_start in (0..num_vertices).step_by(batch_size) {
            let chunk_end = (chunk_start + batch_size).min(num_vertices);
            let ids: Vec<i64> = (chunk_start..chunk_end).map(|i| i as i64).collect();
            self.graph
                .run(query("UNWIND $ids AS id CREATE (:Node {id: id})").param("ids", ids))
                .await?;
        }

        self.graph
            .run(query(
                "CREATE INDEX node_id_idx IF NOT EXISTS FOR (n:Node) ON (n.id)",
            ))
            .await?;
        // Wait for index to come online.
        self.graph
            .run(query("CALL db.awaitIndexes(300)"))
            .await
            .ok();

        // Batch-create edges: pass flat src/dst arrays and zip them in Cypher.
        for chunk in edges.chunks(batch_size) {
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

        Ok(start.elapsed())
    }

    async fn bfs_full(&mut self, start_vertex: u64) -> Result<(Duration, usize)> {
        let start = Instant::now();
        // Variable-length path reachability via built-in Cypher.
        let mut result = self
            .graph
            .execute(
                query(
                    "MATCH (s:Node {id: $start})-[*]->(n) \
                     RETURN count(DISTINCT n) AS cnt",
                )
                .param("start", start_vertex as i64),
            )
            .await?;

        let mut count: usize = 0;
        while let Some(row) = result.next().await? {
            count = row.get::<i64>("cnt").unwrap_or(0) as usize;
        }
        // +1 to include the start vertex itself.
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
        let start = Instant::now();
        let mut result = self
            .graph
            .execute(
                query("MATCH (:Node {id: $v})-[:EDGE]->(n) RETURN count(n) AS cnt")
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
