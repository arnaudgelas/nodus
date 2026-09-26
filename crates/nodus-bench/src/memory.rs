//! T-085: the published memory model — bytes per vertex and per edge, broken down by
//! component, per relation kind, per compaction policy, with and without the D-08 transpose.
//!
//! # Method (this is the part that has to be precise enough to re-run)
//!
//! One process per configuration. Within it:
//!
//! 1. Take a meter reading. Generate the graph. Take another: the difference is the
//!    **input** (the harness's own `Vec<(u64, u64)>`), and it is subtracted from everything
//!    that follows — it is the benchmark's memory, not the engine's.
//! 2. Build the database (see [`crate::build`]), then **drop the harness's own
//!    `Vec<VertexId>`** (8 B per vertex) so it is not mistaken for engine memory, keeping one
//!    id as the transpose probe. Take a reading: the difference is the engine's **Rust
//!    heap** — side tables, `Vec<Arc<Level>>` spines, slot→gen vectors, `HashMap` name keys.
//!    It does **not** include the GraphBLAS arrays, which are allocated through GraphBLAS's
//!    own arena-0 `malloc` and are invisible to the Rust allocator (see [`crate::meter`]).
//! 3. Read the **GraphBLAS arrays** exactly, from `Level::arena_bytes()` summed over levels
//!    and roles. This is the same accessor `V0-SCAFFOLD-STATUS.md` §28's table used.
//! 4. Optionally force every level's D-08 transpose (one reverse read) and read
//!    `Level::transpose_bytes()` the same way.
//! 5. Optionally write one `I64` property per vertex into a column and record the Rust-heap
//!    delta: that is the **property column chunk** cost. Note this reading is only clean for
//!    a kind whose republish is cheap: the column arrives in its own commit, and for
//!    `Identified` that commit also republishes a multi-hundred-megabyte side-table
//!    structure, whose `HashMap` rebuild noise swamps the column. Measure columns on
//!    `Structural` (`--kind structural --column`), which is what `docs/memory-model.md`
//!    does.
//! 6. Record peak RSS as the independent upper bound on the sum.
//!
//! # What "bytes per edge" divides by
//!
//! `edges` is **stored entries** (`adds` nnz summed over levels and roles), not the number
//! of `add_edge` calls: for the 2-role incidence kind one binary edge is two memberships,
//! and for a hypergraph one hyperedge is `|e|` memberships. `bytes_per_edge` therefore
//! compares *storage per stored entry* across kinds, and `bytes_per_binary_edge` is also
//! reported for the two kinds where a "binary edge" is a meaningful unit.
//!
//! # Component attribution
//!
//! GraphBLAS arrays and transposes are measured **directly and exactly**. The Rust-heap
//! total is measured directly; its split into *side tables* versus *level and allocator
//! bookkeeping* is a **differential**: the same graph at the same scale, same policy, built
//! as `Structural` (which has no side tables) and as `Identified` (which has), differ by the
//! side tables plus the edge slot→gen vector, and the latter is known exactly. That
//! subtraction is done in the report, not here, so that every number in a single JSON record
//! is one this process actually measured.

use crate::build::{self, Kind};
use crate::gen::{self, EdgeList, Family, HyperList, SizeDist};
use crate::meter::{self, Meters};
use nodus_core::{Column, CompactionPolicy, Value};
use std::time::Instant;

/// How the graph for a run was obtained.
#[derive(Debug, Clone)]
pub enum Source {
    /// A synthetic binary family.
    Synthetic(Family),
    /// A synthetic hypergraph with this size distribution.
    SyntheticHyper(SizeDist),
    /// A file on this machine.
    File(String),
}

impl Source {
    /// The JSON spelling.
    pub fn label(&self) -> String {
        match self {
            Source::Synthetic(f) => f.name().to_string(),
            Source::SyntheticHyper(d) => format!("hyper:{}", d.label()),
            Source::File(p) => format!("file:{p}"),
        }
    }
}

/// Which value type the measured property column holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnType {
    /// 8-byte integers: the general property case.
    I64,
    /// Booleans: what a label costs, since v0 stores labels as `Bool` columns.
    Bool,
}

impl ColumnType {
    /// Parse a CLI spelling.
    pub fn parse(s: &str) -> Option<ColumnType> {
        match s {
            "i64" => Some(ColumnType::I64),
            "bool" => Some(ColumnType::Bool),
            _ => None,
        }
    }

