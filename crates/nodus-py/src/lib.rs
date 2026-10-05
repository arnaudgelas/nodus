//! `nodus-py`: the Python module `nodus` (T-094), a thin PyO3 layer over the `nodus`
//! facade. Depends on `nodus` only -- no `nodus-core`, no `graphblas`.
//!
//! Python-facing conventions:
//! - Vertex and edge ids are Python `int`s (the packed `gen << 40 | slot` raw id).
//! - Property values map `None`/`bool`/`int`/`float`/`str`/`bytes` to the engine's
//!   `Null`/`Bool`/`I64`/`F64`/`String`/`Bytes`, plus `Timestamp` (milliseconds since the
//!   Unix epoch), which both reads back and writes as a `nodus.Timestamp` -- `int` already
//!   means `Value::I64`, so the instant type needs a wrapper to be expressible at all.
//! - Directions are `"out"` (forward) / `"in"` (reverse); `max_hops=None` is unbounded.
//! - `Database.write()` is a context manager: commit on normal exit, abort on exception.
//! - The query builder (`Query`) is immutable: each method returns a new `Query` carrying an
//!   owned `nodus::QuerySpec`; terminals (`vertices()`, `rows()`, `count()`, `plan()`) run it
//!   through the facade, which replays it through the same typed builder Rust callers use, so
//!   `plan()` is the engine's own IR.
//! - `CsrMatrix` exposes `indptr`/`indices` as read-only NumPy `uint64` arrays whose memory
//!   is the engine's (see `nodus::CsrView` for when that is zero-copy and when a merge ran).
//! - Analytics (`LiveView`, and the one-shot methods on `Snapshot`) return **dicts of
//!   NumPy arrays**: a `vertices`/`hyperedges` `uint64` array in slot order plus one array
//!   per result column (`uint64` for levels/degrees/components, `float64` for ranks and
//!   coefficients). Unlike `CsrMatrix`, these arrays are **copies**: the kernels return owned
//!   Rust `Vec<(id, value)>` pairs, so the values are unzipped into fresh NumPy buffers --
//!   there is no engine memory to alias. A result is O(live vertices) so the copy is the same
//!   order as the kernel's own output.
//! - Import/export (T-091): `import_matrix_market` / `export_matrix_market`, `import_csv` /
//!   `export_csv`, `import_hif` / `export_hif`. Every reader validates in stages and raises
//!   `FormatError` (or `HifError`) with the offending line number; nothing is written to the
//!   database unless validation passed.

// pyo3's `#[pyclass(from_py_object)]` expansion calls `.clone()` on `PyTimestamp`, which is `Copy`;
// the lint fires at the attribute and cannot be allowed on the item.
#![allow(clippy::clone_on_copy)]

use std::collections::BTreeMap;

use numpy::ndarray::ArrayView1;
use numpy::{PyArray1, PyArrayMethods};
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyKeyError, PyOSError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyTuple};

use nodus::{
    ComembershipForm, CompactionPolicy, Direction, DurableOptions, SlotReusePolicy, EdgeId, Error, JoinKind, JoinSpec, MaxHops, QuerySpec, QueryStep, RelationKind, Value,
    VertexId,
};

create_exception!(nodus, NodusError, PyException, "Base class of every nodus error.");
create_exception!(nodus, StaleIdError, NodusError, "An id whose entity has been removed.");
create_exception!(nodus, WriterBusyError, NodusError, "Another write transaction is open.");
create_exception!(nodus, CardinalityGuardError, NodusError, "Matrix co-membership refused (estimate over budget).");
create_exception!(nodus, HifError, NodusError, "A HIF document failed staged validation.");
create_exception!(nodus, FormatError, NodusError, "An interchange file failed staged validation (MatrixMarket/CSV).");
create_exception!(nodus, NegativeCycleError, NodusError, "A negative-weight cycle is reachable from the shortest-path source.");
create_exception!(nodus, ViewError, NodusError, "An analytics kernel was given the wrong view, or an id not in it.");
create_exception!(
    nodus,
    NeedsReopenError,
    NodusError,
    "A durable database failed after a commit became durable; reads work, writes are refused. Reopen it."
);
create_exception!(nodus, GqlError, NodusError, "A GQL query failed to parse, bind, or is outside the supported subset.");
create_exception!(
    nodus,
    ForkUnsafeError,
    NodusError,
    "The engine was used in a process that inherited it across fork()."
);

// ---------------------------------------------------------------------------
// S-01: fork() safety.
//
// SuiteSparse:GraphBLAS 10.5.1 does not support being *used* after `fork()`.
// Its own `GxB_atfork_child` (vendor/GraphBLAS/Source/atfork/) replaces every
// arena's malloc with a function that returns NULL and wipes the OpenMP locks,
// precisely so that a child which touches GraphBLAS gets `GrB_OUT_OF_MEMORY`
// rather than deadlocking on a lock held by a thread that does not exist in the
// child. `GxB_atfork_prepare`/`GxB_atfork_parent` are both no-ops in 10.5.1.
//
// A `fork()` from a process with OpenMP worker threads running (the default
// wheel build, D-03) is undefined behaviour in any case: only async-signal-safe
// calls are legal between `fork()` and `exec()`, and `malloc` is not one.
//
// nodus therefore **refuses** to be used in a forked child rather than risking
// it. The mechanism is `ENGINE_PID`: the pid in which a `Database` was first
// constructed. Any engine entry point called from a different pid raises
// `ForkUnsafeError` with the actionable fix (the `spawn` start method).
//
// Two deliberate narrowings, both so the guard refuses only what is actually
// dubious:
//
// - It keys on *opening the engine*, not on importing the module. A parent that
//   merely `import nodus` and then forks workers (the gunicorn/uvicorn
//   `preload_app` shape) has initialised no GraphBLAS arena and started no
//   OpenMP thread, so its children may open databases of their own -- each one
//   then records its own pid and is unencumbered thereafter.
// - `NODUS_ALLOW_FORK=1` disables it entirely. This is an escape hatch, not a
//   supported mode: see docs/design/07 §3 for what was and was not measured.
//   Honest note: on macOS arm64 (libomp 23.1.2, GraphBLAS 10.5.1) this lane
//   could *not* provoke a failure -- every fork scenario tried, including
//   forking with OpenMP worker threads still spinning and then doing heavy
//   engine work in the child, completed cleanly. The guard rests on the
//   library's own documented position, not on a crash observed here, and Linux
//   (`libgomp`, `fork` as the default start method) was not tested at all.
// ---------------------------------------------------------------------------

/// The pid in which the engine was first entered (a `Database` constructed), or
/// 0 if it has not been. It is this pid, not the importing pid, that the guard
/// compares against: a process that only *imported* `nodus` has initialised no
/// GraphBLAS arena and started no OpenMP thread, so its forked children are
/// free to open databases of their own -- and a child that legitimately does so
/// records its own pid here rather than tripping on its parent's.
static ENGINE_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Record that this process has entered the engine (first writer wins).
#[inline]
fn mark_engine_touched() {
    ENGINE_PID.store(std::process::id(), std::sync::atomic::Ordering::Relaxed);
}

/// Refuse to enter the engine from a process that inherited it across `fork()`.
#[inline]
fn fork_guard() -> PyResult<()> {
    let owner = ENGINE_PID.load(std::sync::atomic::Ordering::Relaxed);
    let current = std::process::id();
    if owner != 0 && owner != current && env_allow_fork().is_none() {
        return Err(ForkUnsafeError::new_err(format!(
            "the nodus engine was opened in process {owner} and is being used in process {current}, \
             which inherited it across fork(). The embedded SuiteSparse:GraphBLAS library is \
             not fork-safe: its own at-fork child handler disables allocation, so engine calls \
             in a forked child fail or hang. Fix: use the 'spawn' start method \
             (multiprocessing.set_start_method('spawn', force=True), or \
             multiprocessing.get_context('spawn'), or \
             concurrent.futures.ProcessPoolExecutor(mp_context=...)), and open the database in \
             each worker rather than inheriting it. On macOS 'spawn' is already the default; \
             on Linux it is not. Set NODUS_ALLOW_FORK=1 to disable this check (unsupported)."
        )));
    }
    Ok(())
}

/// `Some(())` when `NODUS_ALLOW_FORK` is set to something truthy.
fn env_allow_fork() -> Option<()> {
    match std::env::var("NODUS_ALLOW_FORK").ok()?.trim() {
        "1" | "on" | "true" | "yes" => Some(()),
        _ => None,
    }
}

fn to_py_err(e: Error) -> PyErr {
    let msg = e.to_string();
    match e {
        Error::StaleId(_) => StaleIdError::new_err(msg),
        Error::UnknownName(_) | Error::UnknownRole { .. } => PyKeyError::new_err(msg),
        Error::NameAlreadyExists(_)
        | Error::InvalidRoles(_)
        | Error::UngatheredColumn(_)
        | Error::InvalidWeight(_)
        | Error::WrongRelationKind { .. } => PyValueError::new_err(msg),
        Error::NegativeCycle => NegativeCycleError::new_err(msg),
        Error::CardinalityGuardExceeded { .. } => CardinalityGuardError::new_err(msg),
        Error::WriterBusy => WriterBusyError::new_err(msg),
        Error::ForkUnsafe { .. } => ForkUnsafeError::new_err(msg),
        Error::TransactionFinished => PyRuntimeError::new_err(msg),
        Error::Io(_) => PyOSError::new_err(msg),
        Error::NeedsReopen(_) => NeedsReopenError::new_err(msg),
        Error::Checkpoint(_) | Error::Internal(_) | Error::Recovery(_) | Error::ReadOnly => NodusError::new_err(msg),
        Error::Hif { .. } => HifError::new_err(msg),
        Error::Format { .. } => FormatError::new_err(msg),
        Error::NotInView { .. } | Error::ViewNotSquare => ViewError::new_err(msg),
    }
}

trait IntoPy2<T> {
    fn py(self) -> PyResult<T>;
}

impl<T> IntoPy2<T> for nodus::Result<T> {
    fn py(self) -> PyResult<T> {
        self.map_err(to_py_err)
    }
}

fn vid(raw: u64) -> VertexId {
    VertexId::from_raw(raw)
}

fn eid(raw: u64) -> EdgeId {
    EdgeId::from_raw(raw)
}

fn vids(raws: &[u64]) -> Vec<VertexId> {
    raws.iter().map(|&r| vid(r)).collect()
}

fn raws(ids: &[VertexId]) -> Vec<u64> {
    ids.iter().map(|v| v.to_raw()).collect()
}

