//! T-080: the oracle-differential sweep.
//!
//! ≥ 100 seeded op sequences × the 4 [`nodus_oracle::POLICIES`], checking the whole read API
//! against the reference [`nodus_oracle::Model`] **and** `Database::check()` cleanliness
//! after every single commit.
//!
//! Every failure prints the seed, the policy, which read disagreed, both answers, and the
//! full transaction list — a reproducing sequence, replayable by
//! `run_sequence(seed, policy, txns, ops)`.

use nodus_oracle::{run_sequence, CompactionPolicy, Op, Outcome, Rng, Transaction, POLICIES};

/// The sweep T-080 specifies: 100 sequences per policy, 4 policies.
const SEEDS: u64 = 100;
const TXNS: usize = 14;
const OPS_PER_TXN: usize = 10;

fn sweep(policy: CompactionPolicy, seeds: u64) {
    for seed in 0..seeds {
        if let Err(d) = run_sequence(seed, policy, TXNS, OPS_PER_TXN) {
            panic!("{d}");
        }
    }
}

#[test]
fn every_commit_policy_matches_the_reference_over_100_sequences() {
    sweep(POLICIES[0], SEEDS);
}

#[test]
fn size_tiered_1_2_matches_the_reference_over_100_sequences() {
    sweep(POLICIES[1], SEEDS);
}

#[test]
fn size_tiered_2_3_matches_the_reference_over_100_sequences() {
    sweep(POLICIES[2], SEEDS);
}

#[test]
fn size_tiered_4_4_matches_the_reference_over_100_sequences() {
    sweep(POLICIES[3], SEEDS);
}

/// The generator must actually exercise the shapes the sweep claims to cover; otherwise
/// "100 clean sequences" says nothing. This asserts coverage on the same seeds the sweep
/// uses, rather than trusting the weights.
#[test]
fn the_generated_sequences_actually_exercise_every_op_and_several_levels() {
    let mut saw_vertex_delete = false;
    let mut saw_parallel_edge = false;
    let mut saw_hyper_delete = false;
    let mut saw_abort = false;
    let mut saw_multi_level = false;
    let mut saw_tombstone = false;
    let mut saw_property = false;

    for seed in 0..SEEDS {
        let h = run_sequence(seed, POLICIES[1], TXNS, OPS_PER_TXN).expect("clean");
        for t in h.history() {
            if t.outcome == Outcome::Abort {
                saw_abort = true;
            }
            for op in &t.ops {
                match op {
                    Op::RemoveVertex(_) => saw_vertex_delete = true,
                    Op::DeleteHyperedge(_) => saw_hyper_delete = true,
                    Op::SetProperty(..) => saw_property = true,
                    _ => {}
                }
            }
        }
        if h.model().identified.values().any(|l| l.len() > 1) {
            saw_parallel_edge = true;
        }
        let snap = h.db().read();
        let levels = snap.structural(nodus_oracle::REL).expect("REL").levels();
        if levels.len() > 1 {
            saw_multi_level = true;
        }
        if levels.iter().any(|l| l.tomb_nnz() > 0) {
            saw_tombstone = true;
        }
    }

    assert!(saw_vertex_delete, "no vertex deletion generated");
    assert!(saw_parallel_edge, "no parallel identified edge generated");
    assert!(saw_hyper_delete, "no hyperedge deletion generated");
    assert!(saw_abort, "no aborting transaction generated");
    assert!(saw_property, "no property write generated");
    assert!(saw_multi_level, "tiering never left more than one level live");
    assert!(saw_tombstone, "no level ever carried a tombstone");
}

/// An aborted transaction must leave the published snapshot byte-for-byte where it was --
/// including the slot allocators, which is the §32.6 case.
#[test]
fn an_aborted_transaction_moves_nothing_and_leaves_check_clean() {
    let mut h = nodus_oracle::Harness::new(7, POLICIES[0]);
    h.apply(Transaction {
        ops: vec![Op::AddVertex, Op::AddVertex, Op::AddEdge(0, 1)],
        outcome: Outcome::Commit,
    })
    .expect("commit");
    let before = h.db().read();
    let before_gens = before.vertex_allocator().gens().to_vec();
    let before_epoch = before.epoch();

    h.apply(Transaction {
        ops: vec![Op::AddVertex, Op::AddEdge(0, 2), Op::RemoveVertex(1)],
        outcome: Outcome::Abort,
    })
    .expect("abort verified");

    let after = h.db().read();
    assert_eq!(after.epoch(), before_epoch, "an abort must not publish");
    assert_eq!(after.vertex_allocator().gens(), before_gens.as_slice());
    after.check().assert_clean();
}

/// A slot reused after an abort must not resolve for the aborted transaction's id
/// (§32.6's two-bumps-per-cycle rule), and `check()` must stay clean across the whole dance.
#[test]
fn slot_reuse_across_an_abort_stays_clean() {
    let mut h = nodus_oracle::Harness::new(11, POLICIES[2]);
    for _ in 0..8 {
        h.apply(Transaction { ops: vec![Op::AddVertex], outcome: Outcome::Commit })
            .expect("commit");
    }
    h.apply(Transaction { ops: vec![Op::RemoveVertex(3)], outcome: Outcome::Commit })
        .expect("commit");
    h.apply(Transaction { ops: vec![Op::AddVertex, Op::AddEdge(0, 1)], outcome: Outcome::Abort })
        .expect("abort verified");
    h.apply(Transaction { ops: vec![Op::AddVertex], outcome: Outcome::Commit })
        .expect("commit");
    h.db().check().assert_clean();
}

/// A longer, heavier run on a handful of seeds -- the sweep above is wide and shallow, this
/// one is narrow and deep, where tiering actually cascades.
#[test]
fn deep_sequences_under_every_policy_stay_clean() {
    for (i, &policy) in POLICIES.iter().enumerate() {
        for seed in 1000..1005u64 {
            if let Err(d) = run_sequence(seed + i as u64 * 100, policy, 40, 14) {
                panic!("{d}");
            }
        }
    }
}

/// The generator itself must be deterministic: same seed, same sequence. Without this a
/// reported "reproducing sequence" would not reproduce.
#[test]
fn the_generator_is_deterministic() {
    let a: Vec<u64> = (0..16).map(|_| Rng::new(42).next_u64()).collect();
    assert!(a.windows(2).all(|w| w[0] == w[1]), "a fresh Rng(42) must always start the same");
    let h1 = run_sequence(5, POLICIES[0], 6, 8).expect("clean");
    let h2 = run_sequence(5, POLICIES[0], 6, 8).expect("clean");
    assert_eq!(h1.history(), h2.history());
    assert_eq!(h1.model(), h2.model());
}