    /// The JSON spelling.
    pub fn name(self) -> &'static str {
        match self {
            ColumnType::I64 => "i64",
            ColumnType::Bool => "bool",
        }
    }
}

/// The configuration of one memory run.
#[derive(Debug, Clone)]
pub struct Config {
    /// Relation kind under test.
    pub kind: Kind,
    /// Where the graph came from.
    pub source: Source,
    /// Vertices to allocate.
    pub n_vertices: u64,
    /// Requested edges (binary edges, or memberships for `Hyper`).
    pub n_edges: u64,
    /// Generator seed (ignored for `Source::File`).
    pub seed: u64,
    /// Compaction policy.
    pub policy: CompactionPolicy,
    /// How many topology commits to split the writes over (= level count under a
    /// non-merging policy).
    pub commits: usize,
    /// Force the D-08 per-level transpose cache to be populated.
    pub transpose: bool,
    /// Also write one property per vertex and measure the column.
    pub with_column: bool,
    /// Which value type that column holds. `Bool` is how the facade stores **labels**
    /// (`@label:<name>` columns, `V0-SCAFFOLD-STATUS.md` §31), so it is the measurement that
    /// answers "what does a label vector cost" — D-09's `GrB_Vector<BOOL>` per label is not
    /// what v0 actually built.
    pub column_type: ColumnType,
}

impl Config {
    /// The JSON spelling of the policy.
    pub fn policy_label(&self) -> String {
        match self.policy {
            CompactionPolicy::EveryCommit => "EveryCommit".to_string(),
            CompactionPolicy::SizeTiered { fanout, min_levels } => {
                format!("SizeTiered{{fanout:{fanout},min_levels:{min_levels}}}")
            }
        }
    }
}

/// Everything one run measured.
#[derive(Debug, Clone)]
pub struct Record {
    /// The configuration that produced it.
    pub config: Config,
    /// Vertices actually allocated.
    pub vertices: u64,
    /// Binary edges (or hyperedges, for `Hyper`) actually written.
    pub binary_edges: u64,
    /// Stored entries: `adds` nnz summed over every level and role.
    pub stored_entries: u64,
    /// Levels the relation ended with.
    pub levels: usize,
    /// GraphBLAS `Ap/Ah/Ai/Ax` bytes, summed over levels and roles.
    pub gb_level_bytes: usize,
    /// GraphBLAS bytes of built D-08 transposes (0 when `transpose` is false).
    pub gb_transpose_bytes: usize,
    /// Engine Rust-heap bytes: the live-byte delta across the build, input excluded.
    pub rust_heap_bytes: i64,
    /// Of which: the two slot→gen vectors plus free lists, computed exactly.
    pub slot_gen_bytes: usize,
    /// Rust-heap bytes the property column added (0 when `with_column` is false).
    pub column_bytes: i64,
    /// Slots written into the column.
    pub column_slots: u64,
    /// The harness's own input edge list, excluded from every engine figure above.
    pub input_bytes: i64,
    /// Peak RSS of the whole process, bytes.
    pub peak_rss_bytes: u64,
    /// Peak live Rust-heap bytes of the whole process.
    pub peak_live_bytes: i64,
    /// Allocation calls during the database build.
    pub build_allocs: u64,
    /// Wall time to build the database.
    pub build_ms: f64,
    /// Wall time to generate or load the graph.
    pub input_ms: f64,
}

impl Record {
    /// Total engine bytes: GraphBLAS arrays + transposes + engine Rust heap + column.
    pub fn total_bytes(&self) -> f64 {
        self.gb_level_bytes as f64
            + self.gb_transpose_bytes as f64
            + self.rust_heap_bytes as f64
            + self.column_bytes as f64
    }

    /// Total bytes per stored entry.
    pub fn bytes_per_edge(&self) -> f64 {
        if self.stored_entries == 0 {
            0.0
        } else {
            self.total_bytes() / self.stored_entries as f64
        }
    }

    /// Total bytes per vertex.
    pub fn bytes_per_vertex(&self) -> f64 {
        if self.vertices == 0 {
            0.0
        } else {
            self.total_bytes() / self.vertices as f64
        }
    }