fn value_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    if obj.is_none() {
        Ok(Value::Null)
    } else if let Ok(b) = obj.cast::<pyo3::types::PyBool>() {
        Ok(Value::Bool(b.is_true()))
    } else if let Ok(t) = obj.extract::<PyTimestamp>() {
        // Before the `i64` branch: `Timestamp.__index__` would otherwise make `extract::<i64>`
        // succeed and silently demote the instant to a plain integer.
        Ok(Value::Timestamp(t.millis))
    } else if let Ok(i) = obj.extract::<i64>() {
        Ok(Value::I64(i))
    } else if let Ok(f) = obj.extract::<f64>() {
        Ok(Value::F64(f))
    } else if let Ok(s) = obj.extract::<String>() {
        Ok(Value::String(s))
    } else if let Ok(b) = obj.cast::<PyBytes>() {
        Ok(Value::Bytes(b.as_bytes().to_vec()))
    } else {
        Err(PyTypeError::new_err(format!(
            "unsupported property value {}: expected None, bool, int, float, str, bytes or Timestamp",
            obj.get_type().name()?
        )))
    }
}

fn value_to_py<'py>(py: Python<'py>, v: Option<Value>) -> PyResult<Bound<'py, PyAny>> {
    Ok(match v {
        None | Some(Value::Null) => py.None().into_bound(py),
        Some(Value::Bool(b)) => b.into_pyobject(py)?.to_owned().into_any(),
        Some(Value::I64(i)) => i.into_pyobject(py)?.into_any(),
        Some(Value::Timestamp(ms)) => PyTimestamp { millis: ms }.into_pyobject(py)?.into_any(),
        Some(Value::F64(f)) => f.into_pyobject(py)?.into_any(),
        Some(Value::String(s)) => s.into_pyobject(py)?.into_any(),
        Some(Value::Bytes(b)) => PyBytes::new(py, &b).into_any(),
    })
}

fn parse_direction(s: &str) -> PyResult<Direction> {
    match s {
        "out" | "forward" => Ok(Direction::Forward),
        "in" | "reverse" => Ok(Direction::Reverse),
        other => Err(PyValueError::new_err(format!("direction must be 'out' or 'in', got {other:?}"))),
    }
}

fn parse_max_hops(max: Option<usize>) -> MaxHops {
    match max {
        Some(n) => MaxHops::Bounded(n),
        None => MaxHops::Unbounded,
    }
}

fn kind_name(k: RelationKind) -> &'static str {
    match k {
        RelationKind::Structural => "structural",
        RelationKind::Identified => "identified",
        RelationKind::Hyper => "hyper",
    }
}

/// An engine `Value::Timestamp`: milliseconds since the Unix epoch, distinguishable from a
/// plain `int` so a property can be written back as the instant type it was read as.
///
/// Python has no builtin that maps onto the engine's `Timestamp` -- `int` already means
/// `Value::I64` and `datetime` carries a timezone the engine does not store -- so this is a
/// thin wrapper rather than a conversion. `Timestamp(ms)` or `nodus.timestamp(ms)` builds
/// one; `set_property`, `eq` and `ne` accept it; `get_property` and `gather` return one for a
/// `Value::Timestamp` column. `int(ts)` is the millisecond value.
#[pyclass(name = "Timestamp", frozen, from_py_object)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PyTimestamp {
    millis: i64,
}

#[pymethods]
impl PyTimestamp {
    #[new]
    fn new(millis: i64) -> Self {
        PyTimestamp { millis }
    }

    /// Milliseconds since the Unix epoch.
    #[getter]
    fn millis(&self) -> i64 {
        self.millis
    }

    fn __int__(&self) -> i64 {
        self.millis
    }

    fn __index__(&self) -> i64 {
        self.millis
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(t) = other.extract::<PyTimestamp>() {
            return t.millis == self.millis;
        }
        false
    }

    fn __hash__(&self) -> i64 {
        self.millis
    }

    fn __repr__(&self) -> String {
        format!("Timestamp({})", self.millis)
    }
}

/// `Timestamp(millis)`, as a free function for symmetry with `eq`/`ne`.
#[pyfunction]
fn timestamp(millis: i64) -> PyTimestamp {
    PyTimestamp { millis }
}

/// The `Bool` column name the facade stores `label` in (`@label:<label>`).
#[pyfunction]
fn label_column(label: &str) -> String {
    nodus::label_column(label)
}

/// A mask-filter / label-scan predicate. Build with `eq`, `ne`, `is_null`, `is_not_null`.
#[pyclass(name = "Predicate", frozen, skip_from_py_object)]
#[derive(Clone)]
struct PyPredicate {
    inner: nodus::Predicate,
}

#[pymethods]
impl PyPredicate {
    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// `column == value`.
#[pyfunction]
fn eq(value: &Bound<'_, PyAny>) -> PyResult<PyPredicate> {
    Ok(PyPredicate { inner: nodus::Predicate::Eq(value_from_py(value)?) })
}

/// `column != value` (null never matches).
#[pyfunction]
fn ne(value: &Bound<'_, PyAny>) -> PyResult<PyPredicate> {
    Ok(PyPredicate { inner: nodus::Predicate::Ne(value_from_py(value)?) })
}

/// The column has no value.
#[pyfunction]
fn is_null() -> PyPredicate {
    PyPredicate { inner: nodus::Predicate::IsNull }
}

/// The column has a value.
#[pyfunction]
fn is_not_null() -> PyPredicate {
    PyPredicate { inner: nodus::Predicate::IsNotNull }
}

fn parse_policy(name: &str, fanout: Option<u64>, min_levels: Option<usize>) -> PyResult<CompactionPolicy> {
    Ok(match name {
        "every_commit" => CompactionPolicy::EveryCommit,
        "size_tiered" => {
            let (f, m) = (fanout.unwrap_or(4), min_levels.unwrap_or(2));
            if f < 1 || m < 2 {
                return Err(PyValueError::new_err("size_tiered needs fanout >= 1 and min_levels >= 2"));
            }
            CompactionPolicy::size_tiered(f, m)
        }
        "deferred" => {
            let m = min_levels.unwrap_or(8);
            if m < 2 {
                return Err(PyValueError::new_err("deferred needs min_levels (the max level count) >= 2"));
            }
            CompactionPolicy::deferred(m)
        }
        other => return Err(PyValueError::new_err(format!("unknown policy {other:?}"))),
    })
}

fn gql_to_py_err(e: nodus_gql::GqlError) -> PyErr {
    match e {
        nodus_gql::GqlError::Engine(e) => to_py_err(e),
        other => GqlError::new_err(other.to_string()),
    }
}

/// Run GQL `text` against `snap`; every result shape becomes a list of dicts.
fn run_gql<'py>(py: Python<'py>, snap: &nodus::Snapshot, text: &str) -> PyResult<Bound<'py, PyList>> {
    use nodus_gql::{Cell, Output};
    let out = nodus_gql::execute(snap, text).map_err(gql_to_py_err)?;
    let list = PyList::empty(py);
    match out {
        Output::Vertices(vs) => {
            for v in vs {
                let d = PyDict::new(py);
                d.set_item("vertex", v.to_raw())?;
                list.append(d)?;
            }
        }
        Output::Rows { rows, .. } => return rows_to_py(py, &rows),
        Output::Count(n) => {
            let d = PyDict::new(py);
            d.set_item("count", n)?;
            list.append(d)?;
        }
        Output::Edges(es) => {
            for e in es {
                let d = PyDict::new(py);
                d.set_item("edge", e.to_raw())?;
                list.append(d)?;
            }
        }
        Output::VertexSets(sets) => {
            let d = PyDict::new(py);
            for (name, vs) in sets {
                d.set_item(name, raws(&vs))?;
            }
            list.append(d)?;
        }
        Output::Table { columns, rows } => {
            for row in rows {
                let d = PyDict::new(py);
                for (name, cell) in columns.iter().zip(row) {
                    match cell {
                        Cell::Vertex(v) => d.set_item(name, v.to_raw())?,
                        Cell::Edge(e) => d.set_item(name, e.to_raw())?,
                        Cell::Value(v) => d.set_item(name, value_to_py(py, Some(v))?)?,
                        Cell::Null => d.set_item(name, py.None())?,
                        other => return Err(GqlError::new_err(format!("unsupported GQL cell: {other:?}"))),
                    }
                }
                list.append(d)?;
            }
        }
        other => return Err(GqlError::new_err(format!("unsupported GQL result shape: {other:?}"))),
    }
    Ok(list)
}

/// An embedded hypergraph database. `Database()` is in-memory; `Database.load(path)` opens a
/// checkpoint directory; `save(path)` writes one.
#[pyclass(name = "Database")]
struct PyDatabase {
    inner: nodus::Database,
}

#[pymethods]
impl PyDatabase {
    #[new]
    fn new() -> PyResult<Self> {
        fork_guard()?;
        mark_engine_touched();
        Ok(PyDatabase { inner: nodus::Database::open_in_memory() })
    }

    /// Load the current checkpoint under `path` (an empty database if there is none).
    #[staticmethod]
    fn load(path: &str) -> PyResult<Self> {
        fork_guard()?;
        mark_engine_touched();
        Ok(PyDatabase { inner: nodus::Database::load(path).py()? })
    }

    /// Write the current snapshot as a new checkpoint under `path`; returns its sequence number.
    fn save(&self, path: &str) -> PyResult<u64> {
        fork_guard()?;
        self.inner.save(path).py()
    }

    /// The current snapshot (immutable, O(1)).
    fn snapshot(&self) -> PyResult<PySnapshot> {
        fork_guard()?;
        Ok(PySnapshot { inner: self.inner.snapshot() })
    }

    /// Begin a write transaction; raises `WriterBusyError` if one is already open. Use as a
    /// context manager: `with db.write() as txn: ...`.
    fn write(&self) -> PyResult<PyWriteTxn> {
        fork_guard()?;
        Ok(PyWriteTxn { inner: Some(self.inner.try_write().py()?) })
    }

