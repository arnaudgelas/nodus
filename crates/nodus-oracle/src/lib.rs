//! T-080: the shared oracle-differential framework.
//!
//! Before this crate, every lane that needed a reference implementation grew its own: §24-§26
//! put `Ref`/`IdRef`/`HyRef` plus three comparators inside `nodus-core`'s `snapshot.rs` test
//! module, §30 put `RefGraph`/`RefHyper` plus `random_db`/`random_hyper_db` inside
//! `nodus-algo/tests/analytics.rs`, §34 put round-trip canonicalisers inside
//! `nodus/tests/interchange.rs`, and `relation.rs`/`hyper_relation.rs`/`traversal.rs`/
//! `columns.rs`/`id.rs` each grew a private `Lcg` and a private `HashMap` shadow. Nine
//! copies of a linear-congruential generator, five copies of `alloc_vertices`, three copies
//! of a `CommitAndReturn` trait, and six partial models of one thing.
//!
//! This crate is the one reference implementation and the one op-sequence generator:
//!
//! - [`Model`] — a naive Rust graph with the same semantics as the engine: live vertex slots,
//!   a structural edge set, an identified parallel-edge multiset, per-role hyperedge
//!   memberships, live hyperedge slots, and one property column. Plain `BTreeSet`/`BTreeMap`;
//!   no GraphBLAS, no levels, no tombstones, no side tables.
//! - [`Op`] and [`gen_transaction`] — the op vocabulary T-080 asks for (add/remove vertex,
//!   add/remove edge, identified edge add/remove, hyperedge create/delete, member add/remove,
//!   property write/clear, commit, abort) and a deterministic SplitMix64 generator over it.
//! - [`Harness`] — drives one op sequence against a real [`Database`] *and* the model in
//!   lockstep, and after **every** commit compares the whole read API against the model and
//!   runs [`nodus_core::Database::check`].
//!
//! # Scope, stated plainly
//!
//! The pre-existing oracles in `nodus-core`, `nodus-algo` and `nodus` were **not deleted**.
//! Those files belong to other lanes on this branch (`snapshot.rs`, `relation.rs`,
//! `hyper_relation.rs` and every `nodus-algo` file are explicitly out of this lane's edit
//! scope), so consolidating *this* crate into existence is the half that could be done
//! without touching them. What is now available is a single implementation any of those
//! lanes can switch to; the `--check` hook ([`Harness::check`]) is wired here and in
//! `nodus-store`'s checkpoint tests, which this lane does own.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use nodus_core::columns::{Column, Value};
use nodus_core::hyper_relation::HyperRelation;
use nodus_core::id::{EdgeId, VertexId};
use nodus_core::relation::{IdentifiedRelation, StructuralRelation};
use nodus_core::snapshot::{Database, Snapshot, SnapshotError};
use nodus_core::Context;

/// Re-exported so a test target only needs to depend on this crate.
pub use nodus_core::level::CompactionPolicy;
/// Re-exported for the same reason.
pub use nodus_core::SlotReusePolicy;

/// The structural relation every harness declares.
pub const REL: &str = "knows";
/// The identified relation every harness declares.
pub const IDREL: &str = "bought";
/// The hyper relation every harness declares.
pub const HYPER: &str = "sale";
/// The roles of [`HYPER`].
pub const ROLES: [&str; 2] = ["buyer", "seller"];
/// The property column every harness declares.
pub const COL: &str = "age";

/// The four compaction policies every sweep runs under (T-080 asks for ≥ 4).
pub const POLICIES: [CompactionPolicy; 4] = [
    CompactionPolicy::EveryCommit,
    CompactionPolicy::SizeTiered { fanout: 1, min_levels: 2 },
    CompactionPolicy::SizeTiered { fanout: 2, min_levels: 3 },
    CompactionPolicy::SizeTiered { fanout: 4, min_levels: 4 },
];

// ---------------------------------------------------------------------------
// deterministic generator
// ---------------------------------------------------------------------------

/// SplitMix64 — the one seeded generator, replacing nine hand-rolled LCGs. Deterministic and
/// portable: the same seed always produces the same op sequence, which is what makes a
/// divergence reportable as a minimal reproducing sequence.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    /// A generator seeded with `seed`.
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xDEAD_BEEF_CAFE_F00D)
    }

    /// The next 64 raw bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A value in `0..n` (`0` if `n == 0`).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    /// `true` with probability `percent`%.
    pub fn chance(&mut self, percent: u64) -> bool {
        self.next_u64() % 100 < percent
    }
}

// ---------------------------------------------------------------------------
// the op vocabulary
// ---------------------------------------------------------------------------

