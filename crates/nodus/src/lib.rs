//! `nodus`: the public facade over the nodus hypergraph engine (T-090).
//!
//! **No GraphBLAS type appears in this API.** The crate depends on `nodus-core`,
//! `nodus-algo` and `nodus-store` only -- never on `graphblas` or `graphblas-sys` --
//! and `tests/no_graphblas_in_api.rs` checks that against the manifest and the `cargo
//! metadata` graph while exercising every public type. Engine failures surface as the opaque
//! [`Error::Internal`] (see [`error`] for why).
//!
//! # Surface
//!
//! - [`Database`]: open in-memory, [`Database::save`]/[`Database::load`] via the D-24
//!   checkpoint store, [`Database::snapshot`] (O(1) read handle), [`Database::write`]
//!   (single-writer transaction), [`CompactionPolicy`].
//! - [`WriteTxn`]: declare relations/hyper-relations/columns; add/remove vertices, labels,
//!   structural and identified edges, hyperedges by `(type, role -> members)`, properties.
//! - [`Snapshot`]: neighbours/degree/has_edge, incident/members, properties and labels,
//!   [`Snapshot::reach`], [`Snapshot::gather`], the D-27 builder ([`VertexQuery`],
//!   [`RowQuery`], [`HyperEdgeQuery`]) and its owned form ([`QuerySpec`] +
//!   [`Snapshot::execute`]), and the CSR export ([`CsrView`]).
//! - [`analytics`] (T-070/T-071/T-072, §34): [`LiveView`] plus BFS, connected components,
//!   PageRank, triangle count, degree statistics and the hypergraph kernels, over facade
//!   types; one-shot forms hang off [`Snapshot`].
//! - Interchange (T-091): [`hif::import_hif`]/[`hif::export_hif`] (JSON hypergraph
//!   interchange), [`io::matrix_market`] and [`io::csv`], all with staged validation and
//!   line-numbered [`Error::Format`] diagnostics.
//!
//! # The full loop: open, write, query, save, load
//!
//! ```
//! use nodus::{Database, Direction, MaxHops, Predicate, Value};
//!
//! # fn main() -> nodus::Result<()> {
//! let db = Database::open_in_memory();
//!
//! // Write: schema, vertices, labels, properties, binary edges, a hyperedge.
//! let mut txn = db.write();
//! txn.declare_relation("knows")?;
//! txn.declare_identified_relation("sent")?;
//! txn.declare_hyper_relation("meeting", &["organizer", "attendee"])?;
//! let alice = txn.add_vertex()?;
//! let bob = txn.add_vertex()?;
//! let carol = txn.add_vertex()?;
//! for (v, name) in [(alice, "alice"), (bob, "bob"), (carol, "carol")] {
//!     txn.set_label(v, "Person")?;
//!     txn.set_property(v, "name", Value::String(name.into()))?;
//! }
//! txn.add_edge("knows", alice, bob)?;
//! txn.add_edge("knows", bob, carol)?;
//! let msg = txn.add_identified_edge("sent", alice, carol)?;
//! let meeting = txn.add_hyperedge("meeting", &[("organizer", &[alice]), ("attendee", &[bob, carol])])?;
//! txn.commit()?;
//!
//! // Query: a snapshot never changes; the builder records the engine's plan.
//! let snap = db.snapshot();
//! assert_eq!(snap.neighbours_out("knows", alice)?, vec![bob]);
//! assert_eq!(snap.edges_between("sent", alice, carol)?, vec![msg]);
//! assert_eq!(snap.members("meeting", meeting, "attendee")?.len(), 2);
//! let two_hops = snap
//!     .with_label("Person")?
//!     .filter_mask("name", Predicate::Eq(Value::String("alice".into())))?
//!     .reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)?;
//! assert_eq!(two_hops.vertices(), vec![bob, carol]);
//! let rows = two_hops.gather(&["name"])?;
//! assert_eq!(rows.rows()[0].get("name"), Some(&Value::String("bob".into())));
//! let co = snap.from_vertices([alice])?.comembership("meeting", "organizer", "attendee", nodus::ComembershipForm::Frontier)?;
//! assert_eq!(co.vertices(), vec![bob, carol]);
//!
//! // Save, then load into a fresh database: same ids, same answers.
//! let dir = std::env::temp_dir().join(format!("nodus-doc-{}", std::process::id()));
//! db.save(&dir)?;
//! let db2 = Database::load(&dir)?;
//! let snap2 = db2.snapshot();
//! assert_eq!(snap2.neighbours_out("knows", bob)?, vec![carol]);
//! assert!(snap2.has_label(alice, "Person")?);
//! assert_eq!(snap2.incident("meeting", alice, "organizer")?, vec![meeting]);
//! std::fs::remove_dir_all(&dir)?;
//! # Ok(()) }
//! ```

#![forbid(unsafe_code)]

pub mod analytics;
pub mod database;
pub mod error;
pub mod hif;
pub mod io;
pub mod query;
pub mod snapshot;
pub(crate) mod wal;
#[cfg(test)]
mod durable_tests;

pub use analytics::{
    Bfs, DegreeStats, DegreeSummary, EdgeWeights, HyperClustering, HyperDegrees, LiveView, PageRank, PageRankOptions,
    SComponents, Side, Sssp, WeightSide,
};
pub use database::{label_column, ConcurrentCheckpoint, Database, DurableOptions, GroupCommitStats, RelationKind, WriteTxn, LABEL_COLUMN_PREFIX};
pub use error::{Error, Result};
pub use hif::{export_hif, export_hif_string, import_hif, import_hif_str, HifImport};
pub use io::csv::{export_csv, export_csv_strings, import_csv, import_csv_str, CsvImport, CsvOptions, CsvType};
pub use io::matrix_market::{
    export_matrix_market, export_matrix_market_string, import_matrix_market, import_matrix_market_str, Field,
    MatrixMarketImport, MatrixMarketOptions,
};
pub use query::{
    explain, BridgeKind, ComembershipForm, Direction, Executor, HyperEdgeQuery, MaxHops, Plan, PlanOp, PlanStep,
    JoinKind, JoinSpec, JoinedRow, JoinedRows, Predicate, QueryResult, QuerySource, QuerySpec, QueryStep, RoleOp, Row, RowQuery,
    StepKind, VertexQuery,
};
pub use snapshot::{CsrView, Snapshot};

// Plain data types from `nodus-core` that carry no engine handle: ids, values, the
// compaction policy, commit statistics, and the stale-id diagnostic.
pub use nodus_core::{
    ColumnKind, CommitStats, CompactionPolicy, CompactionReport, Compactor, CompactorStats, EdgeId, SlotReusePolicy, StaleId,
    Value, VertexId,
};
