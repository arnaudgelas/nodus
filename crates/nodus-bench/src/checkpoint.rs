//! T-051 / T-052: the D-24 checkpoint measured at scale — save/load wall time, throughput,
//! on-disk size against the T-085 in-memory model, and **peak RSS during each phase**.
//!
//! # Why the phases are separable, and why `--phase` exists
//!
//! `getrusage`'s `ru_maxrss` is a process-wide *high-water mark*: it never goes down. That
//! makes it exactly the right instrument for T-051's question ("does `save` stream, or does
//! its peak track the database?") — if peak RSS after `save` equals peak RSS after the build,
//! `save` allocated nothing that the build had not already paid for — and exactly the wrong
//! instrument for measuring `load` in the same process, where the build's own peak dominates.
//!
//! So [`run`] takes a [`Phase`]:
//!
//! - [`Phase::BuildSave`] builds the database, saves it, and leaves the checkpoint directory
//!   in place. Its peak-RSS figures are the ones T-051 asks for.
//! - [`Phase::Load`] opens an existing checkpoint directory in a **fresh process** and loads
//!   it, with no build in the same address space. Its peak RSS is the load figure.
//! - [`Phase::All`] does build → save → load → structural comparison in one process. Its
//!   timings are honest; its `load` peak RSS is not isolated, and the record says so
//!   (`load_rss_isolated: false`).
//!
//! # The Rust-heap meter is the finer instrument
//!
//! [`crate::meter`]'s counting allocator sees every Rust allocation and *not* the GraphBLAS
//! arena (see that module). A checkpoint writer that genuinely streamed from the published
//! container arrays would allocate O(1) Rust heap per relation; one that materialises the
//! entry set first allocates O(entries). [`peak_live_delta`] over the save window therefore
//! answers the streaming question in bytes, independently of RSS's coarse page accounting.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use nodus_core::{Column, CompactionPolicy, Context, Database, Snapshot, Value};
use nodus_store::checkpoint::CheckpointStore;

use crate::build::{self, Kind, REL};
use crate::gen::{self, Family, SizeDist};
use crate::meter::{self, Meters};

/// Which half of the round trip a run performs. See the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Build the database, save it, keep the directory. Isolated `save` peak RSS.
    BuildSave,
    /// Load an existing checkpoint directory. Isolated `load` peak RSS.
    Load,
    /// Build, save, load and structurally compare, in one process.
    All,
}

impl Phase {
    /// Parse a CLI spelling.
    pub fn parse(s: &str) -> Option<Phase> {
        match s {
            "build-save" | "save" => Some(Phase::BuildSave),
            "load" => Some(Phase::Load),
            "all" => Some(Phase::All),
            _ => None,
        }
    }

    /// The JSON spelling.
    pub fn name(self) -> &'static str {
        match self {
            Phase::BuildSave => "build-save",
            Phase::Load => "load",
            Phase::All => "all",
        }
    }
}

/// One checkpoint run's configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// Relation kind under test.
    pub kind: Kind,
    /// Binary family (ignored for [`Kind::Hyper`]).
    pub family: Family,
    /// Hyperedge size distribution (only for [`Kind::Hyper`]).
    pub sizes: SizeDist,
    /// Vertices to allocate.
    pub n_vertices: u64,
    /// Requested binary edges (memberships, for [`Kind::Hyper`]).
    pub n_edges: u64,
    /// Generator seed.
    pub seed: u64,
    /// Load the input from this dataset file (HIF JSON for [`Kind::Hyper`], MatrixMarket/SNAP
    /// otherwise) instead of generating it.
    pub path: Option<String>,
    /// Where the checkpoint store lives.
    pub dir: PathBuf,
    /// Also write one `I64` property column per vertex, so the column path is exercised.
    pub with_column: bool,
    /// Which half to run.
    pub phase: Phase,
    /// Delete `dir` when the run finishes.
    pub cleanup: bool,
}

