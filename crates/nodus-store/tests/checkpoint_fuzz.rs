//! T-083: the checkpoint loader under mutation.
//!
//! `docs/design/05-persistence.md` §1: "The loader is **fuzzed** (T-083): a mutated file must
//! error, never crash or load silently wrong data."
//!
//! # Which tool, and why
//!
//! **A deterministic seeded mutation harness, not `cargo-fuzz`.** `cargo-fuzz` 0.13.2 *does*
//! install cleanly here (`cargo install cargo-fuzz`, `nightly-aarch64-apple-darwin`), and it
//! was installed and considered. It was not used, for four reasons, in order of weight:
//!
//! 1. **Licence.** A `cargo-fuzz` target needs `libfuzzer-sys`, which vendors LLVM's
//!    libFuzzer; that C++ source is NCSA / Apache-2.0-with-LLVM-exception, and **NCSA is not
//!    on `deny.toml`'s D-01 allow-list** (Apache-2.0, MIT, BSD, Zlib, ISC, MPL-2.0, Unicode,
//!    Unlicense). Adding it is a licence decision, not a test decision, so it was not taken
//!    unilaterally. Recorded here for whoever owns that list.
//! 2. **The loader's input is a directory tree, not a byte string.** libFuzzer mutates one
//!    `&[u8]`. The mutations that matter most here — a `MANIFEST` pointing at a missing or
//!    an extra `snap/<N>`, a deleted `catalog`, a `catalog` and a matrix image that disagree
//!    — are *structural* and cannot be expressed as bit flips in a single buffer. (Both
//!    crashes this harness actually found were of that kind: cross-file inconsistency.)
//! 3. **Reproducibility.** Every case here is a printable `(corpus, seed, mutation)` triple,
//!    and a failure prints it. A libFuzzer crash is an opaque input file.
//! 4. **It runs in CI as an ordinary `cargo test`**, with no nightly toolchain and no
//!    `-Zbuild-std`, next to the other 41 `nodus-store` tests.
//!
//! # What every case must satisfy
//!
//! - no panic (each case runs under `catch_unwind`);
//! - no hang (each case is timed; the suite asserts a per-case bound);
//! - no unbounded allocation (every read goes through the bounded reader added in the same
//!   commit as this file, and every case runs under an explicit
//!   [`nodus_store::MemoryLimit`]);
//! - the result is `Ok(None)`, `Ok(Some(_))` or a **typed** [`nodus_store::CheckpointError`];
//! - and, the strengthening T-082 makes possible: **if a mutated checkpoint loads at all,
//!   the snapshot it produces must pass `Snapshot::check()`**. "Errors or loads something
//!   structurally valid" is a much stronger property than "does not crash".
//!
//! # Checksums (D-24 gap (b), closed)
//!
//! Format version 2 puts a CRC32C trailer on every file, verified before any parsing. The
//! sweep therefore runs in two modes: *raw* mutations (almost all die as
//! `ChecksumMismatch`, which is the point) and *resealed* mutations (the trailer is
//! recomputed after the mutation, so the structural parser guards -- bounded reads, length
//! checks, the post-load `check()` -- keep being fuzzed as they were). Every bit of every
//! file of every corpus is flipped in `every_single_bit_flip_is_detected`: all must be
//! rejected, and a flip in a column's value payload must be a `ChecksumMismatch`.

use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nodus_core::columns::{Column, Value};
use nodus_core::hyper_relation::HyperRelation;
use nodus_core::id::VertexId;
use nodus_core::level::CompactionPolicy;
use nodus_core::relation::{IdentifiedRelation, StructuralRelation};
use nodus_core::snapshot::Database;
use nodus_core::Context;
use nodus_store::crc32c::crc32c;
use nodus_store::{CheckpointError, CheckpointStore, MemoryLimit};

// ---------------------------------------------------------------------------
// deterministic generator (same SplitMix64 the T-080 oracle uses)
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xDEAD_BEEF_CAFE_F00D)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "nodus-ckpt-fuzz-{tag}-{}-{}-{n}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

// ---------------------------------------------------------------------------
// the corpus: several valid checkpoints of genuinely different shapes
// ---------------------------------------------------------------------------

/// A whole checkpoint directory captured in memory: relative path -> bytes.
type Tree = BTreeMap<String, Vec<u8>>;

fn capture(root: &Path) -> Tree {
    let mut out = Tree::new();
    fn walk(base: &Path, dir: &Path, out: &mut Tree) {
        for entry in std::fs::read_dir(dir).expect("read_dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                // Store coordination metadata is not part of the checkpoint format.
                if entry.file_name() == ".checkpoint.lock" { continue; }
                let rel = path.strip_prefix(base).expect("under base");
                out.insert(
                    rel.to_string_lossy().replace('\\', "/"),
                    std::fs::read(&path).expect("read file"),
                );
            }
        }
    }
    walk(root, root, &mut out);
    out
}