/// One mutation. Vertex and hyperedge operands are **indices into the harness's
/// ever-allocated lists**, not slots or ids, so a generated sequence is a plain value that
/// can be printed, shrunk by hand, and replayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Allocate a vertex.
    AddVertex,
    /// Free vertex `v` and cascade it out of every relation and the column.
    RemoveVertex(usize),
    /// Add a structural edge.
    AddEdge(usize, usize),
    /// Remove a structural edge.
    RemoveEdge(usize, usize),
    /// Add an identified (parallel-capable) edge.
    AddIdentifiedEdge(usize, usize),
    /// Remove the *representative* (most recently added) identified edge of a pair.
    RemoveIdentifiedEdge(usize, usize),
    /// Create a hyperedge.
    CreateHyperedge,
    /// Add vertex `v` to hyperedge `h` in role `ROLES[role]`.
    AddMember {
        /// Hyperedge index.
        h: usize,
        /// Index into [`ROLES`].
        role: usize,
        /// Vertex index.
        v: usize,
    },
    /// Remove vertex `v` from hyperedge `h` in role `ROLES[role]`.
    RemoveMember {
        /// Hyperedge index.
        h: usize,
        /// Index into [`ROLES`].
        role: usize,
        /// Vertex index.
        v: usize,
    },
    /// Delete hyperedge `h` (every role).
    DeleteHyperedge(usize),
    /// Write the `age` property of vertex `v`.
    SetProperty(usize, i64),
    /// Clear the `age` property of vertex `v`.
    ClearProperty(usize),
    /// Change the database's compaction policy (index into [`POLICIES`]). Applied *between*
    /// transactions, never inside one.
    SetPolicy(usize),
}

/// How a generated transaction ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The closure returns `Ok`; the snapshot is published.
    Commit,
    /// The closure returns `Err`; nothing is published and the model must not move.
    Abort,
}

/// One generated transaction: a list of ops and how it ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    /// The ops, applied in order.
    pub ops: Vec<Op>,
    /// Commit or abort.
    pub outcome: Outcome,
}

/// Generate one transaction against a world of `n_verts` ever-allocated vertices and
/// `n_hedges` ever-created hyperedges. `abort_percent` of transactions abort.
pub fn gen_transaction(rng: &mut Rng, n_verts: usize, n_hedges: usize, len: usize) -> Transaction {
    let mut ops = Vec::with_capacity(len);
    // Keep a local count so ops generated later in the same transaction can refer to
    // vertices/hyperedges this transaction itself creates.
    let mut nv = n_verts;
    let mut nh = n_hedges;
    for _ in 0..len {
        let roll = rng.below(100);
        let op = match roll {
            0..=14 => {
                nv += 1;
                Op::AddVertex
            }
            15..=19 if nv > 0 => Op::RemoveVertex(rng.below(nv)),
            20..=44 if nv > 1 => Op::AddEdge(rng.below(nv), rng.below(nv)),
            45..=54 if nv > 1 => Op::RemoveEdge(rng.below(nv), rng.below(nv)),
            55..=66 if nv > 1 => Op::AddIdentifiedEdge(rng.below(nv), rng.below(nv)),
            67..=72 if nv > 1 => Op::RemoveIdentifiedEdge(rng.below(nv), rng.below(nv)),
            73..=77 => {
                nh += 1;
                Op::CreateHyperedge
            }
            78..=87 if nh > 0 && nv > 0 => Op::AddMember {
                h: rng.below(nh),
                role: rng.below(ROLES.len()),
                v: rng.below(nv),
            },
            88..=91 if nh > 0 && nv > 0 => Op::RemoveMember {
                h: rng.below(nh),
                role: rng.below(ROLES.len()),
                v: rng.below(nv),
            },
            92..=93 if nh > 0 => Op::DeleteHyperedge(rng.below(nh)),
            94..=97 if nv > 0 => Op::SetProperty(rng.below(nv), rng.next_u64() as i64 % 1000),
            _ if nv > 0 => Op::ClearProperty(rng.below(nv)),
            _ => {
                nv += 1;
                Op::AddVertex
            }
        };
        ops.push(op);
    }
    let outcome = if rng.chance(12) { Outcome::Abort } else { Outcome::Commit };
    Transaction { ops, outcome }
}

// ---------------------------------------------------------------------------
// the reference implementation
// ---------------------------------------------------------------------------

/// The naive reference graph: exactly what the engine is supposed to mean, with none of the
/// machinery. Everything is keyed by **slot index**, which is what the engine's matrices are
/// indexed by, so a mismatch is reported in the engine's own coordinates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Model {
    /// Slots of vertices currently alive.
    pub live_vertices: BTreeSet<u64>,
    /// Slots of hyperedges currently alive.
    pub live_hyperedges: BTreeSet<u64>,
    /// `REL`: the structural edge set.
    pub structural: BTreeSet<(u64, u64)>,
    /// `IDREL`: parallel edges per pair, in insertion order (the last one is the
    /// *representative* the engine caches in its matrix cell).
    pub identified: BTreeMap<(u64, u64), Vec<u64>>,
    /// `HYPER`: `(hyperedge slot, role index) -> member vertex slots`.
    pub hyper: BTreeMap<(u64, usize), BTreeSet<u64>>,
    /// `COL`: the property column.
    pub props: BTreeMap<u64, i64>,
}

