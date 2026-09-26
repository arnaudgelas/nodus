//! MatrixMarket coordinate files for one binary relation (T-091).
//!
//! # What is supported
//!
//! Banner: `%%MatrixMarket matrix coordinate <field> <symmetry>`, case-insensitive, with
//! `field` one of `pattern` / `integer` and `symmetry` one of `general` / `symmetric`. The
//! `array` storage format, and the `real` / `complex` fields, are rejected at the `"schema"`
//! stage -- the engine's binary relations are boolean adjacency (or a representative `EdgeId`
//! per entry), so there is nothing here for a real-valued matrix to mean.
//!
//! Body: a dimension line `nrows ncols nnz`, then `nnz` entry lines, 1-based, `i j` for
//! `pattern` and `i j value` for `integer`. `%` comment lines and blank lines are skipped
//! anywhere. The matrix must be **square** (a binary relation is `vertices x vertices`).
//!
//! # Import
//!
//! [`import_matrix_market`] declares `relation` as a **structural** relation and mints
//! `nrows` vertices, so row/column index `i` (1-based) is [`MatrixMarketImport::vertices`]`[i
//! - 1]`. An `integer` file's values are read and validated but **not stored**: an
//! `IdentifiedRelation`'s cell holds an `EdgeId` this database minted, which a foreign file
//! cannot supply, and no weight matrix exists (D-06). The count is reported in
//! [`MatrixMarketImport::values_ignored`] rather than silently dropped.
//!
//! A `symmetric` file stores only the lower triangle; both `(i, j)` and `(j, i)` are added
//! (an entry above the diagonal is an error at the `"ids"` stage, as the format requires).
//!
//! # Export
//!
//! [`export_matrix_market`] reads the level-merged CSR of the relation
//! ([`crate::Snapshot::csr`]) and writes the **live vertices in slot order, densely
//! re-indexed**: index `i` (1-based) is `snapshot.vertices()[i - 1]`, so `nrows` is the live
//! vertex count and not the matrix's (power-of-two) capacity. That makes
//! import -> export -> import a fixed point even after deletions; the cost is that the file
//! does not preserve which slot a vertex occupied, which no MatrixMarket reader could use
//! anyway. [`MatrixMarketOptions::symmetric`] writes the lower triangle only and **fails**
//! (rather than silently losing entries) if the matrix is not symmetric.

use std::io::Write;
use std::path::Path;

use nodus_core::VertexId;

use crate::database::Database;
use crate::error::{Error, Result};
use crate::io::format_err;
use crate::snapshot::Snapshot;
use crate::RelationKind;

const FORMAT: &str = "matrix-market";

/// The numeric field of a MatrixMarket coordinate file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// `pattern`: entry lines are `i j`, no value.
    Pattern,
    /// `integer`: entry lines are `i j value`.
    Integer,
}

/// What [`import_matrix_market`] produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixMarketImport {
    /// The structural relation the entries were written to.
    pub relation: String,
    /// Vertex for each 1-based matrix index: index `i` is `vertices[i - 1]`.
    pub vertices: Vec<VertexId>,
    /// Entries added (both triangles counted, for a `symmetric` file).
    pub edges: usize,
    /// The file's declared field.
    pub field: Field,
    /// Whether the file declared `symmetric`.
    pub symmetric: bool,
    /// `integer` values read and discarded (see the module doc comment).
    pub values_ignored: usize,
}

/// How [`export_matrix_market`] writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatrixMarketOptions {
    /// `Pattern` writes `i j`; `Integer` writes `i j value`, the value being the
    /// representative `EdgeId` for an identified relation and `1` for a structural one.
    pub field: Field,
    /// Write only the lower triangle under a `symmetric` banner. Fails with
    /// [`Error::Format`] if the matrix is not symmetric.
    pub symmetric: bool,
}

impl Default for MatrixMarketOptions {
    fn default() -> Self {
        MatrixMarketOptions { field: Field::Pattern, symmetric: false }
    }
}

struct Header {
    field: Field,
    symmetric: bool,
}

/// Lines of a MatrixMarket body, paired with their 1-based line number, comments and blanks
/// removed.
fn body_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines().enumerate().filter_map(|(i, l)| {
        let t = l.trim();
        if t.is_empty() || t.starts_with('%') {
            None
        } else {
            Some((i + 1, t))
        }
    })
}

