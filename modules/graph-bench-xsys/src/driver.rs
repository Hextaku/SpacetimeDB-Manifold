use anyhow::Result;
use serde::Serialize;
use std::time::Duration;

fn duration_as_ms<S: serde::Serializer>(d: &Duration, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_f64(d.as_secs_f64() * 1000.0)
}

/// Results from a single benchmark run against one system + one dataset.
#[derive(Debug, Clone, Serialize)]
pub struct BenchResult {
    pub system: String,
    pub dataset: String,
    #[serde(serialize_with = "duration_as_ms")]
    pub load_time: Duration,
    #[serde(serialize_with = "duration_as_ms")]
    pub bfs_full_time: Duration,
    pub bfs_visited: usize,
    #[serde(serialize_with = "duration_as_ms")]
    pub shortest_path_time: Duration,
    pub shortest_path_hops: usize,
    #[serde(serialize_with = "duration_as_ms")]
    pub neighbor_count_time: Duration,
    pub neighbor_count: usize,
}

/// Aggregated results across multiple runs for one system + dataset.
#[derive(Debug, Clone, Serialize)]
pub struct BenchSummary {
    pub system: String,
    pub dataset: String,
    pub num_runs: usize,
    pub avg_load_ms: f64,
    pub avg_bfs_ms: f64,
    pub avg_shortest_path_ms: f64,
    pub avg_neighbor_count_ms: f64,
    pub bfs_visited: usize,
    pub shortest_path_hops: usize,
    pub neighbor_count: usize,
    pub runs: Vec<BenchResult>,
}

impl BenchSummary {
    pub fn from_runs(runs: Vec<BenchResult>) -> Self {
        let n = runs.len() as f64;
        let system = runs[0].system.clone();
        let dataset = runs[0].dataset.clone();
        let bfs_visited = runs[0].bfs_visited;
        let shortest_path_hops = runs[0].shortest_path_hops;
        let neighbor_count = runs[0].neighbor_count;

        let avg_load_ms = runs.iter().map(|r| r.load_time.as_secs_f64() * 1000.0).sum::<f64>() / n;
        let avg_bfs_ms = runs.iter().map(|r| r.bfs_full_time.as_secs_f64() * 1000.0).sum::<f64>() / n;
        let avg_shortest_path_ms = runs.iter().map(|r| r.shortest_path_time.as_secs_f64() * 1000.0).sum::<f64>() / n;
        let avg_neighbor_count_ms = runs.iter().map(|r| r.neighbor_count_time.as_secs_f64() * 1000.0).sum::<f64>() / n;

        Self {
            system,
            dataset,
            num_runs: runs.len(),
            avg_load_ms,
            avg_bfs_ms,
            avg_shortest_path_ms,
            avg_neighbor_count_ms,
            bfs_visited,
            shortest_path_hops,
            neighbor_count,
            runs,
        }
    }
}

/// Trait that each system driver implements.
pub trait BenchDriver {
    fn name(&self) -> &str;

    /// Load vertices and edges into the system, return elapsed time.
    fn load(
        &mut self,
        edges: &[(u64, u64)],
        num_vertices: usize,
    ) -> impl std::future::Future<Output = Result<Duration>> + Send;

    /// Full BFS from vertex 0, return (elapsed, visited_count).
    fn bfs_full(
        &mut self,
        start: u64,
    ) -> impl std::future::Future<Output = Result<(Duration, usize)>> + Send;

    /// Shortest path between two vertices, return (elapsed, hop_count).
    fn shortest_path(
        &mut self,
        src: u64,
        dst: u64,
    ) -> impl std::future::Future<Output = Result<(Duration, usize)>> + Send;

    /// Count 1-hop neighbors of a vertex, return (elapsed, count).
    fn neighbor_count(
        &mut self,
        vertex: u64,
    ) -> impl std::future::Future<Output = Result<(Duration, usize)>> + Send;

    /// Cleanup after benchmark run.
    fn cleanup(&mut self) -> impl std::future::Future<Output = Result<()>> + Send;
}
