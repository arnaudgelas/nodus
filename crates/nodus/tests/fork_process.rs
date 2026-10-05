//! Real `fork(2)` tests for the S-01 fork guard (Unix only).
//!
//! The unit tests in `src/database.rs` inject a pid source; these prove the guard against an
//! actual forked child. The child runs a closure that returns an exit code and leaves with
//! `_exit`, so no inherited destructor, lock or GraphBLAS object is torn down at exit.
//!
//! Contract for an already-acquired [`nodus::Snapshot`]: **unguarded, and not supported across
//! a fork**. A `Snapshot` is a plain `Arc` over immutable data with no owner pid, so it cannot
//! refuse (its ~80 read methods, mostly infallible, and the analytics views derived from it
//! would all need a check). Using it in a forked child is outside the supported contract
//! because GraphBLAS/OpenMP runtime state is not fork-safe. `snapshot_acquired_before_fork_*`
//! pins the observed behaviour (a plain read in the child is not refused), not a guarantee.
//! A child that needs data should reopen/load its own `Database`.
#![cfg(unix)]

use nodus::{Database, DurableOptions, Error, Value};

/// Runs `child` in a forked child and returns its exit code (101 if it panicked; -1 if it hung
/// and was killed after 60 s).
fn in_forked_child(child: impl FnOnce() -> i32) -> i32 {
    // SAFETY: this binary has a single `#[test]`, so the harness has no other test thread
    // running; the child never returns into the harness.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        let code = std::panic::catch_unwind(std::panic::AssertUnwindSafe(child)).unwrap_or(101);
        // SAFETY: `_exit` skips destructors and atexit handlers by design.
        unsafe { libc::_exit(code) }
    }
    let mut status = 0;
    for _ in 0..600 {
        // SAFETY: a pid of our own child and a valid out-pointer.
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if r == pid {
            assert!(libc::WIFEXITED(status), "child died abnormally: status {status}");
            return libc::WEXITSTATUS(status);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // SAFETY: killing and reaping our own child.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
        libc::waitpid(pid, &mut status, 0);
    }
    -1
}

fn fork_err<T>(r: Result<T, Error>) -> bool {
    matches!(r, Err(Error::ForkUnsafe { .. }))
}

#[test]
fn real_fork_scenarios() {
    if std::env::var_os("NODUS_ALLOW_FORK").is_some() {
        return; // the opt-out legitimately disables every refusal checked here
    }
    database_refuses_in_forked_child();
    inherited_write_txn_refuses_in_forked_child();
    snapshot_acquired_before_fork_is_not_guarded();
    inherited_durable_handle_refuses_and_leaves_the_log_alone(false);
    inherited_durable_handle_refuses_and_leaves_the_log_alone(true);
}