fn stage_schema(text: &str) -> Result<(Header, usize, usize, usize, usize)> {
    let first = text.lines().next().ok_or_else(|| format_err(FORMAT, "schema", None, None, "file is empty"))?;
    let banner = first.trim();
    let lower = banner.to_ascii_lowercase();
    if !lower.starts_with("%%matrixmarket") {
        return Err(format_err(FORMAT, "schema", None, Some(1), format!("not a MatrixMarket banner: {banner:?}")));
    }
    let fields: Vec<&str> = lower.split_ascii_whitespace().collect();
    if fields.len() < 5 {
        return Err(format_err(
            FORMAT,
            "schema",
            None,
            Some(1),
            format!("banner needs `matrix coordinate <field> <symmetry>`, got {banner:?}"),
        ));
    }
    if fields[1] != "matrix" {
        return Err(format_err(FORMAT, "schema", None, Some(1), format!("object must be `matrix`, got {:?}", fields[1])));
    }
    if fields[2] != "coordinate" {
        return Err(format_err(
            FORMAT,
            "schema",
            None,
            Some(1),
            format!("only the `coordinate` format is supported, got {:?}", fields[2]),
        ));
    }
    let field = match fields[3] {
        "pattern" => Field::Pattern,
        "integer" => Field::Integer,
        other => {
            return Err(format_err(
                FORMAT,
                "schema",
                None,
                Some(1),
                format!("field must be `pattern` or `integer`, got {other:?}"),
            ))
        }
    };
    let symmetric = match fields[4] {
        "general" => false,
        "symmetric" => true,
        other => {
            return Err(format_err(
                FORMAT,
                "schema",
                None,
                Some(1),
                format!("symmetry must be `general` or `symmetric`, got {other:?}"),
            ))
        }
    };

    let (line_no, dims) = body_lines(text)
        .find(|&(n, _)| n > 1)
        .ok_or_else(|| format_err(FORMAT, "schema", None, None, "file ends before the dimension line"))?;
    let parts: Vec<&str> = dims.split_ascii_whitespace().collect();
    if parts.len() != 3 {
        return Err(format_err(
            FORMAT,
            "schema",
            None,
            Some(line_no),
            format!("dimension line must be `nrows ncols nnz`, got {dims:?}"),
        ));
    }
    let mut n = [0usize; 3];
    for (k, p) in parts.iter().enumerate() {
        n[k] = p
            .parse::<usize>()
            .map_err(|_| format_err(FORMAT, "schema", None, Some(line_no), format!("{p:?} is not a non-negative integer")))?;
    }
    let (nrows, ncols, nnz) = (n[0], n[1], n[2]);
    if nrows != ncols {
        return Err(format_err(
            FORMAT,
            "schema",
            None,
            Some(line_no),
            format!("a binary relation needs a square matrix, got {nrows} x {ncols}"),
        ));
    }
    Ok((Header { field, symmetric }, nrows, ncols, nnz, line_no))
}

/// [`import_matrix_market`] over an in-memory document.
pub fn import_matrix_market_str(db: &Database, text: &str, relation: &str) -> Result<MatrixMarketImport> {
    let (header, nrows, _ncols, nnz, dim_line) = stage_schema(text)?;

    // --- stage "ids": parse and check every entry, writing nothing ----------------------
    let mut pairs: Vec<(usize, usize)> = Vec::with_capacity(nnz);
    let mut values_ignored = 0usize;
    let mut seen = std::collections::BTreeSet::new();
    for (line_no, line) in body_lines(text).filter(|&(n, _)| n > dim_line) {
        if pairs.len() >= nnz {
            return Err(format_err(
                FORMAT,
                "ids",
                None,
                Some(line_no),
                format!("more entries than the declared nnz of {nnz}"),
            ));
        }
        let parts: Vec<&str> = line.split_ascii_whitespace().collect();
        let want = if header.field == Field::Integer { 3 } else { 2 };
        if parts.len() != want {
            return Err(format_err(
                FORMAT,
                "ids",
                None,
                Some(line_no),
                format!("entry needs {want} fields for a `{:?}` file, got {}", header.field, parts.len()),
            ));
        }
        let mut idx = [0usize; 2];
        for k in 0..2 {
            idx[k] = parts[k]
                .parse::<usize>()
                .map_err(|_| format_err(FORMAT, "ids", None, Some(line_no), format!("{:?} is not an index", parts[k])))?;
            if idx[k] < 1 || idx[k] > nrows {
                return Err(format_err(
                    FORMAT,
                    "ids",
                    None,
                    Some(line_no),
                    format!("index {} is outside 1..={nrows}", idx[k]),
                ));
            }
        }
        if header.field == Field::Integer {
            parts[2]
                .parse::<i64>()
                .map_err(|_| format_err(FORMAT, "ids", None, Some(line_no), format!("{:?} is not an integer", parts[2])))?;
            values_ignored += 1;
        }
        let (i, j) = (idx[0], idx[1]);
        if header.symmetric && j > i {
            return Err(format_err(
                FORMAT,
                "ids",
                None,
                Some(line_no),
                format!("a `symmetric` file stores the lower triangle only, got ({i}, {j})"),
            ));
        }
        if !seen.insert((i, j)) {
            return Err(format_err(FORMAT, "ids", None, Some(line_no), format!("duplicate entry ({i}, {j})")));
        }
        pairs.push((i, j));
    }
    if pairs.len() != nnz {
        return Err(format_err(
            FORMAT,
            "ids",
            None,
            Some(dim_line),
            format!("declared nnz of {nnz} but the file holds {} entries", pairs.len()),
        ));
    }

    // --- stage "commit" -----------------------------------------------------------------
    let mut txn = db.try_write()?;
    txn.declare_relation(relation)?;
    let vertices: Vec<VertexId> = (0..nrows).map(|_| txn.add_vertex()).collect::<Result<_>>()?;
    let mut edges: Vec<(VertexId, VertexId)> = Vec::with_capacity(if header.symmetric { pairs.len() * 2 } else { pairs.len() });
    for &(i, j) in &pairs {
        edges.push((vertices[i - 1], vertices[j - 1]));
        if header.symmetric && i != j {
            edges.push((vertices[j - 1], vertices[i - 1]));
        }
    }
    let added = txn.add_edges_batch(relation, &edges)?;
    txn.commit()?;

    Ok(MatrixMarketImport {
        relation: relation.to_string(),
        vertices,
        edges: added,
        field: header.field,
        symmetric: header.symmetric,
        values_ignored,
    })
}

