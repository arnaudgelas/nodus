//! Write-ahead-log operation encoding (D-23 / D-26, `docs/design/05-persistence.md` §3-§4).
//!
//! A committed transaction is logged as **one** `Data` record whose body is the ordered list
//! of facade-level mutations the transaction performed ([`WalOp`]), exactly as they were
//! applied. Replay re-executes them through the same [`crate::WriteTxn`] methods against a
//! fresh copy of the base state. Ids are therefore *not* logged as inputs: the allocators are
//! deterministic, so replaying the same operations from the same base state mints the same
//! ids. Operations that mint an id carry the id they minted (`expected`), and replay refuses
//! with [`crate::Error::Recovery`] if it mints a different one: a replay that drifted from
//! the original execution is detected, never silently accepted.
//!
//! Only operations that **succeeded** are recorded. Operations that can fail after partially
//! mutating the working state are recorded step by step (a hyperedge creation and each of its
//! member additions are separate ops), and a transaction in which an operation failed after a
//! possible partial mutation is marked tainted and refuses to commit on a durable database.
//!
//! The body layout is versioned (`WAL_BODY_VERSION`), little-endian, length-prefixed, and every
//! length is checked against the remaining bytes before anything is allocated, so a corrupt
//! (but CRC-valid) record yields a typed error rather than a panic or a huge allocation.

use nodus_core::Value;

use crate::error::{Error, Result};

/// Body format version byte.
pub(crate) const WAL_BODY_VERSION: u8 = 1;

/// One logged facade mutation. Vertex and edge ids are raw packed ids.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum WalOp {
    DeclareRelation(String),
    DeclareIdentified(String),
    DeclareHyper { name: String, roles: Vec<String> },
    DeclareColumn(String),
    AddVertex { expected: u64 },
    RemoveVertex(u64),
    SetProperty { v: u64, column: String, value: Value },
    AddEdge { relation: String, s: u64, t: u64 },
    AddEdgesBatch { relation: String, edges: Vec<(u64, u64)> },
    RemoveEdge { relation: String, s: u64, t: u64 },
    AddIdentifiedEdge { relation: String, s: u64, t: u64, expected: u64 },
    RemoveIdentifiedEdge { relation: String, s: u64, t: u64, edge: u64 },
    CreateHyperedge { hyper: String, expected: u64 },
    AddMember { hyper: String, e: u64, role: String, v: u64 },
    RemoveMember { hyper: String, e: u64, role: String, v: u64 },
    RemoveHyperedge { hyper: String, e: u64 },
}

fn corrupt(msg: &str) -> Error {
    Error::Recovery(format!("undecodable log record: {msg}"))
}

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(u32::try_from(b.len()).expect("log field longer than 4 GiB"));
        self.0.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(corrupt("truncated field"));
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> Result<Vec<u8>> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn str(&mut self) -> Result<String> {
        String::from_utf8(self.bytes()?).map_err(|_| corrupt("invalid UTF-8"))
    }
    /// A count whose elements each take at least `min_elem` bytes: bounded by what remains.
    fn count(&mut self, min_elem: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n.checked_mul(min_elem).is_none_or(|b| b > self.0.len()) {
            return Err(corrupt("count exceeds remaining bytes"));
        }
        Ok(n)
    }
}

fn put_value(w: &mut W, v: &Value) {
    match v {
        Value::Null => w.u8(0),
        Value::Bool(b) => {
            w.u8(1);
            w.u8(u8::from(*b));
        }
        Value::I64(x) => {
            w.u8(2);
            w.u64(*x as u64);
        }
        Value::F64(x) => {
            w.u8(3);
            w.u64(x.to_bits());
        }
        Value::String(s) => {
            w.u8(4);
            w.str(s);
        }
        Value::Bytes(b) => {
            w.u8(5);
            w.bytes(b);
        }
        Value::Timestamp(t) => {
            w.u8(6);
            w.u64(*t as u64);
        }
    }
}

fn get_value(r: &mut R<'_>) -> Result<Value> {
    Ok(match r.u8()? {
        0 => Value::Null,
        1 => match r.u8()? {
            0 => Value::Bool(false),
            1 => Value::Bool(true),
            _ => return Err(corrupt("bad bool")),
        },
        2 => Value::I64(r.u64()? as i64),
        3 => Value::F64(f64::from_bits(r.u64()?)),
        4 => Value::String(r.str()?),
        5 => Value::Bytes(r.bytes()?),
        6 => Value::Timestamp(r.u64()? as i64),
        _ => return Err(corrupt("unknown value tag")),
    })
}

