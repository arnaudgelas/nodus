//! CSV import/export: a **vertices file** plus an **edges file** (T-091).
//!
//! # Shape
//!
//! - *Vertices file*: a header row, one required id column ([`CsvOptions::id_column`],
//!   default `"id"`), and any number of property columns. The id is kept in the property
//!   column named by [`CsvOptions::id_property`] (default `"csv:id"`) so an export can write
//!   the same ids back out. A column named `":label"` (see [`LABEL_COLUMN`]) is read as a
//!   space-separated list of labels rather than as a property.
//! - *Edges file*: a header row with [`CsvOptions::src_column`] and
//!   [`CsvOptions::dst_column`] (default `"src"` / `"dst"`), both holding vertex ids from the
//!   vertices file. Any other column is ignored (edge properties have nowhere to live: the
//!   engine's property columns are indexed by vertex slot).
//!
//! # Types: declared or inferred
//!
//! A property column's type is whatever [`CsvOptions::types`] declares for it; a column with
//! no declaration is **inferred** from its non-empty values over the whole file, in the order
//! `Int -> Float -> Bool -> String` (every value parses as an integer -> `Int`, else every
//! value parses as a float -> `Float`, else every value is `true`/`false` -> `Bool`, else
//! `String`). An empty field is always [`nodus_core::Value::Null`] (the property is left
//! unset), never `""`. A *declared* type that a value does not satisfy is an error at the
//! `"schema"` stage, with the row's line number -- inference never silently widens a declared
//! column to `String`.
//!
//! # Staged validation
//!
//! `"schema"` (headers, duplicate header names, declared types, per-field parses),
//! `"ids"` (duplicate vertex id, an edge naming an unknown id, a duplicate edge), then
//! `"commit"` (one transaction, [`crate::WriteTxn::add_edges_batch`] for the edges). Errors
//! carry the file and the 1-based line number. The parser is RFC 4180: `"` quotes a field,
//! `""` is a literal quote inside one, and a quoted field may span lines -- so the "line
//! number" of a row is the line its **first** character is on.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use nodus_core::{Value, VertexId};

use crate::database::Database;
use crate::error::{Error, Result};
use crate::io::format_err;
use crate::snapshot::Snapshot;

const FORMAT: &str = "csv";

/// Header name of the vertices-file column read as a space-separated list of labels.
pub const LABEL_COLUMN: &str = ":label";

/// A declared column type for the vertices file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CsvType {
    /// `nodus_core::Value::I64`.
    Int,
    /// `nodus_core::Value::F64`.
    Float,
    /// `nodus_core::Value::Bool` (`true` / `false`, case-insensitive).
    Bool,
    /// `nodus_core::Value::String`.
    String,
}

/// Column names and declared types for [`import_csv`] / [`export_csv`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvOptions {
    /// Header name of the id column in the vertices file.
    pub id_column: String,
    /// Header name of the source column in the edges file.
    pub src_column: String,
    /// Header name of the destination column in the edges file.
    pub dst_column: String,
    /// Property column the external id is stored in.
    pub id_property: String,
    /// Declared types, by header name. Undeclared columns are inferred.
    pub types: BTreeMap<String, CsvType>,
}

impl Default for CsvOptions {
    fn default() -> Self {
        CsvOptions {
            id_column: "id".into(),
            src_column: "src".into(),
            dst_column: "dst".into(),
            id_property: "csv:id".into(),
            types: BTreeMap::new(),
        }
    }
}

/// What [`import_csv`] produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvImport {
    /// The structural relation the edges were written to.
    pub relation: String,
    /// External id -> vertex.
    pub vertices: BTreeMap<String, VertexId>,
    /// Edges added (duplicates in the file are rejected, so this is the row count).
    pub edges: usize,
    /// Every property column written, with the type used (declared or inferred).
    pub columns: Vec<(String, CsvType)>,
    /// Labels seen, sorted.
    pub labels: Vec<String>,
}

