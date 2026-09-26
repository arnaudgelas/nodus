//! `nodus-py`: the Python module `nodus` (T-094), a thin PyO3 layer over the `nodus`
//! facade. Depends on `nodus` only -- no `nodus-core`, no `graphblas`.
//!
//! Python-facing conventions:
//! - Vertex and edge ids are Python `int`s (the packed `gen << 40 | slot` raw id).
//! - Property values map `None`/`bool`/`int`/`float`/`str`/`bytes` to the engine's
//!   `Null`/`Bool`/`I64`/`F64`/`String`/`Bytes`; an engine `Timestamp` reads back as `int`
//!   (milliseconds since the Unix epoch) and cannot be written from Python in this pass.
//! - Directions are `"out"` (forward) / `"in"` (reverse); `max_hops=None` is unbounded.
//! - `Database.write()` is a context manager: commit on normal exit, abort on exception.
//! - The query builder ([`Query`]) is immutable: each method returns a new `Query` carrying an
//!   owned `nodus::QuerySpec`; terminals (`vertices()`, `rows()`, `count()`, `plan()`) run it
//!   through the facade, which replays it through the same typed builder Rust callers use, so
//!   `plan()` is the engine's own IR.
//! - [`CsrMatrix`] exposes `indptr`/`indices` as read-only NumPy `uint64` arrays whose memory
//!   is the engine's (see `nodus::CsrView` for when that is zero-copy and when a merge ran).

use std::collections::BTreeMap;

use numpy::ndarray::ArrayView1;
use numpy::{PyArray1, PyArrayMethods};
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyKeyError, PyOSError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyTuple};

use nodus::{
    ComembershipForm, CompactionPolicy, Direction, EdgeId, Error, MaxHops, QuerySpec, QueryStep, RelationKind, Value,
    VertexId,
};

create_exception!(nodus, NodusError, PyException, "Base class of every nodus error.");
create_exception!(nodus, StaleIdError, NodusError, "An id whose entity has been removed.");
create_exception!(nodus, WriterBusyError, NodusError, "Another write transaction is open.");
create_exception!(nodus, CardinalityGuardError, NodusError, "Matrix co-membership refused (estimate over budget).");
create_exception!(nodus, HifError, NodusError, "A HIF document failed staged validation.");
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
        | Error::WrongRelationKind { .. } => PyValueError::new_err(msg),
        Error::CardinalityGuardExceeded { .. } => CardinalityGuardError::new_err(msg),
        Error::WriterBusy => WriterBusyError::new_err(msg),
        Error::TransactionFinished => PyRuntimeError::new_err(msg),
        Error::Io(_) => PyOSError::new_err(msg),
        Error::Checkpoint(_) | Error::Internal(_) => NodusError::new_err(msg),
        Error::Hif { .. } => HifError::new_err(msg),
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
            "unsupported property value {}: expected None, bool, int, float, str or bytes",
            obj.get_type().name()?
        )))
    }
}

fn value_to_py<'py>(py: Python<'py>, v: Option<Value>) -> PyResult<Bound<'py, PyAny>> {
    Ok(match v {
        None | Some(Value::Null) => py.None().into_bound(py),
        Some(Value::Bool(b)) => b.into_pyobject(py)?.to_owned().into_any(),
        Some(Value::I64(i)) | Some(Value::Timestamp(i)) => i.into_pyobject(py)?.into_any(),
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
        })
    }

    /// Set the compaction policy: `set_policy("every_commit")` or
    /// `set_policy("size_tiered", fanout=4, min_levels=2)`.
    #[pyo3(signature = (name, fanout=None, min_levels=None))]
    fn set_policy(&self, name: &str, fanout: Option<u64>, min_levels: Option<usize>) -> PyResult<()> {
        fork_guard()?;
        let policy = match name {
            "every_commit" => CompactionPolicy::EveryCommit,
            "size_tiered" => {
                let (f, m) = (fanout.unwrap_or(4), min_levels.unwrap_or(2));
                if f < 1 || m < 2 {
                    return Err(PyValueError::new_err("size_tiered needs fanout >= 1 and min_levels >= 2"));
                }
                CompactionPolicy::size_tiered(f, m)
            }
            other => return Err(PyValueError::new_err(format!("unknown policy {other:?}"))),
        };
        self.inner.set_policy(policy);
        Ok(())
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

fn rows_to_py<'py>(py: Python<'py>, rows: &[nodus::Row]) -> PyResult<Bound<'py, PyList>> {
    let list = PyList::empty(py);
    for r in rows {
        let d = PyDict::new(py);
        d.set_item("vertex", r.vertex.to_raw())?;
        for (name, v) in &r.values {
            d.set_item(name, value_to_py(py, v.clone())?)?;
        }
        list.append(d)?;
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

/// The `nodus` Python module.
#[pymodule(name = "nodus")]
fn nodus_py(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add_class::<PyDatabase>()?;
    m.add_class::<PyWriteTxn>()?;
    m.add_class::<PySnapshot>()?;
    m.add_class::<PyQuery>()?;
    m.add_class::<PyHyperEdgeQuery>()?;
    m.add_class::<PyCsrMatrix>()?;
    m.add_class::<PyPredicate>()?;
    m.add_function(wrap_pyfunction!(eq, m)?)?;
    m.add_function(wrap_pyfunction!(ne, m)?)?;
    m.add_function(wrap_pyfunction!(is_null, m)?)?;
    m.add_function(wrap_pyfunction!(is_not_null, m)?)?;
    m.add_function(wrap_pyfunction!(import_hif, m)?)?;
    m.add("NodusError", py.get_type::<NodusError>())?;
    m.add("StaleIdError", py.get_type::<StaleIdError>())?;
    m.add("WriterBusyError", py.get_type::<WriterBusyError>())?;
    m.add("CardinalityGuardError", py.get_type::<CardinalityGuardError>())?;
    m.add("HifError", py.get_type::<HifError>())?;
    m.add("ForkUnsafeError", py.get_type::<ForkUnsafeError>())?;
    m.add("LABEL_COLUMN_PREFIX", nodus::LABEL_COLUMN_PREFIX)?;
    m.add("HIF_ID_COLUMN", nodus::hif::HIF_ID_COLUMN)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