impl Model {
    /// Drop every trace of vertex slot `v` — the same cascade the engine's
    /// `on_vertex_deleted` performs, plus the column clear a caller must do by hand.
    pub fn remove_vertex(&mut self, v: u64) {
        self.live_vertices.remove(&v);
        self.structural.retain(|&(s, t)| s != v && t != v);
        self.identified.retain(|&(s, t), _| s != v && t != v);
        for members in self.hyper.values_mut() {
            members.remove(&v);
        }
        self.props.remove(&v);
    }

    /// Drop every trace of hyperedge slot `h`.
    pub fn remove_hyperedge(&mut self, h: u64) {
        self.live_hyperedges.remove(&h);
        self.hyper.retain(|&(e, _), _| e != h);
    }

    /// Out-neighbours of `v` in `REL`, ascending.
    pub fn out(&self, v: u64) -> Vec<u64> {
        self.structural.iter().filter(|&&(s, _)| s == v).map(|&(_, t)| t).collect()
    }

    /// In-neighbours of `v` in `REL`, ascending.
    pub fn inn(&self, v: u64) -> Vec<u64> {
        self.structural.iter().filter(|&&(_, t)| t == v).map(|&(s, _)| s).collect()
    }

    /// Out-neighbours of `v` in `IDREL` (distinct targets), ascending.
    pub fn id_out(&self, v: u64) -> Vec<u64> {
        self.identified.keys().filter(|&&(s, _)| s == v).map(|&(_, t)| t).collect()
    }

    /// In-neighbours of `v` in `IDREL` (distinct sources), ascending.
    pub fn id_in(&self, v: u64) -> Vec<u64> {
        let mut out: Vec<u64> =
            self.identified.keys().filter(|&&(_, t)| t == v).map(|&(s, _)| s).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Hyperedges `v` plays `role` in, ascending.
    pub fn incident(&self, v: u64, role: usize) -> Vec<u64> {
        self.hyper
            .iter()
            .filter(|(&(_, r), members)| r == role && members.contains(&v))
            .map(|(&(e, _), _)| e)
            .collect()
    }

    /// Members of `h` in `role`, ascending.
    pub fn members(&self, h: u64, role: usize) -> Vec<u64> {
        self.hyper.get(&(h, role)).map(|s| s.iter().copied().collect()).unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// the harness
// ---------------------------------------------------------------------------

/// A divergence between the engine and the model, with everything needed to reproduce it.
#[derive(Debug, Clone)]
pub struct Divergence {
    /// The seed the sequence was generated from.
    pub seed: u64,
    /// The policy in force.
    pub policy: CompactionPolicy,
    /// How many transactions had been committed when it was found.
    pub after_commit: usize,
    /// What disagreed.
    pub what: String,
    /// The engine's answer.
    pub engine: String,
    /// The model's answer.
    pub model: String,
    /// The transactions applied so far — the reproducing sequence.
    pub history: Vec<Transaction>,
}

impl std::fmt::Display for Divergence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "divergence at seed {} policy {:?} after commit {}: {}",
            self.seed, self.policy, self.after_commit, self.what
        )?;
        writeln!(f, "  engine: {}", self.engine)?;
        writeln!(f, "  model:  {}", self.model)?;
        writeln!(f, "  reproducing sequence ({} transactions):", self.history.len())?;
        for (i, t) in self.history.iter().enumerate() {
            writeln!(f, "    [{i}] {:?} {:?}", t.outcome, t.ops)?;
        }
        Ok(())
    }
}

/// Drives one op sequence against a real [`Database`] and [`Model`] in lockstep.
pub struct Harness {
    db: Arc<Database>,
    /// Reader pins (v1 epoch-retirement lane): snapshots held open, each with the model as it
    /// stood when pinned. Every verification re-checks every pin against its own model, so a
    /// compaction, a retirement or a later commit that disturbed a pinned reader is caught.
    pins: Vec<(Arc<Snapshot>, Model)>,
    /// Kept alive for the lifetime of the harness: relations built later (none today, but
    /// a caller adding a schema op will need it) must use the same `Context`.
    _ctx: Context,
    model: Model,
    /// Every vertex ever allocated (dead ones included; ops address these by index).
    verts: Vec<VertexId>,
    /// Every hyperedge ever created.
    hedges: Vec<EdgeId>,
    seed: u64,
    policy: CompactionPolicy,
    history: Vec<Transaction>,
    commits: usize,
}

impl Harness {
    /// A fresh harness with the schema (`REL`, `IDREL`, `HYPER` with [`ROLES`], `COL`)
    /// already declared.
    pub fn new(seed: u64, policy: CompactionPolicy) -> Self {
        Self::with_options(seed, policy, SlotReusePolicy::Immediate)
    }