    /// The compaction policy: `"every_commit"` or `("size_tiered", fanout, min_levels)`.
    #[getter]
    fn policy<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(match self.inner.policy() {
            CompactionPolicy::EveryCommit => "every_commit".into_pyobject(py)?.into_any(),
            CompactionPolicy::SizeTiered { fanout, min_levels } => {
                ("size_tiered", fanout, min_levels).into_pyobject(py)?.into_any()
            }
            CompactionPolicy::Deferred { max_levels } => ("deferred", max_levels).into_pyobject(py)?.into_any(),
        })
    }

    /// Set the compaction policy: `set_policy("every_commit")`,
    /// `set_policy("size_tiered", fanout=4, min_levels=2)` or `set_policy("deferred", min_levels=8)`.
    #[pyo3(signature = (name, fanout=None, min_levels=None))]
    fn set_policy(&self, name: &str, fanout: Option<u64>, min_levels: Option<usize>) -> PyResult<()> {
        fork_guard()?;
        self.inner.set_policy(parse_policy(name, fanout, min_levels)?);
        Ok(())
    }

    /// Open (creating if needed) a **durable** database in the directory `path`: loads the
    /// latest checkpoint, replays the write-ahead log, and makes every later commit durable
    /// before it is published. One opener per directory (a second `open` raises `OSError`).
    /// Optional keywords tune `DurableOptions`; `drain_wait_ms` is in milliseconds.
    #[staticmethod]
    #[pyo3(signature = (path, segment_size_bytes=None, log_bound_percent=None, min_log_bound_bytes=None, recovery_memory_limit=None, drain_wait_ms=None))]
    fn open(
        path: &str,
        segment_size_bytes: Option<u64>,
        log_bound_percent: Option<u64>,
        min_log_bound_bytes: Option<u64>,
        recovery_memory_limit: Option<u64>,
        drain_wait_ms: Option<u64>,
    ) -> PyResult<Self> {
        fork_guard()?;
        mark_engine_touched();
        let mut opts = DurableOptions::default();
        if let Some(v) = segment_size_bytes {
            opts.segment_size_bytes = v;
        }
        if let Some(v) = log_bound_percent {
            opts.log_bound_percent = v;
        }
        if let Some(v) = min_log_bound_bytes {
            opts.min_log_bound_bytes = v;
        }
        if let Some(v) = recovery_memory_limit {
            opts.recovery_memory_limit = v;
        }
        if let Some(v) = drain_wait_ms {
            opts.drain_wait = std::time::Duration::from_millis(v);
        }
        Ok(PyDatabase { inner: nodus::Database::open_with(path, opts).py()? })
    }

    /// `True` for a database created by `Database.open`.
    #[getter]
    fn is_durable(&self) -> PyResult<bool> {
        fork_guard()?;
        Ok(self.inner.is_durable())
    }

    /// `None`, or the reason string once the database is in the `NeedsReopenError` state
    /// (reads still work on the last published snapshot; every write is refused).
    #[getter]
    fn needs_reopen(&self) -> PyResult<Option<String>> {
        fork_guard()?;
        Ok(self.inner.needs_reopen())
    }

    /// Bytes of write-ahead log on disk (`None` for an in-memory database).
    #[getter]
    fn wal_bytes(&self) -> PyResult<Option<u64>> {
        fork_guard()?;
        Ok(self.inner.wal_bytes())
    }

    /// Checkpoint a durable database now (saves the snapshot and discards the log); returns the
    /// checkpoint sequence number. Raises `NodusError` on an in-memory database.
    fn checkpoint(&self) -> PyResult<u64> {
        fork_guard()?;
        self.inner.checkpoint().py()
    }

    /// One compaction pass off the commit path with `policy` (same arguments as `set_policy`;
    /// default `"every_commit"`, i.e. full compaction). Returns a report dict.
    #[pyo3(signature = (name="every_commit", fanout=None, min_levels=None))]
    fn compact_with<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        fanout: Option<u64>,
        min_levels: Option<usize>,
    ) -> PyResult<Bound<'py, PyDict>> {
        fork_guard()?;
        let policy = parse_policy(name, fanout, min_levels)?;
        let r = self.inner.compact_with(policy).py()?;
        let d = PyDict::new(py);
        d.set_item("merges_planned", r.merges_planned)?;
        d.set_item("merges_applied", r.merges_applied)?;
        d.set_item("merges_stale", r.merges_stale)?;
        d.set_item("levels_before", r.levels_before)?;
        d.set_item("levels_after", r.levels_after)?;
        d.set_item("plan_micros", r.plan_micros)?;
        d.set_item("apply_micros", r.apply_micros)?;
        Ok(d)
    }

    /// Full compaction of every relation (`compact_with("every_commit")`).
    fn compact<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        self.compact_with(py, "every_commit", None, None)
    }

    /// The slot-reuse policy: `"immediate"` (default) or `"epoch_retired"`.
    #[getter]
    fn slot_reuse(&self) -> PyResult<&'static str> {
        fork_guard()?;
        Ok(match self.inner.slot_reuse() {
            SlotReusePolicy::Immediate => "immediate",
            SlotReusePolicy::EpochRetired => "epoch_retired",
        })
    }

    /// Set the slot-reuse policy for subsequent commits: `"immediate"` or `"epoch_retired"`.
    fn set_slot_reuse(&self, name: &str) -> PyResult<()> {
        fork_guard()?;
        let p = match name {
            "immediate" => SlotReusePolicy::Immediate,
            "epoch_retired" => SlotReusePolicy::EpochRetired,
            other => return Err(PyValueError::new_err(format!("unknown slot-reuse policy {other:?}"))),
        };
        self.inner.set_slot_reuse(p);
        Ok(())
    }

    /// Number of distinct published snapshots still alive (1 = no reader pins an older one).
    #[getter]
    fn live_snapshots(&self) -> PyResult<usize> {
        fork_guard()?;
        Ok(self.inner.live_snapshots())
    }

    /// Run a GQL query against the current snapshot; see `Snapshot.query`.
    fn query<'py>(&self, py: Python<'py>, text: &str) -> PyResult<Bound<'py, PyList>> {
        fork_guard()?;
        run_gql(py, &self.inner.snapshot(), text)
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// A write transaction. Every method mirrors `nodus::WriteTxn`.
#[pyclass(name = "WriteTxn")]
struct PyWriteTxn {
    inner: Option<nodus::WriteTxn>,
}

impl PyWriteTxn {
    fn t(&mut self) -> PyResult<&mut nodus::WriteTxn> {
        fork_guard()?;
        self.inner.as_mut().ok_or_else(|| PyRuntimeError::new_err("transaction already committed or aborted"))
    }

    fn t_ref(&self) -> PyResult<&nodus::WriteTxn> {
        fork_guard()?;
        self.inner.as_ref().ok_or_else(|| PyRuntimeError::new_err("transaction already committed or aborted"))
    }
}

#[pymethods]
impl PyWriteTxn {
    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (exc_type, _exc, _tb))]
    fn __exit__(&mut self, exc_type: Option<&Bound<'_, PyAny>>, _exc: Option<&Bound<'_, PyAny>>, _tb: Option<&Bound<'_, PyAny>>) -> PyResult<bool> {
        if exc_type.is_none() {
            if let Some(t) = self.inner.take() {
                t.commit().py()?;
            }
        } else {
            self.inner.take();
        }
        Ok(false)
    }

    /// Publish the transaction.
    fn commit(&mut self) -> PyResult<()> {
        let t = self.inner.take().ok_or_else(|| PyRuntimeError::new_err("transaction already committed or aborted"))?;
        t.commit().py().map(|_| ())
    }

    /// Discard the transaction.
    fn abort(&mut self) {
        self.inner.take();
    }

    fn declare_relation(&mut self, name: &str) -> PyResult<()> {
        self.t()?.declare_relation(name).py()
    }

    fn declare_identified_relation(&mut self, name: &str) -> PyResult<()> {
        self.t()?.declare_identified_relation(name).py()
    }

    fn declare_hyper_relation(&mut self, name: &str, roles: Vec<String>) -> PyResult<()> {
        let refs: Vec<&str> = roles.iter().map(String::as_str).collect();
        self.t()?.declare_hyper_relation(name, &refs).py()
    }

    fn declare_column(&mut self, name: &str) -> PyResult<()> {
        self.t()?.declare_column(name).py()
    }

    fn relation_kind(&self, name: &str) -> PyResult<Option<&'static str>> {
        Ok(self.t_ref()?.relation_kind(name).map(kind_name))
    }

    fn add_vertex(&mut self) -> PyResult<u64> {
        Ok(self.t()?.add_vertex().py()?.to_raw())
    }

    fn remove_vertex(&mut self, v: u64) -> PyResult<()> {
        self.t()?.remove_vertex(vid(v)).py()
    }

    fn contains_vertex(&self, v: u64) -> PyResult<bool> {
        Ok(self.t_ref()?.contains_vertex(vid(v)))
    }

    fn set_label(&mut self, v: u64, label: &str) -> PyResult<()> {
        self.t()?.set_label(vid(v), label).py()
    }

    fn remove_label(&mut self, v: u64, label: &str) -> PyResult<()> {
        self.t()?.remove_label(vid(v), label).py()
    }

    fn has_label(&self, v: u64, label: &str) -> PyResult<bool> {
        self.t_ref()?.has_label(vid(v), label).py()
    }

    fn set_property(&mut self, v: u64, column: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let val = value_from_py(value)?;
        self.t()?.set_property(vid(v), column, val).py()
    }

    fn get_property<'py>(&self, py: Python<'py>, v: u64, column: &str) -> PyResult<Bound<'py, PyAny>> {
        value_to_py(py, self.t_ref()?.get_property(vid(v), column).py()?)
    }

    fn add_edge(&mut self, relation: &str, s: u64, t: u64) -> PyResult<bool> {
        self.t()?.add_edge(relation, vid(s), vid(t)).py()
    }

    /// T-025 bulk load: add every `(src, dst)` pair to structural relation `relation` in one
    /// pass (resolved, sorted, deduplicated, one capacity growth). Returns how many pairs
    /// were not already present. Same storage path as `add_edge` -- the commit still builds
    /// one new level.
    fn add_edges_batch(&mut self, relation: &str, edges: Vec<(u64, u64)>) -> PyResult<usize> {
        let pairs: Vec<(VertexId, VertexId)> = edges.iter().map(|&(s, t)| (vid(s), vid(t))).collect();
        self.t()?.add_edges_batch(relation, &pairs).py()
    }

    /// T-025 bulk load: create one hyperedge per entry of `hyperedges`, each a
    /// `{role: [vertex, ...]}` dict as `add_hyperedge` takes. Returns the new ids in order.
    fn add_hyperedges_batch(&mut self, hyper: &str, hyperedges: Vec<Bound<'_, PyDict>>) -> PyResult<Vec<u64>> {
        // Own every role name and member list first, then hand out the borrowed slices the
        // facade wants (they must outlive the call).
        let mut owned: Vec<Vec<(String, Vec<VertexId>)>> = Vec::with_capacity(hyperedges.len());
        for d in &hyperedges {
            let mut groups = Vec::new();
            for (k, v) in d.iter() {
                let role: String = k.extract()?;
                let members: Vec<u64> = v.extract()?;
                groups.push((role, vids(&members)));
            }
            owned.push(groups);
        }
        let per_edge: Vec<Vec<(&str, &[VertexId])>> = owned
            .iter()
            .map(|g| g.iter().map(|(r, m)| (r.as_str(), m.as_slice())).collect())
            .collect();
        let refs: Vec<&[(&str, &[VertexId])]> = per_edge.iter().map(|g| g.as_slice()).collect();
        let ids = self.t()?.add_hyperedges_batch(hyper, &refs).py()?;
        Ok(ids.iter().map(|e| e.to_raw()).collect())
    }

    fn remove_edge(&mut self, relation: &str, s: u64, t: u64) -> PyResult<bool> {
        self.t()?.remove_edge(relation, vid(s), vid(t)).py()
    }

    fn add_identified_edge(&mut self, relation: &str, s: u64, t: u64) -> PyResult<u64> {
        Ok(self.t()?.add_identified_edge(relation, vid(s), vid(t)).py()?.to_raw())
    }

    fn remove_identified_edge(&mut self, relation: &str, s: u64, t: u64, edge: u64) -> PyResult<bool> {
        self.t()?.remove_identified_edge(relation, vid(s), vid(t), eid(edge)).py()
    }

    fn has_edge(&self, relation: &str, s: u64, t: u64) -> PyResult<bool> {
        self.t_ref()?.has_edge(relation, vid(s), vid(t)).py()
    }

    /// `add_hyperedge("meeting", {"organizer": [a], "attendee": [b, c]})` -> hyperedge id.
    fn add_hyperedge(&mut self, hyper: &str, members: &Bound<'_, PyDict>) -> PyResult<u64> {
        let mut groups: Vec<(String, Vec<VertexId>)> = Vec::new();
        for (k, v) in members.iter() {
            let role: String = k.extract()?;
            let ids: Vec<u64> = v.extract()?;
            groups.push((role, vids(&ids)));
        }
        let refs: Vec<(&str, &[VertexId])> = groups.iter().map(|(r, v)| (r.as_str(), v.as_slice())).collect();
        Ok(self.t()?.add_hyperedge(hyper, &refs).py()?.to_raw())
    }

    fn add_member(&mut self, hyper: &str, e: u64, role: &str, v: u64) -> PyResult<bool> {
        self.t()?.add_member(hyper, eid(e), role, vid(v)).py()
    }

    fn remove_member(&mut self, hyper: &str, e: u64, role: &str, v: u64) -> PyResult<bool> {
        self.t()?.remove_member(hyper, eid(e), role, vid(v)).py()
    }

    fn remove_hyperedge(&mut self, hyper: &str, e: u64) -> PyResult<()> {
        self.t()?.remove_hyperedge(hyper, eid(e)).py()
    }

    fn members(&self, hyper: &str, e: u64, role: &str) -> PyResult<Vec<u64>> {
        Ok(raws(&self.t_ref()?.members(hyper, eid(e), role).py()?))
    }
}

