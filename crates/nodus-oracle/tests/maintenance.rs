//! v1 maintenance lane: epoch retirement and off-commit-path compaction, checked against the
//! independent oracle [`nodus_oracle::Model`] (plain `BTreeSet`/`BTreeMap`; no levels, no
//! tombstones, no GraphBLAS).
//!
//! What is verified, after every step of every sequence:
//!
//! - the current snapshot matches the model and `Database::check()` is clean;
//! - **every pinned snapshot still matches the model as it stood when it was pinned**
//!   (reader-pinning / snapshot safety: a later commit, a compaction that replaced levels the
//!   reader holds, or a slot retirement must not change a single answer a pinned reader gets);
//! - compaction never changes any read (the model is not touched by a maintenance op).
//!
//! Policies swept: every policy in [`POLICIES`], plus [`CompactionPolicy::Deferred`], each with
//! the default immediate slot reuse and with opt-in epoch retirement.

use std::time::Duration;

use nodus_oracle::{
    run_sequence_with, CompactionPolicy, Harness, Maintenance, Op, Outcome, SlotReusePolicy, Transaction, HYPER, IDREL,
    POLICIES, REL,
};

const SEEDS: u64 = 60;
const TXNS: usize = 16;
const OPS: usize = 10;

fn maint(slot_reuse: SlotReusePolicy) -> Maintenance {
    Maintenance { slot_reuse, compact_percent: 35, pin_percent: 30, unpin_percent: 30 }
}

fn sweep(policy: CompactionPolicy, slot_reuse: SlotReusePolicy) {
    for seed in 0..SEEDS {
        if let Err(d) = run_sequence_with(seed, policy, maint(slot_reuse), TXNS, OPS) {
            panic!("{d}");
        }
    }
}

fn commit(h: &mut Harness, ops: Vec<Op>) {
    h.apply(Transaction { ops, outcome: Outcome::Commit }).expect("commit verified");
}

#[test]
fn deferred_policy_with_compaction_pins_and_immediate_reuse_matches_the_oracle() {
    sweep(CompactionPolicy::deferred(3), SlotReusePolicy::Immediate);
    sweep(CompactionPolicy::deferred(8), SlotReusePolicy::Immediate);
}

#[test]
fn deferred_policy_with_compaction_pins_and_epoch_retirement_matches_the_oracle() {
    sweep(CompactionPolicy::deferred(3), SlotReusePolicy::EpochRetired);
    sweep(CompactionPolicy::deferred(8), SlotReusePolicy::EpochRetired);
}

#[test]
fn every_policy_with_off_path_compaction_and_pins_matches_the_oracle() {
    for slot_reuse in [SlotReusePolicy::Immediate, SlotReusePolicy::EpochRetired] {
        for policy in POLICIES {
            sweep(policy, slot_reuse);
        }
    }
}

#[test]
fn deep_sequences_under_deferred_and_retirement_stay_clean() {
    for seed in 2000..2006u64 {
        let m = Maintenance { slot_reuse: SlotReusePolicy::EpochRetired, compact_percent: 25, pin_percent: 20, unpin_percent: 25 };
        if let Err(d) = run_sequence_with(seed, CompactionPolicy::deferred(5), m, 60, 14) {
            panic!("{d}");
        }
    }
}

/// The default configuration is exactly what it was: one tombstone-free level per relation
/// after every commit, nothing retired, and compaction has nothing to do (it publishes
/// nothing, so the snapshot pointer does not even change).
#[test]
fn the_defaults_are_unchanged_and_compaction_is_a_no_op_under_them() {
    let mut h = Harness::new(5, CompactionPolicy::default());
    assert_eq!(h.db().policy(), CompactionPolicy::EveryCommit);
    assert_eq!(h.db().slot_reuse(), SlotReusePolicy::Immediate);
    for _ in 0..4 {
        commit(&mut h, vec![Op::AddVertex, Op::AddVertex, Op::AddEdge(0, 1), Op::RemoveVertex(0)]);
    }
    let before = h.db().read();
    assert_eq!(before.structural(REL).unwrap().levels().len(), 1);
    assert_eq!(before.identified(IDREL).unwrap().levels().len(), 1);
    assert!(before.vertex_allocator().retired_slots().is_empty());
    let report = h.compact(CompactionPolicy::EveryCommit).expect("clean");
    assert_eq!(report.merges_planned, 0);
    assert_eq!(report.merges_applied, 0);
    assert!(std::sync::Arc::ptr_eq(&before, &h.db().read()), "a no-op compaction must not republish");
}

