//! Analytics through the facade: BFS, connected components, PageRank, triangle count,
//! degree statistics, and the hypergraph kernels (hyperdegree, s-components, 2-section
//! clustering), over facade types only.
//!
//! # What changes versus `nodus_algo`
//!
//! The engine-side kernels (`nodus_algo::analytics` / `nodus_algo::hyper_analytics`) take a
//! `nodus_algo::LiveView` and speak in **slots** -- the row/column index a vertex or
//! hyperedge occupies in the matrices. The facade speaks in [`VertexId`]/[`EdgeId`], so
//! [`LiveView`] here records, at construction time, the id behind every dense row and column
//! (two plain `Vec`s; the view itself still holds no snapshot, no level and no published
//! matrix -- see `nodus_algo::live_view`'s "No pinning" section, which this wrapper does not
//! weaken). Every result is therefore `(VertexId, _)` or `(EdgeId, _)`, ascending by slot.
//! No `nodus_algo::QueryError` and no `nodus_algo` type appears in any signature.
//!
//! # One view, several kernels
//!
//! Building a view is the expensive part (a Rust merge of the relation's levels plus one
//! `GrB_Matrix_build`). [`Snapshot::live_view`] hands you one so several kernels can share
//! it:
//!
//! ```
//! # use nodus::{Database, PageRankOptions};
//! # fn main() -> nodus::Result<()> {
//! let db = Database::open_in_memory();
//! let mut txn = db.write();
//! txn.declare_relation("knows")?;
//! let vs: Vec<_> = (0..4).map(|_| txn.add_vertex().unwrap()).collect();
//! for w in vs.windows(2) { txn.add_edge("knows", w[0], w[1])?; }
//! txn.add_edge("knows", vs[3], vs[0])?;
//! txn.commit()?;
//!
//! let snap = db.snapshot();
//! let view = snap.live_view("knows")?;          // built once
//! let bfs = view.bfs(vs[0])?;                   // reused
//! let cc = view.connected_components()?;
//! let pr = view.pagerank(PageRankOptions::default())?;
//! assert_eq!(bfs.level(vs[2]), Some(2));
//! assert_eq!(cc.len(), 4);
//! assert!((pr.ranks.iter().map(|&(_, r)| r).sum::<f64>() - 1.0).abs() < 1e-9);
//! # Ok(()) }
//! ```
//!
//! The one-shot forms on [`Snapshot`] ([`Snapshot::pagerank`] and friends) build a view,
//! run one kernel and drop it -- convenient, but building `k` views to run `k` kernels.

use nodus_algo::{analytics as algo, hyper_analytics as hyper, live_view::LiveView as AlgoView};

use crate::error::{Error, Result};
use crate::snapshot::Snapshot;
use nodus_core::{EdgeId, VertexId};

pub use nodus_algo::analytics::{DegreeSummary, PageRankOptions, WeightSide};

/// Which side of a hyper-relation's incidence an s-component computation runs over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// Components of **vertices**: `u ~ v` iff they share at least `s` hyperedges.
    Vertices,
    /// Components of **hyperedges**: `e ~ f` iff they share at least `s` vertices.
    Hyperedges,
}

impl From<Side> for hyper::Side {
    fn from(s: Side) -> Self {
        match s {
            Side::Vertices => hyper::Side::Vertices,
            Side::Hyperedges => hyper::Side::Hyperedges,
        }
    }
}

/// Default budget for the D-13'' cardinality guard on the hypergraph kernels
/// (`Σ_e |e|²` / `Σ_v d(v)²`); [`Error::CardinalityGuardExceeded`] carries the estimate when
/// it is exceeded.
pub const DEFAULT_BUDGET: u64 = hyper::DEFAULT_BUDGET;

/// An owned, compacted copy of one relation's live structure -- the thing every kernel runs
/// on. Build one with [`Snapshot::live_view`] / [`Snapshot::hyper_live_view`] and run as many
/// kernels on it as you like.
///
/// A view holds **no** snapshot, level or published matrix: it is `'static` and `Send`, and
/// keeping one alive pins no epoch. It is a point-in-time copy, so commits after it was built
/// are not reflected in it.
pub struct LiveView {
    inner: AlgoView,
    /// Vertex behind every dense row, ascending by slot.
    row_ids: Vec<VertexId>,
    /// Hyperedge behind every dense column (hyper views only).
    col_edges: Vec<EdgeId>,
}