    /// [`Self::new`] with an explicit [`SlotReusePolicy`].
    pub fn with_options(seed: u64, policy: CompactionPolicy, slot_reuse: SlotReusePolicy) -> Self {
        let db = Arc::new(Database::with_options(policy, slot_reuse));
        let ctx = Context::new();
        db.commit(|ws| {
            ws.insert_structural(REL, StructuralRelation::new(&ctx)?)?;
            ws.insert_identified(IDREL, IdentifiedRelation::new(&ctx)?)?;
            ws.insert_hyper(HYPER, HyperRelation::new(&ctx, &ROLES)?)?;
            ws.insert_column(COL, Column::new())?;
            Ok(())
        })
        .expect("schema commit");
        Harness {
            db,
            pins: Vec::new(),
            _ctx: ctx,
            model: Model::default(),
            verts: Vec::new(),
            hedges: Vec::new(),
            seed,
            policy,
            history: Vec::new(),
            commits: 1,
        }
    }

    /// The reference model.
    pub fn model(&self) -> &Model {
        &self.model
    }

    /// The database under test.
    pub fn db(&self) -> &Database {
        &self.db
    }

    /// A shared handle to the database under test (for `spawn_compactor`).
    pub fn db_arc(&self) -> Arc<Database> {
        Arc::clone(&self.db)
    }

    /// Pin the current snapshot together with the model as it stands now (a reader that
    /// started here and never lets go until [`Self::unpin`]). Returns the pin's index.
    pub fn pin(&mut self) -> usize {
        self.pins.push((self.db.read(), self.model.clone()));
        self.pins.len() - 1
    }

    /// Release pin `i` (swap-remove). Out-of-range is a no-op.
    pub fn unpin(&mut self, i: usize) {
        if i < self.pins.len() {
            self.pins.swap_remove(i);
        }
    }

    /// How many pins are held.
    pub fn pin_count(&self) -> usize {
        self.pins.len()
    }

    /// Run one foreground compaction pass under `policy` (the maintenance op: it must change
    /// no read), then verify everything -- the current snapshot against the model and every
    /// pin against its own.
    pub fn compact(&mut self, policy: CompactionPolicy) -> Result<nodus_core::CompactionReport, Box<Divergence>> {
        let report = self.db.compact_with(policy).map_err(|e| {
            self.diverge("Database::compact_with", format!("{e:?}"), "Ok".to_string())
        })?;
        self.verify()?;
        Ok(report)
    }

    /// The transactions applied so far.
    pub fn history(&self) -> &[Transaction] {
        &self.history
    }

    /// How many vertices have ever been allocated.
    pub fn vertex_count(&self) -> usize {
        self.verts.len()
    }

    /// How many hyperedges have ever been created.
    pub fn hyperedge_count(&self) -> usize {
        self.hedges.len()
    }

    /// Change the compaction policy (T-080's "compaction policy change" op).
    pub fn set_policy(&mut self, policy: CompactionPolicy) {
        self.policy = policy;
        self.db.set_policy(policy);
    }

    /// Apply one transaction to both sides. Returns `Ok(())` when engine and model agree
    /// afterwards *and* [`nodus_core::Database::check`] is clean, and a [`Divergence`]
    /// otherwise.
    pub fn apply(&mut self, txn: Transaction) -> Result<(), Box<Divergence>> {
        if let [Op::SetPolicy(i)] = txn.ops.as_slice() {
            let p = POLICIES[i % POLICIES.len()];
            self.set_policy(p);
            self.history.push(txn);
            return self.verify();
        }

        let mut tentative = self.model.clone();
        let mut new_verts: Vec<VertexId> = Vec::new();
        let mut new_hedges: Vec<EdgeId> = Vec::new();
        let base_verts = self.verts.clone();
        let base_hedges = self.hedges.clone();
        let ops = txn.ops.clone();
        let abort = txn.outcome == Outcome::Abort;

        let res = self.db.commit(|ws| {
            for op in &ops {
                apply_op(
                    ws,
                    op,
                    &mut tentative,
                    &base_verts,
                    &mut new_verts,
                    &base_hedges,
                    &mut new_hedges,
                )?;
            }
            if abort {
                // The abort path: the closure returns an error, so nothing is published.
                return Err(SnapshotError::UnknownName("__oracle_abort__".to_string()));
            }
            Ok(())
        });

        match (res, abort) {
            (Ok(()), false) => {
                self.model = tentative;
                self.verts.extend(new_verts);
                self.hedges.extend(new_hedges);
                self.commits += 1;
            }
            (Err(_), true) => { /* aborted: model and id lists must not move */ }
            (Err(e), false) => panic!("unexpected commit error: {e}"),
            (Ok(()), true) => panic!("an aborting transaction committed"),
        }

        self.history.push(txn);
        self.verify()
    }