fn put_op(w: &mut W, op: &WalOp) {
    match op {
        WalOp::DeclareRelation(n) => {
            w.u8(1);
            w.str(n);
        }
        WalOp::DeclareIdentified(n) => {
            w.u8(2);
            w.str(n);
        }
        WalOp::DeclareHyper { name, roles } => {
            w.u8(3);
            w.str(name);
            w.u32(roles.len() as u32);
            for r in roles {
                w.str(r);
            }
        }
        WalOp::DeclareColumn(n) => {
            w.u8(4);
            w.str(n);
        }
        WalOp::AddVertex { expected } => {
            w.u8(5);
            w.u64(*expected);
        }
        WalOp::RemoveVertex(v) => {
            w.u8(6);
            w.u64(*v);
        }
        WalOp::SetProperty { v, column, value } => {
            w.u8(7);
            w.u64(*v);
            w.str(column);
            put_value(w, value);
        }
        WalOp::AddEdge { relation, s, t } => {
            w.u8(8);
            w.str(relation);
            w.u64(*s);
            w.u64(*t);
        }
        WalOp::AddEdgesBatch { relation, edges } => {
            w.u8(9);
            w.str(relation);
            w.u32(edges.len() as u32);
            for (s, t) in edges {
                w.u64(*s);
                w.u64(*t);
            }
        }
        WalOp::RemoveEdge { relation, s, t } => {
            w.u8(10);
            w.str(relation);
            w.u64(*s);
            w.u64(*t);
        }
        WalOp::AddIdentifiedEdge { relation, s, t, expected } => {
            w.u8(11);
            w.str(relation);
            w.u64(*s);
            w.u64(*t);
            w.u64(*expected);
        }
        WalOp::RemoveIdentifiedEdge { relation, s, t, edge } => {
            w.u8(12);
            w.str(relation);
            w.u64(*s);
            w.u64(*t);
            w.u64(*edge);
        }
        WalOp::CreateHyperedge { hyper, expected } => {
            w.u8(13);
            w.str(hyper);
            w.u64(*expected);
        }
        WalOp::AddMember { hyper, e, role, v } => {
            w.u8(14);
            w.str(hyper);
            w.u64(*e);
            w.str(role);
            w.u64(*v);
        }
        WalOp::RemoveMember { hyper, e, role, v } => {
            w.u8(15);
            w.str(hyper);
            w.u64(*e);
            w.str(role);
            w.u64(*v);
        }
        WalOp::RemoveHyperedge { hyper, e } => {
            w.u8(16);
            w.str(hyper);
            w.u64(*e);
        }
    }
}

fn get_op(r: &mut R<'_>) -> Result<WalOp> {
    Ok(match r.u8()? {
        1 => WalOp::DeclareRelation(r.str()?),
        2 => WalOp::DeclareIdentified(r.str()?),
        3 => {
            let name = r.str()?;
            let n = r.count(4)?;
            let mut roles = Vec::with_capacity(n);
            for _ in 0..n {
                roles.push(r.str()?);
            }
            WalOp::DeclareHyper { name, roles }
        }
        4 => WalOp::DeclareColumn(r.str()?),
        5 => WalOp::AddVertex { expected: r.u64()? },
        6 => WalOp::RemoveVertex(r.u64()?),
        7 => WalOp::SetProperty { v: r.u64()?, column: r.str()?, value: get_value(r)? },
        8 => WalOp::AddEdge { relation: r.str()?, s: r.u64()?, t: r.u64()? },
        9 => {
            let relation = r.str()?;
            let n = r.count(16)?;
            let mut edges = Vec::with_capacity(n);
            for _ in 0..n {
                edges.push((r.u64()?, r.u64()?));
            }
            WalOp::AddEdgesBatch { relation, edges }
        }
        10 => WalOp::RemoveEdge { relation: r.str()?, s: r.u64()?, t: r.u64()? },
        11 => WalOp::AddIdentifiedEdge { relation: r.str()?, s: r.u64()?, t: r.u64()?, expected: r.u64()? },
        12 => WalOp::RemoveIdentifiedEdge { relation: r.str()?, s: r.u64()?, t: r.u64()?, edge: r.u64()? },
        13 => WalOp::CreateHyperedge { hyper: r.str()?, expected: r.u64()? },
        14 => WalOp::AddMember { hyper: r.str()?, e: r.u64()?, role: r.str()?, v: r.u64()? },
        15 => WalOp::RemoveMember { hyper: r.str()?, e: r.u64()?, role: r.str()?, v: r.u64()? },
        16 => WalOp::RemoveHyperedge { hyper: r.str()?, e: r.u64()? },
        _ => return Err(corrupt("unknown op tag")),
    })
}