/// An immutable snapshot. Every method mirrors `nodus::Snapshot`.
#[pyclass(name = "Snapshot", skip_from_py_object)]
#[derive(Clone)]
struct PySnapshot {
    inner: nodus::Snapshot,
}

#[pymethods]
impl PySnapshot {
    /// Run a GQL query (`MATCH ... RETURN ...`, see `nodus-gql`) and return a list of dicts:
    /// `RETURN x` -> `{"vertex": id}`; `x.col` / several columns -> `{"vertex": id, col: value}`;
    /// `COUNT(x)` -> `[{"count": n}]`; a hyperedge variable -> `{"edge": id}`; several vertex
    /// variables -> one dict `{var: [ids]}`. Raises `GqlError` for syntax, binding or
    /// unsupported-subset failures, and the usual engine exceptions otherwise.
    fn query<'py>(&self, py: Python<'py>, text: &str) -> PyResult<Bound<'py, PyList>> {
        fork_guard()?;
        run_gql(py, &self.inner, text)
    }

    #[getter]
    fn epoch(&self) -> u64 {
        self.inner.epoch()
    }

    fn relation_kind(&self, name: &str) -> Option<&'static str> {
        self.inner.relation_kind(name).map(kind_name)
    }

    /// `[(name, kind), ...]` for every binary relation.
    fn relations(&self) -> Vec<(String, &'static str)> {
        self.inner.relations().into_iter().map(|(n, k)| (n, kind_name(k))).collect()
    }

    fn hyper_relations(&self) -> Vec<String> {
        self.inner.hyper_relations()
    }

    fn roles(&self, hyper: &str) -> PyResult<Vec<String>> {
        self.inner.roles(hyper).py()
    }

    fn columns(&self) -> Vec<String> {
        self.inner.columns()
    }

    fn labels(&self) -> Vec<String> {
        self.inner.labels()
    }

    fn vertex_count(&self) -> usize {
        self.inner.vertex_count()
    }

    fn vertices(&self) -> Vec<u64> {
        raws(&self.inner.vertices())
    }

    fn contains_vertex(&self, v: u64) -> bool {
        self.inner.contains_vertex(vid(v))
    }

    /// The matrix row/column index of vertex `v`.
    fn slot_of(&self, v: u64) -> PyResult<u64> {
        self.inner.slot_of(vid(v)).py()
    }

    fn vertex_at_slot(&self, index: u64) -> Option<u64> {
        self.inner.vertex_at_slot(index).map(|v| v.to_raw())
    }

    /// The incidence-matrix column index of hyperedge `e`.
    fn hyperedge_slot_of(&self, e: u64) -> PyResult<u64> {
        self.inner.hyperedge_slot_of(eid(e)).py()
    }

    /// The `EdgeId` at hyperedge slot `index`, or `None` if the slot is free. The inverse of
    /// `hyperedge_slot_of`.
    fn hyperedge_at_slot(&self, index: u64) -> Option<u64> {
        self.inner.hyperedge_at_slot(index).map(|e| e.to_raw())
    }

    fn has_label(&self, v: u64, label: &str) -> PyResult<bool> {
        self.inner.has_label(vid(v), label).py()
    }

    fn labels_of(&self, v: u64) -> PyResult<Vec<String>> {
        fork_guard()?;
        self.inner.labels_of(vid(v)).py()
    }

    fn get_property<'py>(&self, py: Python<'py>, v: u64, column: &str) -> PyResult<Bound<'py, PyAny>> {
        fork_guard()?;
        value_to_py(py, self.inner.get_property(vid(v), column).py()?)
    }

    fn neighbours_out(&self, relation: &str, v: u64) -> PyResult<Vec<u64>> {
        fork_guard()?;
        Ok(raws(&self.inner.neighbours_out(relation, vid(v)).py()?))
    }

    fn neighbours_in(&self, relation: &str, v: u64) -> PyResult<Vec<u64>> {
        fork_guard()?;
        Ok(raws(&self.inner.neighbours_in(relation, vid(v)).py()?))
    }

    fn degree_out(&self, relation: &str, v: u64) -> PyResult<u64> {
        fork_guard()?;
        self.inner.degree_out(relation, vid(v)).py()
    }

    fn degree_in(&self, relation: &str, v: u64) -> PyResult<u64> {
        fork_guard()?;
        self.inner.degree_in(relation, vid(v)).py()
    }

    fn has_edge(&self, relation: &str, s: u64, t: u64) -> PyResult<bool> {
        fork_guard()?;
        self.inner.has_edge(relation, vid(s), vid(t)).py()
    }

    fn edges_between(&self, relation: &str, s: u64, t: u64) -> PyResult<Vec<u64>> {
        fork_guard()?;
        Ok(self.inner.edges_between(relation, vid(s), vid(t)).py()?.iter().map(|e| e.to_raw()).collect())
    }

    fn incident(&self, hyper: &str, v: u64, role: &str) -> PyResult<Vec<u64>> {
        fork_guard()?;
        Ok(self.inner.incident(hyper, vid(v), role).py()?.iter().map(|e| e.to_raw()).collect())
    }

    fn members(&self, hyper: &str, e: u64, role: &str) -> PyResult<Vec<u64>> {
        fork_guard()?;
        Ok(raws(&self.inner.members(hyper, eid(e), role).py()?))
    }

    fn is_member(&self, hyper: &str, e: u64, role: &str, v: u64) -> PyResult<bool> {
        fork_guard()?;
        self.inner.is_member(hyper, eid(e), role, vid(v)).py()
    }

    /// `reach(["knows"], [a], min_hops=1, max_hops=2, direction="out")`.
    #[pyo3(signature = (relations, sources, min_hops=1, max_hops=None, direction="out"))]
    fn reach(&self, relations: Vec<String>, sources: Vec<u64>, min_hops: usize, max_hops: Option<usize>, direction: &str) -> PyResult<Vec<u64>> {
        fork_guard()?;
        let refs: Vec<&str> = relations.iter().map(String::as_str).collect();
        Ok(raws(&self.inner.reach(&refs, vids(&sources), min_hops, parse_max_hops(max_hops), parse_direction(direction)?).py()?))
    }

    /// `gather([a, b], ["name", "age"])` -> `[{"vertex": a, "name": ..., "age": ...}, ...]`.
    fn gather<'py>(&self, py: Python<'py>, ids: Vec<u64>, columns: Vec<String>) -> PyResult<Bound<'py, PyList>> {
        fork_guard()?;
        let refs: Vec<&str> = columns.iter().map(String::as_str).collect();
        rows_to_py(py, &self.inner.gather(vids(&ids), &refs).py()?)
    }

    /// Start a query from explicit vertices.
    #[pyo3(name = "from_vertices")]
    fn query_from_vertices(&self, ids: Vec<u64>) -> PyQuery {
        PyQuery { snapshot: self.inner.clone(), spec: QuerySpec::from_vertices(vids(&ids)) }
    }

    /// Start a query from every vertex whose `column` matches `predicate`.
    fn label_scan(&self, column: &str, predicate: &PyPredicate) -> PyQuery {
        PyQuery { snapshot: self.inner.clone(), spec: QuerySpec::label_scan(column, predicate.inner.clone()) }
    }

    /// Start a query from every vertex carrying `label`.
    fn with_label(&self, label: &str) -> PyQuery {
        PyQuery {
            snapshot: self.inner.clone(),
            spec: QuerySpec::label_scan(&nodus::label_column(label), nodus::Predicate::Eq(Value::Bool(true))),
        }
    }

    /// Hyperedges of type `hyper` where `v` plays `role` (chain `.and_role`/`.or_role`).
    fn hyperedges_where(&self, hyper: &str, role: &str, v: u64) -> PyHyperEdgeQuery {
        PyHyperEdgeQuery {
            snapshot: self.inner.clone(),
            hyper: hyper.to_string(),
            ops: vec![RoleStep::From(role.to_string(), vid(v))],
        }
    }

    /// CSR view of a binary relation's adjacency matrix.
    /// An owned `LiveView` of binary relation `relation`, for the analytics kernels.
    fn live_view(&self, relation: &str) -> PyResult<PyLiveView> {
        Ok(PyLiveView { inner: self.inner.live_view(relation).py()? })
    }

    /// An owned `LiveView` of hyper-relation `hyper` over the union of `roles`.
    fn hyper_live_view(&self, hyper: &str, roles: Vec<String>) -> PyResult<PyLiveView> {
        let refs: Vec<&str> = roles.iter().map(String::as_str).collect();
        Ok(PyLiveView { inner: self.inner.hyper_live_view(hyper, &refs).py()? })
    }

    /// One-shot BFS over `relation` (builds a view, runs, drops it).
    fn bfs<'py>(&self, py: Python<'py>, relation: &str, source: u64) -> PyResult<Bound<'py, PyDict>> {
        self.live_view(relation)?.bfs(py, source)
    }

    /// One-shot connected components over `relation`.
    fn connected_components<'py>(&self, py: Python<'py>, relation: &str) -> PyResult<Bound<'py, PyDict>> {
        self.live_view(relation)?.connected_components(py)
    }

    /// One-shot PageRank over `relation`.
    #[pyo3(signature = (relation, damping=0.85, tolerance=1e-6, max_iterations=100))]
    fn pagerank<'py>(
        &self,
        py: Python<'py>,
        relation: &str,
        damping: f64,
        tolerance: f64,
        max_iterations: u32,
    ) -> PyResult<Bound<'py, PyDict>> {
        self.live_view(relation)?.pagerank(py, damping, tolerance, max_iterations)
    }

    /// One-shot weighted single-source shortest paths over `relation`. Edge weights come from
    /// the numeric (`int`/`float`) vertex property `column`: edge `u -> v` weighs the value at
    /// `v` (`side="target"`, default) or at `u` (`side="source"`); edges whose endpoint has no
    /// value are dropped. Negative weights are allowed. Returns `{"vertices", "distance",
    /// "rounds"}` for every vertex reachable from `source` (unreachable ones are absent);
    /// raises `NegativeCycleError` if a negative cycle is reachable and `ValueError` for a
    /// non-numeric column.
    #[pyo3(signature = (relation, column, source, side="target"))]
    fn sssp<'py>(&self, py: Python<'py>, relation: &str, column: &str, source: u64, side: &str) -> PyResult<Bound<'py, PyDict>> {
        let side = match side {
            "target" => nodus::WeightSide::Target,
            "source" => nodus::WeightSide::Source,
            other => return Err(PyValueError::new_err(format!("side must be 'target' or 'source', got {other:?}"))),
        };
        let r = self.inner.sssp(relation, column, side, vid(source)).py()?;
        let (ids, dist) = pairs_f64(py, &r.distance);
        let d = PyDict::new(py);
        d.set_item("vertices", ids)?;
        d.set_item("distance", dist)?;
        d.set_item("rounds", r.rounds)?;
        Ok(d)
    }

    /// One-shot triangle count over `relation`.
    fn triangle_count(&self, relation: &str) -> PyResult<u64> {
        self.live_view(relation)?.triangle_count()
    }

    /// One-shot degree statistics over `relation`.
    fn degree_stats<'py>(&self, py: Python<'py>, relation: &str) -> PyResult<Bound<'py, PyDict>> {
        self.live_view(relation)?.degree_stats(py)
    }

    /// One-shot hyperdegree over `hyper`'s `roles`.
    fn hyperdegree<'py>(&self, py: Python<'py>, hyper: &str, roles: Vec<String>) -> PyResult<Bound<'py, PyDict>> {
        self.hyper_live_view(hyper, roles)?.hyperdegree(py)
    }

    /// One-shot s-components over `hyper`'s `roles`. See `LiveView.s_components`.
    #[pyo3(signature = (hyper, roles, s=1, side="vertices", budget=None))]
    fn s_components<'py>(
        &self,
        py: Python<'py>,
        hyper: &str,
        roles: Vec<String>,
        s: u64,
        side: &str,
        budget: Option<u64>,
    ) -> PyResult<Bound<'py, PyDict>> {
        self.hyper_live_view(hyper, roles)?.s_components(py, s, side, budget)
    }

    /// One-shot hypergraph clustering coefficients over `hyper`'s `roles`.
    #[pyo3(signature = (hyper, roles, budget=None))]
    fn hyper_clustering<'py>(
        &self,
        py: Python<'py>,
        hyper: &str,
        roles: Vec<String>,
        budget: Option<u64>,
    ) -> PyResult<Bound<'py, PyDict>> {
        self.hyper_live_view(hyper, roles)?.hyper_clustering(py, budget)
    }

    fn csr(&self, relation: &str) -> PyResult<PyCsrMatrix> {
        fork_guard()?;
        Ok(PyCsrMatrix { inner: self.inner.csr(relation).py()? })
    }

    /// CSR view of the incidence matrix of `role` in hyper-relation `hyper`.
    fn incidence_csr(&self, hyper: &str, role: &str) -> PyResult<PyCsrMatrix> {
        fork_guard()?;
        Ok(PyCsrMatrix { inner: self.inner.incidence_csr(hyper, role).py()? })
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

fn row_to_py<'py>(py: Python<'py>, r: &nodus::Row) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("vertex", r.vertex.to_raw())?;
    for (name, v) in &r.values {
        d.set_item(name, value_to_py(py, v.clone())?)?;
    }
    Ok(d)
}

