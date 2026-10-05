//! **Gather (T-026) and predicate masks (T-031).**
//!
//! `04-query-and-operators.md` §7's pipeline, made explicit and measurable:
//!
//! ```text
//! result pattern ──(slot list)──► ids by shift+gen ──(batched column gathers,
//!       one pass per projected property)──► typed row batches
//! ```
//!
//! ## What changed versus the row-at-a-time gather
//!
//! `Query::gather` used to walk the `HashSet<VertexId>` into a `Vec`, sort it by re-resolving
//! every id through the allocator inside the comparator (`O(n log n)` *resolutions*), then,
//! per row, re-resolve the id again and build a `Vec<(String, Option<Value>)>` — cloning the
//! column's name `String` once per row per column.
//!
//! The pipeline below instead:
//!
//! 1. keeps the result **as slot indices** and sorts *those* (`sort_unstable` over `u64`, no
//!    allocator round-trip in the comparator at all);
//! 2. converts slots to ids in one `shift+gen` pass ([`crate::frontier::ids_of`]);
//! 3. gathers **column-major**: one pass per column over the whole slot list, so the column's
//!    chunk lookup stays hot and the name is cloned once per *column*, not once per row;
//! 4. transposes into [`crate::query::Row`]s at the end (or hands back the column-major
//!    [`RowBatch`] directly, which is what a caller measuring rows/s wants).
//!
//! The row-major shape is preserved exactly: `Row::values` is still `(name, value)` in
//! gather order. `tests/gather_oracle.rs` checks the two agree row for row.
//!
//! ## Honest limit: `Column::get` is the floor
//!
//! `nodus_core::columns::Column` exposes exactly one read — `get(Slot) -> Option<Value>` —
//! which allocates a `Value` per entry and **clones the string** for an interned `String`
//! column. That allocation is inside `nodus-core` and this crate cannot see past it (chunk
//! storage, the validity bitset and the interner are all private). So the batched gather
//! below removes the *query-side* per-row overhead (id resolution, name cloning, `Vec`
//! churn) and cannot remove the per-value `Value` construction. §7 of
//! `docs/memory-model.md` and §37 of `docs/V0-SCAFFOLD-STATUS.md` report the resulting split
//! with that boundary named, rather than claiming a win that is not there.

use nodus_core::columns::{Column, Value};
use nodus_core::id::{Slot, VertexId, VertexSlotAllocator};
use nodus_core::snapshot::Snapshot;

use crate::error::{QueryError, Result};
use crate::ir::{CmpOp, Predicate};
use crate::query::Row;

/// A column-major batch of gathered property values: `columns[j]` holds one entry per
/// vertex, in `vertices` order. This is the shape T-026's pipeline actually produces; the
/// row-major [`Row`] list is a transposition of it.
#[derive(Debug, Clone, PartialEq)]
pub struct RowBatch {
    /// The vertices, ascending by slot index.
    pub vertices: Vec<VertexId>,
    /// The slot index of each vertex, in the same order (kept so a caller can gather more
    /// columns later without re-resolving).
    pub slots: Vec<u64>,
    /// Column names, in gather order.
    pub names: Vec<String>,
    /// One value vector per name, each `vertices.len()` long.
    pub columns: Vec<Vec<Option<Value>>>,
}

impl RowBatch {
    /// How many rows this batch holds.
    pub fn len(&self) -> usize {
        self.vertices.len()
    }

    /// Whether the batch is empty.
    pub fn is_empty(&self) -> bool {
        self.vertices.is_empty()
    }

    /// Transpose to the row-major [`Row`] shape the builder's public API returns.
    pub fn into_rows(self) -> Vec<Row> {
        let n = self.vertices.len();
        let mut rows: Vec<Row> = self
            .vertices
            .into_iter()
            .map(|v| Row { vertex: v, values: Vec::with_capacity(self.names.len()) })
            .collect();
        for (name, col) in self.names.into_iter().zip(self.columns) {
            debug_assert_eq!(col.len(), n);
            for (row, value) in rows.iter_mut().zip(col) {
                row.values.push((name.clone(), value));
            }
        }
        rows
    }
}

