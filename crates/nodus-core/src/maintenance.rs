//! Opt-in v1 maintenance: **off-commit-path compaction** and **epoch retirement**
//! (`docs/design/06-concurrency-v1.md` sections 2 and 3).
//!
//! Nothing here runs unless a caller asks. The default [`CompactionPolicy::EveryCommit`] and
//! [`SlotReusePolicy::Immediate`](crate::id::SlotReusePolicy::Immediate) are untouched, and the one commit path is unchanged for
//! them. What this module adds:
//!
//! - **Plan/apply compaction** ([`Snapshot::plan_compaction`] / [`Snapshot::apply_compaction`]).
//!   The plan is the same Rust k-way merge-join a commit would run ([`crate::level::merge_levels`]),
//!   executed against an *immutable* snapshot with no lock held and no input modified. Applying
//!   it builds a new snapshot in which merged levels replace their inputs *by `Arc` identity*;
//!   a merge whose inputs a later commit already changed is discarded as stale. A merged level
//!   has exactly the logical content of its inputs, so a published compaction never changes any
//!   read, and a dropped one costs only the wasted work. Readers pinned on the old snapshot keep
//!   the input levels alive through their `Arc`s; they are freed when the last reader lets go.
//! - **[`Compactor`]**, a background thread that runs such a task on an interval or on demand.
//! - **[`SnapshotRegistry`]**, the reader-pinning ledger epoch retirement needs: weak
//!   references to every snapshot a database has published, so the oldest epoch any reader can
//!   still observe is known without touching the read path.
//!
//! # Guardrails (design section 2)
//!
//! Compaction here is a Rust merge producing a *new* level (guardrails 3, 4); no trigger is a
//! count of pending changes (guardrail 2: the policies look at level sizes/counts only); no
//! matrix is resized (guardrail 5); levels stay peers (guardrail 1).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::level::{CompactionPolicy, LevelMerge};
use crate::relation::EdgeIdRaw;
use crate::snapshot::{Result, Snapshot, SnapshotError};

/// A hyper relation's planned merges, per role.
pub(crate) type HyperMerges = Vec<(String, Vec<LevelMerge<bool>>)>;

/// Merges planned against one snapshot, per relation. Opaque: apply it with
/// [`Snapshot::apply_compaction`] to whichever snapshot is current when you are ready.
pub struct CompactionPlan {
    structural: Vec<(String, Vec<LevelMerge<bool>>)>,
    identified: Vec<(String, Vec<LevelMerge<EdgeIdRaw>>)>,
    hyper: Vec<(String, HyperMerges)>,
    /// Time spent in the Rust merges.
    plan_time: Duration,
}

impl CompactionPlan {
    /// Number of merges planned (a cascade counts each step).
    pub fn merge_count(&self) -> usize {
        self.structural.iter().map(|(_, m)| m.len()).sum::<usize>()
            + self.identified.iter().map(|(_, m)| m.len()).sum::<usize>()
            + self.hyper.iter().flat_map(|(_, roles)| roles.iter()).map(|(_, m)| m.len()).sum::<usize>()
    }

    /// Whether there is nothing to do (every list is stable under the policy).
    pub fn is_empty(&self) -> bool {
        self.merge_count() == 0
    }
}

/// What one compaction pass did. Informational; no policy reads it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CompactionReport {
    /// Merges planned.
    pub merges_planned: u32,
    /// Merges spliced into a published snapshot.
    pub merges_applied: u32,
    /// Merges discarded because a commit changed their inputs after planning.
    pub merges_stale: u32,
    /// Total levels across all lists before the pass.
    pub levels_before: u32,
    /// Total levels across all lists after the pass (equal to `levels_before` if nothing applied).
    pub levels_after: u32,
    /// Microseconds spent in the Rust merges (off the commit path).
    pub plan_micros: u64,
    /// Microseconds spent building and publishing the compacted snapshot.
    pub apply_micros: u64,
}

impl CompactionReport {
    /// Accumulate another pass's report into this one (`levels_before` keeps the first
    /// pass's value, `levels_after` takes the last's).
    pub fn absorb(&mut self, other: &CompactionReport) {
        if self.merges_planned == 0 && self.merges_applied == 0 && self.plan_micros == 0 {
            self.levels_before = other.levels_before;
        }
        self.merges_planned += other.merges_planned;
        self.merges_applied += other.merges_applied;
        self.merges_stale += other.merges_stale;
        self.levels_after = other.levels_after;
        self.plan_micros += other.plan_micros;
        self.apply_micros += other.apply_micros;
    }
}

impl Snapshot {
    /// Total number of levels across every relation (per role for hyper relations).
    pub fn level_count(&self) -> usize {
        self.structural.values().map(|r| r.levels().len()).sum::<usize>()
            + self.identified.values().map(|r| r.levels().len()).sum::<usize>()
            + self
                .hyper
                .values()
                .map(|h| h.roles().filter_map(|r| h.role_levels(r)).map(<[_]>::len).sum::<usize>())
                .sum::<usize>()
    }