fn rows_to_py<'py>(py: Python<'py>, rows: &[nodus::Row]) -> PyResult<Bound<'py, PyList>> {
    let list = PyList::empty(py);
    for r in rows {
        list.append(row_to_py(py, r)?)?;
    }
    Ok(list)
}

/// The D-27 builder, owned form. Immutable: every step returns a new `Query`.
#[pyclass(name = "Query", skip_from_py_object)]
#[derive(Clone)]
struct PyQuery {
    snapshot: nodus::Snapshot,
    spec: QuerySpec,
}

impl PyQuery {
    fn with(&self, step: QueryStep) -> Self {
        PyQuery { snapshot: self.snapshot.clone(), spec: self.spec.clone().push(step) }
    }

    fn run(&self) -> PyResult<nodus::QueryResult> {
        fork_guard()?;
        self.snapshot.execute(&self.spec).py()
    }
}

#[pymethods]
impl PyQuery {
    #[pyo3(signature = (relation, direction="out"))]
    fn expand(&self, relation: &str, direction: &str) -> PyResult<Self> {
        Ok(self.with(QueryStep::Expand { relation: relation.to_string(), dir: parse_direction(direction)? }))
    }

    #[pyo3(signature = (relations, min_hops=1, max_hops=None, direction="out"))]
    fn reach(&self, relations: Vec<String>, min_hops: usize, max_hops: Option<usize>, direction: &str) -> PyResult<Self> {
        Ok(self.with(QueryStep::Reach { relations, min: min_hops, max: parse_max_hops(max_hops), dir: parse_direction(direction)? }))
    }

    fn hyper_expand(&self, hyper: &str, from_role: &str, to_role: &str) -> Self {
        self.with(QueryStep::HyperExpand {
            hyper: hyper.to_string(),
            from_role: from_role.to_string(),
            to_role: to_role.to_string(),
        })
    }

    /// `form` is `"frontier"` (default) or `"matrix"` (guarded; `budget` defaults to 10**8).
    #[pyo3(signature = (hyper, role_a, role_b, form="frontier", budget=None))]
    fn comembership(&self, hyper: &str, role_a: &str, role_b: &str, form: &str, budget: Option<u64>) -> PyResult<Self> {
        let form = match form {
            "frontier" => ComembershipForm::Frontier,
            "matrix" => ComembershipForm::Matrix { budget: budget.unwrap_or(ComembershipForm::DEFAULT_BUDGET) },
            other => return Err(PyValueError::new_err(format!("form must be 'frontier' or 'matrix', got {other:?}"))),
        };
        Ok(self.with(QueryStep::Comembership {
            hyper: hyper.to_string(),
            role_a: role_a.to_string(),
            role_b: role_b.to_string(),
            form,
        }))
    }

    fn filter_mask(&self, column: &str, predicate: &PyPredicate) -> Self {
        self.with(QueryStep::FilterMask { column: column.to_string(), predicate: predicate.inner.clone() })
    }

    fn intersect(&self, other: &PyQuery) -> Self {
        self.with(QueryStep::Intersect { other: Box::new(other.spec.clone()) })
    }

    fn union(&self, other: &PyQuery) -> Self {
        self.with(QueryStep::Union { other: Box::new(other.spec.clone()) })
    }

    fn gather(&self, columns: Vec<String>) -> Self {
        self.with(QueryStep::Gather { columns })
    }

    fn project(&self, columns: Vec<String>) -> Self {
        self.with(QueryStep::Project { columns })
    }

    fn limit(&self, n: usize) -> Self {
        self.with(QueryStep::Limit { n })
    }

    fn collect(&self) -> Self {
        self.with(QueryStep::Collect)
    }

    /// Hash join with `right` on `self.left_key == right.right_key`; both sides must end in
    /// a `gather`. `kind` is `"inner"` (default), `"left"`, `"right"` or `"full"`. Returns a
    /// `Join` (a terminal): `rows()` is `[{"left": row | None, "right": row | None}]`, a
    /// `None` side meaning that side was padded. Replays through the facade's
    /// `RowQuery::join`.
    #[pyo3(signature = (right, left_key, right_key, kind="inner"))]
    fn join(&self, right: &PyQuery, left_key: &str, right_key: &str, kind: &str) -> PyResult<PyJoin> {
        let kind = match kind {
            "inner" => JoinKind::Inner,
            "left" => JoinKind::Left,
            "right" => JoinKind::Right,
            "full" => JoinKind::Full,
            other => {
                return Err(PyValueError::new_err(format!("kind must be 'inner', 'left', 'right' or 'full', got {other:?}")))
            }
        };
        Ok(PyJoin {
            snapshot: self.snapshot.clone(),
            spec: JoinSpec {
                left: self.spec.clone(),
                right: right.spec.clone(),
                left_key: left_key.to_string(),
                right_key: right_key.to_string(),
                kind,
            },
        })
    }

