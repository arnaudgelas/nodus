//! Direct sorted-COO import and slot-level hyper frontier dedup, before/after harness.
//! Run with `cargo run --release --example import_bench -p nodus` (system GraphBLAS:
//! `--features graphblas-sys/system`). Prints one JSON object per line; the result checksums
//! (`edges_added`, `result_sum`) must match between revisions, the times are what change.
//! Records for the revisions this lane compared are in `docs/measurements/streaming-load/`.

use std::time::Instant;

use nodus::{ComembershipForm, Database, Result, VertexId};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

const REPS: usize = 5;

fn main() -> Result<()> {
    let n_vertices = 100_000usize;
    let n_edges = 1_000_000usize;
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let coo: Vec<(usize, usize)> =
        (0..n_edges).map(|_| ((rng.next() % n_vertices as u64) as usize, (rng.next() % n_vertices as u64) as usize)).collect();
    let more: Vec<(usize, usize)> =
        (0..n_edges / 2).map(|_| ((rng.next() % n_vertices as u64) as usize, (rng.next() % n_vertices as u64) as usize)).collect();

    // --- structural import: fresh relation, then a second batch into the populated one ----
    let (mut fill, mut commit, mut fill2, mut commit2) = (vec![], vec![], vec![], vec![]);
    let (mut added, mut added2, mut nnz) = (0usize, 0usize, 0usize);
    for _ in 0..REPS {
        let db = Database::open_in_memory();
        let mut txn = db.write();
        txn.declare_relation("r")?;
        let v: Vec<VertexId> = (0..n_vertices).map(|_| txn.add_vertex()).collect::<Result<_>>()?;
        let pairs: Vec<(VertexId, VertexId)> = coo.iter().map(|&(s, t)| (v[s], v[t])).collect();
        let t0 = Instant::now();
        added = txn.add_edges_batch("r", &pairs)?;
        fill.push(t0.elapsed().as_secs_f64() * 1e3);
        let t1 = Instant::now();
        txn.commit()?;
        commit.push(t1.elapsed().as_secs_f64() * 1e3);

        let mut txn = db.write();
        let pairs2: Vec<(VertexId, VertexId)> = more.iter().map(|&(s, t)| (v[s], v[t])).collect();
        let t0 = Instant::now();
        added2 = txn.add_edges_batch("r", &pairs2)?;
        fill2.push(t0.elapsed().as_secs_f64() * 1e3);
        let t1 = Instant::now();
        txn.commit()?;
        commit2.push(t1.elapsed().as_secs_f64() * 1e3);
        nnz = db.snapshot().csr("r")?.nnz();
    }
    println!(
        "{{\"bench\":\"structural_import\",\"vertices\":{n_vertices},\"requested\":{n_edges},\"edges_added\":{added},\"fill_ms\":{:.2},\"commit_ms\":{:.2},\"second_requested\":{},\"second_added\":{added2},\"second_fill_ms\":{:.2},\"second_commit_ms\":{:.2},\"nnz\":{nnz}}}",
        median(fill),
        median(commit),
        more.len(),
        median(fill2),
        median(commit2)
    );

    // --- hyper batch import + frontier operators ------------------------------------------
    let n_hyper = 200_000usize;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let edges_spec: Vec<Vec<usize>> = (0..n_hyper)
        .map(|_| {
            let k = 2 + (rng.next() % 7) as usize;
            (0..k).map(|_| (rng.next() % n_vertices as u64) as usize).collect()
        })
        .collect();
    let (mut hfill, mut hcommit) = (vec![], vec![]);
    let mut db_keep = None;
    let mut ids_keep: Vec<VertexId> = Vec::new();
    for _ in 0..REPS {
        let db = Database::open_in_memory();
        let mut txn = db.write();
        txn.declare_hyper_relation("h", &["member"])?;
        let v: Vec<VertexId> = (0..n_vertices).map(|_| txn.add_vertex()).collect::<Result<_>>()?;
        let members: Vec<Vec<VertexId>> = edges_spec.iter().map(|e| e.iter().map(|&i| v[i]).collect()).collect();
        let groups: Vec<[(&str, &[VertexId]); 1]> = members.iter().map(|m| [("member", m.as_slice())]).collect();
        let refs: Vec<&[(&str, &[VertexId])]> = groups.iter().map(|g| &g[..]).collect();
        let t0 = Instant::now();
        txn.add_hyperedges_batch("h", &refs)?;
        hfill.push(t0.elapsed().as_secs_f64() * 1e3);
        let t1 = Instant::now();
        txn.commit()?;
        hcommit.push(t1.elapsed().as_secs_f64() * 1e3);
        db_keep = Some(db);
        ids_keep = v;
    }
    println!(
        "{{\"bench\":\"hyper_import\",\"hyperedges\":{n_hyper},\"fill_ms\":{:.2},\"commit_ms\":{:.2}}}",
        median(hfill),
        median(hcommit)
    );

    let db = db_keep.unwrap();
    let snap = db.snapshot();
    for &k in &[1usize, 16, 256] {
        let calls = if k == 256 { 50 } else { 400 };
        let mut rng = Rng(0xDEAD_BEEF_1234_5678 ^ k as u64);
        let frontiers: Vec<Vec<VertexId>> =
            (0..calls).map(|_| (0..k).map(|_| ids_keep[(rng.next() % n_vertices as u64) as usize]).collect()).collect();
        // warm: builds the lazily cached transposes, identical work in every revision
        for f in &frontiers {
            snap.from_vertices(f.iter().copied())?.comembership("h", "member", "member", ComembershipForm::Frontier)?;
        }
        let mut times = vec![];
        let mut sum = 0usize;
        for _ in 0..REPS {
            sum = 0;
            let t0 = Instant::now();
            for f in &frontiers {
                sum += snap
                    .from_vertices(f.iter().copied())?
                    .comembership("h", "member", "member", ComembershipForm::Frontier)?
                    .vertices()
                    .len();
            }
            times.push(t0.elapsed().as_secs_f64() * 1e9 / calls as f64);
        }
        println!(
            "{{\"bench\":\"hyper_frontier\",\"k\":{k},\"calls\":{calls},\"result_sum\":{sum},\"ns_per_call\":{:.0}}}",
            median(times)
        );
    }
    Ok(())
}