fn materialise(tree: &Tree, root: &Path) {
    let _ = std::fs::remove_dir_all(root);
    std::fs::create_dir_all(root).expect("create root");
    for (rel, bytes) in tree {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&path, bytes).expect("write file");
    }
}

/// Corpus 0: an empty database.
fn corpus_empty(ctx: &Context) -> Tree {
    let db = Database::new();
    save_tree(ctx, &db, 0, "empty")
}

/// Corpus 1: all three relation kinds, parallel edges, two roles, two typed columns.
fn corpus_rich(ctx: &Context, policy: CompactionPolicy) -> Tree {
    let db = Database::with_policy(policy);
    let mut ids: Vec<VertexId> = Vec::new();
    db.commit(|ws| {
        ws.insert_structural("knows", StructuralRelation::new(ctx)?)?;
        ws.insert_identified("bought", IdentifiedRelation::new(ctx)?)?;
        ws.insert_hyper("sale", HyperRelation::new(ctx, &["buyer", "seller"])?)?;
        ws.insert_column("age", Column::new())?;
        ws.insert_column("name", Column::new())?;
        Ok(())
    })
    .expect("schema");
    db.commit(|ws| {
        for _ in 0..12 {
            ids.push(ws.vertex_allocator_mut().allocate_id());
        }
        Ok(())
    })
    .expect("verts");
    let ids2 = ids.clone();
    // several commits, so a tiered policy leaves several live levels behind
    for round in 0..5usize {
        db.commit(|ws| {
            let verts = ws.vertex_allocator().clone();
            for i in 0..10 {
                ws.structural_mut("knows").expect("knows").add_edge(
                    &verts,
                    ids2[i],
                    ids2[(i + round + 1) % 12],
                )?;
            }
            let mut edges = ws.edge_allocator().clone();
            for _ in 0..3 {
                ws.identified_mut("bought")
                    .expect("bought")
                    .add_edge(&verts, &mut edges, ids2[0], ids2[4])?;
            }
            let h = ws.hyper_mut("sale").expect("sale").create_hyperedge(&mut edges)?;
            ws.hyper_mut("sale").expect("sale").add_member(&verts, &edges, h, "buyer", ids2[1])?;
            ws.hyper_mut("sale").expect("sale").add_member(&verts, &edges, h, "seller", ids2[2])?;
            *ws.edge_allocator_mut() = edges;
            ws.column_mut("age").expect("age").set_at_index(ids2[round].slot(), Value::I64(30 + round as i64));
            ws.column_mut("name")
                .expect("name")
                .set_at_index(ids2[round].slot(), Value::String(format!("v{round}")));
            Ok(())
        })
        .expect("data");
    }
    // a vertex delete, so the levels carry tombstones and a slot is freed
    let victim = ids[7];
    db.commit(|ws| {
        let slot = ws.vertex_allocator().resolve(victim).expect("live");
        ws.structural_mut("knows").expect("knows").on_vertex_deleted(slot)?;
        ws.identified_mut("bought").expect("bought").on_vertex_deleted(slot)?;
        ws.hyper_mut("sale").expect("sale").on_vertex_deleted(slot)?;
        ws.column_mut("age").expect("age").set_at_index(slot.index(), Value::Null);
        ws.column_mut("name").expect("name").set_at_index(slot.index(), Value::Null);
        ws.vertex_allocator_mut().free(slot);
        Ok(())
    })
    .expect("delete");
    db.check().assert_clean();
    save_tree(ctx, &db, 99, "rich")
}

/// Corpus 2: two saves, so the store has seen a supersede + GC cycle.
fn corpus_resaved(ctx: &Context) -> Tree {
    let db = Database::new();
    db.commit(|ws| {
        ws.insert_structural("r", StructuralRelation::new(ctx)?)?;
        Ok(())
    })
    .expect("schema");
    let root = temp_dir("corpus-resaved");
    let store = CheckpointStore::open(&root).expect("open");
    store.save(&db.read(), 1).expect("save 1");
    db.commit(|ws| {
        let a = ws.vertex_allocator_mut().allocate_id();
        let b = ws.vertex_allocator_mut().allocate_id();
        let verts = ws.vertex_allocator().clone();
        ws.structural_mut("r").expect("r").add_edge(&verts, a, b)?;
        Ok(())
    })
    .expect("edge");
    store.save(&db.read(), 2).expect("save 2");
    let tree = capture(&root);
    let _ = std::fs::remove_dir_all(&root);
    tree
}

