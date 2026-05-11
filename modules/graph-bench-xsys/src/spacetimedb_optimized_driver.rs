use crate::driver::BenchDriver;
use anyhow::{bail, Context, Result};
use reqwest::Client;
use serde_json::json;
use std::path::Path;
use std::time::{Duration, Instant};

fn unique_db_name() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    format!("bench-graph-opt-{ts}")
}

/// Optimized SpacetimeDB driver that uses procedures (not reducers) for queries.
/// Procedures run outside the transaction lock — the DB is only locked for a
/// short snapshot of the edge table, then BFS/traversal runs without holding any tx.
/// Return values come back directly in the HTTP response body.
pub struct SpacetimeDbOptimizedDriver {
    client: Client,
    base_url: String,
    database_identity: String,
}

impl SpacetimeDbOptimizedDriver {
    pub async fn connect(base_url: &str, wasm_path: &Path) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(300))
            .build()
            .expect("reqwest client build");

        let base_url = base_url.trim_end_matches('/').to_string();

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
        let database_identity = response
            .get("Success")
            .and_then(|s| s.get("database_identity"))
            .and_then(|v| v.as_str())
            .with_context(|| format!("publish response missing database_identity: {body}"))?
            .to_string();

        eprintln!("  [stdb-opt] Published module as {database_identity}");

        Ok(Self {
            client,
            base_url,
            database_identity,
        })
    }

    fn call_url(&self, name: &str) -> String {
        format!(
            "{}/v1/database/{}/call/{}",
            self.base_url, self.database_identity, name
        )
    }

    /// Call a reducer (fire-and-forget, no return value).
    async fn call_reducer(&self, name: &str, args: serde_json::Value) -> Result<()> {
        let res = self
            .client
            .post(&self.call_url(name))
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

    /// Call a procedure and parse the BenchProcResult (value + tx_us) from the response.
    /// Returns (value, tx_duration).
    async fn call_procedure(&self, name: &str, args: serde_json::Value) -> Result<(u64, Duration)> {
        let res = self
            .client
            .post(&self.call_url(name))
            .header("Content-Type", "application/json")
            .body(args.to_string())
            .send()
            .await?;

        let status = res.status();
        let body = res.text().await?;
        if !status.is_success() {
            bail!("SpacetimeDB procedure error ({}): {}", status, body);
        }

        let value: serde_json::Value = serde_json::from_str(&body)
            .with_context(|| format!("invalid procedure response: {body}"))?;

        // BenchProcResult serializes as {"value": N, "tx_us": M} or [N, M]
        let (result, tx_us) = if let Some(obj) = value.as_object() {
            let v = obj.get("value").and_then(|v| v.as_u64()).unwrap_or(0);
            let t = obj.get("tx_us").and_then(|v| v.as_u64()).unwrap_or(0);
            (v, t)
        } else if let Some(arr) = value.as_array() {
            let v = arr.first().and_then(|v| v.as_u64()).unwrap_or(0);
            let t = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(0);
            (v, t)
        } else {
            bail!("unexpected procedure response format: {body}");
        };

        Ok((result, Duration::from_micros(tx_us)))
    }
}

impl BenchDriver for SpacetimeDbOptimizedDriver {
    fn name(&self) -> &str {
        "SpacetimeDB (optimized)"
    }

    async fn load(&mut self, edges: &[(u64, u64)], num_vertices: usize) -> Result<Duration> {
        let _ = self.call_reducer("clear_graph", json!([])).await;

        let start = Instant::now();

        self.call_reducer("bench_bulk_insert_vertices", json!([num_vertices as u64]))
            .await?;

        let edge_batch = 10_000;
        for chunk in edges.chunks(edge_batch) {
            let flat: Vec<u64> = chunk.iter().flat_map(|&(s, d)| [s + 1, d + 1]).collect();
            self.call_reducer("bench_bulk_insert_edges", json!([flat]))
                .await?;
        }

        Ok(start.elapsed())
    }

    async fn bfs_full(&mut self, start_vertex: u64) -> Result<(Duration, usize)> {
        let stdb_id = start_vertex + 1;
        let start = Instant::now();
        let (count, tx_dur) = self
            .call_procedure("bench_opt_bfs_count", json!([stdb_id]))
            .await?;
        let total = start.elapsed();
        eprintln!("    (tx held: {tx_dur:?} of {total:?} total)");
        Ok((total, count as usize))
    }

    async fn shortest_path(&mut self, src: u64, dst: u64) -> Result<(Duration, usize)> {
        let stdb_src = src + 1;
        let stdb_dst = dst + 1;
        let start = Instant::now();
        let (hops, tx_dur) = self
            .call_procedure("bench_opt_shortest_path_hops", json!([stdb_src, stdb_dst]))
            .await?;
        let total = start.elapsed();
        eprintln!("    (tx held: {tx_dur:?} of {total:?} total)");
        Ok((total, hops as usize))
    }

    async fn neighbor_count(&mut self, vertex: u64) -> Result<(Duration, usize)> {
        let stdb_id = vertex + 1;
        let start = Instant::now();
        let (count, tx_dur) = self
            .call_procedure("bench_opt_neighbor_count", json!([stdb_id]))
            .await?;
        let total = start.elapsed();
        eprintln!("    (tx held: {tx_dur:?} of {total:?} total)");
        Ok((total, count as usize))
    }

    async fn cleanup(&mut self) -> Result<()> {
        self.call_reducer("clear_graph", json!([])).await?;
        Ok(())
    }
}
