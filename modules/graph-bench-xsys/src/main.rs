mod age_driver;
mod dataset;
mod driver;
mod neo4j_driver;
mod neo4j_optimized_driver;
mod report;
mod spacetimedb_driver;
mod spacetimedb_optimized_driver;

use anyhow::{Context, Result};
use clap::Parser;
use driver::{BenchDriver, BenchResult, BenchSummary};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "graph-bench-xsys", about = "Cross-system graph benchmark")]
struct Cli {
    /// Dataset to benchmark: small, medium, large, or all (default: all)
    #[arg(long, env = "BENCH_DATASET", default_value = "all")]
    dataset: String,

    /// Which systems to run (comma-separated): spacetimedb,stdb-opt,neo4j,neo4j-opt,age
    #[arg(long, env = "BENCH_SYSTEMS", default_value = "spacetimedb")]
    systems: String,

    /// Number of benchmark iterations per system+dataset (results are averaged)
    #[arg(long, env = "BENCH_RUNS", default_value = "10")]
    runs: usize,

    /// Neo4j Bolt URI
    #[arg(long, env = "NEO4J_URI", default_value = "bolt://localhost:7687")]
    neo4j_uri: String,

    /// Neo4j username (empty when NEO4J_AUTH=none)
    #[arg(long, env = "NEO4J_USER", default_value = "")]
    neo4j_user: String,

    /// Neo4j password (empty when NEO4J_AUTH=none)
    #[arg(long, env = "NEO4J_PASSWORD", default_value = "")]
    neo4j_password: String,

    /// PostgreSQL connection string for AGE (port 5455 matches `just bench-xsys-up`)
    #[arg(
        long,
        env = "AGE_CONNSTR",
        default_value = "host=localhost port=5455 dbname=bench_age user=postgres"
    )]
    age_connstr: String,

    /// SpacetimeDB HTTP API base URL (default matches `just bench-xsys-up`)
    #[arg(long, env = "STDB_URL", default_value = "http://localhost:3000")]
    stdb_url: String,

    /// Path to the compiled graph_module.wasm (auto-published to STDB Docker).
    #[arg(
        long,
        env = "STDB_WASM",
        default_value = "target/wasm32-unknown-unknown/release/graph_module.wasm"
    )]
    stdb_wasm: PathBuf,

    /// Output file path for the markdown report
    #[arg(long, default_value = "artifacts/benchmarks/graph-cross-system-benchmarks.md")]
    output: String,

    /// Output file path for JSON results (empty = no JSON output)
    #[arg(long, env = "BENCH_OUTPUT_JSON", default_value = "")]
    output_json: String,

    /// Hardware description for the report header
    #[arg(long, default_value = "")]
    hardware: String,
}

const QUERY_SAMPLES: usize = 5;

async fn run_bench(
    driver: &mut dyn DynBenchDriver,
    ds_name: &str,
    edges: &[(u64, u64)],
    num_vertices: usize,
) -> Result<BenchResult> {
    let system = driver.name().to_string();
    eprintln!("  [{system}] Loading {num_vertices} vertices, {} edges ...", edges.len());

    let load_time = driver.dyn_load(edges, num_vertices).await?;
    eprintln!("  [{system}] Load: {load_time:?}");

    // --- Neighbor count: sample QUERY_SAMPLES evenly-spaced vertices, average times ---
    let n_max = (num_vertices as u64).saturating_sub(1);
    let neighbor_vertices: Vec<u64> = (0..QUERY_SAMPLES)
        .map(|i| n_max * i as u64 / (QUERY_SAMPLES as u64 - 1).max(1))
        .collect();

    let mut neighbor_total = Duration::ZERO;
    let mut neighbor_count_v0 = 0usize;
    for (i, &v) in neighbor_vertices.iter().enumerate() {
        let (t, cnt) = driver.dyn_neighbor_count(v).await?;
        eprintln!("    sample {}: Neighbors({v}): {cnt} in {t:?}", i + 1);
        neighbor_total += t;
        if i == 0 {
            neighbor_count_v0 = cnt;
        }
    }
    let neighbor_avg = neighbor_total / QUERY_SAMPLES as u32;
    eprintln!(
        "  [{system}] Neighbors avg ({QUERY_SAMPLES} samples): {neighbor_avg:?}"
    );

    let (bfs_time, bfs_visited) = driver.dyn_bfs_full(0).await?;
    eprintln!("  [{system}] BFS full: {bfs_visited} visited in {bfs_time:?}");

    // --- Shortest path: sample QUERY_SAMPLES diverse pairs, average times ---
    let sp_pairs: Vec<(u64, u64)> = vec![
        (0, n_max),
        (1, n_max / 2),
        (n_max / 4, 3 * n_max / 4),
        (n_max / 3, 2 * n_max / 3),
        (n_max / 10, 9 * n_max / 10),
    ];

    let mut sp_total = Duration::ZERO;
    let mut sp_hops_first = 0usize;
    for (i, &(src, dst)) in sp_pairs.iter().enumerate() {
        let (t, hops) = driver.dyn_shortest_path(src, dst).await?;
        eprintln!("    sample {}: Shortest path {src}->{dst}: {hops} hops in {t:?}", i + 1);
        sp_total += t;
        if i == 0 {
            sp_hops_first = hops;
        }
    }
    let sp_avg = sp_total / sp_pairs.len() as u32;
    eprintln!(
        "  [{system}] Shortest path avg ({QUERY_SAMPLES} samples): {sp_avg:?}"
    );

    driver.dyn_cleanup().await?;

    Ok(BenchResult {
        system,
        dataset: ds_name.to_string(),
        load_time,
        bfs_full_time: bfs_time,
        bfs_visited,
        shortest_path_time: sp_avg,
        shortest_path_hops: sp_hops_first,
        neighbor_count_time: neighbor_avg,
        neighbor_count: neighbor_count_v0,
    })
}

