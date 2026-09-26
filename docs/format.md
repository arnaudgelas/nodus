# Formats (T-054)

Normative specification of the byte- and text-level formats nodus reads and writes. Two
halves:

1. **The checkpoint format (D-24)** — the engine's own on-disk form, written by
   `Database::save` and read by `Database::load`. Referenced as normative by
   [`05-persistence.md`](design/05-persistence.md) §1. **Not written yet**: the implementation
   is in `crates/nodus-store/src/checkpoint.rs` and `docs/V0-SCAFFOLD-STATUS.md` §21 describes
   it, but neither is a specification. This remains T-054's open half.
2. **The interchange formats (T-091)** — MatrixMarket, CSV and HIF: what nodus reads from and
   writes to the outside world. Specified below; implemented in `crates/nodus/src/io/` and
   `crates/nodus/src/hif.rs`, with the Python surface in `crates/nodus-py`.

---

## 1. Rules that hold for every interchange format

**Staged validation.** Every reader runs three stages, each to completion before the next
begins, so a rejected document leaves the database byte-for-byte untouched:

| Stage | What it checks |
|---|---|
| `schema` | The header and the shape: the MatrixMarket banner and dimension line, the CSV header row and declared column types, the HIF top-level object. Per-field parses live here too. |
| `ids` | Referential and uniqueness checks over the whole body, with nothing written: an index outside `1..=nrows`, a duplicate vertex id, an edge naming an unknown vertex, a duplicate edge or incidence. |
| `commit` | One write transaction. Binary edges go in through `WriteTxn::add_edges_batch` (T-025). |

**Errors, not panics.** A rejected document is `nodus::Error::Format { format, stage, file,
line, message }` (or `Error::Hif { stage, message }` for HIF, which predates the variant),
carrying the 1-based line number in the source whenever the failure is attributable to one,
and the file name when a reader reads more than one. `FormatError` / `HifError` in Python.
No input reaches a `panic!`, an `unwrap` or an index out of range: `crates/nodus/tests/
interchange.rs` asserts this for a truncated file, a bad header, an out-of-range id, a
duplicate edge and a wrong dimension, in every format.

**Round-tripping.** `import -> export -> import` is a fixed point for all three formats
(25 seeds each, `crates/nodus/tests/interchange.rs`), up to the ids the second import mints.
The exporters write the **live vertices in slot order, densely re-indexed**, never matrix
capacity or raw slots — otherwise a database with freed slots would export empty rows that a
reader would turn into isolated vertices, and the round trip would not close.

**What no interchange format can carry.** Edge properties (the engine indexes property
columns by *vertex* slot, D-09), `EdgeId`s minted by another database, and edge weights (no
weight matrix `W_{R,prop}` exists — D-06). Readers that meet such data report it in their
return value (`values_ignored`, `skipped_edge_attrs`) rather than dropping it silently.

---

## 2. MatrixMarket (`crates/nodus/src/io/matrix_market.rs`)

One binary relation as a coordinate-format file.

### Grammar

```
line 1:   %%MatrixMarket matrix coordinate <field> <symmetry>
          <field>    ::= pattern | integer
          <symmetry> ::= general | symmetric
          (case-insensitive)
anywhere: %<comment>            -- skipped
          <blank>               -- skipped
next:     <nrows> <ncols> <nnz> -- non-negative decimal integers, nrows == ncols
then:     <i> <j>               -- 1-based, for `pattern`
          <i> <j> <value>       -- 1-based plus a decimal i64, for `integer`
```

`matrix` and `coordinate` are the only object and storage format accepted; `array`, `real`
and `complex` are rejected at the `schema` stage, because a binary relation is boolean
adjacency (or a representative `EdgeId` per entry) and a real-valued matrix has nothing to
map onto. `nrows != ncols` is rejected for the same reason.

### Reading

`import_matrix_market(db, path, relation)` declares `relation` as a **structural** relation
and mints `nrows` vertices, so 1-based index `i` is `vertices[i - 1]`.

- `symmetric` files store the lower triangle; both `(i, j)` and `(j, i)` are added, and an
  entry with `j > i` is an `ids`-stage error.
- `integer` values are parsed and validated, then **discarded** — an identified relation's
  cell holds an `EdgeId` this database minted, which a foreign file cannot supply. The count
  comes back as `values_ignored`.
