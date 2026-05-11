use crate::driver::BenchDriver;
use anyhow::{Context, Result};
use std::time::{Duration, Instant};
use tokio_postgres::{Client, NoTls};

const GRAPH_NAME: &str = "bench_graph";

/// Apache AGE driver over PostgreSQL via tokio-postgres.
pub struct AgeDriver {
    client: Client,
    _conn_handle: tokio::task::JoinHandle<()>,
}

impl AgeDriver {
    pub async fn connect(connstr: &str) -> Result<Self> {
        let (client, connection) = tokio_postgres::connect(connstr, NoTls)
            .await
            .context("failed to connect to PostgreSQL")?;

        let handle = tokio::spawn(async move {
            if let Err(e) = connection.await {
                eprintln!("AGE connection error: {e}");
            }
        });

        client
            .batch_execute("LOAD 'age'; SET search_path = ag_catalog, public;")
            .await
            .context("failed to load AGE extension")?;

        Ok(Self {
            client,
            _conn_handle: handle,
        })
    }

    async fn cypher_exec(&self, cypher: &str) -> Result<()> {
        let sql = format!(
            "SELECT * FROM cypher('{GRAPH_NAME}', $$ {cypher} $$) AS (v agtype);"
        );
        self.client.batch_execute(&sql).await?;
        Ok(())
    }

    #[allow(dead_code)]
    async fn cypher_query_count(&self, cypher: &str) -> Result<i64> {
        let sql = format!(
            "SELECT cnt::text FROM cypher('{GRAPH_NAME}', $$ {cypher} $$) AS (cnt agtype);"
        );
        let rows = self.client.query(&sql, &[]).await?;
        if let Some(row) = rows.first() {
            let val: String = row.get(0);
            let count: i64 = val.trim().parse().unwrap_or(0);
            Ok(count)
        } else {
            Ok(0)
        }
    }

    /// Get label_id and sequence name for a given label from ag_catalog.
    async fn get_label_info(&self, label_name: &str) -> Result<(i64, String)> {
        let row = self
            .client
            .query_one(
                "SELECT id::bigint, seq_name FROM ag_catalog.ag_label \
                 WHERE graph = (SELECT graphid FROM ag_catalog.ag_graph WHERE name = $1) \
                 AND name = $2",
                &[&GRAPH_NAME, &label_name],
            )
            .await
            .with_context(|| format!("failed to get label info for '{label_name}'"))?;
        let label_id: i64 = row.get(0);
        let seq_name: String = row.get(1);
        Ok((label_id, seq_name))
    }
}

impl BenchDriver for AgeDriver {
    fn name(&self) -> &str {
        "Apache AGE"
    }

    async fn load(&mut self, edges: &[(u64, u64)], num_vertices: usize) -> Result<Duration> {
        let _ = self
            .client
            .batch_execute(&format!("SELECT drop_graph('{GRAPH_NAME}', true);"))
            .await;
        self.client
            .batch_execute(&format!("SELECT create_graph('{GRAPH_NAME}');"))
            .await
            .context("create_graph failed")?;

        // Bootstrap vertex and edge labels via Cypher so AGE creates internal tables.
        self.cypher_exec("CREATE (:V {id: -1})-[:E]->(:V {id: -2})")
            .await
            .context("bootstrap label creation failed")?;

        let start = Instant::now();

        // Get label info for direct SQL insertion.
        let (v_label_id, v_seq) = self.get_label_info("V").await?;
        let (e_label_id, e_seq) = self.get_label_info("E").await?;

        // Fully qualified sequence names (schema.seq).
        let v_seq_fq = format!("\"{GRAPH_NAME}\".\"{}\"", v_seq);
        let e_seq_fq = format!("\"{GRAPH_NAME}\".\"{}\"", e_seq);

        // Direct SQL bulk insert vertices.
        // Properties are passed as agtype JSON literals: '{"id": N}'::agtype
        let v_batch = 5000;
        for chunk_start in (0..num_vertices).step_by(v_batch) {
            let chunk_end = (chunk_start + v_batch).min(num_vertices);
            let mut values = String::new();
            for id in chunk_start..chunk_end {
                if !values.is_empty() {
                    values.push(',');
                }
                values.push_str(&format!(
                    "(ag_catalog._graphid({v_label_id}, nextval('{v_seq_fq}')), \
                     '{{\"id\": {id}}}'::agtype)"
                ));
            }
            let sql = format!(
                "INSERT INTO \"{GRAPH_NAME}\".\"V\" (id, properties) VALUES {values};"
            );
            self.client.batch_execute(&sql).await
                .context("direct SQL vertex insert failed")?;
        }

        // Build a lookup: vertex property id -> graphid for edge creation.
        // graphid is retrieved as text to avoid cast issues; used as-is in SQL.
        let rows = self
            .client
            .query(
                &format!(
                    "SELECT id::text, (properties::text::jsonb)->>'id' AS vid \
                     FROM \"{GRAPH_NAME}\".\"V\""
                ),
                &[],
            )
            .await
            .context("failed to query vertex graphids")?;

        let mut id_to_graphid: std::collections::HashMap<i64, String> = std::collections::HashMap::new();
        for row in &rows {
            let graphid: String = row.try_get(0).unwrap_or_default();
            let vid_str: String = row.try_get(1).unwrap_or_default();
            if let Ok(vid) = vid_str.parse::<i64>() {
                id_to_graphid.insert(vid, graphid);
            }
        }

        // Direct SQL bulk insert edges.
        let e_batch = 5000;
        for chunk in edges.chunks(e_batch) {
            let mut values = String::new();
            for &(s, d) in chunk {
                let Some(start_gid) = id_to_graphid.get(&(s as i64)) else {
                    continue;
                };
                let Some(end_gid) = id_to_graphid.get(&(d as i64)) else {
                    continue;
                };
                if !values.is_empty() {
                    values.push(',');
                }
                values.push_str(&format!(
                    "(ag_catalog._graphid({e_label_id}, nextval('{e_seq_fq}')), \
                     '{start_gid}'::graphid, '{end_gid}'::graphid, \
                     '{{}}'::agtype)"
                ));
            }
            if !values.is_empty() {
                let sql = format!(
                    "INSERT INTO \"{GRAPH_NAME}\".\"E\" (id, start_id, end_id, properties) VALUES {values};"
                );
                self.client.batch_execute(&sql).await
                    .context("direct SQL edge insert failed")?;
            }
        }

        // Clean up bootstrap vertices (id: -1, -2) and edge.
        let _ = self
            .client
            .batch_execute(&format!(
                "DELETE FROM \"{GRAPH_NAME}\".\"E\" WHERE start_id IN \
                 (SELECT id FROM \"{GRAPH_NAME}\".\"V\" WHERE (properties::text::jsonb)->>'id' IN ('-1', '-2')); \
                 DELETE FROM \"{GRAPH_NAME}\".\"V\" WHERE (properties::text::jsonb)->>'id' IN ('-1', '-2');"
            ))
            .await;

        Ok(start.elapsed())
    }