    /// Run and return the vertex set (sorted ids).
    fn vertices(&self) -> PyResult<Vec<u64>> {
        Ok(raws(&self.run()?.vertices))
    }

    /// Run and return rows (`[{"vertex": id, col: value, ...}]`); requires a `gather`.
    fn rows<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let res = self.run()?;
        match res.rows {
            Some(rows) => rows_to_py(py, &rows),
            None => Err(PyValueError::new_err("rows() needs a gather() step; use vertices() for a vertex set")),
        }
    }

    /// Run and return the cardinality.
    fn count(&self) -> PyResult<usize> {
        Ok(self.run()?.count())
    }

    /// Run and return the engine's recorded plan, one `PlanOp` per step (Rust `Debug` text).
    fn plan(&self) -> PyResult<Vec<String>> {
        Ok(self.run()?.plan.iter().map(|op| format!("{op:?}")).collect())
    }

    /// Run and render the plan in D-28's executor-phase view.
    fn explain(&self) -> PyResult<String> {
        Ok(nodus::explain(&self.run()?.plan))
    }

    fn __repr__(&self) -> String {
        format!("Query({:?})", self.spec)
    }
}

/// An owned join of two row-valued queries (`Query.join`). Terminals run it.
#[pyclass(name = "Join", skip_from_py_object)]
#[derive(Clone)]
struct PyJoin {
    snapshot: nodus::Snapshot,
    spec: JoinSpec,
}

impl PyJoin {
    fn run(&self) -> PyResult<nodus::JoinedRows> {
        fork_guard()?;
        self.snapshot.execute_join(&self.spec).py()
    }
}

#[pymethods]
impl PyJoin {
    /// `[{"left": row | None, "right": row | None}]` in the engine's canonical order.
    fn rows<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let res = self.run()?;
        let list = PyList::empty(py);
        for jr in res.rows() {
            let d = PyDict::new(py);
            d.set_item("left", jr.left.as_ref().map(|r| row_to_py(py, r)).transpose()?)?;
            d.set_item("right", jr.right.as_ref().map(|r| row_to_py(py, r)).transpose()?)?;
            list.append(d)?;
        }
        Ok(list)
    }

    fn count(&self) -> PyResult<usize> {
        Ok(self.run()?.count())
    }

    /// The left input's columns (what a padded left row is all-`None` over).
    fn left_columns(&self) -> PyResult<Vec<String>> {
        Ok(self.run()?.left_columns().to_vec())
    }

    fn right_columns(&self) -> PyResult<Vec<String>> {
        Ok(self.run()?.right_columns().to_vec())
    }

    fn __repr__(&self) -> String {
        format!("Join({:?})", self.spec)
    }
}

#[derive(Clone)]
enum RoleStep {
    From(String, VertexId),
    And(String, VertexId),
    Or(String, VertexId),
}

/// D-27 §5 role intersection, owned form.
#[pyclass(name = "HyperEdgeQuery", skip_from_py_object)]
#[derive(Clone)]
struct PyHyperEdgeQuery {
    snapshot: nodus::Snapshot,
    hyper: String,
    ops: Vec<RoleStep>,
}

impl PyHyperEdgeQuery {
    fn run(&self) -> PyResult<nodus::HyperEdgeQuery<'_>> {
        fork_guard()?;
        let mut it = self.ops.iter();
        let Some(RoleStep::From(role, v)) = it.next() else {
            return Err(PyRuntimeError::new_err("empty hyperedge query"));
        };
        let mut q = self.snapshot.hyperedges_where(&self.hyper, role, *v).py()?;
        for op in it {
            q = match op {
                RoleStep::And(role, v) => q.and_role(role, *v).py()?,
                RoleStep::Or(role, v) => q.or_role(role, *v).py()?,
                RoleStep::From(..) => unreachable!("From only at position 0"),
            };
        }
        Ok(q)
    }

    fn with(&self, op: RoleStep) -> Self {
        let mut ops = self.ops.clone();
        ops.push(op);
        PyHyperEdgeQuery { snapshot: self.snapshot.clone(), hyper: self.hyper.clone(), ops }
    }
}

#[pymethods]
impl PyHyperEdgeQuery {
    fn and_role(&self, role: &str, v: u64) -> Self {
        self.with(RoleStep::And(role.to_string(), vid(v)))
    }

    fn or_role(&self, role: &str, v: u64) -> Self {
        self.with(RoleStep::Or(role.to_string(), vid(v)))
    }

    fn edges(&self) -> PyResult<Vec<u64>> {
        Ok(self.run()?.edges().iter().map(|e| e.to_raw()).collect())
    }

    fn members(&self, role: &str) -> PyResult<Vec<u64>> {
        Ok(raws(&self.run()?.members(role).py()?))
    }

    fn count(&self) -> PyResult<usize> {
        Ok(self.run()?.count())
    }

    fn plan(&self) -> PyResult<Vec<String>> {
        Ok(self.run()?.plan().iter().map(|op| format!("{op:?}")).collect())
    }
}


// ---------------------------------------------------------------------------------------
// Analytics (section 34): a `LiveView` and the kernels, results as NumPy arrays.
// ---------------------------------------------------------------------------------------

/// Unzip `(id, value)` pairs into two owned NumPy arrays. These are copies of the kernel's
/// own output (see the module doc comment): there is no engine buffer behind them.
fn pairs_u64<'py>(py: Python<'py>, pairs: &[(VertexId, u64)]) -> (Bound<'py, PyArray1<u64>>, Bound<'py, PyArray1<u64>>) {
    let ids: Vec<u64> = pairs.iter().map(|&(v, _)| v.to_raw()).collect();
    let vals: Vec<u64> = pairs.iter().map(|&(_, x)| x).collect();
    (PyArray1::from_vec(py, ids), PyArray1::from_vec(py, vals))
}

fn pairs_f64<'py>(py: Python<'py>, pairs: &[(VertexId, f64)]) -> (Bound<'py, PyArray1<u64>>, Bound<'py, PyArray1<f64>>) {
    let ids: Vec<u64> = pairs.iter().map(|&(v, _)| v.to_raw()).collect();
    let vals: Vec<f64> = pairs.iter().map(|&(_, x)| x).collect();
    (PyArray1::from_vec(py, ids), PyArray1::from_vec(py, vals))
}

fn summary_dict<'py>(py: Python<'py>, s: &nodus::DegreeSummary) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("min", s.min)?;
    d.set_item("max", s.max)?;
    d.set_item("mean", s.mean)?;
    d.set_item("histogram", PyArray1::from_slice(py, &s.histogram))?;
    Ok(d)
}

/// An owned copy of one relation's live structure. Build it once with
/// `Snapshot.live_view(relation)` / `Snapshot.hyper_live_view(hyper, roles)` and run as many
/// kernels on it as you like -- building the view is the expensive part. A view holds no
/// snapshot and pins no epoch; it is a point-in-time copy and does not see later commits.
/// `unsendable`: a view owns a GraphBLAS `GrB_Matrix`, which is `Send` but not `Sync`, so the
/// object is pinned to the thread that built it (PyO3 raises if another thread touches it).
/// Build one view per thread if you want parallel kernels.
#[pyclass(name = "LiveView", unsendable)]
struct PyLiveView {
    inner: nodus::LiveView,
}

#[pymethods]
impl PyLiveView {
    /// The relation (or hyper-relation) the view was induced from.
    #[getter]
    fn relation_name(&self) -> &str {
        self.inner.relation_name()
    }

    /// `True` for a binary-relation view, `False` for a hyper-relation incidence view.
    #[getter]
    fn is_square(&self) -> bool {
        self.inner.is_square()
    }

    /// Number of live vertices (the view's row dimension).
    #[getter]
    fn vertex_count(&self) -> usize {
        self.inner.vertex_count()
    }

    /// Columns: live vertices for a binary view, incident hyperedges for a hyper view.
    #[getter]
    fn column_count(&self) -> usize {
        self.inner.column_count()
    }

    /// Stored entries (edges, or incidences).
    #[getter]
    fn nnz(&self) -> u64 {
        self.inner.nnz()
    }

    /// The snapshot epoch the view was induced from.
    #[getter]
    fn epoch(&self) -> u64 {
        self.inner.epoch()
    }