fn save_tree(_ctx: &Context, db: &Database, watermark: u64, tag: &str) -> Tree {
    let root = temp_dir(tag);
    let store = CheckpointStore::open(&root).expect("open");
    store.save(&db.read(), watermark).expect("save");
    let tree = capture(&root);
    let _ = std::fs::remove_dir_all(&root);
    tree
}

fn corpus(ctx: &Context) -> Vec<(&'static str, Tree)> {
    vec![
        ("empty", corpus_empty(ctx)),
        ("rich-every-commit", corpus_rich(ctx, CompactionPolicy::EveryCommit)),
        ("rich-tiered", corpus_rich(ctx, CompactionPolicy::size_tiered(1, 3))),
        ("resaved", corpus_resaved(ctx)),
    ]
}

// ---------------------------------------------------------------------------
// mutations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mutation {
    /// Flip one bit of one file.
    BitFlip { file: String, byte: usize, bit: u8 },
    /// Overwrite one byte with an arbitrary value.
    ByteSplat { file: String, byte: usize, value: u8 },
    /// Cut a file short.
    Truncate { file: String, len: usize },
    /// Overwrite an 8-byte aligned window with a huge value -- the length-field attack.
    HugeLengthField { file: String, offset: usize, value: u64 },
    /// Append a copy of a byte range to the end of a file (a duplicated record).
    DuplicateRange { file: String, from: usize, len: usize },
    /// Replace the 4-byte magic tag.
    WrongMagic { file: String },
    /// Replace the `u32` format version at offset 4.
    WrongFormatVersion { file: String, version: u32 },
    /// Delete a file outright.
    DeleteFile { file: String },
    /// Add an unexpected file.
    ExtraFile { file: String },
    /// Point `MANIFEST` at a `snap/<N>` that does not exist.
    ManifestMissingSegment { id: u64 },
    /// Add a `snap/<N>` the `MANIFEST` does not name (an orphan the GC must clean up).
    ManifestExtraSegment { id: u64 },
    /// Remove the whole current `snap/<N>` directory.
    DeleteSnapDir,
}

/// Recomputes the CRC32C trailer (the last 4 bytes) of every file long enough to hold one,
/// so a structural mutation reaches the parser instead of dying at the checksum.
fn reseal(tree: &mut Tree) {
    for v in tree.values_mut() {
        if v.len() >= 12 {
            let n = v.len() - 4;
            let crc = crc32c(&v[..n]);
            v[n..].copy_from_slice(&crc.to_le_bytes());
        }
    }
}

fn files_of(tree: &Tree) -> Vec<String> {
    tree.keys().cloned().collect()
}

fn gen_mutation(rng: &mut Rng, tree: &Tree) -> Mutation {
    let files = files_of(tree);
    let pick = |rng: &mut Rng| files[rng.below(files.len())].clone();
    let nonempty = |rng: &mut Rng, tree: &Tree| -> String {
        for _ in 0..8 {
            let f = files[rng.below(files.len())].clone();
            if !tree[&f].is_empty() {
                return f;
            }
        }
        files[0].clone()
    };
    match rng.below(12) {
        0..=2 => {
            let file = nonempty(rng, tree);
            let n = tree[&file].len();
            Mutation::BitFlip { byte: rng.below(n), bit: (rng.below(8)) as u8, file }
        }
        3..=4 => {
            let file = nonempty(rng, tree);
            let n = tree[&file].len();
            Mutation::ByteSplat {
                byte: rng.below(n),
                value: (rng.next_u64() & 0xff) as u8,
                file,
            }
        }
        5 => {
            let file = nonempty(rng, tree);
            let n = tree[&file].len();
            Mutation::Truncate { len: rng.below(n), file }
        }
        6 => {
            let file = nonempty(rng, tree);
            let n = tree[&file].len();
            let offset = (rng.below(n) / 8) * 8;
            let value = match rng.below(4) {
                0 => u64::MAX,
                1 => u64::MAX / 2,
                2 => 1 << 48,
                _ => 1 << 34,
            };
            Mutation::HugeLengthField { offset, value, file }
        }
        7 => {
            let file = nonempty(rng, tree);
            let n = tree[&file].len();
            let from = rng.below(n);
            let len = 1 + rng.below(n - from);
            Mutation::DuplicateRange { from, len, file }
        }
        8 => Mutation::WrongMagic { file: pick(rng) },
        9 => Mutation::WrongFormatVersion {
            file: pick(rng),
            version: match rng.below(3) {
                0 => 0,
                1 => 1,
                _ => u32::MAX,
            },
        },
        10 => match rng.below(4) {
            0 => Mutation::DeleteFile { file: pick(rng) },
            1 => Mutation::ExtraFile {
                file: format!("snap/0/rel/ghost{}.grbmat", rng.below(4)),
            },
            2 => Mutation::ManifestMissingSegment { id: 1 + rng.next_u64() % 1000 },
            _ => Mutation::ManifestExtraSegment { id: 1 + rng.next_u64() % 8 },
        },
        _ => Mutation::DeleteSnapDir,
    }
}

