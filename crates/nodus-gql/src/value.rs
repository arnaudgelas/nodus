//! Value comparison for the predicates and aggregates the engine does not provide
//! (ordered comparison, `MIN`/`MAX`, `SUM`). Pure functions over [`nodus::Value`].

use std::cmp::Ordering;

use nodus::Value;

use crate::ast::OrdOp;

/// Total-where-defined order of two non-null values: numbers (integer or float, compared as
/// numbers), strings (bytewise), timestamps and booleans (`false < true`) each against their
/// own kind. Anything else (mixed kinds, NaN, bytes, null) is incomparable (`None`), exactly
/// like the engine's `Eq` treats a type mismatch as "no match".
pub fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::I64(x), Value::I64(y)) => Some(x.cmp(y)),
        (Value::F64(x), Value::F64(y)) => x.partial_cmp(y),
        (Value::I64(x), Value::F64(y)) => (*x as f64).partial_cmp(y),
        (Value::F64(x), Value::I64(y)) => x.partial_cmp(&(*y as f64)),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Timestamp(x), Value::Timestamp(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

/// Whether `value op lit` holds. A null (`None`) or an incomparable pair never matches.
pub fn ord_holds(op: OrdOp, value: Option<&Value>, lit: &Value) -> bool {
    let Some(v) = value else { return false };
    match compare(v, lit) {
        None => false,
        Some(o) => match op {
            OrdOp::Lt => o == Ordering::Less,
            OrdOp::Le => o != Ordering::Greater,
            OrdOp::Gt => o == Ordering::Greater,
            OrdOp::Ge => o != Ordering::Less,
        },
    }
}