/// **T-026's gather, batched.** `slots` need not be sorted; the batch is returned in
/// ascending slot order (the determinism `Query::gather` has always promised).
///
/// Returns [`QueryError::UnknownColumn`] for a name the snapshot does not have, and
/// [`QueryError::StaleId`] for a slot that is not live — the same two failures the
/// row-at-a-time path had, in the same order (names first, then slots).
pub fn gather_batch(snapshot: &Snapshot, slots: &[u64], columns: &[&str]) -> Result<RowBatch> {
    let verts = snapshot.vertex_allocator();
    let mut cols: Vec<&Column> = Vec::with_capacity(columns.len());
    for &name in columns {
        cols.push(snapshot.column(name).ok_or_else(|| QueryError::UnknownColumn(name.to_string()))?);
    }

    let mut ordered: Vec<u64> = slots.to_vec();
    ordered.sort_unstable();

    // Every slot must still resolve, exactly as the old `verts.resolve(v)?` per row did.
    for &s in &ordered {
        if !verts.is_live_slot(s) {
            let found = verts.gens().get(s as usize).copied();
            return Err(QueryError::StaleId(nodus_core::id::StaleId {
                slot: s,
                expected_gen: found.unwrap_or(0),
                found_gen: found,
            }));
        }
    }

    let vertices = crate::frontier::ids_of(verts, &ordered);
    // Resolve each slot **once**, not once per column: `Slot` has no public constructor from
    // a raw index (by design, `id.rs`), so this round trip through the allocator is the one
    // piece of the pipeline this crate cannot make cheaper from outside `nodus-core` -- but
    // it need only be paid per row, not per (row, column).
    let resolved: Vec<Slot> = vertices.iter().map(|&v| verts.resolve(v).expect("liveness checked above")).collect();

    // Column-major: one pass per column over the whole (ascending) slot list, so the
    // column's chunk stays hot and its name is cloned once per column, not once per row.
    let mut data: Vec<Vec<Option<Value>>> = Vec::with_capacity(cols.len());
    for col in &cols {
        let mut values = Vec::with_capacity(resolved.len());
        for &s in &resolved {
            values.push(col.get(s));
        }
        data.push(values);
    }

    Ok(RowBatch {
        vertices,
        slots: ordered,
        names: columns.iter().map(|s| (*s).to_string()).collect(),
        columns: data,
    })
}

// ---------------------------------------------------------------------------
// T-031: predicate -> mask, without a per-row closure call
// ---------------------------------------------------------------------------

/// A [`Predicate`] compiled against one column, so the match loop dispatches **once**, not
/// once per row.
///
/// `Predicate::matches` is `&self`-dispatched over four variants and compares `Option<&Value>`
/// against an owned `Value` — three branches and a `Value` discriminant comparison per row,
/// with the comparison target re-read from behind a reference every time. [`CompiledPredicate`]
/// hoists all of that: the variant is matched once, the comparison target is unpacked to a
/// primitive once where the predicate is over a primitive, and the per-row body becomes a
/// single typed comparison.
///
/// **What it cannot hoist**, stated plainly: `Column::get` still builds an `Option<Value>`
/// per row (and clones the string for a `String` column) because that is the only read
/// `nodus-core` exposes. The `String` arm therefore compares `&str` against the *already
/// allocated* clone — the allocation is the cost, and it is not this crate's to remove.
#[derive(Debug, Clone)]
pub enum CompiledPredicate {
    /// `== i64`.
    EqI64(i64),
    /// `!= i64` (and not null).
    NeI64(i64),
    /// `== bool`.
    EqBool(bool),
    /// `!= bool` (and not null).
    NeBool(bool),
    /// `== f64` (bit-exact, matching `Value`'s own `PartialEq`).
    EqF64(f64),
    /// `!= f64` (and not null).
    NeF64(f64),
    /// `== str`.
    EqStr(String),
    /// `!= str` (and not null).
    NeStr(String),
    /// Null.
    IsNull,
    /// Not null.
    IsNotNull,
    /// Ordered comparison against an `i64` target (integer entries compare as integers, float
    /// entries as numbers; anything else never matches).
    OrdI64(CmpOp, i64),
    /// Ordered comparison against an `f64` target.
    OrdF64(CmpOp, f64),
    /// Ordered comparison against a string target (bytewise).
    OrdStr(CmpOp, String),
    /// Anything else (`Bytes`/`Timestamp`/`Null` targets): fall back to `Predicate::matches`,
    /// which is still correct, just not specialised.
    General(Predicate),
}

impl CompiledPredicate {
    /// Compile `p`. Infallible: an uncompilable shape falls back to [`Self::General`].
    pub fn compile(p: &Predicate) -> Self {
        match p {
            Predicate::IsNull => CompiledPredicate::IsNull,
            Predicate::IsNotNull => CompiledPredicate::IsNotNull,
            Predicate::Eq(v) => match v {
                Value::I64(x) => CompiledPredicate::EqI64(*x),
                Value::Bool(x) => CompiledPredicate::EqBool(*x),
                Value::F64(x) => CompiledPredicate::EqF64(*x),
                Value::String(s) => CompiledPredicate::EqStr(s.clone()),
                _ => CompiledPredicate::General(p.clone()),
            },
            Predicate::Lt(v) => Self::compile_ord(CmpOp::Lt, v, p),
            Predicate::Le(v) => Self::compile_ord(CmpOp::Le, v, p),
            Predicate::Gt(v) => Self::compile_ord(CmpOp::Gt, v, p),
            Predicate::Ge(v) => Self::compile_ord(CmpOp::Ge, v, p),
            Predicate::Ne(v) => match v {
                Value::I64(x) => CompiledPredicate::NeI64(*x),
                Value::Bool(x) => CompiledPredicate::NeBool(*x),
                Value::F64(x) => CompiledPredicate::NeF64(*x),
                Value::String(s) => CompiledPredicate::NeStr(s.clone()),
                _ => CompiledPredicate::General(p.clone()),
            },
        }
    }