impl std::fmt::Debug for LiveView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(f)
    }
}

impl LiveView {
    fn wrap(snapshot: &Snapshot, inner: AlgoView) -> Self {
        let row_ids = inner
            .rows()
            .slots()
            .iter()
            .map(|&s| snapshot.vertex_at_slot(s).expect("a view row is a live vertex slot"))
            .collect();
        let col_edges = if inner.is_square() {
            Vec::new()
        } else {
            inner
                .cols()
                .slots()
                .iter()
                .map(|&s| snapshot.hyperedge_at_slot(s).expect("a hyper view column is a live hyperedge slot"))
                .collect()
        };
        LiveView { inner, row_ids, col_edges }
    }

    /// The relation (or hyper-relation) name the view was induced from.
    pub fn relation_name(&self) -> &str {
        self.inner.relation_name()
    }

    /// `true` for a binary-relation view, `false` for a hyper-relation incidence view.
    pub fn is_square(&self) -> bool {
        self.inner.is_square()
    }

    /// Number of live vertices in the view (its row dimension).
    pub fn vertex_count(&self) -> usize {
        self.row_ids.len()
    }

    /// Number of columns: live vertices for a binary view, incident hyperedges for a hyper
    /// view.
    pub fn column_count(&self) -> usize {
        self.inner.n_cols() as usize
    }

    /// Number of stored entries (edges, or incidences).
    pub fn nnz(&self) -> u64 {
        self.inner.nnz()
    }

    /// The snapshot epoch the view was induced from (informational; nothing is pinned).
    pub fn epoch(&self) -> u64 {
        self.inner.epoch()
    }

    /// The vertices of the view, ascending by slot -- the order every per-vertex result is in.
    pub fn vertices(&self) -> &[VertexId] {
        &self.row_ids
    }

    /// The hyperedges of a hyper view, ascending by slot; empty for a binary view.
    pub fn hyperedges(&self) -> &[EdgeId] {
        &self.col_edges
    }

    /// Kernels return original slots; find the dense position by binary search over the
    /// view's ascending slot list, then take the id recorded for it.
    fn row_id(&self, slot: u64) -> VertexId {
        let slots = self.inner.rows().slots();
        let idx = slots.binary_search(&slot).expect("kernel returned a slot of this view");
        self.row_ids[idx]
    }

    fn col_edge(&self, slot: u64) -> EdgeId {
        let slots = self.inner.cols().slots();
        let idx = slots.binary_search(&slot).expect("kernel returned a column slot of this view");
        self.col_edges[idx]
    }

    fn map_vertices<T>(&self, pairs: Vec<(u64, T)>) -> Vec<(VertexId, T)> {
        pairs.into_iter().map(|(s, v)| (self.row_id(s), v)).collect()
    }

    /// The slot `v` occupies, checked to be in this view.
    fn slot_of(&self, v: VertexId) -> Result<u64> {
        let slots = self.inner.rows().slots();
        // The view records ids in slot order, so the id list is searchable by position only.
        match self.row_ids.iter().position(|&id| id == v) {
            Some(i) => Ok(slots[i]),
            None => Err(Error::NotInView { slot: None }),
        }
    }

    // --- vertex-graph kernels -----------------------------------------------------------

    /// Breadth-first search from `source` over the view's edges (following their direction).
    pub fn bfs(&self, source: VertexId) -> Result<Bfs> {
        let slot = self.slot_of(source)?;
        let r = algo::bfs(&self.inner, slot)?;
        let parent = r.parent.into_iter().map(|(v, p)| (self.row_id(v), self.row_id(p))).collect();
        Ok(Bfs { level: self.map_vertices(r.level), parent })
    }

    /// Connected components of the view treated as undirected. `(vertex, representative)`
    /// for every vertex, ascending by slot; the representative is the component's
    /// smallest-slot vertex.
    pub fn connected_components(&self) -> Result<Vec<(VertexId, VertexId)>> {
        let r = algo::connected_components(&self.inner)?;
        Ok(r.into_iter().map(|(v, l)| (self.row_id(v), self.row_id(l))).collect())
    }

