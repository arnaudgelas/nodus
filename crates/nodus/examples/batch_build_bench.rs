//! T-025: the batch build (`WriteTxn::add_edges_batch`) against the per-edge path
//! (`WriteTxn::add_edge`), at 10^5 and 10^6 edges. Run with
//! `cargo run --release --example batch_build_bench`; the numbers in
//! `docs/V0-SCAFFOLD-STATUS.md` §34 come from this program.
//!
//! Both runs build the *same* graph into a fresh database and commit once, so what is
//! measured is the write-set fill (the commit's CSR build and container load are identical
//! either way and are included in the reported commit time separately).

use std::time::Instant;

use nodus::{Database, Result, VertexId};

/// xorshift64*, so the two runs see identical edges without a dependency.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn edges(n_vertices: usize, n_edges: usize) -> Vec<(usize, usize)> {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    (0..n_edges)
        .map(|_| ((rng.next() % n_vertices as u64) as usize, (rng.next() % n_vertices as u64) as usize))
        .collect()
}

fn vertices(txn: &mut nodus::WriteTxn, n: usize) -> Result<Vec<VertexId>> {
    (0..n).map(|_| txn.add_vertex()).collect()
}

fn main() -> Result<()> {
    for &(n_vertices, n_edges) in &[(10_000usize, 100_000usize), (100_000, 1_000_000)] {
        let coo = edges(n_vertices, n_edges);
        println!("\n=== {n_edges} edges over {n_vertices} vertices ===");

        // --- per-edge -------------------------------------------------------------------
        let db = Database::open_in_memory();
        let mut txn = db.write();
        txn.declare_relation("r")?;
        let v = vertices(&mut txn, n_vertices)?;
        let t0 = Instant::now();
        let mut added = 0usize;
        for &(s, t) in &coo {
            if txn.add_edge("r", v[s], v[t])? {
                added += 1;
            }
        }
        let fill_per_edge = t0.elapsed();
        let t1 = Instant::now();
        txn.commit()?;
        let commit_per_edge = t1.elapsed();

        // --- batch ----------------------------------------------------------------------
        let db2 = Database::open_in_memory();
        let mut txn = db2.write();
        txn.declare_relation("r")?;
        let v2 = vertices(&mut txn, n_vertices)?;
        let pairs: Vec<(VertexId, VertexId)> = coo.iter().map(|&(s, t)| (v2[s], v2[t])).collect();
        let t0 = Instant::now();
        let added2 = txn.add_edges_batch("r", &pairs)?;
        let fill_batch = t0.elapsed();
        let t1 = Instant::now();
        txn.commit()?;
        let commit_batch = t1.elapsed();

        assert_eq!(added, added2, "the two paths must add the same edges");
        assert_eq!(db.snapshot().csr("r")?.nnz(), db2.snapshot().csr("r")?.nnz());

        let speedup = fill_per_edge.as_secs_f64() / fill_batch.as_secs_f64();
        println!("distinct edges: {added}");
        println!("per-edge  fill {:>9.3?}  commit {:>9.3?}", fill_per_edge, commit_per_edge);
        println!("batch     fill {:>9.3?}  commit {:>9.3?}", fill_batch, commit_batch);
        println!("fill speedup: {speedup:.2}x");
        let total_pe = fill_per_edge + commit_per_edge;
        let total_b = fill_batch + commit_batch;
        println!("end-to-end speedup: {:.2}x", total_pe.as_secs_f64() / total_b.as_secs_f64());
    }
    Ok(())
}
