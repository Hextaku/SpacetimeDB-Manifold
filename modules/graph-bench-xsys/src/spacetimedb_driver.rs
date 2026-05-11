use crate::driver::BenchDriver;
use anyhow::{bail, Context, Result};
use reqwest::Client;
use serde_json::json;
use std::path::Path;
use std::time::{Duration, Instant};

fn unique_db_name() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    format!("bench-graph-{ts}")
}

/// SpacetimeDB driver that connects to the Docker STDB instance over HTTP
/// and queries using the native Cypher engine (openCypher → SpacetimeDB).
pub struct SpacetimeDbDriver {
    client: Client,
    base_url: String,
    database_identity: String,
}

impl SpacetimeDbDriver {
    /// Create a new driver and auto-publish the WASM module.
    /// `wasm_path` should point to the compiled graph_module.wasm.
    pub async fn connect(base_url: &str, wasm_path: &Path) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(300))
            .build()
            .expect("reqwest client build");

        let base_url = base_url.trim_end_matches('/').to_string();

        // Wait for STDB to be ready.
        let ping_url = format!("{base_url}/v1/ping");
        for attempt in 1..=30 {
            match client.get(&ping_url).send().await {
                Ok(r) if r.status().is_success() => break,
                _ => {
                    if attempt == 30 {
                        bail!("SpacetimeDB not ready after 30 attempts");
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }

        // Publish the WASM module to get a database identity.
        let wasm_bytes = std::fs::read(wasm_path)
            .with_context(|| format!("cannot read WASM module: {}", wasm_path.display()))?;

        let db_name = unique_db_name();
        let publish_url = format!("{base_url}/v1/database/{db_name}");
        let res = client
            .put(&publish_url)
            .query(&[("host_type", "Wasm")])
            .header("Content-Type", "application/wasm")
            .body(wasm_bytes)
            .send()
            .await
            .context("failed to publish module")?;

        let status = res.status();
        let body = res.text().await?;
        if !status.is_success() {
            bail!("STDB publish failed ({}): {}", status, body);
        }

        let response: serde_json::Value = serde_json::from_str(&body)
            .with_context(|| format!("invalid publish response: {body}"))?;
        // PublishResult is a tagged enum: {"Success": {"database_identity": "...", ...}}
        let database_identity = response
            .get("Success")
            .and_then(|s| s.get("database_identity"))
            .and_then(|v| v.as_str())
            .with_context(|| format!("publish response missing database_identity: {body}"))?
            .to_string();

        eprintln!("  [spacetimedb] Published module as {database_identity}");

        Ok(Self {
            client,
            base_url,
            database_identity,
        })
    }

    fn db_uri(&self, endpoint: &str) -> String {
        format!(
            "{}/v1/database/{}/{}",
            self.base_url, self.database_identity, endpoint
        )
    }

    async fn sql(&self, query: &str) -> Result<serde_json::Value> {
        let res = self
            .client
            .post(self.db_uri("sql"))
            .header("Content-Type", "application/json")
            .body(query.to_string())
            .send()
            .await?;

        let status = res.status();
        let body = res.text().await?;
        if !status.is_success() {
            bail!("SpacetimeDB SQL error ({}): {}", status, body);
        }
        let json: serde_json::Value = serde_json::from_str(&body)
            .with_context(|| format!("invalid JSON from STDB SQL: {body}"))?;
        Ok(json)
    }

    async fn call_reducer(&self, name: &str, args: serde_json::Value) -> Result<()> {
        let url = self.db_uri("call") + "/" + name;
        let res = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .body(args.to_string())
            .send()
            .await?;

        let status = res.status();
        let body = res.text().await?;
        if !status.is_success() {
            bail!("SpacetimeDB reducer error ({}): {}", status, body);
        }
        Ok(())
    }

    /// Count the number of rows returned by a SQL/Cypher query.
    fn count_rows(json: &serde_json::Value) -> usize {
        json.as_array()
            .and_then(|arr| arr.first())
            .and_then(|stmt| stmt.get("rows"))
            .and_then(|r| r.as_array())
            .map(|rows| rows.len())
            .unwrap_or(0)
    }
}

impl BenchDriver for SpacetimeDbDriver {
    fn name(&self) -> &str {
        "SpacetimeDB"
    }

    async fn load(&mut self, edges: &[(u64, u64)], num_vertices: usize) -> Result<Duration> {
        let _ = self.call_reducer("clear_graph", json!([])).await;

        let start = Instant::now();

        // Bulk-insert all vertices (auto_inc assigns IDs 1..num_vertices).
        self.call_reducer("bench_bulk_insert_vertices", json!([num_vertices as u64]))
            .await?;

        // Bulk-insert edges in batches. Offset all IDs by +1 since STDB uses 1-based auto_inc.
        let edge_batch = 10_000;
        for chunk in edges.chunks(edge_batch) {
            let flat: Vec<u64> = chunk.iter().flat_map(|&(s, d)| [s + 1, d + 1]).collect();
            self.call_reducer("bench_bulk_insert_edges", json!([flat]))
                .await?;
        }

        Ok(start.elapsed())
    }

    async fn bfs_full(&mut self, start_vertex: u64) -> Result<(Duration, usize)> {
        // Use the bfs reducer which writes results, then count via SQL.
        // Offset vertex ID by +1 for STDB's 1-based auto_inc IDs.
        let stdb_id = start_vertex + 1;
        let start = Instant::now();
        let tag = format!("__bench_bfs_{stdb_id}");
        self.call_reducer("bfs", json!([stdb_id, 4294967295u64, tag]))
            .await?;
        let json = self
            .sql(&format!(
                "SELECT * FROM traversal_result WHERE run_tag = '{tag}'"
            ))
            .await?;
        let count = Self::count_rows(&json);
        let _ = self.call_reducer("clear_traversal_results", json!([tag])).await;
        Ok((start.elapsed(), count))
    }

    async fn shortest_path(&mut self, src: u64, dst: u64) -> Result<(Duration, usize)> {
        let stdb_src = src + 1;
        let stdb_dst = dst + 1;
        let start = Instant::now();
        let tag = format!("__bench_sp_{stdb_src}_{stdb_dst}");
        self.call_reducer("shortest_path", json!([stdb_src, stdb_dst, tag]))
            .await?;
        let json = self
            .sql(&format!(
                "SELECT * FROM path_result WHERE run_tag = '{tag}'"
            ))
            .await?;
        let count = Self::count_rows(&json);
        let hops = if count == 0 { 0 } else { count - 1 };
        let _ = self.call_reducer("clear_traversal_results", json!([tag])).await;
        Ok((start.elapsed(), hops))
    }

    async fn neighbor_count(&mut self, vertex: u64) -> Result<(Duration, usize)> {
        let stdb_id = vertex + 1;
        let start = Instant::now();
        let tag = format!("__bench_nb_{stdb_id}");
        self.call_reducer("bfs", json!([stdb_id, 1u32, tag])).await?;
        let json = self
            .sql(&format!(
                "SELECT * FROM traversal_result WHERE run_tag = '{tag}'"
            ))
            .await?;
        let total = Self::count_rows(&json);
        let count = if total > 0 { total - 1 } else { 0 };
        let _ = self.call_reducer("clear_traversal_results", json!([tag])).await;
        Ok((start.elapsed(), count))
    }

    async fn cleanup(&mut self) -> Result<()> {
        self.call_reducer("clear_graph", json!([])).await?;
        Ok(())
    }
}