/// Object-safe wrapper around BenchDriver (which uses RPITIT).
#[async_trait::async_trait]
trait DynBenchDriver: Send {
    fn name(&self) -> &str;
    async fn dyn_load(&mut self, edges: &[(u64, u64)], num_vertices: usize) -> Result<Duration>;
    async fn dyn_bfs_full(&mut self, start: u64) -> Result<(Duration, usize)>;
    async fn dyn_shortest_path(&mut self, src: u64, dst: u64) -> Result<(Duration, usize)>;
    async fn dyn_neighbor_count(&mut self, vertex: u64) -> Result<(Duration, usize)>;
    async fn dyn_cleanup(&mut self) -> Result<()>;
}

macro_rules! impl_dyn_bench_driver {
    ($t:ty) => {
        #[async_trait::async_trait]
        impl DynBenchDriver for $t {
            fn name(&self) -> &str {
                BenchDriver::name(self)
            }
            async fn dyn_load(
                &mut self,
                edges: &[(u64, u64)],
                num_vertices: usize,
            ) -> Result<Duration> {
                BenchDriver::load(self, edges, num_vertices).await
            }
            async fn dyn_bfs_full(&mut self, start: u64) -> Result<(Duration, usize)> {
                BenchDriver::bfs_full(self, start).await
            }
            async fn dyn_shortest_path(
                &mut self,
                src: u64,
                dst: u64,
            ) -> Result<(Duration, usize)> {
                BenchDriver::shortest_path(self, src, dst).await
            }
            async fn dyn_neighbor_count(&mut self, vertex: u64) -> Result<(Duration, usize)> {
                BenchDriver::neighbor_count(self, vertex).await
            }
            async fn dyn_cleanup(&mut self) -> Result<()> {
                BenchDriver::cleanup(self).await
            }
        }
    };
}

impl_dyn_bench_driver!(spacetimedb_driver::SpacetimeDbDriver);
impl_dyn_bench_driver!(spacetimedb_optimized_driver::SpacetimeDbOptimizedDriver);
impl_dyn_bench_driver!(neo4j_driver::Neo4jDriver);
impl_dyn_bench_driver!(neo4j_optimized_driver::Neo4jOptimizedDriver);
impl_dyn_bench_driver!(age_driver::AgeDriver);