// ---------------------------------------------------------------------------------------
// RFC 4180 reader/writer
// ---------------------------------------------------------------------------------------

/// One parsed row: its fields and the 1-based line its first character was on.
struct Row {
    fields: Vec<String>,
    line: usize,
}

/// Parses `text` as RFC 4180 CSV. Rejects an unterminated quoted field (a truncated file).
fn parse_csv(text: &str, file: &str) -> Result<Vec<Row>> {
    let bytes: Vec<char> = text.chars().collect();
    let mut rows = Vec::new();
    let mut fields: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut line = 1usize;
    let mut row_line = 1usize;
    let mut i = 0usize;
    let mut in_row = false;
    while i < bytes.len() {
        let c = bytes[i];
        if !in_row {
            row_line = line;
            in_row = true;
        }
        if c == '"' {
            i += 1;
            loop {
                if i >= bytes.len() {
                    return Err(format_err(
                        FORMAT,
                        "schema",
                        Some(file),
                        Some(row_line),
                        "file ends inside a quoted field (truncated?)",
                    ));
                }
                let q = bytes[i];
                if q == '"' {
                    if i + 1 < bytes.len() && bytes[i + 1] == '"' {
                        field.push('"');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                if q == '\n' {
                    line += 1;
                }
                field.push(q);
                i += 1;
            }
            continue;
        }
        match c {
            ',' => {
                fields.push(std::mem::take(&mut field));
                i += 1;
            }
            '\n' | '\r' => {
                if c == '\r' && i + 1 < bytes.len() && bytes[i + 1] == '\n' {
                    i += 1;
                }
                fields.push(std::mem::take(&mut field));
                rows.push(Row { fields: std::mem::take(&mut fields), line: row_line });
                line += 1;
                i += 1;
                in_row = false;
            }
            _ => {
                field.push(c);
                i += 1;
            }
        }
    }
    if in_row || !field.is_empty() || !fields.is_empty() {
        fields.push(field);
        rows.push(Row { fields, line: row_line });
    }
    // A trailing newline produces no row; a file of only blank lines produces empty rows.
    rows.retain(|r| !(r.fields.len() == 1 && r.fields[0].is_empty()));
    Ok(rows)
}

/// Quotes `s` if it needs it.
fn quote(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn write_row(out: &mut impl Write, fields: &[String]) -> std::io::Result<()> {
    let line: Vec<String> = fields.iter().map(|f| quote(f)).collect();
    writeln!(out, "{}", line.join(","))
}

// ---------------------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------------------

/// One vertices-file row after the `schema` stage: its id, its parsed properties, its labels.
type ParsedVertex = (String, Vec<(String, Value)>, Vec<String>);

fn header_index(header: &[String], name: &str, file: &str) -> Result<usize> {
    header
        .iter()
        .position(|h| h == name)
        .ok_or_else(|| format_err(FORMAT, "schema", Some(file), Some(1), format!("no {name:?} column in the header")))
}

fn check_unique_header(header: &[String], file: &str) -> Result<()> {
    let mut seen = BTreeSet::new();
    for h in header {
        if h.is_empty() {
            return Err(format_err(FORMAT, "schema", Some(file), Some(1), "header has an empty column name"));
        }
        if !seen.insert(h) {
            return Err(format_err(FORMAT, "schema", Some(file), Some(1), format!("duplicate header column {h:?}")));
        }
    }
    Ok(())
}

fn infer_type(values: &[&str]) -> CsvType {
    let non_empty: Vec<&&str> = values.iter().filter(|v| !v.is_empty()).collect();
    if non_empty.is_empty() {
        return CsvType::String;
    }
    if non_empty.iter().all(|v| v.parse::<i64>().is_ok()) {
        return CsvType::Int;
    }
    if non_empty.iter().all(|v| v.parse::<f64>().is_ok()) {
        return CsvType::Float;
    }
    if non_empty.iter().all(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "false")) {
        return CsvType::Bool;
    }
    CsvType::String
}

fn parse_value(raw: &str, ty: CsvType, file: &str, line: usize, column: &str) -> Result<Option<Value>> {
    if raw.is_empty() {
        return Ok(None);
    }
    let bad = |what: &str| format_err(FORMAT, "schema", Some(file), Some(line), format!("column {column:?}: {raw:?} is not {what}"));
    Ok(Some(match ty {
        CsvType::Int => Value::I64(raw.parse::<i64>().map_err(|_| bad("an integer"))?),
        CsvType::Float => Value::F64(raw.parse::<f64>().map_err(|_| bad("a number"))?),
        CsvType::Bool => match raw.to_ascii_lowercase().as_str() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => return Err(bad("a boolean")),
        },
        CsvType::String => Value::String(raw.to_string()),
    }))
}

/// Imports `vertices_csv` and `edges_csv` (already-read text) as structural relation
/// `relation`. See the module doc comment.
pub fn import_csv_str(
    db: &Database,
    vertices_csv: &str,
    edges_csv: &str,
    relation: &str,
    opts: &CsvOptions,
) -> Result<CsvImport> {
    const VF: &str = "vertices";
    const EF: &str = "edges";

    // --- stage "schema" -----------------------------------------------------------------
    let vrows = parse_csv(vertices_csv, VF)?;
    let erows = parse_csv(edges_csv, EF)?;
    let vheader = &vrows
        .first()
        .ok_or_else(|| format_err(FORMAT, "schema", Some(VF), None, "file is empty (no header row)"))?
        .fields;
    check_unique_header(vheader, VF)?;
    let id_idx = header_index(vheader, &opts.id_column, VF)?;
    let eheader = &erows
        .first()
        .ok_or_else(|| format_err(FORMAT, "schema", Some(EF), None, "file is empty (no header row)"))?
        .fields;
    check_unique_header(eheader, EF)?;
    let src_idx = header_index(eheader, &opts.src_column, EF)?;
    let dst_idx = header_index(eheader, &opts.dst_column, EF)?;

    for name in opts.types.keys() {
        if !vheader.contains(name) {
            return Err(format_err(
                FORMAT,
                "schema",
                Some(VF),
                Some(1),
                format!("a type was declared for {name:?}, which is not a column of this file"),
            ));
        }
    }

    for r in &vrows[1..] {
        if r.fields.len() != vheader.len() {
            return Err(format_err(
                FORMAT,
                "schema",
                Some(VF),
                Some(r.line),
                format!("row has {} fields, the header has {}", r.fields.len(), vheader.len()),
            ));
        }
    }
    for r in &erows[1..] {
        if r.fields.len() != eheader.len() {
            return Err(format_err(
                FORMAT,
                "schema",
                Some(EF),
                Some(r.line),
                format!("row has {} fields, the header has {}", r.fields.len(), eheader.len()),
            ));
        }
    }

    // Column types: declared, else inferred over the whole file.
    let mut columns: Vec<(String, CsvType)> = Vec::new();
    for (k, name) in vheader.iter().enumerate() {
        if k == id_idx || name == LABEL_COLUMN {
            continue;
        }
        let ty = match opts.types.get(name) {
            Some(&t) => t,
            None => {
                let vals: Vec<&str> = vrows[1..].iter().map(|r| r.fields[k].as_str()).collect();
                infer_type(&vals)
            }
        };
        columns.push((name.clone(), ty));
    }

    // Parse every property value now (a declared type that does not hold is a schema error).
    let mut parsed: Vec<ParsedVertex> = Vec::with_capacity(vrows.len() - 1);
    let mut labels_seen: BTreeSet<String> = BTreeSet::new();
    for r in &vrows[1..] {
        let id = r.fields[id_idx].clone();
        if id.is_empty() {
            return Err(format_err(FORMAT, "schema", Some(VF), Some(r.line), "empty id"));
        }
        let mut props = Vec::new();
        for (name, ty) in &columns {
            let k = vheader.iter().position(|h| h == name).expect("column came from the header");
            if let Some(v) = parse_value(&r.fields[k], *ty, VF, r.line, name)? {
                props.push((name.clone(), v));
            }
        }
        let mut labels = Vec::new();
        if let Some(k) = vheader.iter().position(|h| h == LABEL_COLUMN) {
            for l in r.fields[k].split_ascii_whitespace() {
                labels.push(l.to_string());
                labels_seen.insert(l.to_string());
            }
        }
        parsed.push((id, props, labels));
    }

    // --- stage "ids" --------------------------------------------------------------------
    let mut ids: BTreeSet<&str> = BTreeSet::new();
    for ((id, _, _), r) in parsed.iter().zip(&vrows[1..]) {
        if !ids.insert(id.as_str()) {
            return Err(format_err(FORMAT, "ids", Some(VF), Some(r.line), format!("duplicate vertex id {id:?}")));
        }
    }
    let mut edge_pairs: Vec<(&str, &str)> = Vec::with_capacity(erows.len().saturating_sub(1));
    let mut edge_seen: BTreeSet<(&str, &str)> = BTreeSet::new();
    for r in &erows[1..] {
        let (s, t) = (r.fields[src_idx].as_str(), r.fields[dst_idx].as_str());
        for (what, id) in [(&opts.src_column, s), (&opts.dst_column, t)] {
            if id.is_empty() {
                return Err(format_err(FORMAT, "ids", Some(EF), Some(r.line), format!("empty {what}")));
            }
            if !ids.contains(id) {
                return Err(format_err(
                    FORMAT,
                    "ids",
                    Some(EF),
                    Some(r.line),
                    format!("{what} {id:?} is not a vertex id in the vertices file"),
                ));
            }
        }
        if !edge_seen.insert((s, t)) {
            return Err(format_err(FORMAT, "ids", Some(EF), Some(r.line), format!("duplicate edge ({s:?}, {t:?})")));
        }
        edge_pairs.push((s, t));
    }

    // --- stage "commit" -----------------------------------------------------------------
    let mut txn = db.try_write()?;
    txn.declare_relation(relation)?;
    txn.declare_column(&opts.id_property).or_else(|e| match e {
        Error::NameAlreadyExists(_) => Ok(()),
        other => Err(other),
    })?;
    let mut vertices: BTreeMap<String, VertexId> = BTreeMap::new();
    for (id, props, labels) in &parsed {
        let v = txn.add_vertex()?;
        txn.set_property(v, &opts.id_property, Value::String(id.clone()))?;
        for (name, value) in props {
            txn.set_property(v, name, value.clone())?;
        }
        for l in labels {
            txn.set_label(v, l)?;
        }
        vertices.insert(id.clone(), v);
    }
    let edges: Vec<(VertexId, VertexId)> = edge_pairs.iter().map(|&(s, t)| (vertices[s], vertices[t])).collect();
    let added = txn.add_edges_batch(relation, &edges)?;
    txn.commit()?;

    Ok(CsvImport {
        relation: relation.to_string(),
        vertices,
        edges: added,
        columns,
        labels: labels_seen.into_iter().collect(),
    })
}

/// Imports the vertices file at `vertices_path` and the edges file at `edges_path` as
/// structural relation `relation`.
pub fn import_csv(
    db: &Database,
    vertices_path: impl AsRef<Path>,
    edges_path: impl AsRef<Path>,
    relation: &str,
    opts: &CsvOptions,
) -> Result<CsvImport> {
    let v = std::fs::read_to_string(vertices_path)?;
    let e = std::fs::read_to_string(edges_path)?;
    import_csv_str(db, &v, &e, relation, opts)
}

// ---------------------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------------------

fn value_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::I64(i) => i.to_string(),
        Value::F64(f) => f.to_string(),
        Value::String(s) => s.clone(),
        // Lossy, and documented as such: a `Bytes` column exports as lowercase hex and a
        // `Timestamp` as its millisecond integer, so re-importing them gives a `String` /
        // `Int` column unless the caller declares otherwise. CSV has no byte or instant type.
        Value::Bytes(b) => b.iter().map(|x| format!("{x:02x}")).collect(),
        Value::Timestamp(ms) => ms.to_string(),
    }
}