    /// GraphBLAS array bytes (transposes included) per stored entry — the component that
    /// should be closest to a constant across kinds.
    pub fn gb_bytes_per_edge(&self) -> f64 {
        if self.stored_entries == 0 {
            0.0
        } else {
            (self.gb_level_bytes + self.gb_transpose_bytes) as f64 / self.stored_entries as f64
        }
    }
}

/// Generate (or load) the input for a config.
fn input(config: &Config) -> (Option<EdgeList>, Option<HyperList>) {
    match &config.source {
        Source::Synthetic(f) => (
            Some(gen::generate(*f, config.n_vertices, config.n_edges, config.seed)),
            None,
        ),
        Source::SyntheticHyper(d) => {
            let n_edges = gen::hyperedges_for_memberships(config.n_edges, *d);
            (None, Some(gen::hypergraph(config.n_vertices, n_edges, *d, config.seed)))
        }
        Source::File(path) => {
            let g = crate::load::load(std::path::Path::new(path), None).expect("dataset load failed");
            (Some(g), None)
        }
    }
}

/// Run one configuration end to end.
pub fn run(config: Config) -> Record {
    let m_start = Meters::now();
    let t0 = Instant::now();
    let (edges, hyper) = input(&config);
    let input_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let m_input = Meters::now();
    let (input_bytes, _) = m_start.delta(m_input);

    let n_vertices = edges
        .as_ref()
        .map(|g| g.n_vertices)
        .or_else(|| hyper.as_ref().map(|h| h.n_vertices))
        .unwrap_or(0);
    let binary_edges = edges
        .as_ref()
        .map(|g| g.edges.len() as u64)
        .or_else(|| hyper.as_ref().map(|h| h.edges.len() as u64))
        .unwrap_or(0);

    let t1 = Instant::now();
    let (db, ids) = match (&edges, &hyper) {
        (Some(g), _) => build::build_binary(config.policy, config.kind, g, config.commits).expect("build failed"),
        (_, Some(h)) => {
            let db = nodus_core::Database::with_policy(config.policy);
            let ids = build::hyper(&db, h, config.commits).expect("build failed");
            (db, ids)
        }
        _ => unreachable!("input() always returns one of the two"),
    };
    let build_ms = t1.elapsed().as_secs_f64() * 1000.0;
    // The builders hand back every `VertexId` they minted (8 B per vertex). That vector is
    // the *harness's*, not the engine's, so it is dropped before the reading is taken —
    // only `probe`, one id, survives to drive the transpose build below. Without this the
    // Rust-heap figure would carry a spurious 8 B/vertex.
    let probe = ids[0];
    drop(ids);
    let m_built = Meters::now();
    let (rust_heap_bytes, build_allocs) = m_input.delta(m_built);

    let snap = db.read();
    let gb_level_bytes = build::level_bytes(&snap, config.kind);
    let levels = build::level_count(&snap, config.kind);
    let stored_entries = build::nnz(&snap, config.kind);
    let slot_gen_bytes = build::slot_gen_bytes(&snap);

    let mut gb_transpose_bytes = 0;
    let mut transpose_rust = 0i64;
    if config.transpose {
        let before = Meters::now();
        build::force_transposes(&snap, config.kind, probe).expect("transpose build failed");
        let after = Meters::now();
        transpose_rust = after.live - before.live;
        gb_transpose_bytes = build::transpose_bytes(&snap, config.kind);
    }
    drop(snap);

    let mut column_bytes = 0i64;
    let mut column_slots = 0u64;
    if config.with_column {
        let before = Meters::now();
        db.commit(|s| {
            let mut col = Column::new();
            for i in 0..n_vertices {
                col.set_at_index(
                    i,
                    match config.column_type {
                        ColumnType::I64 => Value::I64(i as i64),
                        ColumnType::Bool => Value::Bool(i % 2 == 0),
                    },
                );
            }
            s.insert_column("p", col)
        })
        .expect("column commit failed");
        column_bytes = Meters::now().live - before.live;
        column_slots = n_vertices;
    }

    let peak_rss_bytes = meter::peak_rss_bytes();
    let peak_live_bytes = meter::peak_live_bytes();

    // Keep the database alive until every reading is taken, then drop it explicitly so the
    // ordering is unambiguous rather than dependent on where the compiler puts the drop.
    drop(db);
    drop(edges);
    drop(hyper);

    Record {
        config,
        vertices: n_vertices,
        binary_edges,
        stored_entries,
        levels,
        gb_level_bytes,
        gb_transpose_bytes,
        rust_heap_bytes: rust_heap_bytes + transpose_rust,
        slot_gen_bytes,
        column_bytes,
        column_slots,
        input_bytes,
        peak_rss_bytes,
        peak_live_bytes,
        build_allocs,
        build_ms,
        input_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small(kind: Kind, transpose: bool) -> Config {
        Config {
            kind,
            source: if kind == Kind::Hyper {
                Source::SyntheticHyper(SizeDist::Fixed(4))
            } else {
                Source::Synthetic(Family::ErdosRenyi)
            },
            n_vertices: 2_000,
            n_edges: 8_000,
            seed: 1,
            policy: CompactionPolicy::EveryCommit,
            commits: 1,
            transpose,
            with_column: true,
            column_type: ColumnType::I64,
        }
    }

    #[test]
    fn every_kind_produces_a_coherent_record() {
        for kind in [Kind::Structural, Kind::Identified, Kind::Incidence, Kind::Hyper] {
            let r = run(small(kind, false));
            assert!(r.gb_level_bytes > 0, "{}: no GraphBLAS bytes", kind.name());
            assert!(r.stored_entries > 0, "{}: no stored entries", kind.name());
            assert_eq!(r.levels, 1, "{}: EveryCommit should leave one level", kind.name());
            assert_eq!(r.gb_transpose_bytes, 0, "{}: no transpose was asked for", kind.name());
            assert!(r.column_bytes > 0, "{}: the column allocated nothing", kind.name());
            assert!(
                r.total_bytes() < r.peak_rss_bytes as f64,
                "{}: component sum exceeded peak RSS",
                kind.name()
            );
            assert!(r.bytes_per_edge() > 0.0 && r.bytes_per_edge() < 10_000.0);
        }
    }

    #[test]
    fn the_transpose_adds_graphblas_bytes_and_the_level_bytes_are_unchanged() {
        let off = run(small(Kind::Structural, false));
        let on = run(small(Kind::Structural, true));
        assert_eq!(off.gb_level_bytes, on.gb_level_bytes, "levels must be unaffected");
        assert!(on.gb_transpose_bytes > 0);
        assert_eq!(
            on.gb_transpose_bytes, on.gb_level_bytes,
            "a square structural level's transpose is the same size as the level"
        );
    }

    #[test]
    fn identified_costs_more_rust_heap_than_structural_on_the_same_graph() {
        let s = run(small(Kind::Structural, false));
        let i = run(small(Kind::Identified, false));
        assert_eq!(s.stored_entries, i.stored_entries);
        assert!(
            i.rust_heap_bytes > s.rust_heap_bytes,
            "identified side tables should show up as Rust heap ({} vs {})",
            i.rust_heap_bytes,
            s.rust_heap_bytes
        );
    }

    #[test]
    fn more_levels_cost_more_graphblas_bytes_for_the_same_graph() {
        let mut one = small(Kind::Structural, false);
        one.policy = CompactionPolicy::size_tiered(1, 8);
        one.commits = 1;
        let mut five = one.clone();
        five.commits = 5;
        let a = run(one);
        let b = run(five);
        assert_eq!(a.levels, 1);
        assert_eq!(b.levels, 5);
        assert_eq!(a.stored_entries, b.stored_entries, "same edges, different level counts");
        assert!(
            b.gb_level_bytes > a.gb_level_bytes,
            "5 levels ({}) should cost more than 1 ({}): each pays its own Ap",
            b.gb_level_bytes,
            a.gb_level_bytes
        );
    }

    #[test]
    fn the_input_edge_list_is_excluded_from_the_engine_figures() {
        let r = run(small(Kind::Structural, false));
        // The generator's own Vec<(u64,u64)> is ~16 B/edge plus the rejection HashSet.
        assert_eq!(r.input_bytes, 8_000 * 16, "the input is the edge Vec exactly: 16 B per edge");
        assert!(
            r.rust_heap_bytes < r.input_bytes,
            "a structural relation's Rust heap ({}) should be far below the input list ({})",
            r.rust_heap_bytes,
            r.input_bytes
        );
    }
}
