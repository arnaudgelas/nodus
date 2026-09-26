//! Loaders for real datasets from a local path (T-005 item (b)).
//!
//! **Nothing here downloads anything.** Both loaders take a filesystem path; the CLI runs on
//! generated graphs and says so when no path is given. That is a deliberate constraint of
//! this task, not an oversight: the published memory model must be re-runnable on a machine
//! with no network.
//!
//! Supported:
//!
//! - **MatrixMarket** (`%%MatrixMarket matrix coordinate ...`): the banner is parsed for
//!   `symmetric`/`general`, `%` comment lines are skipped, the size line gives
//!   `rows cols entries`, and each entry line's first two fields are 1-based indices.
//!   Values are ignored (topology only). A `symmetric` banner materialises both directions.
//! - **SNAP edge lists**: `#`-commented, one `src dst` pair per line, whitespace- or
//!   tab-separated, ids arbitrary `u64`s. Ids are **remapped densely** in first-appearance
//!   order, since SNAP ids are usually sparse and the engine indexes by slot.

use crate::gen::EdgeList;
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// Why a load failed.
#[derive(Debug)]
pub enum LoadError {
    /// The file could not be opened or read.
    Io(std::io::Error),
    /// The file's structure did not match the claimed format.
    Format(String),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Io(e) => write!(f, "I/O error: {e}"),
            LoadError::Format(m) => write!(f, "format error: {m}"),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<std::io::Error> for LoadError {
    fn from(e: std::io::Error) -> Self {
        LoadError::Io(e)
    }
}

/// Which on-disk format a path holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// MatrixMarket coordinate format.
    MatrixMarket,
    /// SNAP-style `#`-commented edge list.
    Snap,
}

impl Format {
    /// Parse a CLI spelling.
    pub fn parse(s: &str) -> Option<Format> {
        match s {
            "mm" | "matrixmarket" | "mtx" => Some(Format::MatrixMarket),
            "snap" | "edgelist" => Some(Format::Snap),
            _ => None,
        }
    }

    /// Guess from the extension and first line; `None` when neither is conclusive.
    pub fn sniff(path: &Path) -> Option<Format> {
        if path.extension().is_some_and(|e| e == "mtx") {
            return Some(Format::MatrixMarket);
        }
        let mut first = String::new();
        BufReader::new(File::open(path).ok()?).read_line(&mut first).ok()?;
        if first.starts_with("%%MatrixMarket") {
            Some(Format::MatrixMarket)
        } else if path.extension().is_some_and(|e| e == "txt" || e == "csv" || e == "edges") {
            Some(Format::Snap)
        } else {
            None
        }
    }

    /// The JSON/table spelling.
    pub fn name(self) -> &'static str {
        match self {
            Format::MatrixMarket => "matrixmarket",
            Format::Snap => "snap",
        }
    }
}

/// Load `path` in `format` (or sniffed, when `format` is `None`).
pub fn load(path: &Path, format: Option<Format>) -> Result<EdgeList, LoadError> {
    let format = format
        .or_else(|| Format::sniff(path))
        .ok_or_else(|| LoadError::Format(format!("cannot tell the format of {}", path.display())))?;
    match format {
        Format::MatrixMarket => load_matrix_market(path),
        Format::Snap => load_snap(path),
    }
}

/// Load a MatrixMarket coordinate file, keeping only the coordinates.
pub fn load_matrix_market(path: &Path) -> Result<EdgeList, LoadError> {
    let mut lines = BufReader::new(File::open(path)?).lines();
    let banner = lines
        .next()
        .transpose()?
        .ok_or_else(|| LoadError::Format("empty file".into()))?;
    if !banner.starts_with("%%MatrixMarket") {
        return Err(LoadError::Format("missing %%MatrixMarket banner".into()));
    }
    let lower = banner.to_ascii_lowercase();
    if !lower.contains("coordinate") {
        return Err(LoadError::Format("only `coordinate` MatrixMarket files are supported".into()));
    }
    let symmetric = lower.contains("symmetric") || lower.contains("hermitian");

    let mut dims: Option<(u64, u64)> = None;
    let mut edges: Vec<(u64, u64)> = Vec::new();
    for line in lines {
        let line = line?;
        let line = line.trim();
        if line.is_empty() || line.starts_with('%') {
            continue;
        }
        let mut it = line.split_whitespace();
        if dims.is_none() {
            let rows: u64 = parse_field(it.next(), "size line rows")?;
            let cols: u64 = parse_field(it.next(), "size line cols")?;
            dims = Some((rows, cols));
            let entries: u64 = parse_field(it.next(), "size line entries")?;
            edges.reserve(entries as usize * if symmetric { 2 } else { 1 });
            continue;
        }
        let r: u64 = parse_field(it.next(), "entry row")?;
        let c: u64 = parse_field(it.next(), "entry col")?;
        if r == 0 || c == 0 {
            return Err(LoadError::Format("MatrixMarket indices are 1-based; found a 0".into()));
        }
        edges.push((r - 1, c - 1));
        if symmetric && r != c {
            edges.push((c - 1, r - 1));
        }
    }
    let (rows, cols) = dims.ok_or_else(|| LoadError::Format("no size line".into()))?;
    finish(edges, rows.max(cols))
}