/// Writes `snapshot`'s vertices and the edges of binary relation `relation` as two CSV
/// documents, returned as `(vertices, edges)` strings.
///
/// Ids are the value of [`CsvOptions::id_property`] when the vertex has one, and otherwise
/// the vertex's slot rendered as a decimal -- so a database that was not imported from CSV
/// still exports something a reader can join on. Every property column of the snapshot is a
/// column of the vertices file (label-backing columns excluded); labels go to
/// [`LABEL_COLUMN`].
pub fn export_csv_strings(snapshot: &Snapshot, relation: &str, opts: &CsvOptions) -> Result<(String, String)> {
    let mut v = Vec::new();
    let mut e = Vec::new();
    export_csv_to(snapshot, relation, opts, &mut v, &mut e)?;
    Ok((String::from_utf8(v).expect("UTF-8 in, UTF-8 out"), String::from_utf8(e).expect("UTF-8 in, UTF-8 out")))
}

/// [`export_csv_strings`] straight to two files. Returns `(vertices written, edges written)`.
pub fn export_csv(
    snapshot: &Snapshot,
    relation: &str,
    vertices_path: impl AsRef<Path>,
    edges_path: impl AsRef<Path>,
    opts: &CsvOptions,
) -> Result<(usize, usize)> {
    let mut vf = std::fs::File::create(vertices_path)?;
    let mut ef = std::fs::File::create(edges_path)?;
    export_csv_to(snapshot, relation, opts, &mut vf, &mut ef)
}

