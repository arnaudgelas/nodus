//! T-034 hazard probes for the OpenMP-ON vs OpenMP-OFF vendored builds
//! (D-03/D-04 groundwork; `docs/V0-SCAFFOLD-STATUS.md` §20 and §29).
//!
//! Every test here is `#[ignore]` **on purpose**: the point of this file is
//! to reproduce (or fail to reproduce) a process-killing race in the
//! vendored GraphBLAS, and a `SIGSEGV`/`SIGTRAP` takes the whole test
//! binary down with it. Run one test per process, several times:
//!
//! ```text
//! for i in 1 2 3 4 5; do
//!   cargo test -p graphblas --test openmp_hazard -- --ignored --exact <name>
//! done
//! ```
//!
//! and count exit codes. The scenarios, all **without** `nodus-core`'s
//! database-wide `RwLock<()>` unless the name says `guarded`:
//!
//! - `counter_24000_independent_matrices_no_lifecycle`: §20's counter-test.
//!   8 threads x 3,000 rounds of `set_element`/`wait`/`extract_element` on
//!   wholly independent matrices. No publish/dup/unload/load anywhere.
//! - `lifecycle_vs_unrelated_readers_unguarded`: one thread runs the
//!   container lifecycle (`wait(MATERIALIZE)` -> `publish` (unload + read-only
//!   load) -> `dup_to_owned` -> `unpublish`) in a loop on its own matrices,
//!   while 8 reader threads do `mxv_published`/`extract_element` plus
//!   `Vector::new`/`set_element`/`wait` on *unrelated*, never-republished
//!   published matrices of their own.
//! - `lifecycle_vs_readers_of_superseded_generation_unguarded`: the exact
//!   scenario T-034 found the crash in -- readers keep reading generation
//!   `k` of one shared `Arc<PublishedMatrix>` while the writer dups it,
//!   mutates the copy, publishes generation `k+1` (a different `GrB_Matrix`)
//!   and swaps it in.
//! - `lifecycle_vs_readers_of_superseded_generation_guarded`: the same, with
//!   the T-034 fix (one `RwLock<()>`: readers `read()`, lifecycle `write()`).
//!
//! `HAZARD_NNZ` (default 200_000) sizes the matrices so that, on an
//! OpenMP-ON build, `mxv`/`dup`/`wait` really fan out over OpenMP threads
//! (GraphBLAS's default chunk is 65,536 units of work per thread).
//! `HAZARD_ROUNDS` (default 200) is the number of lifecycle cycles.
//! `HAZARD_WRITER=full|publish|dup|wait` narrows what the writer thread does
//! in `lifecycle_vs_unrelated_readers_unguarded` (see `lifecycle_cycle`);
//! `HAZARD_READER=full|vector|extract|mxv` narrows the reader side
//! (see `reader_step`).
//!
//! What §29 found with these: the crash needs **small** matrices and a
//! tight loop (`HAZARD_NNZ=200 HAZARD_ROUNDS=5000`); at the 200k default
//! the per-op work is long enough that the window is rarely hit. Its root
//! cause was a double free of the container's component vectors in
//! `container::publish` (fixed in the same lane), identical on OpenMP-ON and
//! OpenMP-OFF builds; after the fix every probe here passes unguarded on both.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use graphblas::container::{publish, PublishedMatrix};
use graphblas::ops::{mxv_published, Semiring};
use graphblas::{Context, Matrix, Vector};

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn nnz() -> usize {
    env_usize("HAZARD_NNZ", 200_000)
}

fn rounds() -> usize {
    env_usize("HAZARD_ROUNDS", 200)
}

/// `n x n` boolean matrix with `nnz` pseudo-random entries (deterministic).
fn random_bool_matrix(ctx: &Context, n: u64, nnz: usize, seed: u64) -> Matrix<bool> {
    let mut rows = Vec::with_capacity(nnz);
    let mut cols = Vec::with_capacity(nnz);
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    for _ in 0..nnz {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        rows.push(x % n);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        cols.push(x % n);
    }
    let vals = vec![true; nnz];
    let mut m = Matrix::<bool>::new(ctx, n, n).unwrap();
    m.build(&rows, &cols, &vals).unwrap();
    m.wait().unwrap();
    m
}

