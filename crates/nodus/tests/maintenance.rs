//! Facade contract for the opt-in v1 maintenance policies: off-commit-path compaction
//! (`CompactionPolicy::Deferred`, `Database::compact*`, `Database::spawn_compactor`) and epoch
//! retirement of freed slots (`SlotReusePolicy::EpochRetired`). The engine-level behaviour is
//! checked against the independent oracle in `nodus-oracle/tests/maintenance.rs`; here: the
//! public API, pinned `Snapshot` handles, and that the defaults did not move.

use std::time::Duration;

use nodus::{CompactionPolicy, Database, Result, SlotReusePolicy, VertexId};

fn edges_of(db: &Database, vs: &[VertexId]) -> Vec<Vec<usize>> {
    let snap = db.snapshot();
    vs.iter()
        .map(|&v| {
            let mut out: Vec<usize> = snap
                .neighbours_out("r", v)
                .unwrap()
                .into_iter()
                .map(|n| vs.iter().position(|&x| x == n).unwrap())
                .collect();
            out.sort_unstable();
            out
        })
        .collect()
}

fn populate(db: &Database, n: usize, commits: usize) -> Result<Vec<VertexId>> {
    let mut vs = Vec::new();
    db.commit(|t| {
        t.declare_relation("r")?;
        for _ in 0..n {
            vs.push(t.add_vertex()?);
        }
        Ok(())
    })?;
    for c in 0..commits {
        db.commit(|t| {
            t.add_edge("r", vs[c % n], vs[(c * 7 + 1) % n])?;
            if c % 3 == 0 {
                t.remove_edge("r", vs[(c + 1) % n], vs[(c * 5) % n])?;
            }
            Ok(())
        })?;
    }
    Ok(vs)
}

#[test]
fn defaults_are_unchanged() {
    let db = Database::open_in_memory();
    assert_eq!(db.policy(), CompactionPolicy::EveryCommit);
    assert_eq!(db.slot_reuse(), SlotReusePolicy::Immediate);
    populate(&db, 12, 6).unwrap();
    let report = db.compact().unwrap();
    assert_eq!((report.merges_planned, report.merges_applied), (0, 0), "EveryCommit leaves nothing to compact");
    assert_eq!(db.live_snapshots(), 1);
}

#[test]
fn deferred_compaction_never_changes_a_read_and_pinned_snapshots_keep_their_view() -> Result<()> {
    let db = Database::with_policy(CompactionPolicy::deferred(32));
    let vs = populate(&db, 16, 20)?;
    let before = edges_of(&db, &vs);
    let pinned = db.snapshot();
    let epoch = pinned.epoch();

    let report = db.compact()?;
    assert!(report.merges_applied > 0, "{report:?}");
    assert!(report.levels_after < report.levels_before, "{report:?}");
    assert_eq!(edges_of(&db, &vs), before, "compaction must not change any read");
    assert_eq!(db.snapshot().epoch(), epoch, "compaction is not a commit");

    // Later commits and another compaction leave the pinned handle exactly as it was.
    db.commit(|t| {
        t.add_edge("r", vs[0], vs[15])?;
        t.remove_vertex(vs[3])
    })?;
    db.compact()?;
    let mut expected_pinned = before.clone();
    for (i, row) in expected_pinned.iter_mut().enumerate() {
        let got: Vec<usize> = {
            let mut o: Vec<usize> = pinned.neighbours_out("r", vs[i])?.into_iter().map(|n| vs.iter().position(|&x| x == n).unwrap()).collect();
            o.sort_unstable();
            o
        };
        assert_eq!(&got, row, "pinned snapshot row {i} changed");
    }
    assert!(db.live_snapshots() >= 2, "the pinned snapshot is alive alongside the current one");
    drop(pinned);
    assert_eq!(db.live_snapshots(), 1);
    Ok(())
}

#[test]
fn epoch_retirement_through_the_facade_holds_slots_while_a_snapshot_is_pinned() -> Result<()> {
    let db = Database::open_in_memory();
    db.set_slot_reuse(SlotReusePolicy::EpochRetired);
    assert_eq!(db.slot_reuse(), SlotReusePolicy::EpochRetired);
    let vs = populate(&db, 6, 0)?;
    let victim_slot = db.snapshot().slot_of(vs[2])?;
    let pinned = db.snapshot();

    db.commit(|t| t.remove_vertex(vs[2]))?;
    let mut fresh = None;
    db.commit(|t| {
        fresh = Some(t.add_vertex()?);
        Ok(())
    })?;
    let fresh = fresh.unwrap();
    assert_ne!(db.snapshot().slot_of(fresh)?, victim_slot, "slot must not be re-bound under a pinned reader");
    assert!(pinned.contains_vertex(vs[2]), "the pinned reader still sees the vertex");
    assert!(!db.snapshot().contains_vertex(vs[2]));

    drop(pinned);
    let mut again = None;
    db.commit(|t| {
        again = Some(t.add_vertex()?);
        Ok(())
    })?;
    assert_eq!(db.snapshot().slot_of(again.unwrap())?, victim_slot, "reusable once no reader can see it");
    Ok(())
}

#[test]
fn a_background_compactor_folds_levels_while_commits_continue() -> Result<()> {
    let db = Database::with_policy(CompactionPolicy::deferred(64));
    let compactor = db.spawn_compactor(CompactionPolicy::EveryCommit, Duration::from_millis(2));
    let vs = populate(&db, 24, 0)?;
    for c in 0..150usize {
        db.commit(|t| {
            t.add_edge("r", vs[c % 24], vs[(c * 11 + 5) % 24])?;
            if c % 4 == 0 {
                t.remove_edge("r", vs[(c + 2) % 24], vs[(c * 3) % 24])?;
            }
            Ok(())
        })?;
        if c % 10 == 0 {
            compactor.wake();
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let during = edges_of(&db, &vs);
    let stats = compactor.stop();
    assert!(stats.runs > 0 && stats.errors == 0, "{stats:?}");
    assert_eq!(edges_of(&db, &vs), during, "stopping the compactor changes nothing");
    db.compact()?;
    assert_eq!(edges_of(&db, &vs), during, "a final full compaction changes nothing");
    Ok(())
}
