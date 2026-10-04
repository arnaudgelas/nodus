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

use crate::gen::{EdgeList, HyperList};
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

/// Split an optional `#sample=N` suffix off a dataset path: `file.txt#sample=20000000` means
/// "load `file.txt`, then keep each edge independently with probability `N / |E|`" (a
/// Bernoulli edge sample, seed 1; the expected size is `N`, the vertex id space is
/// unchanged so isolated vertices appear). Returns the bare path and the target size.
pub fn split_sample(path: &Path) -> (std::path::PathBuf, Option<u64>) {
    let s = path.to_string_lossy();
    if let Some((base, n)) = s.rsplit_once("#sample=") {
        if let Ok(n) = n.parse::<u64>() {
            return (std::path::PathBuf::from(base), Some(n));
        }
    }
    (path.to_path_buf(), None)
}

/// Load `path` in `format` (or sniffed, when `format` is `None`). A `#sample=N` suffix on the
/// path subsamples the edges, see [`split_sample`].
pub fn load(path: &Path, format: Option<Format>) -> Result<EdgeList, LoadError> {
    let (path, sample) = split_sample(path);
    let path = path.as_path();
    let mut g = load_whole(path, format)?;
    if let Some(n) = sample {
        let total = g.edges.len() as u64;
        if n < total {
            let mut rng = crate::rng::Rng::new(1);
            let mut kept = Vec::with_capacity(n as usize + n as usize / 50);
            for &e in &g.edges {
                if rng.below(total) < n {
                    kept.push(e);
                }
            }
            g.edges = kept; // order preserved: still sorted and distinct
        }
    }
    Ok(g)
}

fn load_whole(path: &Path, format: Option<Format>) -> Result<EdgeList, LoadError> {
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

/// Load a hypergraph from a **HIF** (Hypergraph Interchange Format) JSON file.
///
/// Only `incidences` (`{"edge": id, "node": id}`) and `nodes` (so isolated nodes count towards
/// the vertex total) are read; attributes and weights are ignored. Ids may be numbers or
/// strings; they are remapped densely in first-appearance order. Each hyperedge's members are
/// sorted and deduplicated; empty hyperedges are dropped. The `NaN`/`Infinity` tokens that
/// some exporters emit inside `attrs` are tolerated.
pub fn load_hif(path: &Path) -> Result<HyperList, LoadError> {
    if crate::hyperfmt::is_benson(path) {
        return crate::hyperfmt::load_benson(path);
    }
    let text = std::fs::read_to_string(path)?;
    let mut p = Json { b: text.as_bytes(), i: 0 };
    let root = p.value().map_err(LoadError::Format)?;
    let J::Obj(root) = root else {
        return Err(LoadError::Format("HIF root is not an object".into()));
    };
    let get = |k: &str| root.iter().find(|(n, _)| n == k).map(|(_, v)| v);
    let key = |v: &J| -> Option<String> {
        match v {
            J::Str(s) => Some(s.clone()),
            J::Num(n) => Some(n.clone()),
            _ => None,
        }
    };
    let mut nodes: HashMap<String, u64> = HashMap::new();
    if let Some(J::Arr(ns)) = get("nodes") {
        for n in ns {
            if let J::Obj(o) = n {
                if let Some(k) = o.iter().find(|(k, _)| k == "node").and_then(|(_, v)| key(v)) {
                    let next = nodes.len() as u64;
                    nodes.entry(k).or_insert(next);
                }
            }
        }
    }
    let Some(J::Arr(inc)) = get("incidences") else {
        return Err(LoadError::Format("HIF file has no `incidences` array".into()));
    };
    let mut edge_ids: HashMap<String, usize> = HashMap::new();
    let mut edges: Vec<Vec<u64>> = Vec::new();
    for rec in inc {
        let J::Obj(o) = rec else { continue };
        let f = |name: &str| o.iter().find(|(k, _)| k == name).and_then(|(_, v)| key(v));
        let (Some(e), Some(n)) = (f("edge"), f("node")) else {
            return Err(LoadError::Format("incidence without edge/node".into()));
        };
        let next = nodes.len() as u64;
        let v = *nodes.entry(n).or_insert(next);
        let next = edges.len();
        let ei = *edge_ids.entry(e).or_insert(next);
        if ei == edges.len() {
            edges.push(Vec::new());
        }
        edges[ei].push(v);
    }
    for e in &mut edges {
        e.sort_unstable();
        e.dedup();
    }
    edges.retain(|e| !e.is_empty());
    Ok(HyperList { n_vertices: nodes.len() as u64, edges })
}

enum J {
    Obj(Vec<(String, J)>),
    Arr(Vec<J>),
    Str(String),
    Num(String),
    Other,
}

/// A deliberately small JSON reader: just enough for HIF, no external crate.
struct Json<'a> {
    b: &'a [u8],
    i: usize,
}

