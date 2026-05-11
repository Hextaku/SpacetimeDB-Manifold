use anyhow::{Context, Result};
use flate2::read::GzDecoder;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Dataset {
    pub name: &'static str,
    pub url: &'static str,
    pub num_vertices: usize,
    pub num_edges: usize,
}

pub const SMALL: Dataset = Dataset {
    name: "ego-Facebook",
    url: "https://snap.stanford.edu/data/facebook_combined.txt.gz",
    num_vertices: 4_039,
    num_edges: 88_234,
};

pub const MEDIUM: Dataset = Dataset {
    name: "com-DBLP",
    url: "https://snap.stanford.edu/data/bigdata/communities/com-dblp.ungraph.txt.gz",
    num_vertices: 317_080,
    num_edges: 1_049_866,
};

pub const LARGE: Dataset = Dataset {
    name: "com-LiveJournal",
    url: "https://snap.stanford.edu/data/bigdata/communities/com-lj.ungraph.txt.gz",
    num_vertices: 3_997_962,
    num_edges: 34_681_189,
};

pub fn all_datasets() -> Vec<&'static Dataset> {
    vec![&SMALL, &MEDIUM, &LARGE]
}

pub fn dataset_by_name(name: &str) -> Option<&'static Dataset> {
    match name.to_lowercase().as_str() {
        "small" | "ego-facebook" | "facebook" => Some(&SMALL),
        "medium" | "com-dblp" | "dblp" => Some(&MEDIUM),
        "large" | "com-livejournal" | "livejournal" => Some(&LARGE),
        _ => None,
    }
}

/// Parsed edge list with contiguous 0-based node IDs.
#[derive(Debug, Clone)]
pub struct EdgeList {
    pub num_vertices: usize,
    pub num_edges: usize,
    /// Raw edges as (src, dst) pairs with remapped contiguous IDs.
    pub edges: Vec<(u64, u64)>,
}

fn cache_dir() -> PathBuf {
    let dir = dirs_next().join("graph-bench-xsys");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn dirs_next() -> PathBuf {
    std::env::temp_dir()
}

/// Download and cache a gzipped SNAP edgelist, returning parsed edges.
pub async fn load_dataset(ds: &Dataset) -> Result<EdgeList> {
    let cache = cache_dir();
    let filename = ds
        .url
        .rsplit('/')
        .next()
        .unwrap_or("dataset.txt.gz")
        .trim_end_matches(".gz");
    let cached_path = cache.join(filename);

    if !cached_path.exists() {
        download_and_decompress(ds.url, &cached_path).await?;
    }

    parse_edgelist(&cached_path)
}

async fn download_and_decompress(url: &str, dest: &Path) -> Result<()> {
    eprintln!("  Downloading {url} ...");
    let bytes = reqwest::get(url)
        .await
        .context("HTTP request failed")?
        .bytes()
        .await
        .context("reading response body")?;

    let decoder = GzDecoder::new(&bytes[..]);
    let mut reader = BufReader::new(decoder);
    let mut content = String::new();
    reader.read_to_string(&mut content)?;
    fs::write(dest, &content)?;
    eprintln!("  Cached to {}", dest.display());
    Ok(())
}

fn parse_edgelist(path: &Path) -> Result<EdgeList> {
    let file = fs::File::open(path)?;
    let reader = BufReader::new(file);

    let mut raw_edges: Vec<(u64, u64)> = Vec::new();
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() >= 2 {
            let src: u64 = parts[0].parse().context("bad src node ID")?;
            let dst: u64 = parts[1].parse().context("bad dst node ID")?;
            raw_edges.push((src, dst));
        }
    }

    // Remap to contiguous 0-based IDs.
    let mut id_map: HashMap<u64, u64> = HashMap::new();
    let mut next_id: u64 = 0;
    for &(src, dst) in &raw_edges {
        if !id_map.contains_key(&src) {
            id_map.insert(src, next_id);
            next_id += 1;
        }
        if !id_map.contains_key(&dst) {
            id_map.insert(dst, next_id);
            next_id += 1;
        }
    }

    let num_vertices = next_id as usize;

    // Remap raw edges to contiguous IDs.
    let edges: Vec<(u64, u64)> = raw_edges
        .iter()
        .map(|&(src, dst)| (id_map[&src], id_map[&dst]))
        .collect();

    Ok(EdgeList {
        num_vertices,
        num_edges: edges.len(),
        edges,
    })
}