    /// Compare the whole read API against the model, and run `check()`.
    pub fn verify(&self) -> Result<(), Box<Divergence>> {
        let snap = self.db.read();
        self.compare_with(&snap, &self.model)?;
        self.check(&snap)?;
        for (pinned, model) in &self.pins {
            self.compare_with(pinned, model)?;
            self.check(pinned)?;
        }
        Ok(())
    }

    /// Compare an arbitrary `snap` -- one that is *not* the database's current snapshot, e.g.
    /// a hand-built compaction of it -- against the harness's current model, and run `check()`.
    pub fn verify_snapshot(&self, snap: &Snapshot) -> Result<(), Box<Divergence>> {
        self.compare_with(snap, &self.model)?;
        self.check(snap)
    }

    /// T-082 hook: `Database::check()` must be clean after every commit.
    pub fn check(&self, snap: &Snapshot) -> Result<(), Box<Divergence>> {
        let report = snap.check();
        if report.is_clean() {
            Ok(())
        } else {
            Err(self.diverge("Database::check()", format!("{report}"), "clean".to_string()))
        }
    }

    fn diverge(&self, what: &str, engine: String, model: String) -> Box<Divergence> {
        Box::new(Divergence {
            seed: self.seed,
            policy: self.policy,
            after_commit: self.commits,
            what: what.to_string(),
            engine,
            model,
            history: self.history.clone(),
        })
    }