    /// Vertex ids in slot order -- the order every per-vertex result array is in.
    fn vertices<'py>(&self, py: Python<'py>) -> Bound<'py, PyArray1<u64>> {
        PyArray1::from_vec(py, self.inner.vertices().iter().map(|v| v.to_raw()).collect())
    }

    /// Hyperedge ids in slot order (empty for a binary view).
    fn hyperedges<'py>(&self, py: Python<'py>) -> Bound<'py, PyArray1<u64>> {
        PyArray1::from_vec(py, self.inner.hyperedges().iter().map(|e| e.to_raw()).collect())
    }

    /// Breadth-first search from `source`. Returns
    /// `{"vertices", "level", "parent_of", "parent"}`: `vertices`/`level` cover every reached
    /// vertex, `parent_of`/`parent` every reached vertex except the source.
    fn bfs<'py>(&self, py: Python<'py>, source: u64) -> PyResult<Bound<'py, PyDict>> {
        let r = self.inner.bfs(vid(source)).py()?;
        let d = PyDict::new(py);
        let (ids, lv) = pairs_u64(py, &r.level);
        d.set_item("vertices", ids)?;
        d.set_item("level", lv)?;
        let pids: Vec<u64> = r.parent.iter().map(|&(v, _)| v.to_raw()).collect();
        let pars: Vec<u64> = r.parent.iter().map(|&(_, p)| p.to_raw()).collect();
        d.set_item("parent_of", PyArray1::from_vec(py, pids))?;
        d.set_item("parent", PyArray1::from_vec(py, pars))?;
        Ok(d)
    }

    /// Connected components (the view treated as undirected). Returns
    /// `{"vertices", "component"}`, the component being the smallest-slot vertex id in it.
    fn connected_components<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let r = self.inner.connected_components().py()?;
        let ids: Vec<u64> = r.iter().map(|&(v, _)| v.to_raw()).collect();
        let labels: Vec<u64> = r.iter().map(|&(_, l)| l.to_raw()).collect();
        let d = PyDict::new(py);
        d.set_item("vertices", PyArray1::from_vec(py, ids))?;
        d.set_item("component", PyArray1::from_vec(py, labels))?;
        Ok(d)
    }

    /// PageRank. Returns `{"vertices", "rank", "iterations", "last_delta"}`; `rank` is
    /// `float64` and sums to 1.
    #[pyo3(signature = (damping=0.85, tolerance=1e-6, max_iterations=100))]
    fn pagerank<'py>(
        &self,
        py: Python<'py>,
        damping: f64,
        tolerance: f64,
        max_iterations: u32,
    ) -> PyResult<Bound<'py, PyDict>> {
        let opts = nodus::PageRankOptions { damping, tolerance, max_iterations };
        let r = self.inner.pagerank(opts).py()?;
        let (ids, ranks) = pairs_f64(py, &r.ranks);
        let d = PyDict::new(py);
        d.set_item("vertices", ids)?;
        d.set_item("rank", ranks)?;
        d.set_item("iterations", r.iterations)?;
        d.set_item("last_delta", r.last_delta)?;
        Ok(d)
    }

    /// Unordered vertex triples that are pairwise adjacent.
    fn triangle_count(&self) -> PyResult<u64> {
        self.inner.triangle_count().py()
    }

    /// Out/in degree per vertex plus summaries. Returns
    /// `{"vertices", "out_degree", "in_degree", "out", "in"}`.
    fn degree_stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let r = self.inner.degree_stats().py()?;
        let (ids, out) = pairs_u64(py, &r.out_degree);
        let (_, inn) = pairs_u64(py, &r.in_degree);
        let d = PyDict::new(py);
        d.set_item("vertices", ids)?;
        d.set_item("out_degree", out)?;
        d.set_item("in_degree", inn)?;
        d.set_item("out", summary_dict(py, &r.out)?)?;
        d.set_item("in", summary_dict(py, &r.in_)?)?;
        Ok(d)
    }

    /// Hyperdegree per vertex and size per hyperedge (hyper views only). Returns
    /// `{"vertices", "vertex_degree", "hyperedges", "edge_size", "vertex", "edge"}`.
    fn hyperdegree<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let r = self.inner.hyperdegree().py()?;
        let (vids_, vdeg) = pairs_u64(py, &r.vertex_degree);
        let eids: Vec<u64> = r.edge_size.iter().map(|&(e, _)| e.to_raw()).collect();
        let esz: Vec<u64> = r.edge_size.iter().map(|&(_, n)| n).collect();
        let d = PyDict::new(py);
        d.set_item("vertices", vids_)?;
        d.set_item("vertex_degree", vdeg)?;
        d.set_item("hyperedges", PyArray1::from_vec(py, eids))?;
        d.set_item("edge_size", PyArray1::from_vec(py, esz))?;
        d.set_item("vertex", summary_dict(py, &r.vertex)?)?;
        d.set_item("edge", summary_dict(py, &r.edge)?)?;
        Ok(d)
    }

    /// s-connected components (hyper views only). `side` is `"vertices"` or `"hyperedges"`.
    /// Returns `{"side", "ids", "component"}`.
    #[pyo3(signature = (s=1, side="vertices", budget=None))]
    fn s_components<'py>(&self, py: Python<'py>, s: u64, side: &str, budget: Option<u64>) -> PyResult<Bound<'py, PyDict>> {
        let side_enum = match side {
            "vertices" => nodus::Side::Vertices,
            "hyperedges" => nodus::Side::Hyperedges,
            other => return Err(PyValueError::new_err(format!("side must be 'vertices' or 'hyperedges', got {other:?}"))),
        };
        let r = self
            .inner
            .s_components(s, side_enum, budget.unwrap_or(nodus::analytics::DEFAULT_BUDGET))
            .py()?;
        let (ids, labels): (Vec<u64>, Vec<u64>) = match &r {
            nodus::SComponents::Vertices(v) => (v.iter().map(|&(a, _)| a.to_raw()).collect(), v.iter().map(|&(_, b)| b.to_raw()).collect()),
            nodus::SComponents::Hyperedges(e) => (e.iter().map(|&(a, _)| a.to_raw()).collect(), e.iter().map(|&(_, b)| b.to_raw()).collect()),
        };
        let d = PyDict::new(py);
        d.set_item("side", side)?;
        d.set_item("ids", PyArray1::from_vec(py, ids))?;
        d.set_item("component", PyArray1::from_vec(py, labels))?;
        d.set_item("component_count", r.component_count())?;
        Ok(d)
    }

    /// 2-section clustering coefficient per vertex (hyper views only). Returns
    /// `{"vertices", "coefficient", "mean_over_eligible"}`.
    #[pyo3(signature = (budget=None))]
    fn hyper_clustering<'py>(&self, py: Python<'py>, budget: Option<u64>) -> PyResult<Bound<'py, PyDict>> {
        let r = self.inner.hyper_clustering(budget.unwrap_or(nodus::analytics::DEFAULT_BUDGET)).py()?;
        let (ids, coef) = pairs_f64(py, &r.coefficient);
        let d = PyDict::new(py);
        d.set_item("vertices", ids)?;
        d.set_item("coefficient", coef)?;
        d.set_item("mean_over_eligible", r.mean_over_eligible)?;
        Ok(d)
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// A CSR matrix over engine memory. `indptr`/`indices` are read-only `uint64` NumPy arrays
/// whose base object is this `CsrMatrix`; `zero_copy` says whether they alias the engine's
/// published arrays (one tombstone-free level) or a merged copy (several levels).
#[pyclass(name = "CsrMatrix")]
struct PyCsrMatrix {
    inner: nodus::CsrView,
}

/// Wrap `slice` (memory owned, directly or indirectly, by `owner`) as a read-only NumPy array
/// without copying.
fn borrow_u64<'py>(owner: &Bound<'py, PyCsrMatrix>, slice: &[u64]) -> Bound<'py, PyArray1<u64>> {
    let view = ArrayView1::from(slice);
    // SAFETY: `slice` is borrowed from `owner.borrow().inner`, a `nodus::CsrView`, which holds
    // an `Arc` to the level (or owns the merged `Vec`) for its whole lifetime, and `CsrView`
    // exposes no mutation, so the memory is neither freed nor reallocated while `owner` -- set
    // as the NumPy array's base object -- is alive.
    let arr = unsafe { PyArray1::borrow_from_array(&view, owner.clone().into_any()) };
    // Engine memory is read-only (D-33''); refuse writes from Python space.
    drop(arr.readwrite().make_nonwriteable());
    arr
}

#[pymethods]
impl PyCsrMatrix {
    /// Row pointers (`nrows + 1`), `uint64`, read-only.
    #[getter]
    fn indptr<'py>(slf: &Bound<'py, Self>) -> Bound<'py, PyArray1<u64>> {
        let b = slf.borrow();
        borrow_u64(slf, b.inner.indptr())
    }

    /// Column indices (`nnz`), `uint64`, read-only.
    #[getter]
    fn indices<'py>(slf: &Bound<'py, Self>) -> Bound<'py, PyArray1<u64>> {
        let b = slf.borrow();
        borrow_u64(slf, b.inner.indices())
    }

    /// Per-entry raw `EdgeId`s for an identified relation; `None` for boolean matrices.
    #[getter]
    fn values<'py>(slf: &Bound<'py, Self>) -> Option<Bound<'py, PyArray1<u64>>> {
        let b = slf.borrow();
        b.inner.values().map(|v| borrow_u64(slf, v))
    }

    #[getter]
    fn shape(&self) -> (u64, u64) {
        self.inner.shape()
    }

    #[getter]
    fn nnz(&self) -> usize {
        self.inner.nnz()
    }

    #[getter]
    fn zero_copy(&self) -> bool {
        self.inner.is_zero_copy()
    }

    #[getter]
    fn level_count(&self) -> usize {
        self.inner.level_count()
    }

    /// `(indptr_ptr, indices_ptr)`: the Rust-side addresses of the two arrays, for the
    /// zero-copy proof (`indptr.__array_interface__['data'][0] == _debug_data_ptrs()[0]`).
    fn _debug_data_ptrs(&self) -> (usize, usize) {
        self.inner.data_ptrs()
    }

    /// `scipy.sparse.csr_matrix` over these arrays. `indptr`/`indices` are handed to SciPy
    /// as `int64` views of the same memory (no copy on our side); `data` is a fresh
    /// `numpy.ones(nnz, bool)` (or the edge ids for an identified relation). Whether SciPy
    /// itself keeps the buffers or casts them to `int32` is SciPy's decision -- see the
    /// binding's tests for what the installed version does.
    fn to_scipy<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let indptr = Self::indptr(slf).call_method1("view", ("int64",))?;
        let indices = Self::indices(slf).call_method1("view", ("int64",))?;
        let nnz = slf.borrow().inner.nnz();
        let data: Bound<'py, PyAny> = match Self::values(slf) {
            Some(v) => v.into_any(),
            None => py.import("numpy")?.call_method1("ones", (nnz, "bool"))?,
        };
        let shape = slf.borrow().inner.shape();
        let csr = py.import("scipy.sparse")?.getattr("csr_matrix")?;
        let args = PyTuple::new(py, [(data, indices, indptr).into_pyobject(py)?.into_any()])?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("shape", shape)?;
        csr.call(args, Some(&kwargs))
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Import a HIF JSON file as hyper-relation `hyper_relation` (default `"hif"`). Returns a
/// dict: `roles`, `vertices` (HIF node id -> vertex id), `hyperedges` (HIF edge id ->
/// hyperedge id), `incidences`, `skipped_edge_attrs`, `skipped_node_attrs`.
#[pyfunction]
#[pyo3(signature = (db, path, hyper_relation="hif"))]
fn import_hif<'py>(py: Python<'py>, db: &PyDatabase, path: &str, hyper_relation: &str) -> PyResult<Bound<'py, PyDict>> {
    fork_guard()?;
    let report = nodus::import_hif(&db.inner, path, hyper_relation).py()?;
    let d = PyDict::new(py);
    d.set_item("hyper_relation", &report.hyper_relation)?;
    d.set_item("roles", &report.roles)?;
    let vs: BTreeMap<&str, u64> = report.vertices.iter().map(|(k, v)| (k.as_str(), v.to_raw())).collect();
    d.set_item("vertices", vs)?;
    let es: BTreeMap<&str, u64> = report.hyperedges.iter().map(|(k, v)| (k.as_str(), v.to_raw())).collect();
    d.set_item("hyperedges", es)?;
    d.set_item("incidences", report.incidences)?;
    d.set_item("skipped_edge_attrs", report.skipped_edge_attrs)?;
    d.set_item("skipped_node_attrs", report.skipped_node_attrs)?;
    Ok(d)
}