- An entry count that disagrees with the declared `nnz`, in either direction, is an error.
- Duplicate `(i, j)` entries are an error (they are not idempotent in the format's semantics).

### Writing

`export_matrix_market(snapshot, relation, path, opts)` reads the level-merged CSR
(`Snapshot::csr`), maps rows and columns through the live-vertex dense re-indexing above, and
writes `nrows = ncols = |live vertices|`. `opts.field` picks `pattern` (entries only) or
`integer` (entries plus the representative `EdgeId`, or `1` for a structural relation).
`opts.symmetric` writes the lower triangle under a `symmetric` banner and **fails** with an
`Error::Format` if the matrix is not symmetric, rather than losing the unmirrored entries.

---

## 3. CSV (`crates/nodus/src/io/csv.rs`)

Two documents: a vertices file and an edges file. RFC 4180 throughout — `"` quotes a field,
`""` is a literal quote inside one, and a quoted field may span lines (a row's reported line
number is the line its first character is on). An unterminated quoted field is a `schema`
error, which is how a truncated file is caught.

### Vertices file

```
id,name,age,:label
a,alice,30,Person
b,"bob, jr",41,Person Admin
c,carol,,Person
```

- The id column is named by `CsvOptions::id_column` (default `id`) and is required, unique and
  non-empty. Its value is stored in the property column `CsvOptions::id_property`
  (default `csv:id`) so an export can write the same ids back.
- `:label` (`io::csv::LABEL_COLUMN`, `nodus.CSV_LABEL_COLUMN` in Python) is a
  space-separated list of labels, not a property.
- Every other column is a property column.

### Edges file

```
src,dst
a,b
b,c
```

`CsvOptions::src_column` / `dst_column` (default `src` / `dst`) are required; both values must
be ids present in the vertices file. Every other column is ignored — there is nowhere to put
an edge property. A repeated `(src, dst)` pair is an `ids` error.

### Column types: declared or inferred

`CsvOptions::types` declares a column as `Int` / `Float` / `Bool` / `String`
(`"int"` / `"float"` / `"bool"` / `"str"` in Python). Undeclared columns are **inferred** from
the non-empty values over the whole file, first match wins:

1. every value parses as `i64` → `Int`
2. every value parses as `f64` → `Float`
3. every value is `true` / `false` (case-insensitive) → `Bool`
4. otherwise → `String`

An empty field is always "unset" (`Value::Null`), never the empty string, in every type. A
*declared* type a value does not satisfy is a `schema` error with the row's line number:
inference never silently widens a declared column to `String`, and declaring a type for a
column the file does not have is likewise an error.

### Writing

`export_csv(snapshot, relation, vertices_path, edges_path, opts)` writes every property column
of the snapshot (label-backing columns excluded, which `Snapshot::columns` already filters),
plus `:label` when any label exists. A vertex with no `csv:id` value exports its **slot** as
the id, so a database that was never imported from CSV still produces a joinable file.
`Bytes` values export as lowercase hex and `Timestamp` as its millisecond integer — lossy, and
they re-import as `String` / `Int` unless the caller declares otherwise. CSV has no byte or
instant type; this is stated rather than worked around.

---

## 4. HIF (`crates/nodus/src/hif.rs`)

The JSON Hypergraph Interchange Format: a top-level object with optional `network-type`,
optional `nodes` and `edges` arrays, and a required `incidences` array.

### Reading

Unchanged from the existing importer (§31): `nodes`/`edges` ids are strings or integers,
`incidences` entries carry `edge`, `node` and an optional `direction` (the **role**, defaulting
to `member`). Nodes may be implicit — mentioned only by an incidence — but an incidence naming
an edge absent from a *present* `edges` list is an `ids` error, as are duplicate node ids,
duplicate edge ids and duplicate `(edge, node, role)` triples. Each node's original id is kept
in the `hif:id` column, and its scalar `attrs` become properties. Edge `attrs` are counted and
skipped (no per-hyperedge property store).

### Writing (T-091)

`export_hif(snapshot, hyper_relation, path)` is the inverse:

- `nodes`: every live vertex. Its `node` id is the `hif:id` value when it has one (string or
  integer, as stored) and otherwise its slot as an integer. Its non-null property columns
  become `attrs`, `hif:id` excluded; `Bytes` exports as hex, `Timestamp` as milliseconds.
- `edges`: every hyperedge of `hyper_relation` that has at least one member, keyed by its
  **hyperedge slot** as an integer.
- `incidences`: one entry per membership, sorted by `(edge, vertex slot, role)`, carrying
  `direction` for every role other than `member`.
- `network-type` is written as `"undirected"`.

`import -> export -> import` preserves the node ids, edge ids and the full
`(edge, node, role)` incidence set, and the second export is byte-identical to the first.

---

## 5. Parquet — evaluated, deferred

Not implemented, explicitly rather than silently. `parquet` + `arrow-array` (56 resolves,
89 packages across all targets) against this workspace's current 64 external packages is a
2.4× dependency graph for one optional file format, and one transitive dependency
(`tiny-keccak`, via `ahash` → `const-random` → `const-random-macro`) is **CC0-1.0 only**,
which is not on `deny.toml`'s allow list — adding it would need a licence exception, which
this pass's rules forbid taking unilaterally. Full reasoning and the measurements are in
`docs/V0-SCAFFOLD-STATUS.md` §34. The CSV path covers the same vertex/edge shape in the
meantime; revisit when a licence exception is actually wanted, or if `ahash` leaves the tree.