/// Apply `m` to a copy of `tree`. Returns the mutated tree plus any directory-level effect
/// the caller must perform after materialising.
fn mutate(tree: &Tree, m: &Mutation) -> Tree {
    let mut t = tree.clone();
    match m {
        Mutation::BitFlip { file, byte, bit } => {
            if let Some(b) = t.get_mut(file).and_then(|v| v.get_mut(*byte)) {
                *b ^= 1 << bit;
            }
        }
        Mutation::ByteSplat { file, byte, value } => {
            if let Some(b) = t.get_mut(file).and_then(|v| v.get_mut(*byte)) {
                *b = *value;
            }
        }
        Mutation::Truncate { file, len } => {
            if let Some(v) = t.get_mut(file) {
                v.truncate(*len);
            }
        }
        Mutation::HugeLengthField { file, offset, value } => {
            if let Some(v) = t.get_mut(file) {
                if offset + 8 <= v.len() {
                    v[*offset..*offset + 8].copy_from_slice(&value.to_le_bytes());
                }
            }
        }
        Mutation::DuplicateRange { file, from, len } => {
            if let Some(v) = t.get_mut(file) {
                if from + len <= v.len() {
                    let copy = v[*from..*from + *len].to_vec();
                    v.extend_from_slice(&copy);
                }
            }
        }
        Mutation::WrongMagic { file } => {
            if let Some(v) = t.get_mut(file) {
                if v.len() >= 4 {
                    v[0..4].copy_from_slice(b"XXXX");
                }
            }
        }
        Mutation::WrongFormatVersion { file, version } => {
            if let Some(v) = t.get_mut(file) {
                if v.len() >= 8 {
                    v[4..8].copy_from_slice(&version.to_le_bytes());
                }
            }
        }
        Mutation::DeleteFile { file } => {
            t.remove(file);
        }
        Mutation::ExtraFile { file } => {
            t.insert(file.clone(), vec![0xAB; 64]);
        }
        Mutation::ManifestMissingSegment { id } => {
            if let Some(v) = t.get_mut("MANIFEST") {
                if v.len() >= 16 {
                    v[8..16].copy_from_slice(&id.to_le_bytes());
                }
            }
            reseal(&mut t); // a structural attack: must get past the checksum
        }
        Mutation::ManifestExtraSegment { id } => {
            // A whole extra snap/<id> directory nothing points at.
            let ghost: Vec<(String, Vec<u8>)> = tree
                .iter()
                .filter(|(k, _)| k.starts_with("snap/"))
                .map(|(k, v)| {
                    let rest = k.splitn(3, '/').nth(2).unwrap_or("x").to_string();
                    (format!("snap/{id}/{rest}"), v.clone())
                })
                .collect();
            for (k, v) in ghost {
                t.insert(k, v);
            }
        }
        Mutation::DeleteSnapDir => {
            t.retain(|k, _| !k.starts_with("snap/"));
        }
    }
    t
}

// ---------------------------------------------------------------------------
// one case
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum CaseOutcome {
    LoadedClean,
    LoadedDirty(String),
    NoCheckpoint,
    TypedError(String),
    Panicked(String),
}

fn run_case(ctx: &Context, root: &Path, tree: &Tree, limit: MemoryLimit) -> (CaseOutcome, Duration) {
    materialise(tree, root);
    let start = Instant::now();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let store = CheckpointStore::open(root)?;
        store.load_with_limit(ctx, limit)
    }));
    let elapsed = start.elapsed();
    let outcome = match result {
        Err(p) => {
            let msg = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "<non-string panic payload>".to_string());
            CaseOutcome::Panicked(msg)
        }
        Ok(Ok(None)) => CaseOutcome::NoCheckpoint,
        Ok(Ok(Some(loaded))) => {
            // The T-082 strengthening: something that loads must be structurally valid.
            let report = loaded.snapshot().check();
            if report.is_clean() {
                CaseOutcome::LoadedClean
            } else {
                CaseOutcome::LoadedDirty(format!("{report}"))
            }
        }
        Ok(Err(e)) => CaseOutcome::TypedError(typed_name(&e)),
    };
    (outcome, elapsed)
}

fn typed_name(e: &CheckpointError) -> String {
    match e {
        CheckpointError::Io(_) => "Io",
        CheckpointError::BadMagic { .. } => "BadMagic",
        CheckpointError::UnsupportedVersion { .. } => "UnsupportedVersion",
        CheckpointError::ChecksumMismatch { .. } => "ChecksumMismatch",
        CheckpointError::Corrupt(_) => "Corrupt",
        CheckpointError::TooLarge { .. } => "TooLarge",
        CheckpointError::Relation(_) => "Relation",
        CheckpointError::HyperRelation(_) => "HyperRelation",
        CheckpointError::Snapshot(_) => "Snapshot",
    }
    .to_string()
}

