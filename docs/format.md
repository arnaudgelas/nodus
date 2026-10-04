# Formats (T-054)

Normative specification of the byte- and text-level formats nodus reads and writes. Two
halves:

1. **The checkpoint format (D-24)** — the engine's own on-disk form, written by
   `Database::save` and read by `Database::load`. Referenced as normative by
   [`05-persistence.md`](design/05-persistence.md) §1. Specified in §6–§14 below; implemented
   in `crates/nodus-store/src/checkpoint.rs`.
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

---

# The checkpoint format (D-24)

Normative from here on. A reader implemented from §6–§14 alone reads what
`nodus_store::checkpoint::CheckpointStore::save` writes at `FORMAT_VERSION = 2`. Where the
prose and `crates/nodus-store/src/checkpoint.rs` disagree, the code is the bug.

Two things the design doc ([`05-persistence.md`](design/05-persistence.md) §1) names are
**not in this format**, and are called out here rather than left for a reader to discover:

- **The design doc's per-array checksums are one CRC32C per file.** Since format version 2
  every checkpoint file, `MANIFEST` included, ends in a 4-byte CRC32C trailer (§8), verified
  before any field is parsed (D-24 gap (b), closed). Format version 1 had none; a flipped bit
  inside an `Ai` array or a column's `i64` was read back as data.
- **There is no compression and no zstd framing.** Every array is written as plain
  little-endian fixed-width integers. §15 measures what zstd *would* buy.

---

## 6. Directory layout

```text
<root>/
  MANIFEST                          the only file written by atomic rename; names the current
                                    checkpoint. Absent => the store has never been saved to.
  snap/
    <N>/                            N is a decimal u64 with no padding ("0", "1", ...)
      catalog                       names, kinds, roles, capacities
      generations                   both SlotAllocators' generation vectors and free lists
      rel/<name>.grbmat             one per structural relation   (dense CSR image)
      rel/<name>.idmat              one per identified relation   (flat triple list)
      inc/<name>__<role>.grbmat     one per (hyper-relation, role) pair
      col/<name>.col                one per property column
```