fn dim_for(nnz: usize) -> u64 {
    // ~4 entries per row on average.
    ((nnz / 4).max(16)) as u64
}

/// One reader step: `mxv` against `a` with a small frontier, plus one
/// `extract_element`, plus fresh vector construction -- the same shape of
/// GraphBLAS work `nodus-core`'s `neighbours_*`/`has_edge` do.
///
/// `HAZARD_READER` narrows it: `full` (default) = all of the below;
/// `vector` = only the private `Vector::new`/`set_element`/`wait` (never
/// touches `a`); `extract` = only `extract_element` on `a`; `mxv` = vector
/// construction + `mxv_published` against `a`.
fn reader_step(ctx: &Context, a: &PublishedMatrix<bool>, i: u64) -> u64 {
    let n = a.nrows();
    let mode = std::env::var("HAZARD_READER").unwrap_or_else(|_| "full".to_string());
    let mut out = 0u64;
    if mode == "full" || mode == "extract" {
        out += a.extract_element(i % n, (i * 13) % n).unwrap().is_some() as u64;
    }
    if mode == "full" || mode == "vector" || mode == "mxv" {
        let mut u = Vector::<bool>::new(ctx, n).unwrap();
        u.set_element(i % n, true).unwrap();
        u.set_element((i * 7 + 3) % n, true).unwrap();
        u.wait().unwrap();
        out += u.nvals().unwrap();
        if mode != "vector" {
            let mut w = Vector::<bool>::new(ctx, n).unwrap();
            mxv_published(&mut w, None, None, Semiring::lor_land_bool(ctx), a, &u, None).unwrap();
            out += w.nvals().unwrap();
        }
    }
    out
}

/// One writer lifecycle cycle on `m`, shaped by `HAZARD_WRITER`:
///
/// - `full` (default): publish (wait + unload + read-only load), dup to
///   owned, unpublish, mutate.
/// - `publish`: publish + unpublish only (no dup).
/// - `dup`: `Matrix::dup` of an ordinary owned matrix only (no container).
/// - `wait`: `set_element` + `wait(MATERIALIZE)` only -- the same calls the
///   24,000-op counter-test makes, as a control.
///
/// Returns the mutable matrix for the next round.
fn lifecycle_cycle(ctx: &Context, mut m: Matrix<bool>, round: u64) -> Matrix<bool> {
    let n = m.nrows().unwrap();
    let mode = std::env::var("HAZARD_WRITER").unwrap_or_else(|_| "full".to_string());
    match mode.as_str() {
        "full" => {
            let published = publish(ctx, m).unwrap();
            let dup = published.dup_to_owned(ctx).unwrap();
            let mut back = published.unpublish().unwrap();
            back.set_element(round % n, (round * 31) % n, true).unwrap();
            back.wait().unwrap();
            drop(dup);
            back
        }
        "publish" => {
            let published = publish(ctx, m).unwrap();
            let mut back = published.unpublish().unwrap();
            back.set_element(round % n, (round * 31) % n, true).unwrap();
            back.wait().unwrap();
            back
        }
        "dup" => {
            let dup = m.dup(ctx).unwrap();
            m.set_element(round % n, (round * 31) % n, true).unwrap();
            m.wait().unwrap();
            drop(dup);
            m
        }
        "wait" => {
            m.set_element(round % n, (round * 31) % n, true).unwrap();
            m.wait().unwrap();
            m
        }
        other => panic!("HAZARD_WRITER={other:?}: expected full|publish|dup|wait"),
    }
}