/// A durable database handle inherited across `fork()`: every path that could touch the
/// log or the checkpoint is refused in the child, the child cannot take over the directory,
/// and the parent's log is exactly as the parent left it (checked by reopening afterwards).
fn inherited_durable_handle_refuses_and_leaves_the_log_alone(group_commit: bool) {
    let dir = std::env::temp_dir().join(format!("nodus-fork-durable-{}-{group_commit}", std::process::id()));
    let child_save = std::env::temp_dir().join(format!("nodus-fork-durable-save-{}-{group_commit}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = DurableOptions { group_commit, ..DurableOptions::default() };
    let db = Database::open_with(&dir, opts.clone()).unwrap();
    db.commit(|t| {
        t.declare_column("name")?;
        let v = t.add_vertex()?;
        t.set_property(v, "name", Value::I64(1))
    })
    .unwrap();
    let wal_before = db.wal_bytes().unwrap();
    // A transaction opened (and mutated) before the fork, inherited by the child.
    let mut txn = db.try_write().unwrap();
    let v = txn.add_vertex().unwrap();
    txn.set_property(v, "name", Value::I64(2)).unwrap();
    let mut slot = Some(txn);
    let code = in_forked_child(|| {
        let refused = fork_err(db.check_fork())
            && fork_err(db.try_write())
            && fork_err(db.commit(|t| t.add_vertex().map(|_| ())))
            && fork_err(db.checkpoint())
            && fork_err(db.checkpoint_concurrent())
            && fork_err(db.save(&child_save))
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.write())).is_err();
        if !refused {
            return 1;
        }
        // The inherited transaction refuses to commit, promptly, without writing a record.
        if !fork_err(slot.take().unwrap().commit()) {
            return 2;
        }
        // The directory lock travels with the parent: the child cannot open it anew.
        if matches!(Database::open_with(&dir, opts.clone()), Err(Error::Io(_))) {
            0
        } else {
            3
        }
    });
    assert_eq!(code, 0, "child checks failed (group_commit = {group_commit})");
    // The child neither appended nor reset anything.
    assert_eq!(db.wal_bytes().unwrap(), wal_before);
    assert!(!child_save.exists());
    // The parent is unaffected: its own transaction still commits (the child's copy did not),
    // and a reopen sees exactly the parent's commits.
    slot.take().unwrap().commit().unwrap();
    db.commit(|t| {
        let v = t.add_vertex()?;
        t.set_property(v, "name", Value::I64(3))
    })
    .unwrap();
    drop(db);
    let db = Database::open_with(&dir, opts).unwrap();
    let snap = db.snapshot();
    let mut names: Vec<i64> = snap
        .vertices()
        .iter()
        .map(|&v| match snap.get_property(v, "name").unwrap() {
            Some(Value::I64(x)) => x,
            other => panic!("unexpected property {other:?}"),
        })
        .collect();
    names.sort_unstable();
    assert_eq!(names, vec![1, 2, 3], "exactly the parent's committed transactions survive");
    drop(snap);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

fn database_refuses_in_forked_child() {
    let db = Database::open_in_memory();
    db.commit(|t| t.declare_relation("r")).unwrap();
    let code = in_forked_child(|| {
        let refused = fork_err(db.check_fork())
            && fork_err(db.try_write())
            && fork_err(db.try_snapshot())
            && fork_err(db.commit(|_| Ok(())))
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.snapshot())).is_err()
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.write())).is_err();
        // open-after-fork is unaffected: a database opened in the child records the child's pid
        let fresh = Database::open_in_memory();
        i32::from(!(refused && fresh.check_fork().is_ok() && fresh.try_snapshot().is_ok()))
    });
    assert_eq!(code, 0, "child Database checks failed");
    // the parent is unaffected
    db.check_fork().unwrap();
    db.commit(|t| t.add_vertex().map(|_| ())).unwrap();
}

fn inherited_write_txn_refuses_in_forked_child() {
    let db = Database::open_in_memory();
    db.commit(|t| t.declare_relation("r")).unwrap();
    let mut txn = db.try_write().unwrap();
    let v = txn.add_vertex().unwrap();
    let mut slot = Some(txn);
    let code = in_forked_child(|| {
        let txn = slot.as_mut().unwrap();
        let refused = fork_err(txn.add_vertex())
            && fork_err(txn.add_edge("r", v, v))
            && fork_err(txn.declare_relation("s"))
            && fork_err(txn.get_property(v, "missing"));
        if !refused {
            return 1;
        }
        // A refused inherited commit must return promptly (not block on the inherited writer
        // slot) and must not destroy inherited state.
        i32::from(!fork_err(slot.take().unwrap().commit()))
    });
    assert_eq!(code, 0, "child WriteTxn checks failed");
    // The parent's transaction is untouched and still commits.
    let txn = slot.take().unwrap();
    txn.commit().unwrap();
    assert_eq!(db.snapshot().vertex_count(), 1);
}

fn snapshot_acquired_before_fork_is_not_guarded() {
    let db = Database::open_in_memory();
    db.commit(|t| {
        t.declare_column("name")?;
        let v = t.add_vertex()?;
        t.set_property(v, "name", Value::I64(7))
    })
    .unwrap();
    let snap = db.snapshot();
    let code = in_forked_child(|| {
        // Documented as unsupported; observed: an acquired snapshot answers a plain read and
        // the Database that produced it still refuses.
        let read_ok = snap.vertex_count() == 1;
        i32::from(!(read_ok && fork_err(db.try_snapshot())))
    });
    assert_eq!(code, 0, "acquired Snapshot read in the child behaved differently");
    assert_eq!(snap.vertex_count(), 1);
}