    /// PageRank (damping, tolerance, iteration cap; dangling mass redistributed).
    pub fn pagerank(&self, opts: PageRankOptions) -> Result<PageRank> {
        let r = algo::pagerank(&self.inner, opts)?;
        Ok(PageRank { ranks: self.map_vertices(r.ranks), iterations: r.iterations, last_delta: r.last_delta })
    }

    /// Number of unordered vertex triples that are pairwise adjacent (the view treated as a
    /// simple undirected graph).
    pub fn triangle_count(&self) -> Result<u64> {
        Ok(algo::triangle_count(&self.inner)?)
    }

    /// Out/in degree per vertex plus min/max/mean and a log₂ histogram of each.
    pub fn degree_stats(&self) -> Result<DegreeStats> {
        let r = algo::degree_stats(&self.inner)?;
        Ok(DegreeStats {
            out_degree: self.map_vertices(r.out_degree),
            in_degree: self.map_vertices(r.in_degree),
            out: r.out,
            in_: r.in_,
        })
    }

    /// Weighted single-source shortest paths from `source` over `weights` (built by
    /// [`Snapshot::edge_weights`] on this view). Bellman-Ford over a min-plus relaxation,
    /// bounded at one round per vertex: [`Error::NegativeCycle`] if a negative cycle is
    /// reachable from `source`. Unreachable vertices are absent from the result. Distances are
    /// exact for integer-valued weights.
    pub fn sssp(&self, weights: &EdgeWeights, source: VertexId) -> Result<Sssp> {
        let slot = self.slot_of(source)?;
        let r = algo::sssp(&self.inner, &weights.inner, slot)?;
        Ok(Sssp { distance: self.map_vertices(r.distance), rounds: r.rounds })
    }

    // --- hypergraph kernels -------------------------------------------------------------

    /// Hyperdegree per vertex (how many hyperedges it is in) and size per hyperedge, with
    /// summaries. Needs a hyper view ([`Error::ViewNotSquare`] otherwise -- the kernel
    /// refuses a binary view).
    pub fn hyperdegree(&self) -> Result<HyperDegrees> {
        let r = hyper::hyperdegree(&self.inner)?;
        Ok(HyperDegrees {
            vertex_degree: self.map_vertices(r.vertex_degree),
            edge_size: r.edge_size.into_iter().map(|(s, n)| (self.col_edge(s), n)).collect(),
            vertex: r.vertex,
            edge: r.edge,
        })
    }

    /// s-connected components on either side of the incidence. Guarded by `budget`
    /// ([`DEFAULT_BUDGET`] is the usual choice); a refusal is
    /// [`Error::CardinalityGuardExceeded`] carrying the estimate.
    pub fn s_components(&self, s: u64, side: Side, budget: u64) -> Result<SComponents> {
        let r = hyper::s_components(&self.inner, s, side.into(), budget)?;
        Ok(match side {
            Side::Vertices => SComponents::Vertices(r.into_iter().map(|(a, b)| (self.row_id(a), self.row_id(b))).collect()),
            Side::Hyperedges => SComponents::Hyperedges(r.into_iter().map(|(a, b)| (self.col_edge(a), self.col_edge(b))).collect()),
        })
    }

    /// 2-section (clique-expansion) clustering coefficient per vertex. Guarded twice by
    /// `budget`.
    pub fn hyper_clustering(&self, budget: u64) -> Result<HyperClustering> {
        let r = hyper::hyper_clustering(&self.inner, budget)?;
        Ok(HyperClustering {
            coefficient: self.map_vertices(r.coefficient),
            mean_over_eligible: r.mean_over_eligible,
        })
    }
}

/// Levels and parents of a breadth-first search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bfs {
    /// `(vertex, hops from the source)` for every reached vertex, ascending by slot. The
    /// source itself is at level 0; unreached vertices are absent.
    pub level: Vec<(VertexId, u64)>,
    /// `(vertex, parent)` for every reached vertex except the source, ascending by slot.
    pub parent: Vec<(VertexId, VertexId)>,
}

impl Bfs {
    /// Hops from the source to `v`, or `None` if `v` was not reached.
    pub fn level(&self, v: VertexId) -> Option<u64> {
        self.level.iter().find(|&&(id, _)| id == v).map(|&(_, l)| l)
    }

