//! Building a `nodus-core` [`Database`] from a generated or loaded graph.
//!
//! One function per relation kind, all sharing the same shape so the memory numbers of the
//! four kinds are comparable: vertices are allocated in commit 1, topology is written in
//! `commits` further commits of equal size, and the level count of the resulting relation is
//! exactly `commits` under a non-merging [`CompactionPolicy::SizeTiered`] and exactly 1 under
//! [`CompactionPolicy::EveryCommit`].
//!
//! # Two deliberate measurement perturbations, stated up front
//!
//! `WorkingSnapshot` hands out `&VertexSlotAllocator` and `&mut WorkingStructuralRelation`
//! from the same `&mut self`, so a mutation closure cannot hold both at once. Every engine
//! test in `nodus-core` works around this by **cloning the allocator inside the closure**,
//! and so does this module. That transiently costs `4 * slot_count` bytes for the vertex
//! allocator (40 MB at 10^7 vertices) and the same again for the edge allocator on the
//! `Identified`/hyper paths. It is freed before the measurement is taken, so it affects
//! **peak RSS only**, never the component totals — see `docs/memory-model.md` §Method.

use crate::gen::{EdgeList, HyperList};
use nodus_core::{
    level, CompactionPolicy, Context, Database, HyperRelation, IdentifiedRelation, Snapshot, SnapshotError,
    StructuralRelation, VertexId,
};
use std::sync::Arc;

/// Which relation kind to store the graph in — the four the memory model reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `A_R : BOOL`, iso, multi-edges collapsed (D-06 `Structural`).
    Structural,
    /// `A_R : UINT64` representative + `by_st`/`by_ts` side tables (D-06 `Identified`).
    Identified,
    /// 2-role incidence: one hyperedge per binary edge, roles `src`/`dst` (D-06's third row).
    Incidence,
    /// A genuine hypergraph: one role, hyperedge sizes from a distribution (D-11).
    Hyper,
}

impl Kind {
    /// Parse a CLI spelling.
    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "structural" => Some(Kind::Structural),
            "identified" => Some(Kind::Identified),
            "incidence" => Some(Kind::Incidence),
            "hyper" => Some(Kind::Hyper),
            _ => None,
        }
    }

    /// The JSON/table spelling.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Structural => "structural",
            Kind::Identified => "identified",
            Kind::Incidence => "incidence_2role",
            Kind::Hyper => "hyper",
        }
    }

    /// The roles a hyper-backed kind declares (empty for the binary kinds).
    pub fn roles(self) -> &'static [&'static str] {
        match self {
            Kind::Incidence => &["src", "dst"],
            Kind::Hyper => &["member"],
            _ => &[],
        }
    }
}

/// The relation name every builder uses.
pub const REL: &str = "r";

type R<T> = Result<T, SnapshotError>;

/// Split `n` items into `parts` contiguous ranges of near-equal size.
fn batches(n: usize, parts: usize) -> Vec<std::ops::Range<usize>> {
    let parts = parts.max(1);
    let per = n.div_ceil(parts);
    (0..parts)
        .map(|i| (i * per).min(n)..((i + 1) * per).min(n))
        .filter(|r| !r.is_empty())
        .collect()
}

/// Allocate `n` vertices in one commit and return their ids.
///
/// Ids are `gen = 0`, `slot = i`, so `ids[i]` addresses slot `i` — which is what makes the
/// generated edge list's slot numbering and the engine's slot numbering the same thing.
fn allocate_vertices(db: &Database, n: u64) -> R<Vec<VertexId>> {
    let mut ids = Vec::with_capacity(n as usize);
    db.commit(|snap| {
        let alloc = snap.vertex_allocator_mut();
        for _ in 0..n {
            ids.push(alloc.allocate_id());
        }
        Ok(())
    })?;
    Ok(ids)
}

/// Build a `Structural` relation holding `graph`, written over `commits` commits.
pub fn structural(db: &Database, graph: &EdgeList, commits: usize) -> R<Vec<VertexId>> {
    let ctx = Context::new();
    db.commit(|snap| snap.insert_structural(REL, StructuralRelation::new(&ctx).expect("relation")))?;
    let ids = allocate_vertices(db, graph.n_vertices)?;
    for range in batches(graph.edges.len(), commits) {
        db.commit(|snap| {
            let verts = snap.vertex_allocator().clone();
            let rel = snap.structural_mut(REL).expect("declared above");
            for &(s, t) in &graph.edges[range.clone()] {
                rel.add_edge(&verts, ids[s as usize], ids[t as usize])?;
            }
            Ok(())
        })?;
    }
    Ok(ids)
}