`<name>` is the relation/column name verbatim, used as a filename. **A name containing `/`,
`\`, a NUL, or the two-character sequence `__` (for a hyper-relation) is not representable
and the writer does not check for it** — a real gap, recorded rather than papered over; v0
mints names only from `WriteTxn::declare_*`, which does not validate them either.

`snap/<N>` directories other than the one `MANIFEST` names are orphans (§12).

Absent directories mean nothing: a checkpoint of a database with no hyper-relations still
creates an empty `inc/`, because the writer `create_dir_all`s all three unconditionally. A
reader must not infer anything from a directory's existence — the **catalog is the only
authority** on what the checkpoint contains.

## 7. Primitives

All integers are **little-endian**, fixed width, unaligned, with no padding between fields.

| Notation | Encoding |
|---|---|
| `u32`, `u64`, `i64` | 4 / 8 / 8 bytes, two's complement for `i64` |
| `f64` | 8 bytes, IEEE-754 binary64, exactly `f64::to_le_bytes` (a NaN's payload survives) |
| `bool` | 1 byte; written as `0x00`/`0x01`, read as *"non-zero is true"* |
| `bytes` | `u64` length `L`, then `L` raw bytes |
| `str` | a `bytes` whose content must be valid UTF-8; otherwise `Corrupt` |
| `vec<u64>` | `u64` count `n`, then `n` × `u64` |
| `vec<u32>` | `u64` count `n`, then `n` × `u32` (note: the **count** is 8 bytes, the elements 4) |

There is no self-delimiting record framing and no length prefix on a file as a whole: every
file is read strictly sequentially, and each field's length is implied by the one before it.
Every file ends in a 4-byte CRC32C trailer (§8), which the loader verifies before it parses
anything, so a truncated or bit-flipped file fails as `ChecksumMismatch` (or, if truncated
below the 12-byte minimum, `Corrupt`) before any field is decoded.

## 8. File header

Every file, `MANIFEST` included, begins with the same 8 bytes:

```text
offset 0  [4] magic      a file-kind tag, ASCII
offset 4  [4] version    u32; FORMAT_VERSION = 2
```

and ends with the same 4:

```text
offset len-4  [4] crc    u32 LE; CRC32C (Castagnoli, init/xorout 0xFFFFFFFF, reflected --
                         the same function as the D-23 log's records, `crc32c.rs`) over
                         bytes [0, len-4) of the file, header included
```

The trailer is **not** part of any file's field list in §9-§11: those tables describe the
bytes between the header and the trailer. Every file is therefore at least 12 bytes. The
loader's order of checks for each file is: size against the `MemoryLimit` (`TooLarge`);
magic (`BadMagic`); version (`UnsupportedVersion`); minimum length; **CRC
(`ChecksumMismatch { what, stored, computed }`)**; and only then field parsing, so a corrupted
length field can never reach an allocation unless its file's checksum also matches. Magic and
version are checked first deliberately: an older (v1, trailer-less) or foreign file gets a
versioned or magic error, not a misleading checksum one.

| Magic | ASCII | File |
|---|---|---|
| `4e 44 43 4d` | `NDCM` | `MANIFEST` |
| `4e 44 43 54` | `NDCT` | `catalog` |
| `4e 44 47 4e` | `NDGN` | `generations` |
| `4e 44 4d 58` | `NDMX` | `*.grbmat` (BOOL matrix image) |
| `4e 44 49 44` | `NDID` | `*.idmat` (identified triple list) |
| `4e 44 43 4c` | `NDCL` | `*.col` (property column) |

A magic that is not the one expected **for that file's role** is `BadMagic { expected, found }`
— the check is per call site, so a `catalog` whose bytes happen to be a valid `generations`
file is still rejected. A version field other than `2` is
`UnsupportedVersion { found, max_known: 2 }`.

## 9. `MANIFEST` (28 bytes, fixed)

```text
[8]  header                    NDCM, version
[8]  snapshot_id       u64     the N of the current snap/<N>
[8]  watermark_txn_id  u64     every D-23 log transaction with txn_id <= this is already
                               reflected in the checkpoint; 0 when no log is in use
[4]  crc32c            u32     trailer (§8), over the preceding 24 bytes
```

`MANIFEST` is read whole into memory (it is capped at 4096 bytes), its checksum verified, and
decoded from the slice; trailing bytes between offset 24 and the trailer are **ignored**, but
since the trailer is the *last* 4 bytes of the file, an extended `MANIFEST` can only pass the
checksum if its writer computed one over the extension.

## 10. `catalog`

The catalog is the checkpoint's table of contents; nothing else enumerates its objects.

```text
[8]  header                    NDCT, version
u64  n_structural
     n_structural × { str name ; u64 capacity }
u64  n_identified
     n_identified × { str name ; u64 capacity }
u64  n_hyper
     n_hyper × { str name ; u64 n_roles ; n_roles × str role ; u64 vertex_capacity
                 ; u64 edge_capacity }
u64  n_columns
     n_columns × str name
```

`capacity` is the relation's matrix dimension (a power of two, ≥ 16), not its live vertex
count. Role order is significant: it is the declared order, and the loader rebuilds the
hyper-relation with exactly this role list in exactly this order.

## 11. The object files

### `rel/<name>.grbmat` and `inc/<name>__<role>.grbmat` — a BOOL matrix image

```text
[8]       header       NDMX, version
u64       nrows        must equal the catalog capacity for this object
vec<u64>  Ap           length is exactly nrows + 1; non-decreasing; Ap[0] == 0
vec<u64>  Ai           length is exactly Ap[nrows]; Ai[Ap[r] .. Ap[r+1]] are row r's columns
```

Always **dense** CSR: `Ap` has one slot per row of the matrix's full capacity whether or not
the row is occupied. The live matrix may be hypersparse; the hypersparse present-vector (`Ah`)
is resolved into real row ids at save time and is never persisted. There is **no `Ax`**: a
BOOL matrix's entries are all `true` (the only writer is `set_element(_, _, true)`), so
membership in `Ai` carries all the information there is.

A checkpoint is also a **full compaction**: under `CompactionPolicy::SizeTiered` a live
relation may hold several immutable levels with tombstones, and what is written here is the
merged, newest-wins view. A checkpoint therefore never contains a tombstone, and a loaded
relation always has exactly one level whatever policy produced it.

Entries are written sorted ascending by `(row, col)`, and duplicates cannot occur. A reader
**must not** rely on sortedness for correctness (the loader re-sorts), but a writer must
produce it for byte-identical re-saves.

`Ap.len() != nrows + 1` is `Corrupt`. Every other invariant above is **unchecked** by this
implementation: an `Ai` shorter than `Ap[nrows]` is a short read; an `Ai` value at or beyond
the column capacity is passed through to `GrB_Matrix_build`, which reports it as an engine
error.

For an incidence file the row dimension is the **vertex** capacity and the column dimension is
the hyperedge capacity, so `nrows` is the hyper-relation's `vertex_capacity`.

### `rel/<name>.idmat` — an identified relation

```text
[8]  header       NDID, version
u64  n
     n × { u64 src_slot ; u64 dst_slot ; u64 edge_id_raw }
```

A flat triple list, **not** a matrix: an identified relation's matrix cell holds a derived
*representative* `EdgeId` for the pair, and the authoritative data is the full `(s, t, EdgeId)`
list its side tables hold. Parallel edges appear as several triples with the same `(s, t)` and
distinct `edge_id_raw`, and their relative order is the order the loader reproduces (which
determines which one becomes the representative). `edge_id_raw` is `EdgeId::to_raw()`, the
packed generation/slot word; the loader does not validate it against `generations`.

The relation's capacity is in the catalog, not in this file.

### `col/<name>.col` — a property column

```text
[8]  header       NDCL, version
u64  n            number of set entries (never the slot count)
     n × { u64 slot_index ; value }
```

A `value` is a 1-byte tag then its payload:

| Tag | Type | Payload |
|---|---|---|
| `0x00` | `Bool` | `bool` (1 byte) |
| `0x01` | `I64` | `i64` |
| `0x02` | `F64` | `f64` |
| `0x03` | `String` | `str` |
| `0x04` | `Bytes` | `bytes` |
| `0x05` | `Timestamp` | `i64`, milliseconds since the Unix epoch |

`Value::Null` is **never written**: an unset slot is absent from the list, and that is what
makes a column's file O(set entries) rather than O(capacity). Any other tag byte is `Corrupt`.

A column is untyped on disk: nothing forbids two entries of one column carrying different
tags, and the loader accepts it, because `Column` itself is a heterogeneous slot→`Value` map.
Entries are written in ascending `slot_index`; the loader does not require it.

**Labels are columns.** The facade stores label *L* as the `Bool` column `@label:L`
(`nodus::LABEL_COLUMN_PREFIX`), so labels are checkpointed by this file and there is no
`labels/` directory, unlike the design doc's layout — `nodus-core` has no label concept of its
own for a `labels/` directory to hold.

### `generations`

```text
[8]        header               NDGN, version
vec<u32>   vertex_generations   one u32 per vertex slot ever allocated
vec<u64>   vertex_free_list     slot indices currently free, in the allocator's own stack order
vec<u32>   edge_generations
vec<u64>   edge_free_list
```

This is the whole of identity state (D-05). Restoring it is what makes a `VertexId` minted
before a save still resolve after a load, and what keeps the next id a loaded database mints
from colliding with a freed one.

## 12. Write protocol, atomicity, and orphan GC

Store operations coordinate through OS file locks on a persistent `.checkpoint.lock`.
Opening (including orphan GC) and saving hold exclusive locks; loading holds a shared
lock until all checkpoint files have been read. Cooperating threads and processes cannot
remove a checkpoint still being saved or loaded. The lock file is store metadata and is
not a versioned checkpoint file.

V2 uses literal schema names in filenames. Before any checkpoint write, save validates the
whole catalog: names must be nonempty and cannot be `.` or `..`, contain path separators
(`/` or `\`), or contain control characters. Names must be unique in the catalog namespace;
hyper roles must be nonempty and unique per relation. Generated filenames must be distinct,
including after ASCII case folding (for case-insensitive volumes). Ambiguous hyper pairs
such as `(a__b, c)` and `(a, b__c)` are rejected. Load applies the same validation before
joining object paths. Accepted names keep their existing v2 filenames, including `@label:L`.
Unicode names remain supported. Filesystem-specific aliases (such as composed/decomposed
Unicode spellings on macOS) are caught by creating each data file exclusively: an existing
filename fails the save instead of overwriting another relation. That failed checkpoint
remains unpublished and the previous MANIFEST/checkpoint stays valid. Exact and ASCII case
collisions are rejected in preflight; Unicode aliases may fail during the unpublished write.
Loads also reject object files that alias the same file identity on Unix, and reject symlink
object files/directories, preventing a forged catalog from reading another relation's data.

`save(snapshot, watermark_txn_id)`:

1. `N := (MANIFEST's snapshot_id) + 1`, or `0` when there is no `MANIFEST`. A leftover
   `snap/N` (a crashed earlier save) is removed first.
2. `mkdir -p snap/N/{rel,inc,col}`.
3. Write every object file, then `catalog`, then `generations`. Each is built in memory with
   its CRC32C trailer, written to its final name in one call, then **fsynced** (`F_FULLFSYNC`
   on macOS, via `fsync.rs`; plain `fsync` elsewhere).
4. fsync the directories, children first: `rel/`, `inc/`, `col/`, `snap/N/`, `snap/`, and the
   store root. After this the whole `snap/N` tree is durable and reachable.
5. Encode the new `MANIFEST`, write it to `.MANIFEST.tmp-<pid>` **in the store root**, fsync
   that file, `rename(2)` it onto `MANIFEST`, then **fsync the store root** again.
6. Run orphan GC (not fsynced; see below).

The rename in step 5 is the commit point. Same-directory `rename(2)` is atomic, and every byte
the new `MANIFEST` points at was durable before the rename was issued, so at any crash point
(process crash or power loss) a reopen sees either the old `MANIFEST` (pointing at the
complete older checkpoint, `snap/N` an orphan) or the new one (pointing at a complete,
CRC-valid `snap/N`). A half-written checkpoint is never loaded: it is only reachable through
a `MANIFEST` that is only renamed into place after the tree is durable. The crash tests
(`checkpoint.rs`, `crash_at_every_step_*`) fail the save at every mkdir/write/fsync/rename/
dir-fsync step, tear or empty the write at each write step, and apply two power-loss models
(unsynced files truncated or vanished, unsynced renames undone); each case reopens, checks
`Snapshot::check()`, checks only the live directory survives GC, and re-saves.

**Guaranteed:** the above, on a filesystem that honours `fsync`/`F_FULLFSYNC` and same-
directory rename atomicity. The `MANIFEST` commit durability (that a *completed* `save`
survives power loss) holds once step 5's directory fsync returns.

**Not guaranteed:**
- If `F_FULLFSYNC` is refused (some network/virtual filesystems) the code falls back to
  `fsync`, which on macOS does not flush the drive cache; power-loss durability is then
  best-effort. Windows gets no directory fsync at all.
- Between the rename and the final directory fsync a power loss may revert to the old
  checkpoint; `save` has not yet returned `Ok`, so this is consistent.
- Orphan GC deletions are not fsynced; after a power loss an already-GC'd directory may
  reappear and is simply GC'd again on the next `open`.
- A disk that lies about fsync, or bit rot after the write, is out of scope (the CRC trailer
  detects the latter at load).
- The temp name carries the pid, so two processes saving into one store do not clobber each
  other's temp file, but they race on `N` and on the rename, and nothing locks the store.
  **One writer per store is a precondition the format does not enforce.**

**Orphan GC** runs on `CheckpointStore::open` and at the end of every `save`: every
`snap/<entry>` that is a directory and is not *exactly* the `MANIFEST`'s `snapshot_id` is
`remove_dir_all`ed — including a directory whose name is not a decimal number at all; stray
`.MANIFEST.tmp-*` files in the root are removed too. With no
`MANIFEST`, every `snap/*` directory is deleted. Files directly under `snap/` are left alone.
Checkpoints are therefore **not** retained: a store holds exactly one, and `save` destroys the
previous one as soon as its own rename lands.

**The D-23 log** is a separate on-disk structure (`0000000001.log`, ... segments of
length/CRC32C/kind records; `crates/nodus-store/src/{record,segment,log}.rs`) and is not part
of the checkpoint format. Its durability protocol, as built and crash-tested
([`05-persistence.md`](design/05-persistence.md) §3a): every append is `write` then fsync
(`F_FULLFSYNC` on macOS); group commit is one write and one fsync; a new segment's directory
entry is fsynced before it is used; `Log::open` truncates the last segment to its last
`Commit` record and fsyncs. Same limits as above: simulated crashes only.

## 13. Compatibility rules

A conforming reader:

- **must reject** a file whose magic is not the one its role requires (`BadMagic`);
- **must reject** any `version` other than one it implements — the field is an exact match,
  not a floor. There is no minor/feature-flag split, no "unknown fields may be skipped", and
  no per-object version: one `u32` per file, all written equal to `FORMAT_VERSION`. A v2
  reader that wants to read v1 must implement v1. **This implementation does not: v1
  checkpoints (no CRC trailer) are rejected with `UnsupportedVersion { found: 1, max_known: 2 }`.**
  No v1 checkpoint was ever deployed outside development, so there is no migration path; a
  development checkpoint must be regenerated from the log or the source data;
- **must reject** a file whose CRC32C trailer does not match its contents
  (`ChecksumMismatch`), before parsing any field of it. This detects every single-bit error,
  every burst up to 32 bits, and a random corruption with probability 1 - 2^-32; it is an
  integrity check against accidental corruption, not a MAC (an adversary can recompute it);
- **must reject** a `.grbmat` whose `Ap` length is not `nrows + 1`;
- **must reject** an unknown value tag in a `.col`;
- **must reject** a non-UTF-8 `str`;
- **must treat** a short read anywhere as a failure of the whole load, leaving the target
  database untouched (the loader builds an entire `WorkingSnapshot` and publishes it only at
  the end, so a mid-file failure cannot produce a partial database);
- **may ignore** bytes between offset 24 and the trailer of `MANIFEST` (this implementation
  does);
- **may ignore** files in `rel/`, `inc/` or `col/` that the catalog does not name — the
  catalog drives the load, and a stray file is never opened;
- **must not** infer object existence, order, or role order from a directory listing.

A writer must not assume any of the "may"s.

**What a format change would require.** Adding zstd framing, per-level (rather than
merged) relations, a `labels/` directory, an `Ax` for a non-BOOL matrix, or a real typed
catalog all change the byte stream and all need `FORMAT_VERSION = 3`; none can be introduced
as an ignorable addition, because no file has an extension point. (The CRC trailer was the
v1 -> v2 change, D-24 gap (b).)

## 14. A worked example: a whole tiny checkpoint, byte by byte

Four vertices, two edges `(0 → 2)` and `(3 → 2)` in one structural relation named `r`; no
columns, no hyper-relations, no identified relations; `watermark_txn_id = 0`. Produced by
`nodus-bench checkpoint --phase build-save --kind structural --edges 2 --vertices 4 --dir <d>`
(release, macOS arm64) and dumped with `xxd`.

```text
=== MANIFEST  (28 bytes)
00000000: 4e44 434d 0200 0000 0000 0000 0000 0000  NDCM............
00000010: 0000 0000 0000 0000 2dab c5da            ........-...
```

`NDCM` · version 2 · `snapshot_id = 0` · `watermark_txn_id = 0` · CRC32C `0xdac5ab2d`
(offsets 24–27, stored little-endian as `2d ab c5 da`, over bytes 0–23).

```text
=== snap/0/catalog  (61 bytes)
00000000: 4e44 4354 0200 0000 0100 0000 0000 0000  NDCT............
00000010: 0100 0000 0000 0000 7210 0000 0000 0000  ........r.......
00000020: 0000 0000 0000 0000 0000 0000 0000 0000  ................
00000030: 0000 0000 0000 0000 00df 280b 55         ..........(.U
```

| Offset | Bytes | Meaning |
|---|---|---|
| 0 | `4e44 4354` | magic `NDCT` |
| 4 | `0200 0000` | version 2 |
| 8 | `0100 0000 0000 0000` | `n_structural = 1` |
| 16 | `0100 0000 0000 0000` | name length 1 |
| 24 | `72` | name `"r"` |
| 25 | `1000 0000 0000 0000` | capacity 16 (the power-of-two matrix dimension, not 4) |
| 33 | `0000 0000 0000 0000` | `n_identified = 0` |
| 41 | `0000 0000 0000 0000` | `n_hyper = 0` |
| 49 | `0000 0000 0000 0000` | `n_columns = 0` |
| 57 | `df28 0b55` | CRC32C trailer `0x550b28df` over bytes 0–56 |

```text
=== snap/0/generations  (60 bytes)
00000000: 4e44 474e 0200 0000 0400 0000 0000 0000  NDGN............
00000010: 0000 0000 0000 0000 0000 0000 0000 0000  ................
00000020: 0000 0000 0000 0000 0000 0000 0000 0000  ................
00000030: 0000 0000 0000 0000 e9ed 1350            ...........P
```

`NDGN` · version 2 · `vertex_generations` count 4 followed by four `u32` zeros (offsets
16–31: four never-freed slots, all at generation 0) · `vertex_free_list` count 0 (offset 32)
· `edge_generations` count 0 (offset 40) · `edge_free_list` count 0 (offset 48) · CRC32C
`0x5013ede9` (offsets 56–59). A structural relation mints no `EdgeId`s, which is why both edge
vectors are empty.

```text
=== snap/0/rel/r.grbmat  (188 bytes)
00000000: 4e44 4d58 0200 0000 1000 0000 0000 0000  NDMX............
00000010: 1100 0000 0000 0000 0000 0000 0000 0000  ................
00000020: 0100 0000 0000 0000 0100 0000 0000 0000  ................
00000030: 0100 0000 0000 0000 0200 0000 0000 0000  ................
00000040: 0200 0000 0000 0000 0200 0000 0000 0000  ................
00000050: 0200 0000 0000 0000 0200 0000 0000 0000  ................
00000060: 0200 0000 0000 0000 0200 0000 0000 0000  ................
00000070: 0200 0000 0000 0000 0200 0000 0000 0000  ................
00000080: 0200 0000 0000 0000 0200 0000 0000 0000  ................
00000090: 0200 0000 0000 0000 0200 0000 0000 0000  ................
000000a0: 0200 0000 0000 0000 0200 0000 0000 0000  ................
000000b0: 0200 0000 0000 0000 ca33 21b4            .........3!.
```

| Offset | Bytes | Meaning |
|---|---|---|
| 0 | `4e44 4d58` | magic `NDMX` |
| 4 | `0200 0000` | version 2 |
| 8 | `1000 0000 0000 0000` | `nrows = 16` (= the catalog capacity) |
| 16 | `1100 0000 0000 0000` | `Ap` count 17 (= `nrows + 1`) |
| 24 | 17 × `u64` | `Ap = [0, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]` |
| 160 | `0200 0000 0000 0000` | `Ai` count 2 (= `Ap[16]`) |
| 168 | `0200 0000 0000 0000` | `Ai[0] = 2` — row 0's only column: the edge `0 → 2` |
| 176 | `0200 0000 0000 0000` | `Ai[1] = 2` — row 3's only column: the edge `3 → 2` |
| 184 | `ca33 21b4` | CRC32C trailer `0xb42133ca` over bytes 0–183 |

Read the rows off `Ap`: row 0 owns `Ai[0..1]`; rows 1 and 2 own nothing (`Ap[1] == Ap[2] ==
Ap[3] == 1`); row 3 owns `Ai[1..2]`; rows 4–15 own nothing. Total
`8 + 8 + 8 + 17·8 + 8 + 2·8 + 4 = 188` bytes — of which **136 are the dense `Ap`** for a
matrix with two entries. That is the dense-CSR tradeoff of §11, priced: at this size the
padding *is* the file.

The whole checkpoint is **337 bytes** for a 4-vertex, 2-edge database (321 in format
version 1; the four 4-byte trailers are the difference).

## 15. Measured cost (T-051/T-052; `docs/V0-SCAFFOLD-STATUS.md` §39)

At 10⁶ and 10⁷ entries the format costs **10.9–12.1 bytes per stored entry** for the three
BOOL-matrix-backed kinds and **30.1 B/entry** for `Identified` (the 24-byte triple plus the
catalog and generation vectors). Against the T-085 in-memory model
(`docs/memory-model.md` §4) a checkpoint is **1.03–1.08×** the live database for
`Structural`, the 2-role incidence and `Hyper` — the on-disk and in-memory topologies are the
same two `u64` arrays — and **0.13×** for `Identified`, whose 200+ B/edge Rust side tables are
rebuilt on load rather than stored.

zstd is not in the format. Piping a whole 10⁶-entry checkpoint through the `zstd` CLI, purely
to price the option, gives **3.55×** at level 3 and **4.29×** at level 19 for `Structural`;
**5.41× / 6.36×** for `Identified`; **5.09× / 6.00×** for the 2-role incidence; **3.75× /
4.38×** for `Hyper`. The dense `Ap` runs and the high zero bytes of every `u64` are what
compress. Adding it needs a `deny.toml` allow-list entry for a compression crate (D-01 has
none), which is a licence decision rather than an engineering one.

### CRC cost (D-24 gap (b), format version 2)

The CRC32C in `crc32c.rs` is a byte-at-a-time table lookup, measured at **478 MB/s** (64 MiB
buffer, release, macOS arm64). It is paid once per file on save and once per file on load,
over bytes already in memory (the save path now assembles each file in memory, then writes it
in one call; the load path already read each file whole). At 10⁶ edges on 10⁵ vertices, with
the checkpoint bench (`nodus-bench checkpoint --kind K --edges 1000000 --vertices 100000`):

| Kind | File | CRC time (file / 478 MB/s), each way | Save, total | Load, total | CRC share of save / load |
|---|---|---|---|---|---|
| `structural` | 9.4 MB | ~20 ms | 36 ms | 348 ms | ~55 % / ~6 % |
| `identified` | 28.4 MB | ~59 ms | 229 ms | 5 755 ms | ~26 % / ~1 % |

The CRC time is computed from the measured throughput, not separately timed in the bench.
Load is dominated by the Rust-side rebuild (`from_entries`/`from_edges`) and `check()`, so
the checksum is noise there; **save of a structural checkpoint is where it shows**, because
that save is otherwise only a sort, a CSR build and a write. A slice-by-8 or hardware
(`crc32c` instruction) implementation would cut it by an order of magnitude and is a local
change to `crc32c.rs`; not done here. Disk size grew by 4 bytes per file (negligible against
the B/entry figures above).

### Streaming v2 serialization (2026-10-04)

The writer preserves this format byte for byte while emitting dense BOOL CSR in two row
passes over immutable newest-wins levels (`Ap`, then `Ai`). Identified triples, sparse
column entries, catalog, and generation arrays also serialize through a fixed buffer with
incremental CRC32C. Production no longer collects a complete serialized file body. The
test-only crash-injection seam collects bytes only during an installed fault/trace session to model exact half/empty tears; fsync and
manifest ordering are unchanged. This is an implementation change, not a format version.
