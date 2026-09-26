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
fn reader_step(ctx: &Context, a: &PublishedMatrix<bool>, i: u64) -> u64 {
    let n = a.nrows();
    let mut u = Vector::<bool>::new(ctx, n).unwrap();
    u.set_element(i % n, true).unwrap();
    u.set_element((i * 7 + 3) % n, true).unwrap();
    u.wait().unwrap();
    let mut w = Vector::<bool>::new(ctx, n).unwrap();
    mxv_published(&mut w, None, None, Semiring::lor_land_bool(ctx), a, &u, None).unwrap();
    let hit = a.extract_element(i % n, (i * 13) % n).unwrap().is_some() as u64;
    w.nvals().unwrap() + hit
}

/// One writer lifecycle cycle on `m`: publish (wait + unload + read-only
/// load), dup to owned, unpublish, mutate; returns the mutable matrix.
fn lifecycle_cycle(ctx: &Context, m: Matrix<bool>, round: u64) -> Matrix<bool> {
    let published = publish(ctx, m).unwrap();
    let dup = published.dup_to_owned(ctx).unwrap();
    let mut back = published.unpublish().unwrap();
    let n = back.nrows().unwrap();
    back.set_element(round % n, (round * 31) % n, true).unwrap();
    back.wait().unwrap();
    drop(dup);
    back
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

    let readers: Vec<_> = (0..8)
        .map(|t| {
            let stop = Arc::clone(&stop);
            let reads = Arc::clone(&reads);
            // Each reader owns its own published matrix: unrelated to the
            // writer's objects, never republished.
            let own = Arc::new(publish(&ctx, random_bool_matrix(&ctx, n, nnz, 1000 + t)).unwrap());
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

    let mut m = random_bool_matrix(&ctx, n, nnz, 7);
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
