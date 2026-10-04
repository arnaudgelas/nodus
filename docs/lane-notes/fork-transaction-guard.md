# Inherited transaction fork guard (2026-10-04)

Transactions acquired before a fork now share the Database PID check before access to
working state, schema constructors, relation-kind validation, mutation, and commit.
Database policy access/mutation panic before entering inherited policy locks, following
the existing infallible snapshot/write convention. Fallible transaction operations
return ForkUnsafe. Owner-process behaviour and the explicit NODUS_ALLOW_FORK opt-out
remain intact.

Refused child commit/drop deliberately forgets its working snapshot and one Inner Arc.
This child-only leak keeps GraphBLAS-owned state alive until process exit and avoids
inherited writer mutex/condition-variable access or destruction. It never releases the
parent's inherited writer slot. Normal owner abort/commit still releases that slot.

Tests inject a thread-local PID source, switching after acquisition. They cover mutations,
all schema forms, reads, commit refusal, and nonblocking abort/drop while writer_busy,
policy, and current-snapshot mutexes are deliberately held. A channel timeout prevents a
regression from hanging the suite. An isolated env-opt-out test covers successful inherited
schema/mutation/commit and abort. No real fork is performed: the facade forbids unsafe code.
Previously acquired Snapshot handles remain explicitly unguarded and are deferred.

Validation with installed GraphBLAS on macOS arm64, OpenMP off: all 57 ordinary
facade tests passed across all targets, plus the isolated opt-out test run explicitly
with NODUS_ALLOW_FORK=1. Strict all-target Clippy (-D warnings) passed. The test source
is injected; actual process-fork behaviour and inherited Snapshot handles remain
unverified. No unsafe code or new dependency was added.