fn export_csv_to(
    snapshot: &Snapshot,
    relation: &str,
    opts: &CsvOptions,
    vout: &mut impl Write,
    eout: &mut impl Write,
) -> Result<(usize, usize)> {
    match snapshot.relation_kind(relation) {
        Some(crate::RelationKind::Hyper) => {
            return Err(Error::WrongRelationKind { name: relation.into(), expected: "binary" })
        }
        None => return Err(Error::UnknownName(relation.to_string())),
        Some(_) => {}
    }
    let props: Vec<String> = snapshot.columns().into_iter().filter(|c| *c != opts.id_property).collect();
    let labels_exist = !snapshot.labels().is_empty();

    let mut header = vec![opts.id_column.clone()];
    header.extend(props.iter().cloned());
    if labels_exist {
        header.push(LABEL_COLUMN.to_string());
    }
    write_row(vout, &header)?;

    let verts = snapshot.vertices();
    let mut id_of: BTreeMap<u64, String> = BTreeMap::new();
    for &v in &verts {
        let slot = snapshot.slot_of(v)?;
        let id = match snapshot.get_property(v, &opts.id_property)? {
            Some(val) => value_text(&val),
            None => slot.to_string(),
        };
        let mut row = vec![id.clone()];
        for c in &props {
            row.push(snapshot.get_property(v, c)?.as_ref().map(value_text).unwrap_or_default());
        }
        if labels_exist {
            row.push(snapshot.labels_of(v)?.join(" "));
        }
        write_row(vout, &row)?;
        id_of.insert(slot, id);
    }

    write_row(eout, &[opts.src_column.clone(), opts.dst_column.clone()])?;
    let csr = snapshot.csr(relation)?;
    let (capacity, _) = csr.shape();
    let indptr = csr.indptr();
    let indices = csr.indices();
    let mut edges = 0usize;
    for slot in 0..capacity {
        let Some(src) = id_of.get(&slot) else { continue };
        let (lo, hi) = (indptr[slot as usize] as usize, indptr[slot as usize + 1] as usize);
        for &c in &indices[lo..hi] {
            let Some(dst) = id_of.get(&c) else { continue };
            write_row(eout, &[src.clone(), dst.clone()])?;
            edges += 1;
        }
    }
    Ok((verts.len(), edges))
}