async fn connect_and_run(
    sys: &str,
    cli: &Cli,
    ds_name: &str,
    edges: &[(u64, u64)],
    num_vertices: usize,
) -> Result<BenchResult> {
    match sys {
        "spacetimedb" | "stdb" => {
            let mut drv =
                spacetimedb_driver::SpacetimeDbDriver::connect(&cli.stdb_url, &cli.stdb_wasm)
                    .await?;
            run_bench(&mut drv, ds_name, edges, num_vertices).await
        }
        "stdb-opt" => {
            let mut drv =
                spacetimedb_optimized_driver::SpacetimeDbOptimizedDriver::connect(
                    &cli.stdb_url,
                    &cli.stdb_wasm,
                )
                .await?;
            run_bench(&mut drv, ds_name, edges, num_vertices).await
        }
        "neo4j" => {
            let mut drv =
                neo4j_driver::Neo4jDriver::connect(&cli.neo4j_uri, &cli.neo4j_user, &cli.neo4j_password)
                    .await?;
            run_bench(&mut drv, ds_name, edges, num_vertices).await
        }
        "neo4j-opt" => {
            let mut drv =
                neo4j_optimized_driver::Neo4jOptimizedDriver::connect(
                    &cli.neo4j_uri,
                    &cli.neo4j_user,
                    &cli.neo4j_password,
                )
                .await?;
            run_bench(&mut drv, ds_name, edges, num_vertices).await
        }
        "age" => {
            let mut drv = age_driver::AgeDriver::connect(&cli.age_connstr).await?;
            run_bench(&mut drv, ds_name, edges, num_vertices).await
        }
        other => anyhow::bail!("unknown system: {other}"),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let num_runs = cli.runs.max(1);

    let datasets: Vec<&dataset::Dataset> = if cli.dataset == "all" {
        dataset::all_datasets()
    } else {
        let ds = dataset::dataset_by_name(&cli.dataset)
            .context(format!("unknown dataset: {}", cli.dataset))?;
        vec![ds]
    };

    let systems: Vec<&str> = cli.systems.split(',').map(|s| s.trim()).collect();

    eprintln!("Benchmark configuration: {} run(s) per system+dataset", num_runs);

    let mut all_summaries: Vec<BenchSummary> = Vec::new();
    let mut latest_results: Vec<BenchResult> = Vec::new();

    for ds in &datasets {
        eprintln!(
            "\n=== Dataset: {} ({} V, {} E) ===",
            ds.name, ds.num_vertices, ds.num_edges
        );
        let edge_list = dataset::load_dataset(ds).await?;
        eprintln!(
            "  Loaded: {} vertices, {} edges",
            edge_list.num_vertices, edge_list.num_edges
        );

        for &sys in &systems {
            let mut runs: Vec<BenchResult> = Vec::new();
            let mut had_error = false;

            for run_idx in 1..=num_runs {
                if num_runs > 1 {
                    eprintln!("  --- Run {run_idx}/{num_runs} ---");
                }

                match connect_and_run(
                    sys,
                    &cli,
                    ds.name,
                    &edge_list.edges,
                    edge_list.num_vertices,
                )
                .await
                {
                    Ok(r) => runs.push(r),
                    Err(e) => {
                        eprintln!("  [{sys}] ERROR on run {run_idx}: {e:#}");
                        had_error = true;
                        break;
                    }
                }
            }

            if runs.is_empty() {
                if !had_error {
                    eprintln!("  Skipping unknown system: {sys}");
                }
                continue;
            }

            if num_runs > 1 {
                let summary = BenchSummary::from_runs(runs.clone());
                eprintln!(
                    "  [{sys}] Average over {} runs: Load={:.1}ms  Neighbors={:.1}ms  BFS={:.1}ms  SP={:.1}ms",
                    summary.num_runs,
                    summary.avg_load_ms,
                    summary.avg_neighbor_count_ms,
                    summary.avg_bfs_ms,
                    summary.avg_shortest_path_ms,
                );
                all_summaries.push(summary);
            }

            latest_results.push(runs.last().unwrap().clone());
        }
    }

    // Write markdown report (uses last run's results for backwards compatibility)
    let hardware = if cli.hardware.is_empty() {
        "| Item | Value |\n|------|-------|\n| CPU | (not specified) |\n| RAM | (not specified) |\n| OS | (not specified) |"
            .to_string()
    } else {
        cli.hardware.clone()
    };

    let report = report::generate_markdown(&latest_results, &hardware);

    if cli.output == "-" {
        print!("{report}");
    } else {
        let parent = std::path::Path::new(&cli.output)
            .parent()
            .unwrap_or(std::path::Path::new("."));
        std::fs::create_dir_all(parent)?;
        std::fs::write(&cli.output, &report)?;
        eprintln!("\nReport written to {}", cli.output);
    }

    // Write JSON output if requested
    if !cli.output_json.is_empty() {
        let json_data = if all_summaries.is_empty() {
            serde_json::to_string_pretty(&latest_results)?
        } else {
            serde_json::to_string_pretty(&all_summaries)?
        };

        let parent = std::path::Path::new(&cli.output_json)
            .parent()
            .unwrap_or(std::path::Path::new("."));
        std::fs::create_dir_all(parent)?;
        std::fs::write(&cli.output_json, &json_data)?;
        eprintln!("JSON results written to {}", cli.output_json);
    }

    Ok(())
}
