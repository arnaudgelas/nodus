//! T-091 import/export: the interchange formats the facade reads and writes.
//!
//! - [`matrix_market`]: MatrixMarket coordinate files (`pattern` and `integer` fields,
//!   `general` and `symmetric` symmetry) for one binary relation.
//! - [`csv`]: a vertices file plus an edges file, with declared or inferred column types.
//! - HIF (JSON hypergraph interchange) lives in [`crate::hif`]: [`crate::hif::import_hif`]
//!   was there already; T-091 adds [`crate::hif::export_hif`] to pair with it.
//!
//! # Staged validation, everywhere
//!
//! Every reader validates in the same three stages HIF import uses, and each stage runs to
//! completion before the next begins, so **a rejected file leaves the database untouched**:
//!
//! 1. `"schema"` -- the header: the MatrixMarket banner and its dimension line, the CSV
//!    header row and the declared types. Shape problems (a non-square matrix for a binary
//!    relation, a missing `src`/`dst` column, a duplicate header name) are caught here.
//! 2. `"ids"` -- referential and uniqueness checks over the whole body, with no writes: an
//!    index outside `1..=nrows`, a duplicate vertex id, an edge naming an unknown vertex, a
//!    duplicate edge.
//! 3. `"commit"` -- one write transaction, using [`crate::WriteTxn::add_edges_batch`].
//!
//! Failures are [`crate::Error::Format`], carrying the format, the stage, the file (when
//! more than one is read) and the **1-based line number** in the source. Nothing in these
//! modules panics on malformed input: `tests/interchange.rs` asserts that for a truncated
//! file, a bad header, an out-of-range id, a duplicate edge and a wrong dimension.
//!
//! # Not built: Parquet
//!
//! Evaluated and **deferred**, with the numbers, in `docs/V0-SCAFFOLD-STATUS.md` §34: the
//! `parquet` + `arrow-array` pair resolves to 89 external packages against this workspace's
//! current 64, and one of them (`tiny-keccak`, reached through `ahash` -> `const-random` ->
//! `const-random-macro`) is **CC0-1.0 only**, which is outside `deny.toml`'s allow list. The
//! CSV path covers the same vertex/edge shape.

pub mod csv;
pub mod matrix_market;

use crate::error::Error;

/// A staged-validation failure in one of the interchange readers.
pub(crate) fn format_err(
    format: &'static str,
    stage: &'static str,
    file: Option<&str>,
    line: Option<usize>,
    message: impl Into<String>,
) -> Error {
    Error::Format { format, stage, file: file.map(str::to_string), line, message: message.into() }
}