    fn compare_with(&self, snap: &Snapshot, model: &Model) -> Result<(), Box<Divergence>> {
        let verts = snap.vertex_allocator();
        let edges = snap.edge_allocator();

        // ---- liveness ----
        let engine_live: BTreeSet<u64> =
            (0..verts.slot_count() as u64).filter(|&i| verts.is_live_slot(i)).collect();
        if engine_live != model.live_vertices {
            return Err(self.diverge(
                "live vertex slots",
                format!("{engine_live:?}"),
                format!("{:?}", model.live_vertices),
            ));
        }

        let live: Vec<u64> = model.live_vertices.iter().copied().collect();

        // ---- structural ----
        let rel = snap.structural(REL).expect("REL declared");
        for &a in &live {
            let va = verts.id_from_index(a);
            let got = rel
                .neighbours_out(verts, va)
                .expect("neighbours_out")
                .into_iter()
                .map(|v| v.slot())
                .collect::<BTreeSet<_>>();
            let want: BTreeSet<u64> = model.out(a).into_iter().collect();
            if got != want {
                return Err(self.diverge(
                    &format!("{REL}.neighbours_out(slot {a})"),
                    format!("{got:?}"),
                    format!("{want:?}"),
                ));
            }
            let got_in = rel
                .neighbours_in(verts, va)
                .expect("neighbours_in")
                .into_iter()
                .map(|v| v.slot())
                .collect::<BTreeSet<_>>();
            let want_in: BTreeSet<u64> = model.inn(a).into_iter().collect();
            if got_in != want_in {
                return Err(self.diverge(
                    &format!("{REL}.neighbours_in(slot {a})"),
                    format!("{got_in:?}"),
                    format!("{want_in:?}"),
                ));
            }
            let d_out = rel.degree_out(verts, va).expect("degree_out");
            if d_out != want.len() as u64 {
                return Err(self.diverge(
                    &format!("{REL}.degree_out(slot {a})"),
                    d_out.to_string(),
                    want.len().to_string(),
                ));
            }
            let d_in = rel.degree_in(verts, va).expect("degree_in");
            if d_in != want_in.len() as u64 {
                return Err(self.diverge(
                    &format!("{REL}.degree_in(slot {a})"),
                    d_in.to_string(),
                    want_in.len().to_string(),
                ));
            }
            for &b in &live {
                let vb = verts.id_from_index(b);
                let got = rel.has_edge(verts, va, vb).expect("has_edge");
                let want = model.structural.contains(&(a, b));
                if got != want {
                    return Err(self.diverge(
                        &format!("{REL}.has_edge({a}, {b})"),
                        got.to_string(),
                        want.to_string(),
                    ));
                }
            }
        }

        // ---- identified ----
        let idrel = snap.identified(IDREL).expect("IDREL declared");
        for &a in &live {
            let va = verts.id_from_index(a);
            for &b in &live {
                let vb = verts.id_from_index(b);
                let got: Vec<u64> = idrel
                    .edges_between(verts, va, vb)
                    .expect("edges_between")
                    .into_iter()
                    .map(|e| e.to_raw())
                    .collect();
                let want = model.identified.get(&(a, b)).cloned().unwrap_or_default();
                if got != want {
                    return Err(self.diverge(
                        &format!("{IDREL}.edges_between({a}, {b})"),
                        format!("{got:?}"),
                        format!("{want:?}"),
                    ));
                }
                let rep = idrel.representative(verts, va, vb).expect("representative");
                let want_rep = want.last().copied();
                if rep.map(|e| e.to_raw()) != want_rep {
                    return Err(self.diverge(
                        &format!("{IDREL}.representative({a}, {b})"),
                        format!("{rep:?}"),
                        format!("{want_rep:?}"),
                    ));
                }
                // The matrix's own cached cell must agree with the side tables.
                let mrep = idrel.matrix_representative(verts, va, vb).expect("matrix_rep");
                if mrep.map(|e| e.to_raw()) != want_rep {
                    return Err(self.diverge(
                        &format!("{IDREL}.matrix_representative({a}, {b})"),
                        format!("{mrep:?}"),
                        format!("{want_rep:?}"),
                    ));
                }
            }
            let got_out: BTreeSet<u64> = idrel
                .neighbours_out(verts, va)
                .expect("id neighbours_out")
                .into_iter()
                .map(|v| v.slot())
                .collect();
            let want_out: BTreeSet<u64> = model.id_out(a).into_iter().collect();
            if got_out != want_out {
                return Err(self.diverge(
                    &format!("{IDREL}.neighbours_out(slot {a})"),
                    format!("{got_out:?}"),
                    format!("{want_out:?}"),
                ));
            }
            let got_in: BTreeSet<u64> = idrel
                .neighbours_in(verts, va)
                .expect("id neighbours_in")
                .into_iter()
                .map(|v| v.slot())
                .collect();
            let want_in: BTreeSet<u64> = model.id_in(a).into_iter().collect();
            if got_in != want_in {
                return Err(self.diverge(
                    &format!("{IDREL}.neighbours_in(slot {a})"),
                    format!("{got_in:?}"),
                    format!("{want_in:?}"),
                ));
            }
        }

        // ---- hyper ----
        let hy = snap.hyper(HYPER).expect("HYPER declared");
        let live_h: Vec<u64> = model.live_hyperedges.iter().copied().collect();
        for &h in &live_h {
            let he = edges.id_from_index(h);
            for (r, role) in ROLES.iter().enumerate() {
                let got: BTreeSet<u64> = hy
                    .members(verts, edges, he, role)
                    .expect("members")
                    .into_iter()
                    .map(|v| v.slot())
                    .collect();
                let want: BTreeSet<u64> = model.members(h, r).into_iter().collect();
                if got != want {
                    return Err(self.diverge(
                        &format!("{HYPER}.members(hyperedge {h}, {role})"),
                        format!("{got:?}"),
                        format!("{want:?}"),
                    ));
                }
                for &v in &live {
                    let vid = verts.id_from_index(v);
                    let got = hy.is_member(verts, edges, he, role, vid).expect("is_member");
                    let want = want.contains(&v);
                    if got != want {
                        return Err(self.diverge(
                            &format!("{HYPER}.is_member({h}, {role}, {v})"),
                            got.to_string(),
                            want.to_string(),
                        ));
                    }
                }
            }
        }
        for &v in &live {
            let vid = verts.id_from_index(v);
            for (r, role) in ROLES.iter().enumerate() {
                let got: BTreeSet<u64> = hy
                    .incident(verts, edges, vid, role)
                    .expect("incident")
                    .into_iter()
                    .map(|e| e.slot())
                    .collect();
                let want: BTreeSet<u64> = model.incident(v, r).into_iter().collect();
                if got != want {
                    return Err(self.diverge(
                        &format!("{HYPER}.incident(slot {v}, {role})"),
                        format!("{got:?}"),
                        format!("{want:?}"),
                    ));
                }
            }
        }

        // ---- property column ----
        let col = snap.column(COL).expect("COL declared");
        let engine_props: BTreeMap<u64, i64> = col
            .iter_entries()
            .filter_map(|(idx, v)| match v {
                Value::I64(x) => Some((idx, x)),
                Value::Null => None,
                other => panic!("column {COL} holds {other:?}, which the oracle never writes"),
            })
            .collect();
        if engine_props != model.props {
            return Err(self.diverge(
                &format!("column {COL}"),
                format!("{engine_props:?}"),
                format!("{:?}", model.props),
            ));
        }

        Ok(())
    }
}

