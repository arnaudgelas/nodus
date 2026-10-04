//! Austin Benson's timestamped-simplex hypergraph format (`<name>-nverts.txt`,
//! `<name>-simplices.txt`, one integer per line), as distributed on
//! <https://www.cs.cornell.edu/~arb/data/>.
//!
//! `nverts[i]` is the size of simplex `i`; `simplices` is the concatenation of every
//! simplex's node ids (1-based). Each timestamped simplex becomes one hyperedge, so a set
//! that occurs twice at different times is two hyperedges (the "unique simplices" count on
//! the dataset pages is smaller than the number loaded here). Members are sorted and
//! deduplicated per hyperedge; empty simplices are dropped. `n_vertices` is the largest id.

use crate::gen::HyperList;
use crate::load::LoadError;
use std::path::{Path, PathBuf};

/// Whether `path` names the `-nverts.txt` file of a dataset in this format.
pub fn is_benson(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with("-nverts.txt"))
}

fn ints(bytes: &[u8]) -> impl Iterator<Item = Result<u64, LoadError>> + '_ {
    bytes.split(|&b| b == b'\n').filter(|l| !l.iter().all(u8::is_ascii_whitespace)).map(|l| {
        let mut n: u64 = 0;
        let mut any = false;
        for &c in l {
            match c {
                b'0'..=b'9' => {
                    n = n * 10 + u64::from(c - b'0');
                    any = true;
                }
                b'\r' | b' ' => {}
                _ => return Err(LoadError::Format(format!("non-integer line {:?}", String::from_utf8_lossy(l)))),
            }
        }
        if any {
            Ok(n)
        } else {
            Err(LoadError::Format("empty integer line".into()))
        }
    })
}

/// Load the dataset whose `-nverts.txt` is `nverts_path`; the `-simplices.txt` sibling is
/// found by name.
pub fn load_benson(nverts_path: &Path) -> Result<HyperList, LoadError> {
    let s = nverts_path.to_string_lossy();
    let simplices_path = PathBuf::from(format!("{}-simplices.txt", s.trim_end_matches("-nverts.txt")));
    let nv_bytes = std::fs::read(nverts_path)?;
    let sizes: Vec<u64> = ints(&nv_bytes).collect::<Result<_, _>>()?;
    drop(nv_bytes);
    let sm_bytes = std::fs::read(&simplices_path)?;
    let mut nodes = ints(&sm_bytes);
    let mut raw: Vec<Vec<u64>> = Vec::with_capacity(sizes.len());
    let mut max_id = 0u64;
    let mut min_id = u64::MAX;
    for &k in &sizes {
        let mut e = Vec::with_capacity(k as usize);
        for _ in 0..k {
            let v = nodes.next().ok_or_else(|| LoadError::Format("simplices file shorter than sum(nverts)".into()))??;
            max_id = max_id.max(v);
            min_id = min_id.min(v);
            e.push(v);
        }
        raw.push(e);
    }
    if nodes.next().is_some() {
        return Err(LoadError::Format("simplices file longer than sum(nverts)".into()));
    }
    // 1-based ids (the format's own convention) shift to slots 0..; a 0-based file is kept.
    let shift = u64::from(min_id >= 1 && min_id != u64::MAX);
    let mut edges: Vec<Vec<u64>> = Vec::with_capacity(raw.len());
    for mut e in raw {
        for v in &mut e {
            *v -= shift;
        }
        e.sort_unstable();
        e.dedup();
        e.shrink_to_fit();
        if !e.is_empty() {
            edges.push(e);
        }
    }
    Ok(HyperList { n_vertices: if sizes.is_empty() { 0 } else { max_id + 1 - shift }, edges })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_from_the_data_description() {
        let d = std::env::temp_dir().join(format!("nodus-benson-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("ex-nverts.txt"), "3\n2\n4\n").unwrap();
        std::fs::write(d.join("ex-simplices.txt"), "1\n2\n3\n2\n4\n1\n3\n4\n5\n").unwrap();
        let p = d.join("ex-nverts.txt");
        assert!(is_benson(&p));
        let h = load_benson(&p).unwrap();
        assert_eq!(h.n_vertices, 5);
        assert_eq!(h.edges, vec![vec![0, 1, 2], vec![1, 3], vec![0, 2, 3, 4]]);
        std::fs::write(d.join("ex-simplices.txt"), "1\n2\n").unwrap();
        assert!(load_benson(&p).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
