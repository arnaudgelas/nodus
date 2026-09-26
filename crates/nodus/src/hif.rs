//! HIF import: the Hypergraph Interchange Format (JSON; `network-type`, `nodes`, `edges`,
//! `incidences`, each with optional `attrs`).
//!
//! Validation is staged, and each stage runs to completion before the next starts, so a
//! rejected document leaves the database untouched:
//!
//! 1. **schema** -- the document is a JSON object; `incidences` is an array of objects each
//!    carrying `edge` and `node` (string or integer); `nodes`/`edges`, if present, are arrays
//!    of objects carrying `node`/`edge`; `attrs`, if present, is an object; `direction`, if
//!    present, is a string.
//! 2. **ids** -- no duplicate ids within `nodes` or within `edges`; every incidence
//!    references an edge listed in `edges` when that list is present (HIF lets `nodes` be
//!    implicit, so incidence nodes absent from `nodes` are created; an incidence edge absent
//!    from a present `edges` list is an error); no duplicate `(edge, node, role)` incidence.
//! Export ([`export_hif`], T-091) is the inverse: every live vertex becomes a `nodes` entry
//! (its id the `hif:id` column when it has one, else its slot as an integer; its property
//! columns become `attrs`), every hyperedge of the named hyper-relation becomes an `edges`
//! entry keyed by its slot, and every membership becomes an `incidences` entry carrying
//! `direction` for any role other than `"member"`. `import -> export -> import` is a fixed
//! point up to vertex/hyperedge *ids*, which the second import mints afresh -- `tests/
//! interchange.rs` checks structural equality (the same node ids, edge ids and
//! `(edge, node, role)` incidence set).
//!
//! 3. **commit** -- one write transaction: the hyper-relation is declared with the roles the
//!    document uses (`direction` when present, else `"member"`), every node becomes a vertex
//!    carrying its original id in the `hif:id` column (`String` or `I64`) and its scalar
//!    `attrs` as properties, every edge becomes a hyperedge. Edge `attrs` are counted and
//!    skipped: the engine's property columns are indexed by vertex slot only.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use nodus_core::{EdgeId, Value, VertexId};
use serde_json::Value as Json;

use crate::database::Database;
use crate::snapshot::Snapshot;
use crate::error::{Error, Result};

/// The property column holding each imported node's original HIF id.
pub const HIF_ID_COLUMN: &str = "hif:id";
/// The role used for an incidence with no `direction`.
pub const DEFAULT_ROLE: &str = "member";

/// What an import produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HifImport {
    /// The hyper-relation the hyperedges were written to.
    pub hyper_relation: String,
    /// Roles declared, in first-seen order.
    pub roles: Vec<String>,
    /// Original node id -> vertex.
    pub vertices: BTreeMap<String, VertexId>,
    /// Original edge id -> hyperedge.
    pub hyperedges: BTreeMap<String, EdgeId>,
    /// Incidences written.
    pub incidences: usize,
    /// Edge `attrs` entries skipped (not representable: no per-hyperedge property store).
    pub skipped_edge_attrs: usize,
    /// Node `attrs` entries skipped because their value was not a scalar.
    pub skipped_node_attrs: usize,
}

fn schema_err(msg: impl Into<String>) -> Error {
    Error::Hif { stage: "schema", message: msg.into() }
}

fn ids_err(msg: impl Into<String>) -> Error {
    Error::Hif { stage: "ids", message: msg.into() }
}

/// A HIF id is a string or an integer; both are kept as their canonical text for mapping and
/// as the typed [`Value`] for the `hif:id` column.
fn id_of(v: &Json, what: &str) -> std::result::Result<(String, Value), Error> {
    match v {
        Json::String(s) => Ok((s.clone(), Value::String(s.clone()))),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Ok((i.to_string(), Value::I64(i))),
            None => Err(schema_err(format!("{what} id must be a string or an integer, got {n}"))),
        },
        other => Err(schema_err(format!("{what} id must be a string or an integer, got {other}"))),
    }
}

fn scalar(v: &Json) -> Option<Value> {
    match v {
        Json::Null => Some(Value::Null),
        Json::Bool(b) => Some(Value::Bool(*b)),
        Json::Number(n) => n.as_i64().map(Value::I64).or_else(|| n.as_f64().map(Value::F64)),
        Json::String(s) => Some(Value::String(s.clone())),
        _ => None,
    }
}

