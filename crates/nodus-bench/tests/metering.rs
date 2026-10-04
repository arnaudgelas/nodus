//! The metering tests: the ones whose assertions read the **process-global** allocation
//! counters in [`nodus_bench::meter`].
//!
//! They live in their own integration-test binary on purpose. `LIVE`/`ALLOCS`/`PEAK_LIVE`
//! are per process, so a metering assertion only means anything if nothing else in the same
//! process is allocating while it runs. Inside the library's unit-test binary that is false
//! — dozens of unrelated tests run concurrently — and three of these failed under a plain
//! `cargo test --workspace` while passing under `--test-threads=1` (deltas came back short,
//! inflated, or negative). That was the only thing keeping §29.5's gate (b) red
//! (`docs/V0-SCAFFOLD-STATUS.md` §36.5).
//!
//! Cargo runs each test target as its own process, and the three assertions below are one
//! `#[test]` so that not even they can overlap: a `Mutex` serialises the *measurement*, but
//! a sibling test's `Vec` dropping mid-measurement still moves a global counter, which is
//! what `input_bytes` caught when these were three separate tests. The published
//! measurements are unaffected either way: `nodus-bench` measures one configuration per
//! process, single-threaded, which is the method `docs/memory-model.md` §2 states.

use nodus_bench::build::Kind;
use nodus_bench::gen::{Family, SizeDist};
use nodus_bench::memory::{run, ColumnType, Config, Source};
use nodus_core::CompactionPolicy;

fn small(kind: Kind, transpose: bool) -> Config {
    Config {
        kind,
        source: if kind == Kind::Hyper {
            Source::SyntheticHyper(SizeDist::Fixed(4))
        } else {
            Source::Synthetic(Family::ErdosRenyi)
        },
        n_vertices: 2_000,
        n_edges: 8_000,
        seed: 1,
        policy: CompactionPolicy::EveryCommit,
        commits: 1,
        transpose,
        with_column: true,
        column_type: ColumnType::I64,
    }
}

#[test]
fn the_metering_record_is_coherent_for_every_kind() {
    let _g = nodus_bench::meter::meter_guard();

    // (1) every kind produces a coherent record
    for kind in [Kind::Structural, Kind::Identified, Kind::Incidence, Kind::Hyper] {
        let r = run(small(kind, false));
        assert!(r.gb_level_bytes > 0, "{}: no GraphBLAS bytes", kind.name());
        assert!(r.stored_entries > 0, "{}: no stored entries", kind.name());
        assert_eq!(r.levels, 1, "{}: EveryCommit should leave one level", kind.name());
        assert_eq!(r.gb_transpose_bytes, 0, "{}: no transpose was asked for", kind.name());
        assert!(r.column_bytes > 0, "{}: the column allocated nothing", kind.name());
        assert!(
            r.total_bytes() < r.peak_rss_bytes as f64,
            "{}: component sum exceeded peak RSS",
            kind.name()
        );
        assert!(r.bytes_per_edge() > 0.0 && r.bytes_per_edge() < 10_000.0);
    }

    // (2) identified's side tables show up as Rust heap
    let s = run(small(Kind::Structural, false));
    let i = run(small(Kind::Identified, false));
    assert_eq!(s.stored_entries, i.stored_entries);
    assert!(
        i.rust_heap_bytes > s.rust_heap_bytes,
        "identified side tables should show up as Rust heap ({} vs {})",
        i.rust_heap_bytes,
        s.rust_heap_bytes
    );

    // (3) the allocator itself tracks a known allocation and its free
    the_allocator_tracks_a_known_allocation_and_its_free();

    // (3b) the allocation count and peak are monotone (moved here from `meter::tests`)
    alloc_count_and_peak_are_monotone();

    // (4) the harness's own input list is excluded from the engine figures
    let r = run(small(Kind::Structural, false));
    // The generator's own Vec<(u64,u64)> is ~16 B/edge plus the rejection HashSet.
    assert_eq!(r.input_bytes, 8_000 * 16, "the input is the edge Vec exactly: 16 B per edge");
    assert!(
        r.rust_heap_bytes < r.input_bytes,
        "a structural relation's Rust heap ({}) should be far below the input list ({})",
        r.rust_heap_bytes,
        r.input_bytes
    );
}

/// Called from the single `#[test]` in this file rather than being one itself: two tests in this binary
/// still run on two threads, and this one asserts that a *global* counter returns to within
/// 4 KiB of where it started, which the sibling's database teardown can break.
fn the_allocator_tracks_a_known_allocation_and_its_free() {
    let before = nodus_bench::meter::live_bytes();
    let v: Vec<u64> = Vec::with_capacity(1 << 16);
    let during = nodus_bench::meter::live_bytes();
    assert!(
        during - before >= (1 << 16) * 8,
        "a 512 KiB Vec should have moved the counter by at least its size ({before} -> {during})"
    );
    drop(v);
    let after = nodus_bench::meter::live_bytes();
    assert!(
        (after - before).abs() < 4096,
        "dropping the Vec should return the counter to ~its start ({before} -> {after})"
    );
}

/// Moved from `meter::tests` in the library's unit-test binary: it reads the process-global
/// `ALLOCS` / peak counters, so a concurrent test's allocations or frees could break it. Same
/// assertions as before. Called from the single `#[test]` above for the same reason as the
/// function before it.
fn alloc_count_and_peak_are_monotone() {
    use nodus_bench::meter::{live_bytes, peak_live_bytes, Meters};
    let a = Meters::now();
    let _v: Vec<u8> = vec![0; 1 << 20];
    let b = Meters::now();
    assert!(b.allocs > a.allocs);
    assert!(peak_live_bytes() >= live_bytes());
}