impl Json<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn value(&mut self) -> Result<J, String> {
        self.ws();
        let c = *self.b.get(self.i).ok_or("unexpected end of JSON")?;
        match c {
            b'{' => {
                self.i += 1;
                let mut v = Vec::new();
                loop {
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(J::Obj(v));
                        }
                        Some(b',') => self.i += 1,
                        Some(b'"') => {
                            let k = self.string()?;
                            self.ws();
                            if self.b.get(self.i) != Some(&b':') {
                                return Err("expected ':'".into());
                            }
                            self.i += 1;
                            v.push((k, self.value()?));
                        }
                        _ => return Err(format!("bad object at byte {}", self.i)),
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut v = Vec::new();
                loop {
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b']') => {
                            self.i += 1;
                            return Ok(J::Arr(v));
                        }
                        Some(b',') => self.i += 1,
                        Some(_) => v.push(self.value()?),
                        None => return Err("unterminated array".into()),
                    }
                }
            }
            b'"' => Ok(J::Str(self.string()?)),
            _ => {
                let st = self.i;
                while self.i < self.b.len() && !matches!(self.b[self.i], b',' | b'}' | b']') && !self.b[self.i].is_ascii_whitespace() {
                    self.i += 1;
                }
                let tok = std::str::from_utf8(&self.b[st..self.i]).map_err(|_| "bad utf8")?;
                if tok.is_empty() {
                    return Err(format!("empty token at byte {st}"));
                }
                let numeric = tok.bytes().next().is_some_and(|c| c == b'-' || c.is_ascii_digit());
                Ok(if numeric { J::Num(tok.to_string()) } else { J::Other })
            }
        }
    }
    fn string(&mut self) -> Result<String, String> {
        self.i += 1; // opening quote
        let mut out = Vec::new();
        while let Some(&c) = self.b.get(self.i) {
            self.i += 1;
            match c {
                b'"' => return String::from_utf8(out).map_err(|_| "bad utf8 in string".into()),
                b'\\' => {
                    let e = *self.b.get(self.i).ok_or("bad escape")?;
                    self.i += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'r' => out.push(b'\r'),
                        b'u' => {
                            let h = std::str::from_utf8(self.b.get(self.i..self.i + 4).ok_or("bad \\u")?).map_err(|_| "bad \\u")?;
                            let cp = u32::from_str_radix(h, 16).map_err(|_| "bad \\u")?;
                            self.i += 4;
                            let ch = char::from_u32(cp).unwrap_or('?');
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        other => out.push(other),
                    }
                }
                other => out.push(other),
            }
        }
        Err("unterminated string".into())
    }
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

    #[test]
    fn hif_loads_incidences_and_tolerates_nan() {
        let p = tmp(
            "h.json",
            r#"{"nodes":[{"node":"z","attrs":{"x":NaN}}],"edges":[],"incidences":[{"edge":"a","node":"p"},{"edge":"a","node":"q"},{"edge":1,"node":"p"},{"edge":"a","node":"p"}]}"#,
        );
        let h = load_hif(&p).unwrap();
        assert_eq!(h.n_vertices, 3);
        assert_eq!(h.edges, vec![vec![1, 2], vec![1]]);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn sample_suffix_keeps_a_sorted_subset_of_about_n_edges() {
        let mut body = String::new();
        for i in 0..2000u64 {
            body.push_str(&format!("{} {}\n", i, (i * 7 + 1) % 2000));
        }
        let p = tmp("s.txt", &body);
        let full = load(&p, None).unwrap();
        let spec = std::path::PathBuf::from(format!("{}#sample=500", p.display()));
        let (base, n) = split_sample(&spec);
        assert_eq!((base, n), (p.clone(), Some(500)));
        let g = load(&spec, None).unwrap();
        assert_eq!(g.n_vertices, full.n_vertices);
        assert!(g.edges.len() > 350 && g.edges.len() < 650, "{}", g.edges.len());
        assert!(g.edges.windows(2).all(|w| w[0] < w[1]));
        assert!(g.edges.iter().all(|e| full.edges.contains(e)));
        assert_eq!(load(&spec, None).unwrap(), g, "deterministic");
        std::fs::remove_file(p).unwrap();
    }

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