/// Everything one checkpoint run measured. Every field is either a direct reading or an
/// exact count; nothing here is extrapolated.
#[derive(Debug, Clone)]
pub struct Record {
    /// The configuration that produced it.
    pub config: Config,
    /// Vertices allocated (0 in [`Phase::Load`], which never builds).
    pub vertices: u64,
    /// Stored entries (`adds` nnz over levels and roles) in the saved snapshot.
    pub stored_entries: u64,
    /// Binary edges written (memberships, for `Hyper`).
    pub binary_edges: u64,
    /// GraphBLAS `Ap/Ai/Ax` bytes of the live relation — the topology half of the T-085
    /// in-memory model.
    pub gb_level_bytes: usize,
    /// Engine Rust-heap bytes measured across the build (T-085's other half).
    pub rust_heap_bytes: i64,
    /// Wall time to build the database, ms (0 in [`Phase::Load`]).
    pub build_ms: f64,
    /// Wall time inside `CheckpointStore::save`, ms.
    pub save_ms: f64,
    /// Wall time inside `CheckpointStore::load`, ms.
    pub load_ms: f64,
    /// Total bytes of every file under the checkpoint directory.
    pub file_bytes: u64,
    /// How many files that is.
    pub file_count: u64,
    /// Peak RSS after the build, before `save` was entered.
    pub rss_after_build: u64,
    /// Peak RSS after `save` returned. Equal to [`Self::rss_after_build`] iff `save`
    /// allocated nothing beyond what the build had already peaked at.
    pub rss_after_save: u64,
    /// Peak RSS after `load` returned.
    pub rss_after_load: u64,
    /// Peak live Rust heap attributable to the `save` window (the counting allocator's
    /// high-water mark over that window, above the live bytes on entry).
    pub save_peak_live_delta: i64,
    /// The same, for the `load` window.
    pub load_peak_live_delta: i64,
    /// Whether [`Self::rss_after_load`] was measured in a process that did not also build.
    pub load_rss_isolated: bool,
    /// `Some(true)`/`Some(false)` when a structural comparison ran; `None` when it did not.
    pub verified: Option<bool>,
    /// What the comparison found, when it found something.
    pub verify_detail: String,
}

impl Record {
    /// Write throughput in MB/s (10⁶ bytes/s), bytes on disk over `save` wall time.
    pub fn write_mb_per_s(&self) -> f64 {
        if self.save_ms <= 0.0 {
            return 0.0;
        }
        (self.file_bytes as f64 / 1e6) / (self.save_ms / 1000.0)
    }

    /// Stored entries written per second.
    pub fn write_entries_per_s(&self) -> f64 {
        if self.save_ms <= 0.0 {
            return 0.0;
        }
        self.stored_entries as f64 / (self.save_ms / 1000.0)
    }

    /// Read throughput in MB/s.
    pub fn read_mb_per_s(&self) -> f64 {
        if self.load_ms <= 0.0 {
            return 0.0;
        }
        (self.file_bytes as f64 / 1e6) / (self.load_ms / 1000.0)
    }

    /// Stored entries read per second.
    pub fn read_entries_per_s(&self) -> f64 {
        if self.load_ms <= 0.0 {
            return 0.0;
        }
        self.stored_entries as f64 / (self.load_ms / 1000.0)
    }

    /// On-disk bytes per stored entry.
    pub fn bytes_per_entry(&self) -> f64 {
        if self.stored_entries == 0 {
            0.0
        } else {
            self.file_bytes as f64 / self.stored_entries as f64
        }
    }

    /// On-disk size as a fraction of the T-085 in-memory total (GraphBLAS arrays + engine
    /// Rust heap). Above 1 means the checkpoint is larger than the live database.
    pub fn disk_over_memory(&self) -> f64 {
        let mem = self.gb_level_bytes as f64 + self.rust_heap_bytes as f64;
        if mem <= 0.0 {
            0.0
        } else {
            self.file_bytes as f64 / mem
        }
    }
}

/// Total bytes and file count under `dir`, recursively.
pub fn dir_size(dir: &Path) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut count = 0u64;
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            let (b, c) = dir_size(&entry.path());
            bytes += b;
            count += c;
        } else if let Ok(md) = entry.metadata() {
            bytes += md.len();
            count += 1;
        }
    }
    (bytes, count)
}