/// Apply one op to the working snapshot and to the tentative model together. The two halves
/// sit side by side on purpose: a semantics change that updates only one of them is a compile
/// error away from being obvious.
#[allow(clippy::too_many_arguments)]
fn apply_op(
    ws: &mut nodus_core::snapshot::WorkingSnapshot,
    op: &Op,
    model: &mut Model,
    base_verts: &[VertexId],
    new_verts: &mut Vec<VertexId>,
    base_hedges: &[EdgeId],
    new_hedges: &mut Vec<EdgeId>,
) -> Result<(), SnapshotError> {
    let vert = |i: usize, new: &Vec<VertexId>| -> Option<VertexId> {
        if i < base_verts.len() {
            Some(base_verts[i])
        } else {
            new.get(i - base_verts.len()).copied()
        }
    };
    let hedge = |i: usize, new: &Vec<EdgeId>| -> Option<EdgeId> {
        if i < base_hedges.len() {
            Some(base_hedges[i])
        } else {
            new.get(i - base_hedges.len()).copied()
        }
    };

    match *op {
        Op::AddVertex => {
            let id = ws.vertex_allocator_mut().allocate_id();
            model.live_vertices.insert(id.slot());
            new_verts.push(id);
        }
        Op::RemoveVertex(i) => {
            let Some(id) = vert(i, new_verts) else { return Ok(()) };
            let Ok(slot) = ws.vertex_allocator().resolve(id) else { return Ok(()) };
            ws.structural_mut(REL).expect(REL).on_vertex_deleted(slot)?;
            ws.identified_mut(IDREL).expect(IDREL).on_vertex_deleted(slot)?;
            ws.hyper_mut(HYPER).expect(HYPER).on_vertex_deleted(slot)?;
            ws.column_mut(COL).expect(COL).set_at_index(slot.index(), Value::Null);
            ws.vertex_allocator_mut().free(slot);
            model.remove_vertex(slot.index());
        }
        Op::AddEdge(i, j) => {
            let (Some(a), Some(b)) = (vert(i, new_verts), vert(j, new_verts)) else {
                return Ok(());
            };
            let verts = ws.vertex_allocator().clone();
            if verts.resolve(a).is_err() || verts.resolve(b).is_err() {
                return Ok(());
            }
            ws.structural_mut(REL).expect(REL).add_edge(&verts, a, b)?;
            model.structural.insert((a.slot(), b.slot()));
        }
        Op::RemoveEdge(i, j) => {
            let (Some(a), Some(b)) = (vert(i, new_verts), vert(j, new_verts)) else {
                return Ok(());
            };
            let verts = ws.vertex_allocator().clone();
            if verts.resolve(a).is_err() || verts.resolve(b).is_err() {
                return Ok(());
            }
            ws.structural_mut(REL).expect(REL).remove_edge(&verts, a, b)?;
            model.structural.remove(&(a.slot(), b.slot()));
        }
        Op::AddIdentifiedEdge(i, j) => {
            let (Some(a), Some(b)) = (vert(i, new_verts), vert(j, new_verts)) else {
                return Ok(());
            };
            let verts = ws.vertex_allocator().clone();
            if verts.resolve(a).is_err() || verts.resolve(b).is_err() {
                return Ok(());
            }
            let mut edges = ws.edge_allocator().clone();
            let e = ws.identified_mut(IDREL).expect(IDREL).add_edge(&verts, &mut edges, a, b)?;
            *ws.edge_allocator_mut() = edges;
            model.identified.entry((a.slot(), b.slot())).or_default().push(e.to_raw());
        }
        Op::RemoveIdentifiedEdge(i, j) => {
            let (Some(a), Some(b)) = (vert(i, new_verts), vert(j, new_verts)) else {
                return Ok(());
            };
            let verts = ws.vertex_allocator().clone();
            if verts.resolve(a).is_err() || verts.resolve(b).is_err() {
                return Ok(());
            }
            let key = (a.slot(), b.slot());
            let Some(list) = model.identified.get_mut(&key) else { return Ok(()) };
            let Some(raw) = list.pop() else { return Ok(()) };
            if list.is_empty() {
                model.identified.remove(&key);
            }
            ws.identified_mut(IDREL).expect(IDREL).remove_edge(
                &verts,
                a,
                b,
                EdgeId::from_raw(raw),
            )?;
        }
        Op::CreateHyperedge => {
            let mut edges = ws.edge_allocator().clone();
            let h = ws.hyper_mut(HYPER).expect(HYPER).create_hyperedge(&mut edges)?;
            *ws.edge_allocator_mut() = edges;
            model.live_hyperedges.insert(h.slot());
            new_hedges.push(h);
        }
        Op::AddMember { h, role, v } => {
            let (Some(he), Some(vid)) = (hedge(h, new_hedges), vert(v, new_verts)) else {
                return Ok(());
            };
            let verts = ws.vertex_allocator().clone();
            let edges = ws.edge_allocator().clone();
            if verts.resolve(vid).is_err() || edges.resolve(he).is_err() {
                return Ok(());
            }
            if !model.live_hyperedges.contains(&he.slot()) {
                return Ok(());
            }
            ws.hyper_mut(HYPER).expect(HYPER).add_member(&verts, &edges, he, ROLES[role], vid)?;
            model.hyper.entry((he.slot(), role)).or_default().insert(vid.slot());
        }
        Op::RemoveMember { h, role, v } => {
            let (Some(he), Some(vid)) = (hedge(h, new_hedges), vert(v, new_verts)) else {
                return Ok(());
            };
            let verts = ws.vertex_allocator().clone();
            let edges = ws.edge_allocator().clone();
            if verts.resolve(vid).is_err() || edges.resolve(he).is_err() {
                return Ok(());
            }
            if !model.live_hyperedges.contains(&he.slot()) {
                return Ok(());
            }
            ws.hyper_mut(HYPER)
                .expect(HYPER)
                .remove_member(&verts, &edges, he, ROLES[role], vid)?;
            if let Some(set) = model.hyper.get_mut(&(he.slot(), role)) {
                set.remove(&vid.slot());
            }
        }
        Op::DeleteHyperedge(h) => {
            let Some(he) = hedge(h, new_hedges) else { return Ok(()) };
            let edges = ws.edge_allocator().clone();
            if edges.resolve(he).is_err() || !model.live_hyperedges.contains(&he.slot()) {
                return Ok(());
            }
            ws.hyper_mut(HYPER).expect(HYPER).delete_hyperedge(&edges, he)?;
            model.remove_hyperedge(he.slot());
        }
        Op::SetProperty(i, x) => {
            let Some(id) = vert(i, new_verts) else { return Ok(()) };
            let Ok(slot) = ws.vertex_allocator().resolve(id) else { return Ok(()) };
            ws.column_mut(COL).expect(COL).set_at_index(slot.index(), Value::I64(x));
            model.props.insert(slot.index(), x);
        }
        Op::ClearProperty(i) => {
            let Some(id) = vert(i, new_verts) else { return Ok(()) };
            let Ok(slot) = ws.vertex_allocator().resolve(id) else { return Ok(()) };
            ws.column_mut(COL).expect(COL).set_at_index(slot.index(), Value::Null);
            model.props.remove(&slot.index());
        }
        Op::SetPolicy(_) => { /* applied between transactions; see Harness::apply */ }
    }
    Ok(())
}