    async fn bfs_full(&mut self, start_vertex: u64) -> Result<(Duration, usize)> {
        // Recursive CTE BFS; UNION (not UNION ALL) deduplicates and prevents cycles.
        let start = Instant::now();
        let sql = format!(
            "WITH RECURSIVE bfs AS ( \
                SELECT id FROM \"{GRAPH_NAME}\".\"V\" \
                WHERE (properties::text::jsonb)->>'id' = '{start_vertex}' \
              UNION \
                SELECT e.end_id FROM \"{GRAPH_NAME}\".\"E\" e \
                JOIN bfs ON bfs.id = e.start_id \
            ) \
            SELECT count(*) FROM bfs;"
        );
        let rows = self.client.query(&sql, &[]).await
            .context("BFS recursive CTE failed")?;
        let count: i64 = rows.first().map(|r| r.get(0)).unwrap_or(0);
        Ok((start.elapsed(), count as usize))
    }

    async fn shortest_path(&mut self, src: u64, dst: u64) -> Result<(Duration, usize)> {
        // Iterative level-by-level BFS using a temp table for visited tracking.
        let start = Instant::now();

        self.client.batch_execute(
            "DROP TABLE IF EXISTS _sp_visited; \
             CREATE TEMP TABLE _sp_visited (id graphid PRIMARY KEY, depth int NOT NULL);"
        ).await.context("create temp table failed")?;

        // Seed with source vertex.
        let seed_sql = format!(
            "INSERT INTO _sp_visited (id, depth) \
             SELECT id, 0 FROM \"{GRAPH_NAME}\".\"V\" \
             WHERE (properties::text::jsonb)->>'id' = '{src}';"
        );
        self.client.batch_execute(&seed_sql).await?;

        // Check if source == dest.
        let dst_gid_sql = format!(
            "SELECT id::text FROM \"{GRAPH_NAME}\".\"V\" \
             WHERE (properties::text::jsonb)->>'id' = '{dst}'"
        );
        let dst_rows = self.client.query(&dst_gid_sql, &[]).await?;
        let dst_gid: String = dst_rows.first()
            .map(|r| r.get(0))
            .unwrap_or_default();

        let mut depth: usize = 0;
        let max_depth = 100;

        loop {
            // Check if destination is reached at current depth.
            let check_sql = format!(
                "SELECT 1 FROM _sp_visited WHERE id = '{dst_gid}'::graphid LIMIT 1"
            );
            let found = self.client.query(&check_sql, &[]).await?;
            if !found.is_empty() {
                break;
            }

            if depth >= max_depth {
                depth = 0;
                break;
            }

            // Expand frontier: insert unvisited neighbors at depth+1.
            let expand_sql = format!(
                "INSERT INTO _sp_visited (id, depth) \
                 SELECT DISTINCT e.end_id, {next_depth} \
                 FROM \"{GRAPH_NAME}\".\"E\" e \
                 JOIN _sp_visited v ON v.id = e.start_id AND v.depth = {depth} \
                 WHERE NOT EXISTS (SELECT 1 FROM _sp_visited x WHERE x.id = e.end_id) \
                 ON CONFLICT DO NOTHING;",
                next_depth = depth + 1
            );
            let tag = self.client.execute(&expand_sql, &[]).await?;
            if tag == 0 {
                depth = 0;
                break;
            }
            depth += 1;
        }

        let _ = self.client.batch_execute("DROP TABLE IF EXISTS _sp_visited;").await;
        Ok((start.elapsed(), depth))
    }

    async fn neighbor_count(&mut self, vertex: u64) -> Result<(Duration, usize)> {
        // Direct SQL for single-hop neighbor count.
        let start = Instant::now();
        let sql = format!(
            "SELECT count(*) FROM \"{GRAPH_NAME}\".\"E\" e \
             JOIN \"{GRAPH_NAME}\".\"V\" v ON v.id = e.start_id \
             WHERE (v.properties::text::jsonb)->>'id' = '{vertex}'"
        );
        let rows = self.client.query(&sql, &[]).await
            .context("neighbor count query failed")?;
        let count: i64 = rows.first().map(|r| r.get(0)).unwrap_or(0);
        Ok((start.elapsed(), count as usize))
    }

    async fn cleanup(&mut self) -> Result<()> {
        let _ = self
            .client
            .batch_execute(&format!("SELECT drop_graph('{GRAPH_NAME}', true);"))
            .await;
        Ok(())
    }
}