/// Build an `Identified` relation holding `graph`, written over `commits` commits.
pub fn identified(db: &Database, graph: &EdgeList, commits: usize) -> R<Vec<VertexId>> {
    let ctx = Context::new();
    db.commit(|snap| snap.insert_identified(REL, IdentifiedRelation::new(&ctx).expect("relation")))?;
    let ids = allocate_vertices(db, graph.n_vertices)?;
    for range in batches(graph.edges.len(), commits) {
        db.commit(|snap| {
            let verts = snap.vertex_allocator().clone();
            // `add_edge` needs `&mut EdgeSlotAllocator` and the relation `&mut` at once; take
            // the allocator out by value and put it back, exactly as `nodus-core`'s own
            // timing tests do.
            let mut edges = snap.edge_allocator().clone();
            {
                let rel = snap.identified_mut(REL).expect("declared above");
                for &(s, t) in &graph.edges[range.clone()] {
                    rel.add_edge(&verts, &mut edges, ids[s as usize], ids[t as usize])?;
                }
            }
            *snap.edge_allocator_mut() = edges;
            Ok(())
        })?;
    }
    Ok(ids)
}

/// Build a 2-role incidence relation: hyperedge `i` has `graph.edges[i].0` in role `src`
/// and `graph.edges[i].1` in role `dst`.
pub fn incidence(db: &Database, graph: &EdgeList, commits: usize) -> R<Vec<VertexId>> {
    let ctx = Context::new();
    let roles = Kind::Incidence.roles();
    db.commit(|snap| snap.insert_hyper(REL, HyperRelation::new(&ctx, roles).expect("relation")))?;
    let ids = allocate_vertices(db, graph.n_vertices)?;
    // One EdgeId per binary edge, all minted up front so the mutation closures below need
    // only a shared borrow of the edge allocator.
    let mut hyperedges = Vec::with_capacity(graph.edges.len());
    db.commit(|snap| {
        let alloc = snap.edge_allocator_mut();
        for _ in 0..graph.edges.len() {
            hyperedges.push(alloc.allocate_id());
        }
        Ok(())
    })?;
    for range in batches(graph.edges.len(), commits) {
        db.commit(|snap| {
            let verts = snap.vertex_allocator().clone();
            let edges = snap.edge_allocator().clone();
            let rel = snap.hyper_mut(REL).expect("declared above");
            for i in range.clone() {
                let (s, t) = graph.edges[i];
                rel.add_member(&verts, &edges, hyperedges[i], "src", ids[s as usize])?;
                rel.add_member(&verts, &edges, hyperedges[i], "dst", ids[t as usize])?;
            }
            Ok(())
        })?;
    }
    Ok(ids)
}

/// Build a one-role hyper relation holding `graph`'s hyperedges.
pub fn hyper(db: &Database, graph: &HyperList, commits: usize) -> R<Vec<VertexId>> {
    let ctx = Context::new();
    let roles = Kind::Hyper.roles();
    db.commit(|snap| snap.insert_hyper(REL, HyperRelation::new(&ctx, roles).expect("relation")))?;
    let ids = allocate_vertices(db, graph.n_vertices)?;
    let mut hyperedges = Vec::with_capacity(graph.edges.len());
    db.commit(|snap| {
        let alloc = snap.edge_allocator_mut();
        for _ in 0..graph.edges.len() {
            hyperedges.push(alloc.allocate_id());
        }
        Ok(())
    })?;
    for range in batches(graph.edges.len(), commits) {
        db.commit(|snap| {
            let verts = snap.vertex_allocator().clone();
            let edges = snap.edge_allocator().clone();
            let rel = snap.hyper_mut(REL).expect("declared above");
            for i in range.clone() {
                for &v in &graph.edges[i] {
                    rel.add_member(&verts, &edges, hyperedges[i], "member", ids[v as usize])?;
                }
            }
            Ok(())
        })?;
    }
    Ok(ids)
}

/// GraphBLAS `Ap/Ah/Ai/Ax` bytes held by the relation named [`REL`] in `snap`, summed over
/// its levels (every role, for the hyper-backed kinds).
pub fn level_bytes(snap: &Snapshot, kind: Kind) -> usize {
    match kind {
        Kind::Structural => snap.structural(REL).map_or(0, |r| sum_levels(r.levels())),
        Kind::Identified => snap.identified(REL).map_or(0, |r| sum_levels(r.levels())),
        Kind::Incidence | Kind::Hyper => snap.hyper(REL).map_or(0, |r| {
            kind.roles()
                .iter()
                .filter_map(|role| r.role_levels(role))
                .map(sum_levels)
                .sum()
        }),
    }
}

