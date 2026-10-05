//! The facade's single error type.
//!
//! Every lower crate has its own error enum (`nodus_core::SnapshotError`/`RelationError`/
//! `HyperRelationError`/`TraversalError`, `nodus_algo::QueryError`,
//! `nodus_store::CheckpointError`), and several of them carry a `graphblas::GraphBlasError`
//! variant by name. The facade flattens all of them into one [`Error`] whose variants are
//! either *caller-actionable* (a stale id, an unknown name, a name collision, a refused
//! query, an I/O failure, an unreadable checkpoint, a malformed HIF file) or the opaque
//! [`Error::Internal`].
//!
//! ## Why `Internal(String)` and not a `GraphBlas(..)` variant
//!
//! `graphblas::GraphBlasError` is a newtype over the FFI `GrB_Info` enum. Exposing it here
//! would (a) make a `graphblas-sys` type part of the facade's ABI, which is exactly what
//! T-090 forbids, and (b) hand the caller a value it cannot act on: at this layer a
//! `GrB_OUT_OF_MEMORY`/`GrB_PANIC`/`GrB_INVALID_VALUE` is an engine fault, not a usage
//! error (usage errors -- stale ids, unknown names -- are caught in Rust before the engine is
//! called and surface as their own variants). The `Display` text of the underlying error is
//! preserved in the string for diagnostics, so nothing is lost except the ability to `match`
//! on a GraphBLAS status code, which no facade caller should be doing.

use std::fmt;

use nodus_algo::QueryError;
use nodus_core::hyper_relation::HyperRelationError;
use nodus_core::relation::RelationError;
use nodus_core::snapshot::SnapshotError;
use nodus_core::traversal::TraversalError;
use nodus_core::StaleId;
use nodus_store::CheckpointError;