#[test]
#[ignore]
fn counter_24000_independent_matrices_no_lifecycle() {
    let threads = 8;
    let per_thread = 3_000u64;
    let total = Arc::new(AtomicU64::new(0));
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            let total = Arc::clone(&total);
            std::thread::spawn(move || {
                let ctx = Context::new();
                let mut m = Matrix::<bool>::new(&ctx, 10_000, 10_000).unwrap();
                for r in 0..per_thread {
                    let (i, j) = ((r * 37 + t) % 10_000, (r * 101 + t) % 10_000);
                    m.set_element(i, j, true).unwrap();
                    m.wait().unwrap();
                    assert_eq!(m.extract_element(i, j).unwrap(), Some(true));
                    total.fetch_add(1, Ordering::Relaxed);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(total.load(Ordering::Relaxed), threads * per_thread);
}

#[test]
#[ignore]
fn lifecycle_vs_unrelated_readers_unguarded() {
    let ctx = Context::new();
    let nnz = nnz();
    let n = dim_for(nnz);
    let stop = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicU64::new(0));

    // Each reader owns its own published matrix: unrelated to the writer's
    // objects, never republished. All of them (and the writer's matrix) are
    // built *before* any thread starts, so the only concurrency in this test
    // is the one it is about.
    let owned: Vec<Arc<PublishedMatrix<bool>>> = (0..8u64)
        .map(|t| Arc::new(publish(&ctx, random_bool_matrix(&ctx, n, nnz, 1000 + t)).unwrap()))
        .collect();
    let mut m = random_bool_matrix(&ctx, n, nnz, 7);

    let readers: Vec<_> = owned
        .into_iter()
        .map(|own| {
            let stop = Arc::clone(&stop);
            let reads = Arc::clone(&reads);
            std::thread::spawn(move || {
                let ctx = Context::new();
                let mut i = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let _ = reader_step(&ctx, &own, i);
                    i += 1;
                    reads.fetch_add(1, Ordering::Relaxed);
                }
            })
        })
        .collect();

    for r in 0..rounds() as u64 {
        m = lifecycle_cycle(&ctx, m, r);
    }
    stop.store(true, Ordering::Relaxed);
    for h in readers {
        h.join().unwrap();
    }
    eprintln!("[hazard] unrelated readers: {} reads alongside {} lifecycle cycles", reads.load(Ordering::Relaxed), rounds());
}

fn superseded_generation(guarded: bool) {
    let ctx = Context::new();
    let nnz = nnz();
    let n = dim_for(nnz);
    let stop = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicU64::new(0));
    let guard = Arc::new(RwLock::new(()));

    let current: Arc<Mutex<Arc<PublishedMatrix<bool>>>> =
        Arc::new(Mutex::new(Arc::new(publish(&ctx, random_bool_matrix(&ctx, n, nnz, 7)).unwrap())));

    let readers: Vec<_> = (0..8)
        .map(|_| {
            let stop = Arc::clone(&stop);
            let reads = Arc::clone(&reads);
            let current = Arc::clone(&current);
            let guard = Arc::clone(&guard);
            std::thread::spawn(move || {
                let ctx = Context::new();
                let mut i = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let snap = Arc::clone(&current.lock().unwrap());
                    if guarded {
                        let _g = guard.read().unwrap();
                        let _ = reader_step(&ctx, &snap, i);
                    } else {
                        let _ = reader_step(&ctx, &snap, i);
                    }
                    i += 1;
                    reads.fetch_add(1, Ordering::Relaxed);
                }
            })
        })
        .collect();

    for r in 0..rounds() as u64 {
        let snap = Arc::clone(&current.lock().unwrap());
        let next = {
            let _g = guarded.then(|| guard.write().unwrap());
            // T-034's `to_mutable` + `publish` on the *same* generation the
            // readers are reading.
            let mut owned = snap.dup_to_owned(&ctx).unwrap();
            owned.set_element(r % n, (r * 31) % n, true).unwrap();
            publish(&ctx, owned).unwrap()
        };
        *current.lock().unwrap() = Arc::new(next);
    }
    stop.store(true, Ordering::Relaxed);
    for h in readers {
        h.join().unwrap();
    }
    eprintln!(
        "[hazard] superseded generation ({}): {} reads alongside {} publish cycles",
        if guarded { "guarded" } else { "unguarded" },
        reads.load(Ordering::Relaxed),
        rounds()
    );
}

#[test]
#[ignore]
fn lifecycle_vs_readers_of_superseded_generation_unguarded() {
    superseded_generation(false);
}

#[test]
#[ignore]
fn lifecycle_vs_readers_of_superseded_generation_guarded() {
    superseded_generation(true);
}