    /// Vertices reached, ascending by slot.
    pub fn reached(&self) -> Vec<VertexId> {
        self.level.iter().map(|&(v, _)| v).collect()
    }
}

/// Per-edge weights for a [`LiveView`], materialised from a numeric vertex property column
/// (see [`Snapshot::edge_weights`]). Owned; pins nothing.
pub struct EdgeWeights {
    inner: algo::EdgeWeights,
}

impl std::fmt::Debug for EdgeWeights {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(f)
    }
}

impl EdgeWeights {
    /// Edges left out because the column had no value at their weight endpoint; such edges
    /// cannot be traversed by [`LiveView::sssp`].
    pub fn dropped_edges(&self) -> u64 {
        self.inner.dropped_edges()
    }
}

/// What [`LiveView::sssp`] produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Sssp {
    /// `(vertex, distance from the source)` for every reachable vertex, ascending by slot; the
    /// source is at 0.0 and unreachable vertices are absent.
    pub distance: Vec<(VertexId, f64)>,
    /// Relaxation rounds run (the last one observed no change).
    pub rounds: u32,
}

impl Sssp {
    /// The distance to `v`, or `None` if it is unreachable.
    pub fn distance_to(&self, v: VertexId) -> Option<f64> {
        self.distance.iter().find(|&&(id, _)| id == v).map(|&(_, d)| d)
    }
}

/// What [`LiveView::pagerank`] produced.
#[derive(Debug, Clone, PartialEq)]
pub struct PageRank {
    /// `(vertex, rank)` for every vertex, ascending by slot. Ranks sum to 1.
    pub ranks: Vec<(VertexId, f64)>,
    /// Iterations run.
    pub iterations: u32,
    /// L1 change at the last iteration.
    pub last_delta: f64,
}

/// What [`LiveView::degree_stats`] produced.
#[derive(Debug, Clone, PartialEq)]
pub struct DegreeStats {
    /// `(vertex, out-degree)`, ascending by slot.
    pub out_degree: Vec<(VertexId, u64)>,
    /// `(vertex, in-degree)`, ascending by slot.
    pub in_degree: Vec<(VertexId, u64)>,
    /// Summary of the out-degree distribution.
    pub out: DegreeSummary,
    /// Summary of the in-degree distribution.
    pub in_: DegreeSummary,
}

/// What [`LiveView::hyperdegree`] produced.
#[derive(Debug, Clone, PartialEq)]
pub struct HyperDegrees {
    /// `(vertex, number of hyperedges it belongs to)`, ascending by slot.
    pub vertex_degree: Vec<(VertexId, u64)>,
    /// `(hyperedge, number of member vertices)`, ascending by slot.
    pub edge_size: Vec<(EdgeId, u64)>,
    /// Summary of the vertex hyperdegree distribution.
    pub vertex: DegreeSummary,
    /// Summary of the hyperedge size distribution.
    pub edge: DegreeSummary,
}

/// What [`LiveView::s_components`] produced -- one variant per [`Side`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SComponents {
    /// `(vertex, representative vertex)`, ascending by slot.
    Vertices(Vec<(VertexId, VertexId)>),
    /// `(hyperedge, representative hyperedge)`, ascending by slot.
    Hyperedges(Vec<(EdgeId, EdgeId)>),
}

impl SComponents {
    /// Number of elements labelled.
    pub fn len(&self) -> usize {
        match self {
            SComponents::Vertices(v) => v.len(),
            SComponents::Hyperedges(e) => e.len(),
        }
    }

    /// Whether nothing was labelled.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of distinct components.
    pub fn component_count(&self) -> usize {
        match self {
            SComponents::Vertices(v) => {
                let mut l: Vec<u64> = v.iter().map(|&(_, r)| r.to_raw()).collect();
                l.sort_unstable();
                l.dedup();
                l.len()
            }
            SComponents::Hyperedges(e) => {
                let mut l: Vec<u64> = e.iter().map(|&(_, r)| r.to_raw()).collect();
                l.sort_unstable();
                l.dedup();
                l.len()
            }
        }
    }
}