/// Built-transpose bytes for the same relation (0 where no transpose has been built).
pub fn transpose_bytes(snap: &Snapshot, kind: Kind) -> usize {
    match kind {
        Kind::Structural => snap.structural(REL).map_or(0, |r| sum_transposes(r.levels())),
        Kind::Identified => snap.identified(REL).map_or(0, |r| sum_transposes(r.levels())),
        Kind::Incidence | Kind::Hyper => snap.hyper(REL).map_or(0, |r| {
            kind.roles()
                .iter()
                .filter_map(|role| r.role_levels(role))
                .map(sum_transposes)
                .sum()
        }),
    }
}

/// How many levels the relation holds (the first role's, for the hyper-backed kinds — every
/// role of a fully-written hyper relation has the same count).
pub fn level_count(snap: &Snapshot, kind: Kind) -> usize {
    match kind {
        Kind::Structural => snap.structural(REL).map_or(0, |r| r.levels().len()),
        Kind::Identified => snap.identified(REL).map_or(0, |r| r.levels().len()),
        Kind::Incidence | Kind::Hyper => snap
            .hyper(REL)
            .and_then(|r| r.role_levels(kind.roles()[0]).map(<[_]>::len))
            .unwrap_or(0),
    }
}

/// Stored entries (`adds` nnz) across every level and role.
pub fn nnz(snap: &Snapshot, kind: Kind) -> u64 {
    match kind {
        Kind::Structural => snap.structural(REL).map_or(0, |r| r.levels().iter().map(|l| l.adds_nnz()).sum()),
        Kind::Identified => snap.identified(REL).map_or(0, |r| r.levels().iter().map(|l| l.adds_nnz()).sum()),
        Kind::Incidence | Kind::Hyper => snap.hyper(REL).map_or(0, |r| {
            kind.roles()
                .iter()
                .filter_map(|role| r.role_levels(role))
                .map(|ls| ls.iter().map(|l| l.adds_nnz()).sum::<u64>())
                .sum()
        }),
    }
}

fn sum_levels<V: level::LevelValue>(levels: &[Arc<level::Level<V>>]) -> usize {
    levels.iter().map(|l| l.arena_bytes()).sum()
}

fn sum_transposes<V: level::LevelValue>(levels: &[Arc<level::Level<V>>]) -> usize {
    levels.iter().map(|l| l.transpose_bytes()).sum()
}