/// Run one whole seeded sequence: `txns` transactions of up to `ops_per_txn` ops each, under
/// `policy`, verifying after every transaction.
pub fn run_sequence(
    seed: u64,
    policy: CompactionPolicy,
    txns: usize,
    ops_per_txn: usize,
) -> Result<Harness, Box<Divergence>> {
    let mut rng = Rng::new(seed);
    let mut h = Harness::new(seed, policy);
    for t in 0..txns {
        // Every fifth transaction is a policy change instead (T-080's policy-change op).
        if t > 0 && t % 5 == 0 {
            h.apply(Transaction {
                ops: vec![Op::SetPolicy(rng.below(POLICIES.len()))],
                outcome: Outcome::Commit,
            })?;
            continue;
        }
        let len = 1 + rng.below(ops_per_txn);
        let txn = gen_transaction(&mut rng, h.vertex_count(), h.hyperedge_count(), len);
        h.apply(txn)?;
    }
    Ok(h)
}

/// Knobs for [`run_sequence_with`]: the v1 maintenance lane's opt-in behaviour, interleaved
/// with the usual random transactions.
#[derive(Debug, Clone, Copy)]
pub struct Maintenance {
    /// Slot-reuse policy of the database.
    pub slot_reuse: SlotReusePolicy,
    /// Percent chance, after each transaction, of a foreground compaction pass
    /// (a random member of [`POLICIES`], or full compaction).
    pub compact_percent: u64,
    /// Percent chance, after each transaction, of pinning the current snapshot.
    pub pin_percent: u64,
    /// Percent chance, after each transaction, of releasing a random pin.
    pub unpin_percent: u64,
}

/// [`run_sequence`] plus reader pinning, off-commit-path compaction and (optionally) epoch
/// retirement, all verified against the model after every step, pins against their own models.
pub fn run_sequence_with(
    seed: u64,
    policy: CompactionPolicy,
    maint: Maintenance,
    txns: usize,
    ops_per_txn: usize,
) -> Result<Harness, Box<Divergence>> {
    let mut rng = Rng::new(seed ^ 0x6D61_696E_7465_6E61);
    let mut h = Harness::with_options(seed, policy, maint.slot_reuse);
    for _ in 0..txns {
        let len = 1 + rng.below(ops_per_txn);
        let txn = gen_transaction(&mut rng, h.vertex_count(), h.hyperedge_count(), len);
        h.apply(txn)?;
        if rng.chance(maint.pin_percent) {
            h.pin();
        }
        if rng.chance(maint.compact_percent) {
            let p = if rng.chance(25) { CompactionPolicy::EveryCommit } else { POLICIES[1 + rng.below(3)] };
            h.compact(p)?;
        }
        if h.pin_count() > 0 && rng.chance(maint.unpin_percent) {
            let i = rng.below(h.pin_count());
            h.unpin(i);
        }
    }
    h.verify()?;
    Ok(h)
}