/// What [`LiveView::hyper_clustering`] produced.
#[derive(Debug, Clone, PartialEq)]
pub struct HyperClustering {
    /// `(vertex, coefficient in [0, 1])`, ascending by slot.
    pub coefficient: Vec<(VertexId, f64)>,
    /// Mean over vertices with at least two 2-section neighbours, or `None` if there are
    /// none.
    pub mean_over_eligible: Option<f64>,
}

impl Snapshot {
    /// A [`LiveView`] of binary relation `relation` (structural first, then identified).
    pub fn live_view(&self, relation: &str) -> Result<LiveView> {
        match self.relation_kind(relation) {
            Some(crate::RelationKind::Hyper) => {
                return Err(Error::WrongRelationKind { name: relation.into(), expected: "binary" })
            }
            None => return Err(Error::UnknownName(relation.to_string())),
            Some(_) => {}
        }
        let inner = AlgoView::relation(self.core(), relation)?;
        Ok(LiveView::wrap(self, inner))
    }

    /// A [`LiveView`] of hyper-relation `hyper`'s incidence over the union of `roles` (at
    /// least one role).
    pub fn hyper_live_view(&self, hyper: &str, roles: &[&str]) -> Result<LiveView> {
        let inner = AlgoView::hyper(self.core(), hyper, roles)?;
        Ok(LiveView::wrap(self, inner))
    }

    /// Materialise edge weights for `view` from the numeric property column `column`
    /// (`I64`/`F64`, negatives allowed). Property columns are per-vertex, so an edge
    /// `u -> v` takes the column value at `v` ([`WeightSide::Target`], the cost of entering
    /// `v`) or at `u` ([`WeightSide::Source`]); an edge whose endpoint has no value is
    /// dropped ([`EdgeWeights::dropped_edges`]). [`Error::UnknownName`] for a missing column,
    /// [`Error::InvalidWeight`] for a non-numeric or non-finite value. Use the snapshot the
    /// view was built from.
    pub fn edge_weights(&self, view: &LiveView, column: &str, side: WeightSide) -> Result<EdgeWeights> {
        Ok(EdgeWeights { inner: algo::edge_weights(&view.inner, self.core(), column, side)? })
    }

    /// One-shot weighted shortest paths over `relation` (builds a view and the weights, runs,
    /// drops both). See [`LiveView::sssp`].
    pub fn sssp(&self, relation: &str, column: &str, side: WeightSide, source: VertexId) -> Result<Sssp> {
        let view = self.live_view(relation)?;
        let weights = self.edge_weights(&view, column, side)?;
        view.sssp(&weights, source)
    }

    /// One-shot BFS over `relation` (builds a view, runs, drops it).
    pub fn bfs(&self, relation: &str, source: VertexId) -> Result<Bfs> {
        self.live_view(relation)?.bfs(source)
    }

    /// One-shot connected components over `relation`.
    pub fn connected_components(&self, relation: &str) -> Result<Vec<(VertexId, VertexId)>> {
        self.live_view(relation)?.connected_components()
    }

    /// One-shot PageRank over `relation`.
    pub fn pagerank(&self, relation: &str, opts: PageRankOptions) -> Result<PageRank> {
        self.live_view(relation)?.pagerank(opts)
    }

    /// One-shot triangle count over `relation`.
    pub fn triangle_count(&self, relation: &str) -> Result<u64> {
        self.live_view(relation)?.triangle_count()
    }

    /// One-shot degree statistics over `relation`.
    pub fn degree_stats(&self, relation: &str) -> Result<DegreeStats> {
        self.live_view(relation)?.degree_stats()
    }

    /// One-shot hyperdegree over `hyper`'s `roles`.
    pub fn hyperdegree(&self, hyper: &str, roles: &[&str]) -> Result<HyperDegrees> {
        self.hyper_live_view(hyper, roles)?.hyperdegree()
    }

    /// One-shot s-components over `hyper`'s `roles`.
    pub fn s_components(&self, hyper: &str, roles: &[&str], s: u64, side: Side, budget: u64) -> Result<SComponents> {
        self.hyper_live_view(hyper, roles)?.s_components(s, side, budget)
    }

    /// One-shot 2-section clustering over `hyper`'s `roles`.
    pub fn hyper_clustering(&self, hyper: &str, roles: &[&str], budget: u64) -> Result<HyperClustering> {
        self.hyper_live_view(hyper, roles)?.hyper_clustering(budget)
    }
}