/// `Deferred` really defers: commits leave levels in place up to `max_levels`, never beyond,
/// and one compaction pass folds a relation back to a single tombstone-free level without
/// changing any read or the snapshot epoch.
#[test]
fn deferred_commits_accumulate_levels_up_to_the_bound_and_compaction_folds_them() {
    let mut h = Harness::new(9, CompactionPolicy::deferred(4));
    commit(&mut h, (0..12).map(|_| Op::AddVertex).collect());
    let mut max_seen = 0;
    for i in 0..10usize {
        commit(&mut h, vec![Op::AddEdge(i, i + 1), Op::AddIdentifiedEdge(i, (i + 3) % 12), Op::RemoveEdge(i.saturating_sub(1), i)]);
        let snap = h.db().read();
        for l in [snap.structural(REL).unwrap().levels().len(), snap.identified(IDREL).unwrap().levels().len()] {
            assert!(l <= 4, "backpressure bound exceeded: {l} levels");
            max_seen = max_seen.max(l);
        }
    }
    assert!(max_seen >= 3, "Deferred never let levels accumulate (max {max_seen}); the policy did nothing");
    let epoch = h.db().read().epoch();
    let report = h.compact(CompactionPolicy::EveryCommit).expect("compaction preserves every read");
    assert!(report.merges_applied > 0 && report.levels_after < report.levels_before, "{report:?}");
    let after = h.db().read();
    assert_eq!(after.epoch(), epoch, "compaction is not a commit");
    assert_eq!(after.structural(REL).unwrap().levels().len(), 1);
    assert_eq!(after.identified(IDREL).unwrap().levels().len(), 1);
    for role in ["buyer", "seller"] {
        // Never written here, so under `Deferred` the role's list is still empty.
        assert!(after.hyper(HYPER).unwrap().role_levels(role).unwrap().len() <= 1);
    }
    assert_eq!(after.structural(REL).unwrap().levels()[0].tomb_nnz(), 0, "a full compaction drops every tombstone");
    // Idempotent: a second pass has nothing to do.
    let again = h.compact(CompactionPolicy::EveryCommit).expect("clean");
    assert_eq!(again.merges_applied, 0);
}

/// Reader pinning: a reader that holds a snapshot across commits, a compaction that replaces
/// the very levels it holds, and later commits, still reads exactly its own state; the
/// replaced levels stay alive for it (same `Arc`s) and are not freed until it lets go.
#[test]
fn a_pinned_reader_survives_compaction_that_replaces_its_levels() {
    let mut h = Harness::new(13, CompactionPolicy::deferred(16));
    commit(&mut h, (0..8).map(|_| Op::AddVertex).collect());
    for i in 0..6usize {
        commit(&mut h, vec![Op::AddEdge(i, i + 1), Op::AddIdentifiedEdge(i + 1, i)]);
    }
    let pin = h.pin();
    let pinned = h.db().read();
    let held: Vec<_> = pinned.structural(REL).unwrap().levels().to_vec();
    assert!(held.len() > 1, "the test needs several levels to replace");
    let weak: Vec<_> = held.iter().map(std::sync::Arc::downgrade).collect();

    commit(&mut h, vec![Op::RemoveEdge(0, 1), Op::AddEdge(7, 0)]);
    h.compact(CompactionPolicy::EveryCommit).expect("pins re-verified after compaction");
    commit(&mut h, vec![Op::RemoveVertex(3), Op::AddVertex]);

    // The current snapshot no longer references any of the levels the reader holds ...
    let now = h.db().read();
    for l in now.structural(REL).unwrap().levels() {
        assert!(!held.iter().any(|old| std::sync::Arc::ptr_eq(old, l)), "compaction left a replaced level in place");
    }
    // ... but the pinned snapshot still does, and it still matches its own model.
    h.verify().expect("pinned snapshot unchanged");
    assert!(weak.iter().all(|w| w.upgrade().is_some()), "levels a reader holds must stay alive");
    drop(held);
    drop(pinned);
    drop(now);
    h.unpin(pin);
    // Nothing pins them now: the replaced levels are freed.
    assert!(weak.iter().all(|w| w.upgrade().is_none()), "replaced levels must be freed once no reader holds them");
}

/// Epoch retirement: a slot a pinned reader can still see live is not re-bound while the pin
/// is held, and is reused as soon as it is released. Under the default policy the same slot is
/// reused at once.
#[test]
fn epoch_retirement_delays_slot_reuse_until_the_oldest_pin_is_released() {
    for (reuse, expect_delayed) in [(SlotReusePolicy::Immediate, false), (SlotReusePolicy::EpochRetired, true)] {
        let mut h = Harness::with_options(21, CompactionPolicy::EveryCommit, reuse);
        commit(&mut h, (0..4).map(|_| Op::AddVertex).collect());
        let victim_slot = h.db().read().vertex_allocator().resolve(h.db().read().vertex_allocator().id_from_index(2)).unwrap().index();
        let pin = h.pin();
        commit(&mut h, vec![Op::RemoveVertex(2)]);
        commit(&mut h, vec![Op::AddVertex]);
        let snap = h.db().read();
        let reused_while_pinned = snap.vertex_allocator().is_live_slot(victim_slot);
        assert_eq!(reused_while_pinned, !expect_delayed, "{reuse:?}: slot {victim_slot} reuse while pinned");
        if expect_delayed {
            assert!(snap.vertex_allocator().retired_slots().iter().any(|&(s, _)| s == victim_slot));
            assert_eq!(snap.vertex_allocator().slot_count(), 5, "a fresh slot was minted instead");
        }
        drop(snap);
        h.verify().expect("pinned reader still sees the dead vertex live");

        h.unpin(pin);
        assert_eq!(h.db().live_snapshots(), 1, "only the current snapshot should be alive");
        commit(&mut h, vec![Op::AddVertex]);
        let snap = h.db().read();
        assert!(snap.vertex_allocator().is_live_slot(victim_slot), "{reuse:?}: slot reusable after the pin is gone");
        assert!(snap.vertex_allocator().retired_slots().is_empty(), "{reuse:?}: nothing left pending");
        snap.check().assert_clean();
    }
}