/// Build the database this run checkpoints, returning it plus the vertex count.
fn build_database(config: &Config) -> (Database, u64, u64) {
    let db = Database::with_policy(CompactionPolicy::EveryCommit);
    let (n_vertices, binary_edges) = match config.kind {
        Kind::Hyper => {
            let h = match &config.path {
                Some(p) => crate::load::load_hif(Path::new(p)).expect("HIF load failed"),
                None => {
                    let n_edges = gen::hyperedges_for_memberships(config.n_edges, config.sizes);
                    gen::hypergraph(config.n_vertices, n_edges, config.sizes, config.seed)
                }
            };
            let n = h.edges.len() as u64;
            let ids = build::hyper(&db, &h, 1).expect("hyper build failed");
            drop(ids);
            (h.n_vertices, n)
        }
        kind => {
            let g = match &config.path {
                Some(p) => crate::load::load(Path::new(p), None).expect("dataset load failed"),
                None => gen::generate(config.family, config.n_vertices, config.n_edges, config.seed),
            };
            let n = g.edges.len() as u64;
            let ids = match kind {
                Kind::Structural => build::structural(&db, &g, 1),
                Kind::Identified => build::identified(&db, &g, 1),
                Kind::Incidence => build::incidence(&db, &g, 1),
                Kind::Hyper => unreachable!("handled above"),
            }
            .expect("build failed");
            drop(ids);
            (g.n_vertices, n)
        }
    };
    if config.with_column {
        db.commit(|s| {
            let mut col = Column::new();
            for i in 0..n_vertices {
                col.set_at_index(i, Value::I64(i as i64));
            }
            s.insert_column("p", col)
        })
        .expect("column commit failed");
    }
    (db, n_vertices, binary_edges)
}

/// A structural comparison of two snapshots, at the granularity a checkpoint must preserve:
/// allocator state, every relation's full entry set, every column's full entry set.
///
/// This is what T-051's "full structural equality" means in the absence of a
/// `Database::check()` (none exists in this tree at `2499ffe`; searched for, not assumed).
/// It is `Ok(())` or a description of the **first** difference found.
pub fn structural_eq(a: &Snapshot, b: &Snapshot) -> Result<(), String> {
    if a.vertex_allocator().gens() != b.vertex_allocator().gens() {
        return Err("vertex allocator generations differ".into());
    }
    if a.vertex_allocator().free_list() != b.vertex_allocator().free_list() {
        return Err("vertex allocator free list differs".into());
    }
    if a.edge_allocator().gens() != b.edge_allocator().gens() {
        return Err("edge allocator generations differ".into());
    }
    if a.edge_allocator().free_list() != b.edge_allocator().free_list() {
        return Err("edge allocator free list differs".into());
    }

    let names = |s: &Snapshot| {
        let mut v: Vec<String> = s.structural_iter().map(|(n, _)| n.to_string()).collect();
        v.sort();
        v
    };
    if names(a) != names(b) {
        return Err("structural relation names differ".into());
    }
    for (name, ra) in a.structural_iter() {
        let rb = b.structural(name).ok_or(format!("{name}: missing after load"))?;
        if ra.capacity() != rb.capacity() {
            return Err(format!("{name}: capacity {} vs {}", ra.capacity(), rb.capacity()));
        }
        let mut ea = ra.entries();
        let mut eb = rb.entries();
        ea.sort_unstable();
        eb.sort_unstable();
        if ea != eb {
            return Err(format!("{name}: entry sets differ ({} vs {})", ea.len(), eb.len()));
        }
    }

    for (name, ra) in a.identified_iter() {
        let rb = b.identified(name).ok_or(format!("{name}: missing after load"))?;
        if ra.capacity() != rb.capacity() {
            return Err(format!("{name}: capacity {} vs {}", ra.capacity(), rb.capacity()));
        }
        let mut ea: Vec<(u64, u64, u64)> = ra.edges().map(|(s, t, e)| (s, t, e.to_raw())).collect();
        let mut eb: Vec<(u64, u64, u64)> = rb.edges().map(|(s, t, e)| (s, t, e.to_raw())).collect();
        ea.sort_unstable();
        eb.sort_unstable();
        if ea != eb {
            return Err(format!("{name}: (s,t,EdgeId) lists differ ({} vs {})", ea.len(), eb.len()));
        }
    }

    for (name, ra) in a.hyper_iter() {
        let rb = b.hyper(name).ok_or(format!("{name}: missing after load"))?;
        let roles_a: Vec<&str> = ra.roles().collect();
        let roles_b: Vec<&str> = rb.roles().collect();
        if roles_a != roles_b {
            return Err(format!("{name}: role lists differ ({roles_a:?} vs {roles_b:?})"));
        }
        if ra.vertex_capacity() != rb.vertex_capacity() || ra.edge_capacity() != rb.edge_capacity() {
            return Err(format!("{name}: capacities differ"));
        }
        for role in &roles_a {
            let mut ea = ra.role_entries(role).ok_or(format!("{name}/{role}: missing"))?;
            let mut eb = rb.role_entries(role).ok_or(format!("{name}/{role}: missing after load"))?;
            ea.sort_unstable();
            eb.sort_unstable();
            if ea != eb {
                return Err(format!(
                    "{name}/{role}: incidence sets differ ({} vs {})",
                    ea.len(),
                    eb.len()
                ));
            }
        }
    }

    for (name, ca) in a.column_iter() {
        let cb = b.column(name).ok_or(format!("column {name}: missing after load"))?;
        let mut ea: Vec<(u64, Value)> = ca.iter_entries().collect();
        let mut eb: Vec<(u64, Value)> = cb.iter_entries().collect();
        ea.sort_by_key(|(i, _)| *i);
        eb.sort_by_key(|(i, _)| *i);
        if ea != eb {
            return Err(format!("column {name}: entries differ ({} vs {})", ea.len(), eb.len()));
        }
    }
    Ok(())
}