    fn compile_ord(op: CmpOp, target: &Value, p: &Predicate) -> Self {
        match target {
            Value::I64(x) => CompiledPredicate::OrdI64(op, *x),
            Value::F64(x) => CompiledPredicate::OrdF64(op, *x),
            Value::String(s) => CompiledPredicate::OrdStr(op, s.clone()),
            _ => CompiledPredicate::General(p.clone()),
        }
    }

    /// Whether `value` matches. Semantically identical to [`Predicate::matches`] for every
    /// input, including nulls (`Ne` never matches a null) and cross-type comparisons (a
    /// `Value::I64` never equals a `Value::F64`, matching `Value`'s derived `PartialEq`).
    #[inline]
    pub fn matches(&self, value: Option<&Value>) -> bool {
        match self {
            CompiledPredicate::IsNull => value.is_none(),
            CompiledPredicate::IsNotNull => value.is_some(),
            CompiledPredicate::EqI64(x) => matches!(value, Some(Value::I64(v)) if v == x),
            CompiledPredicate::NeI64(x) => match value {
                None => false,
                Some(Value::I64(v)) => v != x,
                Some(_) => true,
            },
            CompiledPredicate::EqBool(x) => matches!(value, Some(Value::Bool(v)) if v == x),
            CompiledPredicate::NeBool(x) => match value {
                None => false,
                Some(Value::Bool(v)) => v != x,
                Some(_) => true,
            },
            CompiledPredicate::EqF64(x) => matches!(value, Some(Value::F64(v)) if v == x),
            CompiledPredicate::NeF64(x) => match value {
                None => false,
                Some(Value::F64(v)) => v != x,
                Some(_) => true,
            },
            CompiledPredicate::EqStr(s) => matches!(value, Some(Value::String(v)) if v == s),
            CompiledPredicate::NeStr(s) => match value {
                None => false,
                Some(Value::String(v)) => v != s,
                Some(_) => true,
            },
            CompiledPredicate::OrdI64(op, x) => match value {
                Some(Value::I64(v)) => op.accepts(v.cmp(x)),
                Some(Value::F64(v)) => (*v).partial_cmp(&(*x as f64)).is_some_and(|o| op.accepts(o)),
                _ => false,
            },
            CompiledPredicate::OrdF64(op, x) => match value {
                Some(Value::F64(v)) => v.partial_cmp(x).is_some_and(|o| op.accepts(o)),
                Some(Value::I64(v)) => (*v as f64).partial_cmp(x).is_some_and(|o| op.accepts(o)),
                _ => false,
            },
            CompiledPredicate::OrdStr(op, s) => match value {
                Some(Value::String(v)) => op.accepts(v.as_str().cmp(s.as_str())),
                _ => false,
            },
            CompiledPredicate::General(p) => p.matches(value),
        }
    }
}

/// **T-031: a BOOL mask over a slot list, one compiled comparison per row.** Returns the
/// slots of `slots` whose `column` entry matches, in input order.
pub fn predicate_mask(col: &Column, verts: &VertexSlotAllocator, slots: &[u64], p: &Predicate) -> Vec<u64> {
    let c = CompiledPredicate::compile(p);
    let mut out = Vec::new();
    for &s in slots {
        if !verts.is_live_slot(s) {
            continue;
        }
        let slot = verts.resolve(verts.id_from_index(s)).expect("liveness just checked");
        if c.matches(col.get(slot).as_ref()) {
            out.push(s);
        }
    }
    out
}

/// **T-031 over a whole column: the label-scan mask.** Every slot whose entry matches, in
/// ascending slot order.
///
/// `Column::iter_present` yields only *valid* entries, so `IsNull` matches nothing here --
/// exactly as `Query::label_scan` has always behaved, since it iterates the same entries.
/// The behaviour is preserved, not fixed, so the two paths stay each other's oracle.
pub fn label_scan_slots(col: &Column, p: &Predicate) -> Vec<u64> {
    let c = CompiledPredicate::compile(p);
    let mut out = Vec::new();
    for (idx, value) in col.iter_present() {
        if c.matches(Some(&value)) {
            out.push(idx);
        }
    }
    out
}