/// Export hyper-relation `hyper_relation` of `snapshot` as a HIF JSON file. Returns the
/// number of incidences written.
#[pyfunction]
#[pyo3(signature = (snapshot, path, hyper_relation="hif"))]
fn export_hif(snapshot: &PySnapshot, path: &str, hyper_relation: &str) -> PyResult<usize> {
    nodus::export_hif(&snapshot.inner, hyper_relation, path).py()
}

/// Import a MatrixMarket coordinate file as structural relation `relation`. Returns a dict:
/// `relation`, `vertices` (a `uint64` NumPy array: 1-based matrix index `i` is
/// `vertices[i - 1]`), `edges`, `field`, `symmetric`, `values_ignored`.
#[pyfunction]
#[pyo3(signature = (db, path, relation="r"))]
fn import_matrix_market<'py>(py: Python<'py>, db: &PyDatabase, path: &str, relation: &str) -> PyResult<Bound<'py, PyDict>> {
    let r = nodus::import_matrix_market(&db.inner, path, relation).py()?;
    let d = PyDict::new(py);
    d.set_item("relation", &r.relation)?;
    d.set_item("vertices", PyArray1::from_vec(py, r.vertices.iter().map(|v| v.to_raw()).collect()))?;
    d.set_item("edges", r.edges)?;
    d.set_item("field", match r.field {
        nodus::Field::Pattern => "pattern",
        nodus::Field::Integer => "integer",
    })?;
    d.set_item("symmetric", r.symmetric)?;
    d.set_item("values_ignored", r.values_ignored)?;
    Ok(d)
}

/// Write binary relation `relation` of `snapshot` as a MatrixMarket coordinate file.
/// `field` is `"pattern"` or `"integer"`; `symmetric=True` writes the lower triangle and
/// raises `FormatError` if the matrix is not symmetric. Returns the entries written.
#[pyfunction]
#[pyo3(signature = (snapshot, path, relation, field="pattern", symmetric=false))]
fn export_matrix_market(snapshot: &PySnapshot, path: &str, relation: &str, field: &str, symmetric: bool) -> PyResult<usize> {
    let field = match field {
        "pattern" => nodus::Field::Pattern,
        "integer" => nodus::Field::Integer,
        other => return Err(PyValueError::new_err(format!("field must be 'pattern' or 'integer', got {other:?}"))),
    };
    nodus::export_matrix_market(&snapshot.inner, relation, path, nodus::MatrixMarketOptions { field, symmetric }).py()
}

fn csv_options(
    id_column: &str,
    src_column: &str,
    dst_column: &str,
    id_property: &str,
    types: Option<&Bound<'_, PyDict>>,
) -> PyResult<nodus::CsvOptions> {
    let mut opts = nodus::CsvOptions {
        id_column: id_column.to_string(),
        src_column: src_column.to_string(),
        dst_column: dst_column.to_string(),
        id_property: id_property.to_string(),
        types: BTreeMap::new(),
    };
    if let Some(d) = types {
        for (k, v) in d.iter() {
            let name: String = k.extract()?;
            let ty: String = v.extract()?;
            let ty = match ty.as_str() {
                "int" => nodus::CsvType::Int,
                "float" => nodus::CsvType::Float,
                "bool" => nodus::CsvType::Bool,
                "str" | "string" => nodus::CsvType::String,
                other => {
                    return Err(PyValueError::new_err(format!(
                        "type for {name:?} must be one of 'int', 'float', 'bool', 'str', got {other:?}"
                    )))
                }
            };
            opts.types.insert(name, ty);
        }
    }
    Ok(opts)
}

/// Import a vertices CSV and an edges CSV as structural relation `relation`. `types` is an
/// optional dict of column name -> `"int"`/`"float"`/`"bool"`/`"str"`; undeclared columns are
/// inferred. Returns a dict: `relation`, `vertices` (external id -> vertex id), `edges`,
/// `columns` (name -> type used), `labels`.
#[pyfunction]
#[pyo3(signature = (db, vertices_path, edges_path, relation="r", *, id_column="id", src_column="src", dst_column="dst", id_property="csv:id", types=None))]
#[allow(clippy::too_many_arguments)]
fn import_csv<'py>(
    py: Python<'py>,
    db: &PyDatabase,
    vertices_path: &str,
    edges_path: &str,
    relation: &str,
    id_column: &str,
    src_column: &str,
    dst_column: &str,
    id_property: &str,
    types: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyDict>> {
    let opts = csv_options(id_column, src_column, dst_column, id_property, types)?;
    let r = nodus::import_csv(&db.inner, vertices_path, edges_path, relation, &opts).py()?;
    let d = PyDict::new(py);
    d.set_item("relation", &r.relation)?;
    let vs: BTreeMap<&str, u64> = r.vertices.iter().map(|(k, v)| (k.as_str(), v.to_raw())).collect();
    d.set_item("vertices", vs)?;
    d.set_item("edges", r.edges)?;
    let cols: BTreeMap<&str, &str> = r
        .columns
        .iter()
        .map(|(n, t)| {
            (
                n.as_str(),
                match t {
                    nodus::CsvType::Int => "int",
                    nodus::CsvType::Float => "float",
                    nodus::CsvType::Bool => "bool",
                    nodus::CsvType::String => "str",
                },
            )
        })
        .collect();
    d.set_item("columns", cols)?;
    d.set_item("labels", &r.labels)?;
    Ok(d)
}

/// Write `snapshot`'s vertices and the edges of binary relation `relation` as two CSV files.
/// Returns `(vertices written, edges written)`.
#[pyfunction]
#[pyo3(signature = (snapshot, vertices_path, edges_path, relation, *, id_column="id", src_column="src", dst_column="dst", id_property="csv:id"))]
#[allow(clippy::too_many_arguments)]
fn export_csv(
    snapshot: &PySnapshot,
    vertices_path: &str,
    edges_path: &str,
    relation: &str,
    id_column: &str,
    src_column: &str,
    dst_column: &str,
    id_property: &str,
) -> PyResult<(usize, usize)> {
    let opts = csv_options(id_column, src_column, dst_column, id_property, None)?;
    nodus::export_csv(&snapshot.inner, relation, vertices_path, edges_path, &opts).py()
}

/// **Known finding, worked around here on purpose (see `docs/V0-SCAFFOLD-STATUS.md` section
/// 34).** Inside this extension module, the *first* GraphBLAS call in the process that needs
/// a JIT-compiled kernel fails with `GxB_JIT_ERROR`; every later one succeeds, including a
/// second call of the very same kernel. It is reproducible on macOS arm64 with the vendored
/// OpenMP build and is independent of which kernel runs first (degree statistics, connected
/// components, BFS -- whichever is first fails), of the cache path
/// (`GRAPHBLAS_CACHE_PATH` to a fresh directory changes nothing) and of whether the kernel is
/// already cached from a Rust run. The equivalent Rust test binaries do **not** reproduce it,
/// so it is specific to the JIT running inside a loaded Python extension.
///
/// The cause is in the vendored engine's JIT and the fix belongs in `crates/graphblas`
/// (a `GxB_JIT_C_CONTROL` setting, or a proper diagnosis), which another lane owns and this
/// pass must not touch. Rather than let one arbitrary caller eat a spurious engine error,
/// the module absorbs that first attempt at import time: two cheap kernels on a 2-vertex
/// throwaway database, both results discarded. This is a workaround, not a fix, and it is
/// written up as an open finding rather than left silent.
fn warm_up_jit() {
    let db = nodus::Database::open_in_memory();
    let built = (|| -> nodus::Result<nodus::LiveView> {
        let mut txn = db.write();
        txn.declare_relation("@jit-warmup")?;
        let a = txn.add_vertex()?;
        let b = txn.add_vertex()?;
        txn.add_edge("@jit-warmup", a, b)?;
        txn.commit()?;
        db.snapshot().live_view("@jit-warmup")
    })();
    if let Ok(view) = built {
        // The first of these is the one expected to fail on an affected build.
        let _ = view.connected_components();
        let _ = view.connected_components();
    }
}

/// The `nodus` Python module.
#[pymodule(name = "nodus")]
fn nodus_py(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    warm_up_jit();
    m.add_class::<PyDatabase>()?;
    m.add_class::<PyWriteTxn>()?;
    m.add_class::<PySnapshot>()?;
    m.add_class::<PyQuery>()?;
    m.add_class::<PyJoin>()?;
    m.add_class::<PyHyperEdgeQuery>()?;
    m.add_class::<PyCsrMatrix>()?;
    m.add_class::<PyLiveView>()?;
    m.add_class::<PyPredicate>()?;
    m.add_class::<PyTimestamp>()?;
    m.add_function(wrap_pyfunction!(eq, m)?)?;
    m.add_function(wrap_pyfunction!(ne, m)?)?;
    m.add_function(wrap_pyfunction!(is_null, m)?)?;
    m.add_function(wrap_pyfunction!(is_not_null, m)?)?;
    m.add_function(wrap_pyfunction!(timestamp, m)?)?;
    m.add_function(wrap_pyfunction!(label_column, m)?)?;
    m.add_function(wrap_pyfunction!(import_hif, m)?)?;
    m.add_function(wrap_pyfunction!(export_hif, m)?)?;
    m.add_function(wrap_pyfunction!(import_matrix_market, m)?)?;
    m.add_function(wrap_pyfunction!(export_matrix_market, m)?)?;
    m.add_function(wrap_pyfunction!(import_csv, m)?)?;
    m.add_function(wrap_pyfunction!(export_csv, m)?)?;
    m.add("NodusError", py.get_type::<NodusError>())?;
    m.add("StaleIdError", py.get_type::<StaleIdError>())?;
    m.add("WriterBusyError", py.get_type::<WriterBusyError>())?;
    m.add("CardinalityGuardError", py.get_type::<CardinalityGuardError>())?;
    m.add("HifError", py.get_type::<HifError>())?;
    m.add("FormatError", py.get_type::<FormatError>())?;
    m.add("ViewError", py.get_type::<ViewError>())?;
    m.add("NegativeCycleError", py.get_type::<NegativeCycleError>())?;
    m.add("ForkUnsafeError", py.get_type::<ForkUnsafeError>())?;
    m.add("NeedsReopenError", py.get_type::<NeedsReopenError>())?;
    m.add("GqlError", py.get_type::<GqlError>())?;
    m.add("LABEL_COLUMN_PREFIX", nodus::LABEL_COLUMN_PREFIX)?;
    m.add("HIF_ID_COLUMN", nodus::hif::HIF_ID_COLUMN)?;
    m.add("CSV_LABEL_COLUMN", nodus::io::csv::LABEL_COLUMN)?;
    m.add("DEFAULT_BUDGET", nodus::analytics::DEFAULT_BUDGET)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