/// Run one checkpoint configuration end to end.
pub fn run(config: Config) -> Record {
    let ctx = Context::new();
    let mut rec = Record {
        config: config.clone(),
        vertices: 0,
        stored_entries: 0,
        binary_edges: 0,
        gb_level_bytes: 0,
        rust_heap_bytes: 0,
        build_ms: 0.0,
        save_ms: 0.0,
        load_ms: 0.0,
        file_bytes: 0,
        file_count: 0,
        rss_after_build: 0,
        rss_after_save: 0,
        rss_after_load: 0,
        save_peak_live_delta: 0,
        load_peak_live_delta: 0,
        load_rss_isolated: config.phase == Phase::Load,
        verified: None,
        verify_detail: String::new(),
    };

    let mut original: Option<Database> = None;

    if config.phase != Phase::Load {
        let m0 = Meters::now();
        let t0 = Instant::now();
        let (db, n_vertices, binary_edges) = build_database(&config);
        rec.build_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let m1 = Meters::now();
        rec.rust_heap_bytes = m1.live - m0.live;
        rec.vertices = n_vertices;
        rec.binary_edges = binary_edges;
        {
            let snap = db.read();
            rec.gb_level_bytes = build::level_bytes(&snap, config.kind);
            rec.stored_entries = build::nnz(&snap, config.kind);
        }
        rec.rss_after_build = meter::peak_rss_bytes();

        // --- save ---
        let store = CheckpointStore::open(&config.dir).expect("checkpoint store open failed");
        let snap = db.read();
        meter::reset_peak_live();
        let live_before = meter::live_bytes();
        let t1 = Instant::now();
        store.save(&snap, 0).expect("checkpoint save failed");
        rec.save_ms = t1.elapsed().as_secs_f64() * 1000.0;
        rec.save_peak_live_delta = meter::peak_live_bytes() - live_before;
        rec.rss_after_save = meter::peak_rss_bytes();
        drop(snap);
        let (b, c) = dir_size(&config.dir);
        rec.file_bytes = b;
        rec.file_count = c;
        original = Some(db);
    } else {
        let (b, c) = dir_size(&config.dir);
        rec.file_bytes = b;
        rec.file_count = c;
        rec.rss_after_build = meter::peak_rss_bytes();
        rec.rss_after_save = rec.rss_after_build;
    }

    if config.phase != Phase::BuildSave {
        // Release the original before loading when we only need the timings; keep it when a
        // structural comparison is wanted (Phase::All), which is the one case where two
        // copies are legitimately resident at once.
        let store = CheckpointStore::open(&config.dir).expect("checkpoint store open failed");
        meter::reset_peak_live();
        let live_before = meter::live_bytes();
        let t2 = Instant::now();
        let loaded = store
            .load(&ctx)
            .expect("checkpoint load failed")
            .expect("no checkpoint in the store");
        rec.load_ms = t2.elapsed().as_secs_f64() * 1000.0;
        rec.load_peak_live_delta = meter::peak_live_bytes() - live_before;
        rec.rss_after_load = meter::peak_rss_bytes();

        if let Some(db) = &original {
            let snap = db.read();
            match structural_eq(&snap, loaded.snapshot()) {
                Ok(()) => {
                    rec.verified = Some(true);
                    rec.verify_detail = "structural equality: allocators, every relation entry set, every column".into();
                }
                Err(e) => {
                    rec.verified = Some(false);
                    rec.verify_detail = e;
                }
            }
        } else {
            let snap = loaded.snapshot();
            rec.vertices = snap.vertex_allocator().gens().len() as u64;
            rec.stored_entries = build::nnz(snap, config.kind);
            rec.gb_level_bytes = build::level_bytes(snap, config.kind);
        }
        drop(loaded);
    }

    drop(original);
    if config.cleanup {
        let _ = fs::remove_dir_all(&config.dir);
    }
    let _ = REL;
    rec
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("nodus-bench-ck-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        p
    }

    fn cfg(kind: Kind, dir: PathBuf) -> Config {
        Config {
            path: None,
            kind,
            family: Family::ErdosRenyi,
            sizes: SizeDist::Fixed(4),
            n_vertices: 500,
            n_edges: 2_000,
            seed: 7,
            dir,
            with_column: true,
            phase: Phase::All,
            cleanup: true,
        }
    }

    #[test]
    fn every_relation_kind_round_trips_structurally() {
        for kind in [Kind::Structural, Kind::Identified, Kind::Incidence, Kind::Hyper] {
            let r = run(cfg(kind, tmp(kind.name())));
            assert_eq!(r.verified, Some(true), "{}: {}", kind.name(), r.verify_detail);
            assert!(r.stored_entries > 0, "{}: nothing was stored", kind.name());
            assert!(r.file_bytes > 0, "{}: checkpoint is empty", kind.name());
        }
    }

    #[test]
    fn a_saved_checkpoint_can_be_loaded_by_a_separate_run() {
        let dir = tmp("two-phase");
        let mut c = cfg(Kind::Structural, dir.clone());
        c.phase = Phase::BuildSave;
        c.cleanup = false;
        let saved = run(c);
        assert!(saved.file_bytes > 0);
        assert_eq!(saved.load_ms, 0.0, "build-save must not load");

        let mut c2 = cfg(Kind::Structural, dir);
        c2.phase = Phase::Load;
        c2.cleanup = true;
        let loaded = run(c2);
        assert!(loaded.load_ms > 0.0);
        assert_eq!(loaded.stored_entries, saved.stored_entries);
        assert!(loaded.load_rss_isolated);
    }

    #[test]
    fn structural_eq_catches_a_real_difference() {
        let db = Database::with_policy(CompactionPolicy::EveryCommit);
        let g = gen::erdos_renyi(100, 300, 1);
        build::structural(&db, &g, 1).unwrap();
        let a = db.read();

        let db2 = Database::with_policy(CompactionPolicy::EveryCommit);
        let g2 = gen::erdos_renyi(100, 301, 2);
        build::structural(&db2, &g2, 1).unwrap();
        let b = db2.read();

        assert!(structural_eq(&a, &a).is_ok());
        assert!(structural_eq(&a, &b).is_err());
    }

    #[test]
    fn dir_size_counts_every_file_recursively() {
        let dir = tmp("dirsize");
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::write(dir.join("x"), [0u8; 10]).unwrap();
        fs::write(dir.join("a/y"), [0u8; 20]).unwrap();
        fs::write(dir.join("a/b/z"), [0u8; 30]).unwrap();
        assert_eq!(dir_size(&dir), (60, 3));
        let _ = fs::remove_dir_all(&dir);
    }
}