/// Force every level's D-08 transpose cache to be populated, by doing one reverse read.
///
/// This is the same path a real reverse-neighbour query takes (`levels_col` ->
/// `Level::transposed`), so the bytes it causes to be allocated are the bytes a workload
/// that reads backwards actually pays.
pub fn force_transposes(snap: &Snapshot, kind: Kind, probe: VertexId) -> Result<(), Box<dyn std::error::Error>> {
    let verts = snap.vertex_allocator();
    match kind {
        Kind::Structural => {
            if let Some(r) = snap.structural(REL) {
                r.neighbours_in(verts, probe)?;
            }
        }
        Kind::Identified => {
            if let Some(r) = snap.identified(REL) {
                // `PublishedIdentifiedRelation::neighbours_in` answers from the side tables,
                // so drive the level path directly to populate the same caches a matrix-side
                // reverse read would.
                for l in r.levels() {
                    l.transposed(snap.guard())?;
                }
            }
        }
        Kind::Incidence | Kind::Hyper => {
            if let Some(r) = snap.hyper(REL) {
                for role in kind.roles() {
                    for l in r.role_levels(role).unwrap_or(&[]) {
                        l.transposed(snap.guard())?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Bytes held by the two slot→gen vectors (`Vec<u32>` per D-05, plus the free-list stack).
pub fn slot_gen_bytes(snap: &Snapshot) -> usize {
    let v = snap.vertex_allocator();
    let e = snap.edge_allocator();
    v.gens().len() * 4 + v.free_list().len() * 8 + e.gens().len() * 4 + e.free_list().len() * 8
}

/// Convenience: a fresh database under `policy` holding `graph` in `kind`.
pub fn build_binary(policy: CompactionPolicy, kind: Kind, graph: &EdgeList, commits: usize) -> R<(Database, Vec<VertexId>)> {
    let db = Database::with_policy(policy);
    let ids = match kind {
        Kind::Structural => structural(&db, graph, commits)?,
        Kind::Identified => identified(&db, graph, commits)?,
        Kind::Incidence => incidence(&db, graph, commits)?,
        Kind::Hyper => unreachable!("Kind::Hyper needs a HyperList; call `hyper`"),
    };
    Ok((db, ids))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen;

    #[test]
    fn batches_partition_exactly() {
        assert_eq!(batches(10, 1), vec![0..10]);
        assert_eq!(batches(10, 3), vec![0..4, 4..8, 8..10]);
        assert_eq!(batches(2, 5), vec![0..1, 1..2]);
        let total: usize = batches(1000, 7).iter().map(|r| r.len()).sum();
        assert_eq!(total, 1000);
    }

    #[test]
    fn structural_stores_exactly_the_generated_edges() {
        let g = gen::erdos_renyi(200, 800, 1);
        let (db, ids) = build_binary(CompactionPolicy::EveryCommit, Kind::Structural, &g, 1).unwrap();
        let snap = db.read();
        assert_eq!(level_count(&snap, Kind::Structural), 1);
        assert_eq!(nnz(&snap, Kind::Structural), 800);
        let rel = snap.structural(REL).unwrap();
        let verts = snap.vertex_allocator();
        for &(s, t) in g.edges.iter().take(50) {
            assert!(rel.has_edge(verts, ids[s as usize], ids[t as usize]).unwrap());
        }
    }

    #[test]
    fn several_commits_produce_several_levels_under_a_non_merging_policy() {
        let g = gen::erdos_renyi(200, 800, 2);
        let policy = CompactionPolicy::size_tiered(1, 8);
        let (db, _) = build_binary(policy, Kind::Structural, &g, 5).unwrap();
        let snap = db.read();
        assert_eq!(level_count(&snap, Kind::Structural), 5);
        assert_eq!(nnz(&snap, Kind::Structural), 800);

        let (db1, _) = build_binary(CompactionPolicy::EveryCommit, Kind::Structural, &g, 5).unwrap();
        assert_eq!(level_count(&db1.read(), Kind::Structural), 1);
    }

    #[test]
    fn identified_and_incidence_store_the_same_graph() {
        let g = gen::erdos_renyi(200, 800, 3);
        let (db_i, _) = build_binary(CompactionPolicy::EveryCommit, Kind::Identified, &g, 1).unwrap();
        assert_eq!(nnz(&db_i.read(), Kind::Identified), 800);
        let (db_c, _) = build_binary(CompactionPolicy::EveryCommit, Kind::Incidence, &g, 1).unwrap();
        // Two memberships per binary edge, one per role.
        assert_eq!(nnz(&db_c.read(), Kind::Incidence), 1600);
    }

    #[test]
    fn hyper_stores_every_membership() {
        let h = gen::hypergraph(500, 200, gen::SizeDist::Fixed(4), 4);
        let db = Database::with_policy(CompactionPolicy::EveryCommit);
        hyper(&db, &h, 1).unwrap();
        assert_eq!(nnz(&db.read(), Kind::Hyper), h.memberships() as u64);
    }

    #[test]
    fn forcing_transposes_populates_the_cache_and_roughly_doubles_the_bytes() {
        let g = gen::erdos_renyi(200, 800, 5);
        let (db, ids) = build_binary(CompactionPolicy::EveryCommit, Kind::Structural, &g, 1).unwrap();
        let snap = db.read();
        assert_eq!(transpose_bytes(&snap, Kind::Structural), 0);
        force_transposes(&snap, Kind::Structural, ids[0]).unwrap();
        let levels = level_bytes(&snap, Kind::Structural);
        let tr = transpose_bytes(&snap, Kind::Structural);
        assert!(tr > 0, "no transpose was built");
        assert_eq!(tr, levels, "a square level's transpose should be byte-identical in size");
    }

    #[test]
    fn slot_gen_bytes_matches_the_documented_four_bytes_per_slot() {
        let g = gen::erdos_renyi(200, 800, 6);
        let (db, _) = build_binary(CompactionPolicy::EveryCommit, Kind::Structural, &g, 1).unwrap();
        let snap = db.read();
        assert_eq!(slot_gen_bytes(&snap), 200 * 4, "structural mints no EdgeIds");
    }
}