/// A compaction planned against a snapshot, applied after commits that changed some of its
/// inputs: stale merges are discarded, the survivors apply, and the result matches the oracle
/// either way. Also covers the plan being applied to a snapshot it was not planned from.
#[test]
fn a_stale_plan_is_discarded_safely_and_a_fresh_one_applies() {
    for tail_commits in [0usize, 1, 3] {
        let mut h = Harness::new(33 + tail_commits as u64, CompactionPolicy::deferred(64));
        commit(&mut h, (0..10).map(|_| Op::AddVertex).collect());
        for i in 0..6usize {
            commit(&mut h, vec![Op::AddEdge(i, i + 1), Op::AddIdentifiedEdge(i, i + 2), Op::RemoveEdge(i, i + 1)]);
        }
        let planned_from = h.db().read();
        let plan = planned_from.plan_compaction(CompactionPolicy::EveryCommit).expect("plan");
        assert!(!plan.is_empty());
        for k in 0..tail_commits {
            // Under `Deferred` a commit only prepends a level, so the plan's inputs survive.
            commit(&mut h, vec![Op::AddEdge(k, 9 - k), Op::RemoveVertex(8 - k)]);
        }
        let (next, report) = h.db().read().apply_compaction(&plan).expect("inputs are untouched, the plan applies");
        assert!(report.merges_applied > 0);
        assert_eq!(report.merges_stale, 0, "prepended levels do not stale a run");
        h.verify_snapshot(&next).expect("compacted snapshot equals the oracle");
    }

    // Now make the inputs change underneath the plan: tighten the policy so a commit itself
    // merges the planned run (the backpressure fallback), then apply the old plan.
    let mut h = Harness::new(77, CompactionPolicy::deferred(64));
    commit(&mut h, (0..10).map(|_| Op::AddVertex).collect());
    for i in 0..5usize {
        commit(&mut h, vec![Op::AddEdge(i, i + 1)]);
    }
    let plan = h.db().read().plan_compaction(CompactionPolicy::EveryCommit).expect("plan");
    h.db().set_policy(CompactionPolicy::EveryCommit);
    commit(&mut h, vec![Op::AddEdge(8, 9)]);
    let current = h.db().read();
    assert_eq!(current.structural(REL).unwrap().levels().len(), 1, "the commit itself compacted");
    assert!(
        current.apply_compaction(&plan).is_none(),
        "every input was merged away by the commit: the whole plan is stale"
    );
    h.verify().expect("nothing published, nothing changed");
}

/// The background compactor, running concurrently with a verified writer: every commit is
/// checked against the oracle while the thread merges levels underneath, pins are held across
/// the merges, and when it stops a final pass leaves one level per list.
#[test]
fn a_background_compactor_running_alongside_commits_never_changes_a_read() {
    for slot_reuse in [SlotReusePolicy::Immediate, SlotReusePolicy::EpochRetired] {
        let mut h = Harness::with_options(55, CompactionPolicy::deferred(12), slot_reuse);
        let compactor = h.db_arc().spawn_compactor(CompactionPolicy::EveryCommit, Duration::from_millis(1));
        let mut rng = nodus_oracle::Rng::new(8);
        for t in 0..120 {
            let len = 1 + rng.below(8);
            let txn = nodus_oracle::gen_transaction(&mut rng, h.vertex_count(), h.hyperedge_count(), len);
            h.apply(txn).unwrap_or_else(|d| panic!("{d}"));
            if t % 7 == 0 {
                h.pin();
            }
            if t % 11 == 0 && h.pin_count() > 2 {
                h.unpin(0);
            }
            if t % 5 == 0 {
                compactor.wake();
            }
            if t % 3 == 0 {
                // Give the thread a chance to land a compaction between commits.
                std::thread::sleep(Duration::from_micros(300));
            }
        }
        let stats = compactor.stop();
        assert!(stats.runs > 0, "{slot_reuse:?}: the compactor never ran");
        assert_eq!(stats.errors, 0);
        h.verify().expect("final state");
        h.compact(CompactionPolicy::EveryCommit).expect("final full compaction");
        let snap = h.db().read();
        assert_eq!(snap.structural(REL).unwrap().levels().len(), 1);
    }
}

/// The compactor holds only a weak reference: dropping the database ends the thread.
#[test]
fn the_compactor_stops_when_the_database_is_dropped() {
    let h = Harness::new(1, CompactionPolicy::deferred(4));
    let compactor = h.db_arc().spawn_compactor(CompactionPolicy::EveryCommit, Duration::from_millis(1));
    drop(h);
    std::thread::sleep(Duration::from_millis(30));
    let stats = compactor.stop();
    assert_eq!(stats.errors, 0);
}