    /// Run `policy`'s merges over every relation of this snapshot, in Rust, without modifying
    /// it and without any lock. `CompactionPolicy::EveryCommit` plans a full compaction of
    /// every multi-level list. See the [module docs](self).
    pub fn plan_compaction(&self, policy: CompactionPolicy) -> Result<CompactionPlan> {
        let t0 = Instant::now();
        let mut structural = Vec::new();
        for (name, rel) in &self.structural {
            let m = rel.plan_compaction(policy)?;
            if !m.is_empty() {
                structural.push((name.clone(), m));
            }
        }
        let mut identified = Vec::new();
        for (name, rel) in &self.identified {
            let m = rel.plan_compaction(policy)?;
            if !m.is_empty() {
                identified.push((name.clone(), m));
            }
        }
        let mut hyper = Vec::new();
        for (name, rel) in &self.hyper {
            let m = rel.plan_compaction(policy).map_err(SnapshotError::from)?;
            if !m.is_empty() {
                hyper.push((name.clone(), m));
            }
        }
        Ok(CompactionPlan { structural, identified, hyper, plan_time: t0.elapsed() })
    }

    /// A new snapshot -- same epoch, same logical content -- with every still-applicable merge
    /// of `plan` spliced in by `Arc` identity, plus a report; `None` if no merge applies.
    /// `self` need not be the snapshot the plan was made from: levels committed since are kept.
    /// O(#levels + allocator size); no merge work happens here.
    pub fn apply_compaction(&self, plan: &CompactionPlan) -> Option<(Snapshot, CompactionReport)> {
        let t0 = Instant::now();
        let mut out = Snapshot {
            vertex_allocator: self.vertex_allocator.clone(),
            edge_allocator: self.edge_allocator.clone(),
            structural: self.structural.clone(),
            identified: self.identified.clone(),
            hyper: self.hyper.clone(),
            columns: self.columns.clone(),
            epoch: self.epoch,
        };
        let (mut applied, mut stale) = (0u32, 0u32);
        for (name, merges) in &plan.structural {
            match self.structural.get(name).and_then(|r| r.with_merges(merges)) {
                Some((rel, a, s)) => {
                    out.structural.insert(name.clone(), rel);
                    applied += a;
                    stale += s;
                }
                None => stale += merges.len() as u32,
            }
        }
        for (name, merges) in &plan.identified {
            match self.identified.get(name).and_then(|r| r.with_merges(merges)) {
                Some((rel, a, s)) => {
                    out.identified.insert(name.clone(), rel);
                    applied += a;
                    stale += s;
                }
                None => stale += merges.len() as u32,
            }
        }
        for (name, merges) in &plan.hyper {
            match self.hyper.get(name).and_then(|r| r.with_merges(merges)) {
                Some((rel, a, s)) => {
                    out.hyper.insert(name.clone(), rel);
                    applied += a;
                    stale += s;
                }
                None => stale += merges.iter().map(|(_, m)| m.len() as u32).sum::<u32>(),
            }
        }
        if applied == 0 {
            return None;
        }
        let report = CompactionReport {
            merges_planned: plan.merge_count() as u32,
            merges_applied: applied,
            merges_stale: stale,
            levels_before: self.level_count() as u32,
            levels_after: out.level_count() as u32,
            plan_micros: plan.plan_time.as_micros() as u64,
            apply_micros: t0.elapsed().as_micros() as u64,
        };
        Some((out, report))
    }
}

/// The reader-pinning ledger: weak references to every snapshot a database has published.
///
/// A reader pins a snapshot simply by holding its `Arc` (`Database::read`), which costs the
/// read path nothing; the registry never sees a read. It only sees *publications* (writer
/// side), and answers "what is the oldest epoch any reader can still observe?" by asking which
/// of those snapshots still have a strong reference. That is the number epoch retirement needs
/// (`SlotAllocator::release_retired`), obtained from the same refcounts that keep old levels
/// alive -- design section 3's "the same `Arc` refcounts ... tell the allocator when that is".
#[derive(Default)]
pub struct SnapshotRegistry {
    live: Mutex<Vec<Weak<Snapshot>>>,
}

impl SnapshotRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a freshly published snapshot (writer side) and forget dead ones.
    pub fn register(&self, snapshot: &Arc<Snapshot>) {
        let mut live = self.live.lock().expect("registry lock poisoned");
        live.retain(|w| w.strong_count() > 0);
        live.push(Arc::downgrade(snapshot));
    }

    /// The smallest epoch among snapshots that still have a strong reference (the current
    /// snapshot always does), or `None` if nothing was ever registered.
    pub fn oldest_live_epoch(&self) -> Option<u64> {
        let mut live = self.live.lock().expect("registry lock poisoned");
        live.retain(|w| w.strong_count() > 0);
        live.iter().filter_map(Weak::upgrade).map(|s| s.epoch()).min()
    }

    /// How many distinct published snapshots are still alive (the current one included).
    pub fn live_snapshots(&self) -> usize {
        let mut live = self.live.lock().expect("registry lock poisoned");
        live.retain(|w| w.strong_count() > 0);
        live.len()
    }
}