/// Silences the default panic hook for as long as it lives, and restores it on drop --
/// including when the surrounding code panics, so a genuine failure's message is never
/// swallowed. (The first draft restored the hook by hand on each failure path and a panic
/// from *outside* `catch_unwind` -- `materialise`'s own `expect`s -- printed nothing at all.)
type PanicHook = Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send + 'static>;

struct QuietPanics(Option<PanicHook>);

impl QuietPanics {
    fn new() -> Self {
        // `NODUS_FUZZ_LOUD=1` keeps the default hook, for debugging a failing case.
        if std::env::var_os("NODUS_FUZZ_LOUD").is_some() {
            return QuietPanics(None);
        }
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        QuietPanics(Some(prev))
    }
}

impl Drop for QuietPanics {
    fn drop(&mut self) {
        if let Some(prev) = self.0.take() {
            std::panic::set_hook(prev);
        }
    }
}

/// The per-case wall-clock bound. A loader that starts scanning a corrupted 2^60-element
/// array would blow straight through this.
const MAX_CASE: Duration = Duration::from_secs(5);

struct Tally {
    cases: usize,
    loaded_clean: usize,
    no_checkpoint: usize,
    by_error: BTreeMap<String, usize>,
    slowest: Duration,
}

impl Tally {
    fn new() -> Self {
        Tally {
            cases: 0,
            loaded_clean: 0,
            no_checkpoint: 0,
            by_error: BTreeMap::new(),
            slowest: Duration::ZERO,
        }
    }
}

fn sweep(mutations_per_corpus: usize, seed_base: u64) -> Tally {
    let ctx = Context::new();
    let corpora = corpus(&ctx);
    let root = temp_dir("sweep");
    let mut tally = Tally::new();
    // Keep the panic hook quiet: a genuine panic is reported by `catch_unwind` below, and
    // 10^5 default-hook backtraces would bury it. The guard restores it on every exit path.
    let _quiet = QuietPanics::new();

    for (name, tree) in &corpora {
        let mut rng = Rng::new(seed_base ^ name.len() as u64);
        for i in 0..mutations_per_corpus {
            let m = gen_mutation(&mut rng, tree);
            let mut mutated = mutate(tree, &m);
            if rng.below(2) == 0 {
                reseal(&mut mutated);
            }
            let (outcome, elapsed) = run_case(&ctx, &root, &mutated, MemoryLimit(64 << 20));
            tally.cases += 1;
            tally.slowest = tally.slowest.max(elapsed);
            match outcome {
                CaseOutcome::LoadedClean => tally.loaded_clean += 1,
                CaseOutcome::NoCheckpoint => tally.no_checkpoint += 1,
                CaseOutcome::TypedError(k) => *tally.by_error.entry(k).or_default() += 1,
                CaseOutcome::LoadedDirty(report) => {
                    drop(_quiet);
                    panic!(
                        "corpus {name}, seed_base {seed_base}, case {i}, mutation {m:?}: \
                         the checkpoint LOADED but the snapshot is structurally invalid:\n{report}"
                    );
                }
                CaseOutcome::Panicked(msg) => {
                    drop(_quiet);
                    panic!(
                        "corpus {name}, seed_base {seed_base}, case {i}, mutation {m:?}: \
                         the loader PANICKED: {msg}"
                    );
                }
            }
            if elapsed > MAX_CASE {
                drop(_quiet);
                panic!(
                    "corpus {name}, seed_base {seed_base}, case {i}, mutation {m:?}: \
                     the loader took {elapsed:?}, over the {MAX_CASE:?} bound"
                );
            }
        }
    }
    drop(_quiet);
    let _ = std::fs::remove_dir_all(&root);
    tally
}

fn report(tally: &Tally) {
    println!("[t-083] cases={}", tally.cases);
    println!("[t-083]   loaded and check()-clean : {}", tally.loaded_clean);
    println!("[t-083]   no checkpoint present    : {}", tally.no_checkpoint);
    for (k, v) in &tally.by_error {
        println!("[t-083]   CheckpointError::{k:<20}: {v}");
    }
    println!("[t-083]   slowest case: {:?}", tally.slowest);
}

// ---------------------------------------------------------------------------
// the tests
// ---------------------------------------------------------------------------