/// Imports the MatrixMarket file at `path` as structural relation `relation`. See the module
/// doc comment.
pub fn import_matrix_market(db: &Database, path: impl AsRef<Path>, relation: &str) -> Result<MatrixMarketImport> {
    let text = std::fs::read_to_string(path)?;
    import_matrix_market_str(db, &text, relation)
}

/// [`export_matrix_market`] into a `String`.
pub fn export_matrix_market_string(
    snapshot: &Snapshot,
    relation: &str,
    opts: MatrixMarketOptions,
) -> Result<String> {
    let mut buf = Vec::new();
    export_matrix_market_to(snapshot, relation, opts, &mut buf)?;
    Ok(String::from_utf8(buf).expect("MatrixMarket output is ASCII"))
}

/// Writes binary relation `relation` of `snapshot` as a MatrixMarket coordinate file at
/// `path`. Returns the number of entries written. See the module doc comment.
pub fn export_matrix_market(
    snapshot: &Snapshot,
    relation: &str,
    path: impl AsRef<Path>,
    opts: MatrixMarketOptions,
) -> Result<usize> {
    let mut f = std::fs::File::create(path)?;
    export_matrix_market_to(snapshot, relation, opts, &mut f)
}

fn export_matrix_market_to(
    snapshot: &Snapshot,
    relation: &str,
    opts: MatrixMarketOptions,
    out: &mut impl Write,
) -> Result<usize> {
    match snapshot.relation_kind(relation) {
        Some(RelationKind::Hyper) => {
            return Err(Error::WrongRelationKind { name: relation.into(), expected: "binary" })
        }
        None => return Err(Error::UnknownName(relation.to_string())),
        Some(_) => {}
    }
    let csr = snapshot.csr(relation)?;
    let (capacity, _) = csr.shape();
    let indptr = csr.indptr();
    let indices = csr.indices();
    let values = csr.values();

    // Rows/columns of the file are the **live vertices in slot order**, densely re-indexed,
    // not the matrix's capacity: a file written from a database with freed slots would
    // otherwise carry empty rows the reader would turn into isolated vertices, and
    // import -> export -> import would not be a fixed point.
    let live = snapshot.vertices();
    let mut dense = vec![u64::MAX; capacity as usize];
    for (d, &v) in live.iter().enumerate() {
        let slot = snapshot.slot_of(v)?;
        if let Some(cell) = dense.get_mut(slot as usize) {
            *cell = d as u64;
        }
    }
    let n = live.len() as u64;

    let mut entries: Vec<(u64, u64, u64)> = Vec::with_capacity(indices.len());
    for slot in 0..capacity {
        let r = dense[slot as usize];
        if r == u64::MAX {
            continue;
        }
        let (lo, hi) = (indptr[slot as usize] as usize, indptr[slot as usize + 1] as usize);
        for k in lo..hi {
            let c = match dense.get(indices[k] as usize) {
                Some(&d) if d != u64::MAX => d,
                _ => continue,
            };
            entries.push((r, c, values.map_or(1, |vs| vs[k])));
        }
    }
    // `dense` is monotonic in slot, so `entries` is already ascending by (row, column).
    debug_assert!(entries.windows(2).all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1)));

    if opts.symmetric {
        let pairs: Vec<(u64, u64)> = entries.iter().map(|&(r, c, _)| (r, c)).collect();
        for &(r, c) in &pairs {
            if r != c && pairs.binary_search(&(c, r)).is_err() {
                return Err(format_err(
                    FORMAT,
                    "schema",
                    None,
                    None,
                    format!("`symmetric` was requested but ({c}, {r}) is missing for ({r}, {c})"),
                ));
            }
        }
        entries.retain(|&(r, c, _)| c <= r);
    }

    let field = match opts.field {
        Field::Pattern => "pattern",
        Field::Integer => "integer",
    };
    let symmetry = if opts.symmetric { "symmetric" } else { "general" };
    writeln!(out, "%%MatrixMarket matrix coordinate {field} {symmetry}")?;
    writeln!(out, "% written by nodus (T-091): relation {relation:?}")?;
    writeln!(out, "{n} {n} {}", entries.len())?;
    for &(r, c, v) in &entries {
        match opts.field {
            Field::Pattern => writeln!(out, "{} {}", r + 1, c + 1)?,
            Field::Integer => writeln!(out, "{} {} {}", r + 1, c + 1, v)?,
        }
    }
    Ok(entries.len())
}