/// Load a SNAP-style edge list, remapping ids densely in first-appearance order.
pub fn load_snap(path: &Path) -> Result<EdgeList, LoadError> {
    let mut map: HashMap<u64, u64> = HashMap::new();
    let mut edges: Vec<(u64, u64)> = Vec::new();
    for line in BufReader::new(File::open(path)?).lines() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('%') {
            continue;
        }
        let mut it = line.split(|c: char| c.is_whitespace() || c == ',').filter(|s| !s.is_empty());
        let a: u64 = parse_field(it.next(), "source id")?;
        let b: u64 = parse_field(it.next(), "target id")?;
        let next = map.len() as u64;
        let s = *map.entry(a).or_insert(next);
        let next = map.len() as u64;
        let t = *map.entry(b).or_insert(next);
        edges.push((s, t));
    }
    let n = map.len() as u64;
    finish(edges, n)
}

fn parse_field<T: std::str::FromStr>(field: Option<&str>, what: &str) -> Result<T, LoadError> {
    field
        .ok_or_else(|| LoadError::Format(format!("missing {what}")))?
        .parse()
        .map_err(|_| LoadError::Format(format!("unparsable {what}")))
}

/// Sort, dedup, drop self-loops — the same normal form the generators produce, so a loaded
/// dataset and a generated one are measured under identical conditions.
fn finish(mut edges: Vec<(u64, u64)>, n_vertices: u64) -> Result<EdgeList, LoadError> {
    edges.retain(|&(s, t)| s != t);
    edges.sort_unstable();
    edges.dedup();
    Ok(EdgeList { n_vertices, edges })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp(name: &str, body: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("nodus-bench-{}-{}", std::process::id(), name));
        let mut f = File::create(&p).unwrap();
        f.write_all(body.as_bytes()).unwrap();
        p
    }

    #[test]
    fn matrix_market_general_round_trips() {
        let p = tmp(
            "general.mtx",
            "%%MatrixMarket matrix coordinate real general\n% a comment\n3 3 3\n1 2 1.0\n2 3 2.0\n3 1 3.0\n",
        );
        let g = load(&p, None).unwrap();
        assert_eq!(g.n_vertices, 3);
        assert_eq!(g.edges, vec![(0, 1), (1, 2), (2, 0)]);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn matrix_market_symmetric_materialises_both_directions_and_drops_the_diagonal() {
        let p = tmp(
            "sym.mtx",
            "%%MatrixMarket matrix coordinate pattern symmetric\n3 3 3\n1 2\n2 3\n2 2\n",
        );
        let g = load(&p, Some(Format::MatrixMarket)).unwrap();
        assert_eq!(g.edges, vec![(0, 1), (1, 0), (1, 2), (2, 1)]);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn snap_remaps_sparse_ids_densely_and_skips_comments() {
        let p = tmp("snap.txt", "# Directed graph\n# FromNodeId\tToNodeId\n900\t17\n17\t42\n900\t17\n42\t42\n");
        let g = load(&p, Some(Format::Snap)).unwrap();
        // First appearance order: 900 -> 0, 17 -> 1, 42 -> 2. (42,42) is a self loop, dropped;
        // (900,17) appears twice, deduped.
        assert_eq!(g.n_vertices, 3);
        assert_eq!(g.edges, vec![(0, 1), (1, 2)]);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn a_malformed_file_is_an_error_not_a_panic() {
        let p = tmp("bad.mtx", "not a matrix market file\n1 2\n");
        assert!(load(&p, Some(Format::MatrixMarket)).is_err());
        std::fs::remove_file(p).unwrap();
    }
}
