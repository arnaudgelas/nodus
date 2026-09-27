//! Process-level meters: a counting global allocator and peak RSS.
//!
//! # Why both, and what each one actually sees
//!
//! The engine's memory lives in **two different heaps**, and the split is not incidental —
//! it is what makes a component breakdown possible at all:
//!
//! - **GraphBLAS matrix arrays** (`Ap/Ah/Ai/Ax`). Per D-33'' Rust owns these arrays, but it
//!   allocates them with *GraphBLAS's own arena-0 `malloc`* (`graphblas::container`'s
//!   `graphblas_malloc_fn`), not with Rust's global allocator — they must be freeable by
//!   GraphBLAS. So [`Counting`] **does not see them**. They are measured exactly and
//!   directly instead, via `nodus_core::Level::arena_bytes` / `transpose_bytes`.
//! - **Everything else** — side tables, property column chunks, slot→gen vectors, the
//!   `Vec<Arc<Level>>` spines, `HashMap` name keys — is ordinary Rust heap, and
//!   [`Counting`] sees every byte of it.
//!
//! The two are therefore disjoint by construction and can be added. [`peak_rss_bytes`]
//! is the independent cross-check on the sum (it also carries allocator fragmentation,
//! the binary, thread stacks and GraphBLAS's own bookkeeping, so it is always larger).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

static LIVE: AtomicI64 = AtomicI64::new(0);
static ALLOCS: AtomicU64 = AtomicU64::new(0);
static PEAK_LIVE: AtomicI64 = AtomicI64::new(0);

/// A pass-through global allocator that counts live bytes and allocation calls.
///
/// Overhead is two relaxed atomics per allocation, which is why allocation counts are
/// reported as "cheap" per T-005 rather than behind a flag.
pub struct Counting;

// SAFETY: every method forwards to `System` with the exact same arguments and returns its
// result unchanged; the only added work is on atomics, which cannot affect the allocator
// contract. `dealloc` is passed the same `ptr`/`layout` pair it was given.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged; `layout` is the caller's valid layout.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            bump(layout.size() as i64);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged; `ptr`/`layout` are the caller's valid pair.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size() as i64, Ordering::Relaxed);
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            bump(layout.size() as i64);
        }
        p
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            bump(new_size as i64 - layout.size() as i64);
        }
        p
    }
}

fn bump(delta: i64) {
    ALLOCS.fetch_add(1, Ordering::Relaxed);
    let now = LIVE.fetch_add(delta, Ordering::Relaxed) + delta;
    // Monotone maximum; a relaxed CAS loop is fine because an occasional lost race only
    // under-reports a peak that a later allocation will re-establish.
    let mut peak = PEAK_LIVE.load(Ordering::Relaxed);
    while now > peak {
        match PEAK_LIVE.compare_exchange_weak(peak, now, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(p) => peak = p,
        }
    }
}

/// Live Rust-heap bytes right now (allocated minus freed, as the allocator saw them).
pub fn live_bytes() -> i64 {
    LIVE.load(Ordering::Relaxed)
}

/// The high-water mark of [`live_bytes`] since process start.
pub fn peak_live_bytes() -> i64 {
    PEAK_LIVE.load(Ordering::Relaxed)
}

/// Reset the [`peak_live_bytes`] high-water mark to the current live figure.
///
/// Peak RSS cannot be reset (the kernel owns it), but the Rust-heap peak can, and that is
/// what makes a *per-phase* Rust-heap peak measurable in one process — used by
/// [`crate::checkpoint`] to bound what `save` and `load` each allocate.
pub fn reset_peak_live() {
    PEAK_LIVE.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
}

/// Total allocation calls since process start.
pub fn alloc_count() -> u64 {
    ALLOCS.load(Ordering::Relaxed)
}

/// Peak resident set size of this process, in bytes.
///
/// `getrusage(RUSAGE_SELF).ru_maxrss`, which is **bytes on macOS** and kibibytes on Linux;
/// this normalises both to bytes. Unlike [`peak_live_bytes`] it includes the GraphBLAS
/// heap, allocator fragmentation, the binary and thread stacks — so it is the honest
/// "what the machine had to find" number, and always exceeds the component sum.
pub fn peak_rss_bytes() -> u64 {
    // SAFETY: `getrusage` writes a fully-initialised `rusage` into the out-pointer; we pass
    // a properly sized, aligned, zeroed local and only read it after a success return.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) != 0 {
            return 0;
        }
        let raw = usage.ru_maxrss as u64;
        if cfg!(target_os = "macos") {
            raw
        } else {
            raw * 1024
        }
    }
}

/// A snapshot of every meter, taken at one instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meters {
    /// Live Rust-heap bytes.
    pub live: i64,
    /// Allocation calls so far.
    pub allocs: u64,
    /// Peak RSS so far, bytes.
    pub peak_rss: u64,
}

impl Meters {
    /// Take a reading.
    pub fn now() -> Meters {
        Meters {
            live: live_bytes(),
            allocs: alloc_count(),
            peak_rss: peak_rss_bytes(),
        }
    }

    /// Rust-heap bytes and allocation calls added between `self` and `later`.
    pub fn delta(self, later: Meters) -> (i64, u64) {
        (later.live - self.live, later.allocs - self.allocs)
    }
}

/// Serialises the tests that read the **process-global** counters above.
///
/// `LIVE`/`ALLOCS`/`PEAK_LIVE` are per *process*, not per thread, so two metering tests
/// running concurrently in one test binary see each other's allocations: a delta can come
/// back short, inflated, or negative. That is what made four `nodus-bench` tests fail under
/// a plain `cargo test --workspace` (they pass with `--test-threads=1`), which in turn was
/// the only thing keeping §29.5's gate (b) red — `V0-SCAFFOLD-STATUS.md` §36.5. It is a
/// property of the harness, not of the engine: any test that asserts on a *global* counter
/// must hold this lock for the whole measurement.
pub static METER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Take [`METER_LOCK`], ignoring poisoning (a panicking metering test must not cascade into
/// every other one).
pub fn meter_guard() -> std::sync::MutexGuard<'static, ()> {
    METER_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_allocator_tracks_a_known_allocation_and_its_free() {
        let _g = meter_guard();
        let before = live_bytes();
        let v: Vec<u64> = Vec::with_capacity(1 << 16);
        let during = live_bytes();
        assert!(
            during - before >= (1 << 16) * 8,
            "a 512 KiB Vec should have moved the counter by at least its size ({} -> {during})",
            before
        );
        drop(v);
        let after = live_bytes();
        assert!(
            (after - before).abs() < 4096,
            "dropping the Vec should return the counter to ~its start ({before} -> {after})"
        );
    }

    #[test]
    fn alloc_count_and_peak_are_monotone() {
        let a = Meters::now();
        let _v: Vec<u8> = vec![0; 1 << 20];
        let b = Meters::now();
        assert!(b.allocs > a.allocs);
        assert!(peak_live_bytes() >= live_bytes());
    }

    #[test]
    fn peak_rss_is_plausible() {
        let rss = peak_rss_bytes();
        // Anything under 1 MiB or over 1 TiB would mean the unit conversion is wrong.
        assert!(rss > (1 << 20), "peak RSS {rss} implausibly small");
        assert!(rss < (1u64 << 40), "peak RSS {rss} implausibly large");
    }
}