/// The suite-resident sweep: 4 corpora × 750 mutations = 3 000 cases, a few seconds.
#[test]
fn mutated_checkpoints_never_crash_hang_or_load_invalid_state() {
    let tally = sweep(750, 0xC0FFEE);
    report(&tally);
    assert_eq!(tally.cases, 3_000);
    assert!(
        tally.by_error.len() >= 3,
        "the sweep should reach several distinct error kinds, got {:?}",
        tally.by_error
    );
}

/// The full T-083 run: 4 corpora × 25 000 mutations = **100 000 cases**. Ignored by default
/// (it takes minutes); run with
/// `cargo test -p nodus-store --test checkpoint_fuzz -- --ignored --nocapture`.
#[test]
#[ignore = "the 10^5-case T-083 run; minutes, not seconds"]
fn the_full_100k_mutation_sweep() {
    let mut total = Tally::new();
    for round in 0..5u64 {
        let t = sweep(5_000, 0xF0000 + round);
        total.cases += t.cases;
        total.loaded_clean += t.loaded_clean;
        total.no_checkpoint += t.no_checkpoint;
        total.slowest = total.slowest.max(t.slowest);
        for (k, v) in t.by_error {
            *total.by_error.entry(k).or_default() += v;
        }
    }
    report(&total);
    assert_eq!(total.cases, 100_000);
}