/// Every error the facade can return. See the module doc comment for the design.
#[derive(Debug)]
pub enum Error {
    /// A `VertexId`/`EdgeId` did not resolve: its slot has been freed (and possibly reused)
    /// since the id was minted, or it was never allocated by this database.
    StaleId(StaleId),
    /// A relation, hyper-relation, or column name that this database does not declare.
    UnknownName(String),
    /// A relation/hyper-relation/column name that is already taken (one flat namespace).
    NameAlreadyExists(String),
    /// A hyper-relation exists but does not declare the requested role.
    UnknownRole {
        /// The hyper-relation type.
        hyper: String,
        /// The role that is not declared on it.
        role: String,
    },
    /// The role list handed to `declare_hyper_relation` is invalid (empty, or a duplicate).
    InvalidRoles(String),
    /// `.project` named a column that was not gathered onto the row set.
    UngatheredColumn(String),
    /// The guarded matrix co-membership form refused to run (D-13''); the estimate is
    /// returned so the caller can add a mask or switch to the frontier form.
    CardinalityGuardExceeded {
        /// Estimated entries the dense-block computation would touch.
        estimate: u128,
        /// The budget it was checked against.
        budget: u64,
    },
    /// Another write transaction is open on this database (single writer, D-14).
    WriterBusy,
    /// The database (or its write transaction) belongs to process `owner` and is being
    /// used in process `current`,
    /// which inherited it across `fork()`. The embedded GraphBLAS is not fork-safe (S-01).
    /// Open a database in the child instead, or set `NODUS_ALLOW_FORK=1` (unsupported).
    ForkUnsafe {
        /// The pid that opened the database.
        owner: u32,
        /// The pid that is using it.
        current: u32,
    },
    /// The transaction was already committed or aborted.
    TransactionFinished,
    /// An operation was applied to a relation of the wrong kind (e.g. `add_identified_edge`
    /// on a structural relation).
    WrongRelationKind {
        /// The relation name.
        name: String,
        /// What the caller expected it to be.
        expected: &'static str,
    },
    /// A filesystem error while saving or loading.
    Io(std::io::Error),
    /// The checkpoint directory holds files this build cannot read (bad magic, unsupported
    /// format version, truncated/inconsistent data). The message is the store's own.
    Checkpoint(String),
    /// An interchange file (MatrixMarket, CSV, HIF) failed validation (T-091). Staged the
    /// same way HIF import is: `stage` is `"schema"` (header/shape), `"ids"` (referential
    /// and uniqueness checks) or `"commit"`, and nothing is written to the database unless
    /// every earlier stage passed. `line` is the 1-based line (or row) number in the source
    /// when the failure is attributable to one.
    Format {
        /// `"matrix-market"`, `"csv"` or `"hif"`.
        format: &'static str,
        /// Which validation stage rejected the input.
        stage: &'static str,
        /// The file the failure is in, when several are read at once (the CSV importer reads
        /// a vertices file and an edges file).
        file: Option<String>,
        /// 1-based line/row number, when the failure is attributable to one.
        line: Option<usize>,
        /// What was wrong.
        message: String,
    },
    /// A HIF document failed validation. `stage` is `"schema"`, `"ids"`, or `"commit"`.
    Hif {
        /// Which validation stage rejected the document.
        stage: &'static str,
        /// What was wrong.
        message: String,
    },
    /// A vertex or hyperedge is not in the [`crate::analytics::LiveView`] a kernel was asked
    /// to run on: it was not live at the snapshot the view was induced from (or, for a hyper
    /// view, plays none of the listed roles). `slot` is the view slot when the engine caught
    /// it, `None` when the facade did (an id with no slot in the view at all).
    NotInView {
        /// The view slot, when the engine reported one.
        slot: Option<u64>,
    },
    /// A vertex-graph kernel (BFS/components/PageRank/triangles/degrees) was run on a
    /// hyper-relation incidence view, or a hypergraph kernel on a binary-relation view.
    ViewNotSquare,
    /// A weighted kernel was given a weight column holding something other than a finite
    /// number (a string/bool/bytes/timestamp value, NaN or infinity). Carries the column name.
    InvalidWeight(String),
    /// Weighted shortest paths found a negative-weight cycle reachable from the source, so
    /// distances are undefined.
    NegativeCycle,
    /// Opening or replaying a durable database's write-ahead log failed: an undecodable
    /// record, a replay that drifted from the original execution (minted a different id), a
    /// refused load of a directory that holds a log, or a memory-limit refusal. Nothing was
    /// opened.
    Recovery(String),
    /// A durable database hit a failure after (or while) making a commit durable and can no
    /// longer guarantee its in-memory state matches its log: writes are refused and reads
    /// continue on the last published snapshot. Drop every handle and reopen the database;
    /// replay brings it back to the last durable commit. A commit that returned this error
    /// may or may not be present after reopening (it was durable iff its `Commit` record
    /// reached the disk).
    NeedsReopen(String),
    /// A write was attempted on a database opened read-only
    /// ([`crate::DurableOptions::read_only`] / [`crate::Database::open_read_only`]).
    ReadOnly,
    /// An engine-level failure underneath the API (a GraphBLAS status other than success).
    /// Not caller-actionable; see the module doc comment for why this is a string.
    Internal(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::StaleId(e) => write!(f, "stale id: {e}"),
            Error::UnknownName(n) => write!(f, "unknown name: {n:?}"),
            Error::NameAlreadyExists(n) => write!(f, "name already exists: {n:?}"),
            Error::UnknownRole { hyper, role } => write!(f, "hyper-relation {hyper:?} has no role {role:?}"),
            Error::InvalidRoles(m) => write!(f, "invalid role list: {m}"),
            Error::UngatheredColumn(n) => write!(f, "column {n:?} was not gathered before project"),
            Error::CardinalityGuardExceeded { estimate, budget } => {
                write!(f, "co-membership matrix form refused: estimate {estimate} exceeds budget {budget}")
            }
            Error::WriterBusy => write!(f, "another write transaction is open on this database"),
            Error::ForkUnsafe { owner, current } => write!(
                f,
                "this nodus Database was opened in process {owner} and is being used in process {current}, which \
                 inherited it across fork(); the embedded SuiteSparse:GraphBLAS library is not fork-safe. \
                 Open a database in the child process instead (opening after fork is fine), or set \
                 NODUS_ALLOW_FORK=1 to disable this check (unsupported)"
            ),
            Error::TransactionFinished => write!(f, "write transaction already committed or aborted"),
            Error::WrongRelationKind { name, expected } => {
                write!(f, "relation {name:?} is not a {expected} relation")
            }
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Checkpoint(m) => write!(f, "checkpoint error: {m}"),
            Error::Format { format, stage, file, line, message } => {
                write!(f, "{format} rejected at stage {stage:?}")?;
                if let Some(file) = file {
                    write!(f, " in {file}")?;
                }
                if let Some(line) = line {
                    write!(f, " at line {line}")?;
                }
                write!(f, ": {message}")
            }
            Error::Hif { stage, message } => write!(f, "HIF import rejected at stage {stage:?}: {message}"),
            Error::NotInView { slot: Some(s) } => write!(f, "slot {s} is not in the live view"),
            Error::NotInView { slot: None } => write!(f, "id is not in the live view"),
            Error::ViewNotSquare => {
                write!(f, "this kernel needs a square (vertex x vertex) view; use the hypergraph kernels for an incidence view")
            }
            Error::InvalidWeight(c) => write!(f, "weight column {c:?} holds a non-numeric or non-finite value"),
            Error::NegativeCycle => write!(f, "a negative-weight cycle is reachable from the source"),
            Error::Recovery(m) => write!(f, "recovery failed: {m}"),
            Error::NeedsReopen(m) => write!(f, "database needs reopen (writes refused): {m}"),
            Error::ReadOnly => write!(f, "database was opened read-only; writes and checkpoints are refused"),
            Error::Internal(m) => write!(f, "internal engine error: {m}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            Error::StaleId(e) => Some(e),
            _ => None,
        }
    }
}