struct Parsed {
    nodes: Vec<(String, Value, BTreeMap<String, Json>)>,
    edges: Option<Vec<(String, BTreeMap<String, Json>)>>,
    /// `(edge, node, role)`.
    incidences: Vec<(String, String, String)>,
    /// Ids of nodes only mentioned by incidences, with their typed value.
    implicit_nodes: BTreeMap<String, Value>,
}

fn stage_schema(doc: &Json) -> Result<Parsed> {
    let obj = doc.as_object().ok_or_else(|| schema_err("document is not a JSON object"))?;
    if let Some(nt) = obj.get("network-type") {
        if !nt.is_string() {
            return Err(schema_err("`network-type` must be a string"));
        }
    }

    let mut nodes = Vec::new();
    if let Some(list) = obj.get("nodes") {
        let arr = list.as_array().ok_or_else(|| schema_err("`nodes` must be an array"))?;
        for (i, n) in arr.iter().enumerate() {
            let o = n.as_object().ok_or_else(|| schema_err(format!("nodes[{i}] is not an object")))?;
            let (id, val) = id_of(o.get("node").ok_or_else(|| schema_err(format!("nodes[{i}] has no `node`")))?, "node")?;
            let attrs = attrs_of(o, &format!("nodes[{i}]"))?;
            nodes.push((id, val, attrs));
        }
    }

    let mut edges = None;
    if let Some(list) = obj.get("edges") {
        let arr = list.as_array().ok_or_else(|| schema_err("`edges` must be an array"))?;
        let mut out = Vec::new();
        for (i, e) in arr.iter().enumerate() {
            let o = e.as_object().ok_or_else(|| schema_err(format!("edges[{i}] is not an object")))?;
            let (id, _) = id_of(o.get("edge").ok_or_else(|| schema_err(format!("edges[{i}] has no `edge`")))?, "edge")?;
            out.push((id, attrs_of(o, &format!("edges[{i}]"))?));
        }
        edges = Some(out);
    }

    let inc = obj
        .get("incidences")
        .ok_or_else(|| schema_err("`incidences` is required"))?
        .as_array()
        .ok_or_else(|| schema_err("`incidences` must be an array"))?;
    let mut incidences = Vec::with_capacity(inc.len());
    let mut implicit_nodes = BTreeMap::new();
    for (i, item) in inc.iter().enumerate() {
        let o = item.as_object().ok_or_else(|| schema_err(format!("incidences[{i}] is not an object")))?;
        let (edge, _) = id_of(o.get("edge").ok_or_else(|| schema_err(format!("incidences[{i}] has no `edge`")))?, "edge")?;
        let (node, node_val) =
            id_of(o.get("node").ok_or_else(|| schema_err(format!("incidences[{i}] has no `node`")))?, "node")?;
        let role = match o.get("direction") {
            None | Some(Json::Null) => DEFAULT_ROLE.to_string(),
            Some(Json::String(s)) => s.clone(),
            Some(other) => return Err(schema_err(format!("incidences[{i}].direction must be a string, got {other}"))),
        };
        attrs_of(o, &format!("incidences[{i}]"))?;
        implicit_nodes.entry(node.clone()).or_insert(node_val);
        incidences.push((edge, node, role));
    }

    Ok(Parsed { nodes, edges, incidences, implicit_nodes })
}