/// Encodes a transaction's operations as one record body.
pub(crate) fn encode_ops(ops: &[WalOp]) -> Vec<u8> {
    let mut w = W(Vec::new());
    w.u8(WAL_BODY_VERSION);
    w.u32(ops.len() as u32);
    for op in ops {
        put_op(&mut w, op);
    }
    w.0
}

/// Decodes a record body produced by [`encode_ops`]. Never panics; trailing bytes, an
/// unknown version, or any malformed field is [`Error::Recovery`].
pub(crate) fn decode_ops(body: &[u8]) -> Result<Vec<WalOp>> {
    let mut r = R(body);
    if r.u8()? != WAL_BODY_VERSION {
        return Err(corrupt("unsupported body version"));
    }
    let n = r.count(1)?;
    let mut ops = Vec::with_capacity(n);
    for _ in 0..n {
        ops.push(get_op(&mut r)?);
    }
    if !r.0.is_empty() {
        return Err(corrupt("trailing bytes"));
    }
    Ok(ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<WalOp> {
        vec![
            WalOp::DeclareRelation("r".into()),
            WalOp::DeclareIdentified("i".into()),
            WalOp::DeclareHyper { name: "h".into(), roles: vec!["a".into(), "b".into()] },
            WalOp::DeclareColumn("c".into()),
            WalOp::AddVertex { expected: 7 },
            WalOp::RemoveVertex(7),
            WalOp::SetProperty { v: 1, column: "c".into(), value: Value::F64(f64::NAN) },
            WalOp::SetProperty { v: 1, column: "c".into(), value: Value::String("héllo".into()) },
            WalOp::SetProperty { v: 1, column: "c".into(), value: Value::Bytes(vec![0, 255]) },
            WalOp::SetProperty { v: 1, column: "c".into(), value: Value::Timestamp(-5) },
            WalOp::SetProperty { v: 1, column: "c".into(), value: Value::Null },
            WalOp::SetProperty { v: 1, column: "c".into(), value: Value::Bool(true) },
            WalOp::SetProperty { v: 1, column: "c".into(), value: Value::I64(i64::MIN) },
            WalOp::AddEdge { relation: "r".into(), s: 1, t: 2 },
            WalOp::AddEdgesBatch { relation: "r".into(), edges: vec![(1, 2), (3, 4)] },
            WalOp::RemoveEdge { relation: "r".into(), s: 1, t: 2 },
            WalOp::AddIdentifiedEdge { relation: "i".into(), s: 1, t: 2, expected: 9 },
            WalOp::RemoveIdentifiedEdge { relation: "i".into(), s: 1, t: 2, edge: 9 },
            WalOp::CreateHyperedge { hyper: "h".into(), expected: 3 },
            WalOp::AddMember { hyper: "h".into(), e: 3, role: "a".into(), v: 1 },
            WalOp::RemoveMember { hyper: "h".into(), e: 3, role: "a".into(), v: 1 },
            WalOp::RemoveHyperedge { hyper: "h".into(), e: 3 },
        ]
    }

    #[test]
    fn round_trips_every_op_bit_exactly() {
        let ops = sample();
        let body = encode_ops(&ops);
        let back = decode_ops(&body).unwrap();
        // NaN != NaN under PartialEq: compare the re-encoding instead.
        assert_eq!(encode_ops(&back), body);
        assert_eq!(back.len(), ops.len());
    }

    #[test]
    fn every_truncation_and_hostile_count_is_a_typed_error_not_a_panic() {
        let body = encode_ops(&sample());
        for cut in 0..body.len() {
            assert!(decode_ops(&body[..cut]).is_err(), "cut {cut}");
        }
        let mut extra = body.clone();
        extra.push(0);
        assert!(decode_ops(&extra).is_err());
        // Op count claiming 4 billion elements in a 5-byte body.
        let mut hostile = vec![WAL_BODY_VERSION];
        hostile.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_ops(&hostile).is_err());
        // Bit flips never panic.
        for i in 0..body.len() {
            for bit in 0..8 {
                let mut b = body.clone();
                b[i] ^= 1 << bit;
                let _ = decode_ops(&b);
            }
        }
    }
}