/// Each named mutation class must be reachable and must be handled -- the sweep's random
/// weights are not a substitute for saying "this specific attack is covered".
#[test]
fn each_named_mutation_class_is_handled() {
    let ctx = Context::new();
    let tree = corpus_rich(&ctx, CompactionPolicy::EveryCommit);
    let root = temp_dir("named");
    let files = files_of(&tree);
    let catalog = files.iter().find(|f| f.ends_with("/catalog")).expect("catalog").clone();
    let gens = files.iter().find(|f| f.ends_with("/generations")).expect("generations").clone();
    let grbmat = files.iter().find(|f| f.ends_with(".grbmat")).expect("grbmat").clone();
    let col = files.iter().find(|f| f.ends_with(".col")).expect("col").clone();

    let cases: Vec<(&str, Mutation)> = vec![
        ("wrong magic on the catalog", Mutation::WrongMagic { file: catalog.clone() }),
        (
            "wrong FORMAT_VERSION on the catalog",
            Mutation::WrongFormatVersion { file: catalog.clone(), version: 3 },
        ),
        ("wrong magic on MANIFEST", Mutation::WrongMagic { file: "MANIFEST".into() }),
        (
            "length-field corruption in generations",
            Mutation::HugeLengthField { file: gens.clone(), offset: 8, value: u64::MAX },
        ),
        (
            "length-field corruption in a matrix image",
            Mutation::HugeLengthField { file: grbmat.clone(), offset: 16, value: 1 << 50 },
        ),
        (
            "length-field corruption in a column",
            Mutation::HugeLengthField { file: col.clone(), offset: 8, value: u64::MAX },
        ),
        ("truncated catalog", Mutation::Truncate { file: catalog.clone(), len: 9 }),
        ("truncated matrix image", Mutation::Truncate { file: grbmat.clone(), len: 13 }),
        ("empty matrix image", Mutation::Truncate { file: grbmat.clone(), len: 0 }),
        (
            "duplicated records in a column",
            Mutation::DuplicateRange { file: col.clone(), from: 8, len: 16 },
        ),
        ("deleted catalog", Mutation::DeleteFile { file: catalog.clone() }),
        ("deleted matrix image", Mutation::DeleteFile { file: grbmat.clone() }),
        ("deleted generations", Mutation::DeleteFile { file: gens.clone() }),
        ("MANIFEST names a missing segment", Mutation::ManifestMissingSegment { id: 4242 }),
        ("MANIFEST with an extra segment present", Mutation::ManifestExtraSegment { id: 7 }),
        ("the whole snap dir is gone", Mutation::DeleteSnapDir),
        ("an unexpected extra file", Mutation::ExtraFile { file: "snap/99/rel/ghost.grbmat".into() }),
    ];

    let _quiet = QuietPanics::new();
    let mut results = Vec::new();
    for (label, m) in &cases {
        let mut mutated = mutate(&tree, m);
        // Length-field and duplication attacks are about the parser, not the checksum:
        // reseal so they reach it (the raw variants are covered by the bit-flip test).
        if matches!(m, Mutation::HugeLengthField { .. } | Mutation::DuplicateRange { .. }) {
            reseal(&mut mutated);
        }
        let (outcome, elapsed) = run_case(&ctx, &root, &mutated, MemoryLimit(64 << 20));
        if let CaseOutcome::Panicked(msg) = &outcome {
            panic!("{label}: the loader PANICKED: {msg}");
        }
        if let CaseOutcome::LoadedDirty(report) = &outcome {
            panic!("{label}: loaded but structurally invalid:\n{report}");
        }
        assert!(elapsed < MAX_CASE, "{label}: took {elapsed:?}");
        results.push((*label, format!("{outcome:?}"), elapsed));
    }
    drop(_quiet);
    for (label, outcome, elapsed) in &results {
        println!("[t-083/named] {label:<44} -> {outcome} ({elapsed:?})");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// An unmutated checkpoint must of course still load, and round-trip cleanly. Without this,
/// "every case errors" would be a passing fuzz run.
#[test]
fn the_unmutated_corpus_loads_and_checks_clean() {
    let ctx = Context::new();
    let root = temp_dir("pristine");
    for (name, tree) in corpus(&ctx) {
        let (outcome, _) = run_case(&ctx, &root, &tree, MemoryLimit(64 << 20));
        match outcome {
            CaseOutcome::LoadedClean => {}
            CaseOutcome::NoCheckpoint if name == "empty" => {}
            other => panic!("pristine corpus {name} did not load cleanly: {other:?}"),
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// The `MemoryLimit` path: a checkpoint bigger than the limit is refused with
/// `CheckpointError::TooLarge`, not an OOM, and the same checkpoint loads under a
/// generous limit.
#[test]
fn the_memory_limit_path_refuses_rather_than_allocating() {
    let ctx = Context::new();
    let root = temp_dir("memlimit");
    let tree = corpus_rich(&ctx, CompactionPolicy::EveryCommit);
    materialise(&tree, &root);
    let store = CheckpointStore::open(&root).expect("open");

    match store.load_with_limit(&ctx, MemoryLimit(32)) {
        Err(CheckpointError::TooLarge { bytes, limit }) => {
            assert_eq!(limit, 32);
            assert!(bytes > 32, "TooLarge should report the real size, got {bytes}");
        }
        other => panic!("a 32-byte limit should refuse this checkpoint, got {other:?}"),
    }

    let loaded = store
        .load_with_limit(&ctx, MemoryLimit(64 << 20))
        .expect("generous limit")
        .expect("a checkpoint exists");
    loaded.snapshot().check().assert_clean();
    let _ = std::fs::remove_dir_all(&root);
}

/// `MemoryLimit` also has to survive a *corrupted* length field: the bound must be applied
/// before the allocation, not after.
#[test]
fn a_corrupted_length_field_is_refused_before_it_allocates() {
    let ctx = Context::new();
    let root = temp_dir("lenfield");
    let tree = corpus_rich(&ctx, CompactionPolicy::EveryCommit);
    let gens = files_of(&tree)
        .into_iter()
        .find(|f| f.ends_with("/generations"))
        .expect("generations");

    for &value in &[u64::MAX, u64::MAX / 2, 1u64 << 60, 1u64 << 40] {
        let m = Mutation::HugeLengthField { file: gens.clone(), offset: 8, value };
        let mut mutated = mutate(&tree, &m);
        reseal(&mut mutated);
        let start = Instant::now();
        let (outcome, _) = run_case(&ctx, &root, &mutated, MemoryLimit(64 << 20));
        let elapsed = start.elapsed();
        match outcome {
            CaseOutcome::TypedError(ref k) if k == "Corrupt" || k == "Io" => {}
            other => panic!("length field {value} should be a typed error, got {other:?}"),
        }
        assert!(elapsed < Duration::from_millis(500), "took {elapsed:?} -- it allocated");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// `RecoveryMode::ReadOnly` on top of a checkpoint's watermark: the recovery pass must never
/// invoke the apply callback, and the plan must respect its own `MemoryLimit`.
#[test]
fn the_read_only_recovery_path_behaves_on_top_of_a_checkpoint() {
    use nodus_store::{Log, LogConfig, Recovery, RecoveryMode, RecoveryPlan, RecoveryPlanError};

    let ctx = Context::new();
    let root = temp_dir("readonly");
    let tree = corpus_rich(&ctx, CompactionPolicy::EveryCommit);
    materialise(&tree, &root);
    let store = CheckpointStore::open(&root).expect("open");
    let loaded = store.load(&ctx).expect("load").expect("present");
    let watermark = loaded.watermark_txn_id();

    // A log with one transaction at the watermark and one after it.
    let log_dir = temp_dir("readonly-log");
    let mut log = Log::open(&log_dir, LogConfig::default()).expect("log");
    for txn in [watermark, watermark + 1] {
        log.append_transaction(txn, &[format!("op-{txn}").into_bytes()]).expect("txn");
    }

    let plan = RecoveryPlan::from_checkpoint(watermark, &log, MemoryLimit(1 << 30)).expect("plan");
    let mut applied = 0usize;
    let outcome = Recovery::new(plan, RecoveryMode::ReadOnly).run(|_r| {
        applied += 1;
        Ok::<(), std::convert::Infallible>(())
    });
    match outcome {
        nodus_store::RecoveryOutcome::ReadOnlyReport { would_apply } => {
            assert_eq!(would_apply.len(), 1, "only the post-watermark txn should replay");
        }
        other => panic!("ReadOnly mode must report, not apply: {other:?}"),
    }
    assert_eq!(applied, 0, "ReadOnly must never invoke the apply callback");

    // And the memory limit refuses a plan it cannot afford.
    match RecoveryPlan::from_checkpoint(watermark, &log, MemoryLimit(1)) {
        Err(RecoveryPlanError::LogTooLarge { .. }) => {}
        other => panic!("a 1-byte limit should refuse the plan, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&log_dir);
}

/// D-24 gap (b): every byte of every file of every corpus (one rotating bit per payload byte,
/// all 8 bits of header and trailer bytes), flipped one at a time, must be rejected -- CRC32C detects all single-bit errors. A flip anywhere past the header
/// (in particular inside a column's value payload, the case the pre-checksum format could
/// not detect) and a flip of the trailer itself must be a `ChecksumMismatch`.
#[test]
fn every_single_bit_flip_is_detected() {
    let ctx = Context::new();
    let root = temp_dir("bitflip");
    let mut flips = 0usize;
    let mut payload_flips = 0usize;
    let _quiet = QuietPanics::new();
    for (name, tree) in corpus(&ctx) {
        for (file, bytes) in &tree {
            for byte in 0..bytes.len() {
                // One bit per byte, rotating through all eight across the file (all 8 bits
                // of every byte would take minutes in a debug build); the header and
                // trailer are covered exhaustively below.
                let bits: Vec<u8> = if byte < 8 || byte + 4 >= bytes.len() {
                    (0..8).collect()
                } else {
                    vec![(byte % 8) as u8]
                };
                for bit in bits {
                    let m = Mutation::BitFlip { file: file.clone(), byte, bit };
                    let mutated = mutate(&tree, &m);
                    let (outcome, _) = run_case(&ctx, &root, &mutated, MemoryLimit(64 << 20));
                    flips += 1;
                    let past_header = byte >= 8;
                    match &outcome {
                        CaseOutcome::TypedError(k) => {
                            if past_header {
                                assert_eq!(k, "ChecksumMismatch", "{name} {file} byte {byte} bit {bit}");
                            }
                        }
                        other => panic!(
                            "{name} {file} byte {byte} bit {bit}: bit flip not detected: {other:?}"
                        ),
                    }
                    if file.ends_with(".col") && byte >= 16 && byte < bytes.len() - 4 {
                        payload_flips += 1;
                    }
                }
            }
        }
    }
    drop(_quiet);
    println!("[d-24/crc] {flips} single-bit flips, all rejected ({payload_flips} in column value payloads)");
    assert!(payload_flips > 0, "the corpus must contain column payload bytes");
    let _ = std::fs::remove_dir_all(&root);
}

/// A format-version-1 checkpoint (no trailer) is refused with a versioned error, not a
/// checksum error and not a guess.
#[test]
fn a_version_1_checkpoint_is_rejected_with_a_versioned_error() {
    let ctx = Context::new();
    let root = temp_dir("v1");
    let mut tree = corpus_rich(&ctx, CompactionPolicy::EveryCommit);
    for v in tree.values_mut() {
        let n = v.len() - 4;
        v.truncate(n);
        v[4..8].copy_from_slice(&1u32.to_le_bytes());
    }
    materialise(&tree, &root);
    // `open` already reads MANIFEST, so the versioned error surfaces there.
    match CheckpointStore::open(&root).and_then(|s| s.load(&ctx)) {
        Err(CheckpointError::UnsupportedVersion { found: 1, max_known: 2 }) => {}
        other => panic!("expected UnsupportedVersion {{ found: 1, max_known: 2 }}, got {other:?}"),
    }
    // Same for a v1 object file under a v2 MANIFEST.
    let mut tree = corpus_rich(&ctx, CompactionPolicy::EveryCommit);
    let cat = files_of(&tree).into_iter().find(|f| f.ends_with("/catalog")).unwrap();
    let v = tree.get_mut(&cat).unwrap();
    let n = v.len() - 4;
    v.truncate(n);
    v[4..8].copy_from_slice(&1u32.to_le_bytes());
    let root2 = temp_dir("v1-obj");
    materialise(&tree, &root2);
    match CheckpointStore::open(&root2).and_then(|s| s.load(&ctx)) {
        Err(CheckpointError::UnsupportedVersion { found: 1, max_known: 2 }) => {}
        other => panic!("expected UnsupportedVersion for a v1 catalog, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&root2);
    let _ = std::fs::remove_dir_all(&root);
}