/// Convenience alias for a `Result` with [`Error`] as the error type.
pub type Result<T> = std::result::Result<T, Error>;

impl From<StaleId> for Error {
    fn from(e: StaleId) -> Self {
        Error::StaleId(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<RelationError> for Error {
    fn from(e: RelationError) -> Self {
        match e {
            RelationError::StaleVertex(s) => Error::StaleId(s),
            RelationError::GraphBlas(g) => Error::Internal(g.to_string()),
        }
    }
}

impl From<HyperRelationError> for Error {
    fn from(e: HyperRelationError) -> Self {
        match e {
            HyperRelationError::StaleVertex(s) | HyperRelationError::StaleEdge(s) => Error::StaleId(s),
            // The core error does not know which hyper-relation it came from; callers that do
            // use `Error::role_of` to fill `hyper` in before this conversion runs.
            HyperRelationError::UnknownRole(role) => Error::UnknownRole { hyper: String::new(), role },
            HyperRelationError::DuplicateRole(r) => Error::InvalidRoles(format!("duplicate role {r:?}")),
            HyperRelationError::NoRoles => Error::InvalidRoles("a hyper-relation needs at least one role".into()),
            HyperRelationError::GraphBlas(g) => Error::Internal(g.to_string()),
        }
    }
}

impl From<TraversalError> for Error {
    fn from(e: TraversalError) -> Self {
        match e {
            TraversalError::Relation(r) => r.into(),
            TraversalError::GraphBlas(g) => Error::Internal(g.to_string()),
        }
    }
}

impl From<SnapshotError> for Error {
    fn from(e: SnapshotError) -> Self {
        match e {
            SnapshotError::Relation(r) => r.into(),
            SnapshotError::HyperRelation(h) => h.into(),
            SnapshotError::NameAlreadyExists(n) => Error::NameAlreadyExists(n),
            SnapshotError::UnknownName(n) => Error::UnknownName(n),
        }
    }
}

impl From<QueryError> for Error {
    fn from(e: QueryError) -> Self {
        match e {
            QueryError::UnknownRelation(n) | QueryError::UnknownHyperRelation(n) | QueryError::UnknownColumn(n) => {
                Error::UnknownName(n)
            }
            QueryError::UnknownRole { hyper, role } => Error::UnknownRole { hyper, role },
            QueryError::UngatheredColumn(n) => Error::UngatheredColumn(n),
            QueryError::StaleId(s) => Error::StaleId(s),
            QueryError::Relation(r) => r.into(),
            QueryError::HyperRelation(h) => h.into(),
            QueryError::Traversal(t) => t.into(),
            QueryError::GraphBlas(g) => Error::Internal(g.to_string()),
            QueryError::CardinalityGuardExceeded { estimate, budget } => {
                Error::CardinalityGuardExceeded { estimate, budget }
            }
            // T-070/T-072 analytics errors (§30/§34). Analytics are public through
            // `crate::analytics`, so these are caller-actionable and get real variants.
            QueryError::SlotNotInView(slot) => Error::NotInView { slot: Some(slot) },
            QueryError::ViewNotSquare => Error::ViewNotSquare,
            QueryError::NonNumericWeight(c) => Error::InvalidWeight(c),
            QueryError::NegativeCycle => Error::NegativeCycle,
        }
    }
}

impl From<CheckpointError> for Error {
    fn from(e: CheckpointError) -> Self {
        match e {
            CheckpointError::Io(io) => Error::Io(io),
            CheckpointError::Relation(r) => r.into(),
            CheckpointError::HyperRelation(h) => h.into(),
            CheckpointError::Snapshot(s) => s.into(),
            other => Error::Checkpoint(other.to_string()),
        }
    }
}

impl Error {
    /// Attach the hyper-relation name to a core `UnknownRole` that lost it in conversion.
    pub(crate) fn with_hyper(self, hyper: &str) -> Self {
        match self {
            Error::UnknownRole { role, .. } => Error::UnknownRole { hyper: hyper.to_string(), role },
            other => other,
        }
    }
}