/// Cumulative counters of a [`Compactor`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CompactorStats {
    /// Task invocations.
    pub runs: u64,
    /// Merges published.
    pub merges_applied: u64,
    /// Merges discarded as stale.
    pub merges_stale: u64,
    /// Task invocations that returned an error.
    pub errors: u64,
}

struct CompactorShared {
    /// `(stop requested, wake requested)`.
    flags: Mutex<(bool, bool)>,
    cv: Condvar,
    runs: AtomicU64,
    applied: AtomicU64,
    stale: AtomicU64,
    errors: AtomicU64,
}

impl CompactorShared {
    fn stats(&self) -> CompactorStats {
        CompactorStats {
            runs: self.runs.load(Ordering::Relaxed),
            merges_applied: self.applied.load(Ordering::Relaxed),
            merges_stale: self.stale.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
        }
    }
}

/// A background compaction thread. Runs `task` every `interval`, and immediately on
/// [`Compactor::wake`]; stops when [`Compactor::stop`] is called, when dropped, or when `task`
/// returns `None` (the database it watched is gone).
pub struct Compactor {
    shared: Arc<CompactorShared>,
    handle: Option<JoinHandle<()>>,
}

impl Compactor {
    /// Spawn the thread. `task` returns `Some(result)` per pass, or `None` to end the thread.
    pub fn spawn<F>(interval: Duration, mut task: F) -> Self
    where
        F: FnMut() -> Option<Result<CompactionReport>> + Send + 'static,
    {
        let shared = Arc::new(CompactorShared {
            flags: Mutex::new((false, false)),
            cv: Condvar::new(),
            runs: AtomicU64::new(0),
            applied: AtomicU64::new(0),
            stale: AtomicU64::new(0),
            errors: AtomicU64::new(0),
        });
        let worker = Arc::clone(&shared);
        let handle = std::thread::Builder::new()
            .name("nodus-compactor".into())
            .spawn(move || loop {
                {
                    let mut f = worker.flags.lock().expect("compactor lock poisoned");
                    if !f.0 && !f.1 {
                        f = worker.cv.wait_timeout(f, interval).expect("compactor lock poisoned").0;
                    }
                    if f.0 {
                        return;
                    }
                    f.1 = false;
                }
                match task() {
                    None => return,
                    Some(Ok(r)) => {
                        worker.runs.fetch_add(1, Ordering::Relaxed);
                        worker.applied.fetch_add(u64::from(r.merges_applied), Ordering::Relaxed);
                        worker.stale.fetch_add(u64::from(r.merges_stale), Ordering::Relaxed);
                    }
                    Some(Err(_)) => {
                        worker.runs.fetch_add(1, Ordering::Relaxed);
                        worker.errors.fetch_add(1, Ordering::Relaxed);
                    }
                }
            })
            .expect("spawn compactor thread");
        Compactor { shared, handle: Some(handle) }
    }

    /// Ask for a pass now instead of waiting out the interval.
    pub fn wake(&self) {
        self.shared.flags.lock().expect("compactor lock poisoned").1 = true;
        self.shared.cv.notify_one();
    }

    /// Counters so far.
    pub fn stats(&self) -> CompactorStats {
        self.shared.stats()
    }

    /// Stop the thread (after the pass in flight, if any), join it, and return the counters.
    pub fn stop(mut self) -> CompactorStats {
        self.shutdown();
        self.shared.stats()
    }

    fn shutdown(&mut self) {
        self.shared.flags.lock().expect("compactor lock poisoned").0 = true;
        self.shared.cv.notify_one();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Compactor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// One compaction pass over a snapshot source, shared by the core and facade databases: plan
/// against the current snapshot with no lock held, then apply to the *freshest* snapshot and
/// swap by compare-and-swap, retrying the (cheap) apply if a commit slipped in. A commit that
/// swaps in a snapshot it built before the compaction landed simply discards it; that only
/// wastes the merge.
pub fn compact_pass(
    read: impl Fn() -> Arc<Snapshot>,
    swap_if_current: impl Fn(&Arc<Snapshot>, Arc<Snapshot>) -> bool,
    policy: CompactionPolicy,
) -> Result<CompactionReport> {
    let base = read();
    let plan = base.plan_compaction(policy)?;
    drop(base);
    let mut report = CompactionReport { merges_planned: plan.merge_count() as u32, ..Default::default() };
    if plan.is_empty() {
        let n = read().level_count() as u32;
        report.levels_before = n;
        report.levels_after = n;
        return Ok(report);
    }
    for _ in 0..8 {
        let cur = read();
        let Some((next, mut r)) = cur.apply_compaction(&plan) else {
            report.levels_before = cur.level_count() as u32;
            report.levels_after = report.levels_before;
            report.merges_stale = report.merges_planned;
            report.plan_micros = plan.plan_time.as_micros() as u64;
            return Ok(report);
        };
        let next = Arc::new(next);
        if swap_if_current(&cur, Arc::clone(&next)) {
            r.merges_planned = report.merges_planned;
            return Ok(r);
        }
    }
    report.merges_stale = report.merges_planned;
    Ok(report)
}