fn attrs_of(o: &serde_json::Map<String, Json>, what: &str) -> Result<BTreeMap<String, Json>> {
    match o.get("attrs") {
        None => Ok(BTreeMap::new()),
        Some(Json::Object(m)) => Ok(m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
        Some(_) => Err(schema_err(format!("{what}.attrs must be an object"))),
    }
}

fn stage_ids(p: &Parsed) -> Result<()> {
    let mut seen = BTreeSet::new();
    for (id, _, _) in &p.nodes {
        if !seen.insert(id) {
            return Err(ids_err(format!("duplicate node id {id:?}")));
        }
    }
    let mut edge_ids = BTreeSet::new();
    if let Some(edges) = &p.edges {
        for (id, _) in edges {
            if !edge_ids.insert(id) {
                return Err(ids_err(format!("duplicate edge id {id:?}")));
            }
        }
    }
    let mut inc_seen = BTreeSet::new();
    for (edge, node, role) in &p.incidences {
        if p.edges.is_some() && !edge_ids.contains(edge) {
            return Err(ids_err(format!("incidence references edge {edge:?} not listed in `edges`")));
        }
        if !inc_seen.insert((edge, node, role)) {
            return Err(ids_err(format!("duplicate incidence (edge {edge:?}, node {node:?}, role {role:?})")));
        }
    }
    Ok(())
}

/// Imports a HIF document from `path` into `db` as hyper-relation `hyper_relation`. See the
/// module doc comment for the staged validation and the mapping.
pub fn import_hif(db: &Database, path: impl AsRef<Path>, hyper_relation: &str) -> Result<HifImport> {
    let text = std::fs::read_to_string(path)?;
    import_hif_str(db, &text, hyper_relation)
}

/// [`import_hif`] over an in-memory document.
pub fn import_hif_str(db: &Database, text: &str, hyper_relation: &str) -> Result<HifImport> {
    let doc: Json = serde_json::from_str(text).map_err(|e| schema_err(format!("not valid JSON: {e}")))?;
    let parsed = stage_schema(&doc)?;
    stage_ids(&parsed)?;

    // Roles, first-seen order.
    let mut roles: Vec<String> = Vec::new();
    for (_, _, role) in &parsed.incidences {
        if !roles.contains(role) {
            roles.push(role.clone());
        }
    }
    if roles.is_empty() {
        roles.push(DEFAULT_ROLE.to_string());
    }

    let mut txn = db.try_write()?;
    let role_refs: Vec<&str> = roles.iter().map(String::as_str).collect();
    txn.declare_hyper_relation(hyper_relation, &role_refs)?;
    txn.declare_column(HIF_ID_COLUMN).or_else(|e| match e {
        Error::NameAlreadyExists(_) => Ok(()),
        other => Err(other),
    })?;

    let mut vertices: BTreeMap<String, VertexId> = BTreeMap::new();
    let mut skipped_node_attrs = 0;
    for (id, val, attrs) in &parsed.nodes {
        let v = txn.add_vertex()?;
        txn.set_property(v, HIF_ID_COLUMN, val.clone())?;
        for (k, a) in attrs {
            match scalar(a) {
                Some(value) => txn.set_property(v, k, value)?,
                None => skipped_node_attrs += 1,
            }
        }
        vertices.insert(id.clone(), v);
    }
    for (id, val) in &parsed.implicit_nodes {
        if !vertices.contains_key(id) {
            let v = txn.add_vertex()?;
            txn.set_property(v, HIF_ID_COLUMN, val.clone())?;
            vertices.insert(id.clone(), v);
        }
    }

    // Group incidences per edge, per role, preserving document order of edges.
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, BTreeMap<String, Vec<VertexId>>> = HashMap::new();
    if let Some(edges) = &parsed.edges {
        for (id, _) in edges {
            order.push(id.clone());
            groups.entry(id.clone()).or_default();
        }
    }
    for (edge, node, role) in &parsed.incidences {
        if !groups.contains_key(edge) {
            order.push(edge.clone());
        }
        groups.entry(edge.clone()).or_default().entry(role.clone()).or_default().push(vertices[node]);
    }

    let mut hyperedges = BTreeMap::new();
    for edge in &order {
        let by_role = &groups[edge];
        let members: Vec<(&str, &[VertexId])> = by_role.iter().map(|(r, vs)| (r.as_str(), vs.as_slice())).collect();
        let e = txn.add_hyperedge(hyper_relation, &members)?;
        hyperedges.insert(edge.clone(), e);
    }
    let skipped_edge_attrs = parsed.edges.as_ref().map_or(0, |es| es.iter().map(|(_, a)| a.len()).sum());

    txn.commit()?;
    Ok(HifImport {
        hyper_relation: hyper_relation.to_string(),
        roles,
        vertices,
        hyperedges,
        incidences: parsed.incidences.len(),
        skipped_edge_attrs,
        skipped_node_attrs,
    })
}


// ---------------------------------------------------------------------------------------
// Export (T-091)
// ---------------------------------------------------------------------------------------

fn json_of(v: &Value) -> Json {
    match v {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::I64(i) => Json::Number((*i).into()),
        Value::F64(f) => serde_json::Number::from_f64(*f).map(Json::Number).unwrap_or(Json::Null),
        Value::String(s) => Json::String(s.clone()),
        // HIF attrs are JSON scalars; bytes have no scalar form, so they export as lowercase
        // hex (and re-import as a string). A timestamp exports as its millisecond integer.
        Value::Bytes(b) => Json::String(b.iter().map(|x| format!("{x:02x}")).collect()),
        Value::Timestamp(ms) => Json::Number((*ms).into()),
    }
}

/// The HIF node id of `v`: its [`HIF_ID_COLUMN`] value when it has one, else its slot.
fn node_id(snapshot: &Snapshot, v: VertexId) -> Result<Json> {
    Ok(match snapshot.get_property(v, HIF_ID_COLUMN).unwrap_or(None) {
        Some(Value::String(s)) => Json::String(s),
        Some(Value::I64(i)) => Json::Number(i.into()),
        _ => Json::Number(snapshot.slot_of(v)?.into()),
    })
}

/// Writes hyper-relation `hyper_relation` of `snapshot` as a HIF document. Returns the
/// document text. See the module doc comment for the mapping and the round-trip contract.
pub fn export_hif_string(snapshot: &Snapshot, hyper_relation: &str) -> Result<String> {
    let roles = snapshot.roles(hyper_relation)?;

    // Incidences, by hyperedge slot, from each role's incidence matrix (rows = vertex slots,
    // columns = hyperedge slots).
    let mut incidences: Vec<(u64, u64, String)> = Vec::new();
    let mut edge_slots: BTreeSet<u64> = BTreeSet::new();
    for role in &roles {
        let csr = snapshot.incidence_csr(hyper_relation, role)?;
        let (nrows, _) = csr.shape();
        let (indptr, indices) = (csr.indptr(), csr.indices());
        for slot in 0..nrows {
            if snapshot.vertex_at_slot(slot).is_none() {
                continue;
            }
            let (lo, hi) = (indptr[slot as usize] as usize, indptr[slot as usize + 1] as usize);
            for &e in &indices[lo..hi] {
                edge_slots.insert(e);
                incidences.push((e, slot, role.clone()));
            }
        }
    }
    incidences.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));

    let mut nodes = Vec::new();
    let columns = snapshot.columns();
    for v in snapshot.vertices() {
        let mut obj = serde_json::Map::new();
        obj.insert("node".into(), node_id(snapshot, v)?);
        let mut attrs = serde_json::Map::new();
        for c in &columns {
            if c == HIF_ID_COLUMN {
                continue;
            }
            if let Some(val) = snapshot.get_property(v, c)? {
                if val != Value::Null {
                    attrs.insert(c.clone(), json_of(&val));
                }
            }
        }
        if !attrs.is_empty() {
            obj.insert("attrs".into(), Json::Object(attrs));
        }
        nodes.push(Json::Object(obj));
    }

    let edges: Vec<Json> = edge_slots
        .iter()
        .map(|&e| {
            let mut o = serde_json::Map::new();
            o.insert("edge".into(), Json::Number(e.into()));
            Json::Object(o)
        })
        .collect();

    let mut inc_json = Vec::with_capacity(incidences.len());
    for (e, slot, role) in &incidences {
        let v = snapshot.vertex_at_slot(*slot).expect("filtered to live slots above");
        let mut o = serde_json::Map::new();
        o.insert("edge".into(), Json::Number((*e).into()));
        o.insert("node".into(), node_id(snapshot, v)?);
        if role != DEFAULT_ROLE {
            o.insert("direction".into(), Json::String(role.clone()));
        }
        inc_json.push(Json::Object(o));
    }

    let mut doc = serde_json::Map::new();
    doc.insert("network-type".into(), Json::String("undirected".into()));
    doc.insert("nodes".into(), Json::Array(nodes));
    doc.insert("edges".into(), Json::Array(edges));
    doc.insert("incidences".into(), Json::Array(inc_json));
    Ok(serde_json::to_string_pretty(&Json::Object(doc)).expect("a JSON object of scalars serialises"))
}

/// [`export_hif_string`] straight to a file. Returns the number of incidences written.
pub fn export_hif(snapshot: &Snapshot, hyper_relation: &str, path: impl AsRef<Path>) -> Result<usize> {
    let text = export_hif_string(snapshot, hyper_relation)?;
    let count = serde_json::from_str::<Json>(&text)
        .ok()
        .and_then(|d| d.get("incidences").and_then(|i| i.as_array().map(|a| a.len())))
        .unwrap_or(0);
    std::fs::write(path, text)?;
    Ok(count)
}
