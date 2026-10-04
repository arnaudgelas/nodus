//! Traversal primitives (T-024): frontier expansion, masked BFS/k-hop, `Reach(S,R,min,max)`
//! (D-29'') and an `mxm`-chain composition operator, built on top of T-021's
//! [`crate::relation`] (`StructuralRelation`/`IdentifiedRelation`) without modifying it.
//!
//! ## Scope boundary and what that implies for this module's design
//!
//! Per this task's instructions, `crates/nodus-core/src/id.rs`, `relation.rs`, and
//! `hyper_relation.rs` were read but not touched. That has two concrete consequences worth
//! stating up front, since they shape every function below:
//!
//! 1. **Neither relation kind exposes its raw `A_R` matrix.** `StructuralRelation`/
//!    `IdentifiedRelation` (T-021) only expose vertex-at-a-time queries
//!    (`neighbours_out`/`neighbours_in`, both already `vxm`/`mxv`-based per T-021's own
//!    report) -- there is no `fn matrix(&self) -> &Matrix<bool>` to call `ops::mxm`/
//!    `ops::eWiseAdd` against directly. Frontier expansion and `Reach` below are therefore
//!    built by **calling those existing per-vertex methods once per frontier vertex and
//!    unioning the results** (`StructuralExpand`, below) rather than constructing a
//!    multi-hot `Vector<bool>` and calling `ops::vxm`/`ops::mxv` on a borrowed matrix that
//!    doesn't exist as a public value. This is "reuse the pattern, don't duplicate the FFI
//!    calls" taken literally: every GraphBLAS call this module's frontier-expansion/`Reach`
//!    path performs happens *inside* `relation.rs`'s already-tested `neighbours_out`/
//!    `neighbours_in`, not in a new `unsafe`/`ops::*` call site here.
//! 2. **The structural union of relations in `R` (D-29'') is computed at the *vector* level,
//!    not the matrix level.** The design doc's prose ("OR their structural patterns
//!    together first ... `eWiseAdd` over `A_R`-shaped BOOL matrices") describes a matrix
//!    union followed by one `vxm`; this module instead computes, per relation, the
//!    frontier's expansion (itself already a `vxm`/`mxv` call inside `relation.rs`) and
//!    takes the **set union** (`HashSet` union, semantically `eWiseAdd`'s `LOR` monoid) of
//!    the resulting frontier vectors. These are equivalent for the boolean/`LOR_LAND_BOOL`
//!    semiring this design uses throughout: `u' * (A1 ∨ A2) = (u' * A1) ∨ (u' * A2)` because
//!    boolean AND distributes over boolean OR, so summing (OR-ing) the per-relation
//!    expansions is the same set as expanding against a pre-unioned matrix. Flagged here as
//!    a real, deliberate implementation choice forced by (1), not an oversight -- if a
//!    future task adds a public `A_R` accessor to `relation.rs`, the matrix-level union the
//!    design doc describes becomes possible too, and would only be a performance change
//!    (fewer, larger `vxm` calls instead of many small ones), not a semantic one.
//!
//! Item 4's `mxm`-chain requirement (`A_R.mxm(A_R)`, a genuine two-matrix `mxm` composition,
//! not just chained `vxm`s) has no such vector-level equivalent -- an actual `Matrix<bool>`
//! is unavoidable. [`two_hop_via_mxm`] builds one honestly: a **domain-induced structural
//! copy** of a [`StructuralRelation`]'s pattern (restricted to a caller-supplied vertex
//! domain, built via repeated calls to the same public `neighbours_out` used everywhere
//! else in this module), then calls `graphblas::ops::mxm` on that copy directly. This is a
//! real, self-contained `Matrix<bool>` this module owns -- not a live view into the
//! relation's own storage -- documented as a limitation in
//! `docs/V0-SCAFFOLD-STATUS.md`'s new section: two hops via `mxm` on the live matrix itself
//! would need `relation.rs` to grow a raw accessor, which is out of this task's scope.
//!
//! ## The "type rule" (D-06) -- enforcement mechanism
//!
//! Every public function in this module accepts only `&StructuralRelation`/
//! `&IdentifiedRelation` (or `&dyn StructuralExpand`, implemented solely by those two types)
//! -- never a `Matrix<T>`, never a caller-supplied `Semiring`/`BinaryOp`. Internally, the one
//! semiring this module ever names is `graphblas::ops::Semiring::lor_land_bool` (structural
//! AND/OR over `BOOL`), used exactly once, in [`two_hop_via_mxm`]. There is no function here
//! that takes a generic `TAB: GraphBlasType` element type or a caller-chosen semiring/monoid
//! -- the only way to reach GraphBLAS through this module is through the fixed, structural
//! path each function hardcodes. This is enforced by the module's own API surface (no
//! generic escape hatch exists to *not* enforce it), not by a runtime check.

use std::collections::{HashMap, HashSet};
use std::fmt;

use graphblas::{ops, Context, GraphBlasError, Matrix};

use crate::id::{VertexId, VertexSlotAllocator};
use crate::relation::{
    IdentifiedRelation, PublishedIdentifiedRelation, PublishedStructuralRelation, RelationError, StructuralRelation,
};

/// Errors from traversal operations: either a relation query failed (typically a stale
/// vertex id) or the one real GraphBLAS call this module makes ([`two_hop_via_mxm`]) failed.
#[derive(Debug)]
pub enum TraversalError {
    /// A relation query failed (see [`RelationError`], usually a stale `VertexId`).
    Relation(RelationError),
    /// The underlying GraphBLAS call in [`two_hop_via_mxm`] failed.
    GraphBlas(GraphBlasError),
}

impl fmt::Display for TraversalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TraversalError::Relation(e) => write!(f, "relation error: {e}"),
            TraversalError::GraphBlas(e) => write!(f, "GraphBLAS error: {e}"),
        }
    }
}

impl std::error::Error for TraversalError {}

impl From<RelationError> for TraversalError {
    fn from(e: RelationError) -> Self {
        TraversalError::Relation(e)
    }
}

impl From<GraphBlasError> for TraversalError {
    fn from(e: GraphBlasError) -> Self {
        TraversalError::GraphBlas(e)
    }
}

/// Convenience alias for a `Result` with [`TraversalError`] as the error type.
pub type Result<T> = std::result::Result<T, TraversalError>;

/// Which direction a frontier expands over a relation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Follow edges forward (`s -> t`): expand via each relation's `neighbours_out`.
    Forward,
    /// Follow edges backward (`t -> s`): expand via each relation's `neighbours_in`.
    Reverse,
}

/// The upper bound on walk length for [`reach`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaxHops {
    /// A finite bound: exactly `max` iterations of masked-OR expansion (D-29'', bounded
    /// case). Cycles are legal within this bound (WALK semantics) -- the frontier is *not*
    /// masked against previously-visited vertices between iterations, only the final
    /// endpoint set is deduplicated (a `HashSet`, per [`reach`]'s doc comment).
    Bounded(usize),
    /// No finite bound: exactly `min` WALK steps, then a visited-mask closure that
    /// terminates in at most `|V|` additional iterations.
    Unbounded,
}

/// A single relation type this module can expand a frontier over, using only that
/// relation's own public, already-structural-semiring query methods -- see the module doc
/// comment's "type rule" section for why this trait is the *entire* enforcement mechanism:
/// nothing implements it except the two D-06 relation kinds, and both implementations only
/// ever call into `relation.rs`'s existing `neighbours_out`/`neighbours_in`.
pub trait StructuralExpand {
    /// Vertices reachable from any vertex in `frontier` by one outgoing edge (structural
    /// union across `frontier`, i.e. this relation's contribution to one `Reach`/k-hop
    /// iteration).
    fn expand_out(&self, verts: &VertexSlotAllocator, frontier: &HashSet<VertexId>) -> Result<HashSet<VertexId>>;

    /// Vertices with an outgoing edge to any vertex in `frontier` (the reverse-direction
    /// equivalent of [`Self::expand_out`]).
    fn expand_in(&self, verts: &VertexSlotAllocator, frontier: &HashSet<VertexId>) -> Result<HashSet<VertexId>>;
}

impl StructuralExpand for StructuralRelation {
    fn expand_out(&self, verts: &VertexSlotAllocator, frontier: &HashSet<VertexId>) -> Result<HashSet<VertexId>> {
        let mut out = HashSet::new();
        for &v in frontier {
            out.extend(self.neighbours_out(verts, v)?);
        }
        Ok(out)
    }

    fn expand_in(&self, verts: &VertexSlotAllocator, frontier: &HashSet<VertexId>) -> Result<HashSet<VertexId>> {
        let mut out = HashSet::new();
        for &v in frontier {
            out.extend(self.neighbours_in(verts, v)?);
        }
        Ok(out)
    }
}

impl StructuralExpand for IdentifiedRelation {
    fn expand_out(&self, verts: &VertexSlotAllocator, frontier: &HashSet<VertexId>) -> Result<HashSet<VertexId>> {
        let mut out = HashSet::new();
        for &v in frontier {
            out.extend(self.neighbours_out(verts, v)?);
        }
        Ok(out)
    }

    fn expand_in(&self, verts: &VertexSlotAllocator, frontier: &HashSet<VertexId>) -> Result<HashSet<VertexId>> {
        let mut out = HashSet::new();
        for &v in frontier {
            out.extend(self.neighbours_in(verts, v)?);
        }
        Ok(out)
    }
}

/// D-27/T-090 addition: the query builder in `nodus-algo` runs `Reach`/`k_hop` over an
/// **immutable, published** `Snapshot` (`crate::snapshot::Snapshot`), never over a mutable
/// working relation -- that is the entire point of "a query builder over an existing
/// immutable/published snapshot" (see this task's scope note). [`StructuralExpand`] was only
/// implemented for the two mutable relation kinds above; these two impls extend the same
/// trait, calling the exact same public `neighbours_out`/`neighbours_in` methods
/// `PublishedStructuralRelation`/`PublishedIdentifiedRelation` (T-034) already expose, with no
/// new GraphBLAS call site and no change to any existing method. Purely additive.
impl StructuralExpand for PublishedStructuralRelation {
    fn expand_out(&self, verts: &VertexSlotAllocator, frontier: &HashSet<VertexId>) -> Result<HashSet<VertexId>> {
        let mut out = HashSet::new();
        for &v in frontier {
            out.extend(self.neighbours_out(verts, v)?);
        }
        Ok(out)
    }

    fn expand_in(&self, verts: &VertexSlotAllocator, frontier: &HashSet<VertexId>) -> Result<HashSet<VertexId>> {
        let mut out = HashSet::new();
        for &v in frontier {
            out.extend(self.neighbours_in(verts, v)?);
        }
        Ok(out)
    }
}

impl StructuralExpand for PublishedIdentifiedRelation {
    fn expand_out(&self, verts: &VertexSlotAllocator, frontier: &HashSet<VertexId>) -> Result<HashSet<VertexId>> {
        let mut out = HashSet::new();
        for &v in frontier {
            out.extend(self.neighbours_out(verts, v)?);
        }
        Ok(out)
    }

    fn expand_in(&self, verts: &VertexSlotAllocator, frontier: &HashSet<VertexId>) -> Result<HashSet<VertexId>> {
        let mut out = HashSet::new();
        for &v in frontier {
            out.extend(self.neighbours_in(verts, v)?);
        }
        Ok(out)
    }
}

/// One hop of frontier expansion (task item #1): the vertices reachable from `frontier` by
/// one edge of `relation`, in `dir`.
pub fn expand_frontier<R: StructuralExpand + ?Sized>(
    relation: &R,
    verts: &VertexSlotAllocator,
    frontier: &HashSet<VertexId>,
    dir: Direction,
) -> Result<HashSet<VertexId>> {
    match dir {
        Direction::Forward => relation.expand_out(verts, frontier),
        Direction::Reverse => relation.expand_in(verts, frontier),
    }
}

/// Masked BFS / k-hop (task item #2): the vertices reachable from `start` within exactly
/// `k` hops of `relation`, in `dir`, **excluding `start` itself** -- each iteration masks
/// out already-visited vertices before expanding again, so a cycle back into `start` or an
/// earlier frontier does not cause revisiting or non-termination. Terminates early
/// (before `k` iterations) once the frontier is exhausted.
pub fn k_hop<R: StructuralExpand + ?Sized>(
    relation: &R,
    verts: &VertexSlotAllocator,
    start: &[VertexId],
    k: usize,
    dir: Direction,
) -> Result<HashSet<VertexId>> {
    let start_set: HashSet<VertexId> = start.iter().copied().collect();
    let mut visited: HashSet<VertexId> = start_set.clone();
    let mut frontier: HashSet<VertexId> = start_set.clone();

    for _ in 0..k {
        let expanded = expand_frontier(relation, verts, &frontier, dir)?;
        // Mask out already-visited vertices (D-29''/task item #2's termination mechanism).
        let next: HashSet<VertexId> = expanded.difference(&visited).copied().collect();
        if next.is_empty() {
            break;
        }
        visited.extend(next.iter().copied());
        frontier = next;
    }

    // Exclude the seeds themselves: k_hop answers "reached by 1..=k hops", not "the set
    // including where we started".
    visited.retain(|v| !start_set.contains(v));
    Ok(visited)
}

/// `Reach(S, R, min, max)` per D-29'' (`docs/design/04-query-and-operators.md` §3).
///
/// - `relations` is `R`: the frontier moves over their structural union each iteration (see
///   the module doc comment for why that union is computed at the vector, not matrix,
///   level).
/// - `sources` is `S`.
/// - Endpoints are accumulated only for walk length `ℓ >= min` (a length-0 walk from a
///   source to itself is included when `min == 0`).
/// - [`MaxHops::Bounded`]: exactly `max` iterations, WALK semantics -- cycles are legal and
///   the frontier is *not* masked against earlier iterations (a vertex first reached at
///   `ℓ=1` can legitimately reappear in the `ℓ=3` frontier via a cycle); the returned
///   `HashSet` still reports it only once, since accumulation is a set union across
///   qualifying `ℓ`, not a list.
/// - [`MaxHops::Unbounded`]: exact WALK semantics with a finite closure. First compute
///   the frontier at exactly `min` steps without masking earlier visits; then take its
///   visited-mask closure. Every qualifying walk has a prefix of length `min`, so this
///   includes exactly the endpoints of walks of length at least `min`. The closure
///   terminates after at most `|V|` further iterations, even when cycles are present.
pub fn reach(
    relations: &[&dyn StructuralExpand],
    verts: &VertexSlotAllocator,
    sources: &[VertexId],
    min: usize,
    max: MaxHops,
    dir: Direction,
) -> Result<HashSet<VertexId>> {
    let mut results: HashSet<VertexId> = HashSet::new();
    if min == 0 {
        results.extend(sources.iter().copied());
    }

    match max {
        MaxHops::Bounded(max_len) => {
            let mut current: HashSet<VertexId> = sources.iter().copied().collect();
            for step in 1..=max_len {
                let next = expand_union(relations, verts, &current, dir)?;
                if step >= min {
                    results.extend(next.iter().copied());
                }
                if next.is_empty() {
                    break;
                }
                current = next;
            }
        }
        MaxHops::Unbounded => {
            let mut current: HashSet<VertexId> = sources.iter().copied().collect();
            for _ in 0..min {
                current = expand_union(relations, verts, &current, dir)?;
                if current.is_empty() {
                    return Ok(results);
                }
            }
            results.extend(current.iter().copied());
            let mut visited = current.clone();
            loop {
                let mut next = expand_union(relations, verts, &current, dir)?;
                next.retain(|v| !visited.contains(v));
                if next.is_empty() {
                    break;
                }
                results.extend(next.iter().copied());
                visited.extend(next.iter().copied());
                current = next;
            }
        }
    }

    Ok(results)
}

/// One masked-OR iteration (D-29''): the structural union, over every relation in
/// `relations`, of that relation's expansion of `frontier` in `dir`.
fn expand_union(
    relations: &[&dyn StructuralExpand],
    verts: &VertexSlotAllocator,
    frontier: &HashSet<VertexId>,
    dir: Direction,
) -> Result<HashSet<VertexId>> {
    let mut next = HashSet::new();
    for relation in relations {
        next.extend(expand_frontier(*relation, verts, frontier, dir)?);
    }
    Ok(next)
}

/// Task item #4: a genuine two-matrix `mxm` composition ("friends of friends"), not chained
/// `vxm` calls -- `A_R.mxm(A_R)` over `LOR_LAND_BOOL` (the same structural semiring
/// `relation.rs`'s own `neighbours_out`/`neighbours_in` already use).
///
/// `domain` is the vertex set the composition is computed over: since `StructuralRelation`
/// exposes no raw `A_R` accessor (see the module doc comment), this builds a fresh,
/// domain-induced `Matrix<bool>` copy of `relation`'s structural pattern restricted to
/// `domain x domain` (via repeated `neighbours_out` calls, deduplicating `domain` first),
/// then calls `graphblas::ops::mxm` on that copy directly. The result is exact for walks
/// whose intermediate vertex is also in `domain`; a vertex not in `domain` is invisible to
/// this composition even if it would otherwise provide a 2-hop path -- callers wanting an
/// exhaustive 2-hop closure should pass the full live vertex domain.
pub fn two_hop_via_mxm(
    relation: &StructuralRelation,
    verts: &VertexSlotAllocator,
    domain: &[VertexId],
) -> Result<HashMap<VertexId, Vec<VertexId>>> {
    let ctx = Context::new();

    let mut index_of: HashMap<VertexId, usize> = HashMap::new();
    let mut ordered: Vec<VertexId> = Vec::new();
    for &v in domain {
        index_of.entry(v).or_insert_with(|| {
            ordered.push(v);
            ordered.len() - 1
        });
    }
    let dim = (ordered.len() as u64).max(1);

    let mut a = Matrix::<bool>::new(&ctx, dim, dim)?;
    for (&v, &i) in &index_of {
        for w in relation.neighbours_out(verts, v)? {
            if let Some(&j) = index_of.get(&w) {
                a.set_element(i as u64, j as u64, true)?;
            }
        }
    }
    a.wait()?;

    let mut c = Matrix::<bool>::new(&ctx, dim, dim)?;
    let semiring = ops::Semiring::lor_land_bool(&ctx);
    ops::mxm(&mut c, None, None, semiring, &a, &a, None)?;
    c.wait()?;

    let (rows, cols, _) = c.extract_tuples()?;
    let mut result: HashMap<VertexId, Vec<VertexId>> = HashMap::new();
    for (r, col) in rows.into_iter().zip(cols) {
        result
            .entry(ordered[r as usize])
            .or_default()
            .push(ordered[col as usize]);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{EdgeSlotAllocator, VertexSlotAllocator};

    /// Numerical-Recipes LCG, matching `id.rs`/`relation.rs`'s style: fixed seed, no
    /// external randomness crate.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0
        }
        fn next_below(&mut self, bound: usize) -> usize {
            (self.next() % bound as u64) as usize
        }
    }

    fn alloc_vertices(n: usize) -> (VertexSlotAllocator, Vec<VertexId>) {
        let mut alloc = VertexSlotAllocator::new();
        let ids = (0..n).map(|_| alloc.allocate_id()).collect();
        (alloc, ids)
    }

    // ---- independent oracle: adjacency built with plain HashMap/HashSet ----

    fn oracle_reach(
        adj: &HashMap<VertexId, HashSet<VertexId>>,
        sources: &[VertexId],
        min: usize,
        max: Option<usize>,
    ) -> HashSet<VertexId> {
        let mut results: HashSet<VertexId> = HashSet::new();
        if min == 0 {
            results.extend(sources.iter().copied());
        }
        match max {
            Some(max_len) => {
                let mut current: HashSet<VertexId> = sources.iter().copied().collect();
                for step in 1..=max_len {
                    let mut next = HashSet::new();
                    for v in &current {
                        if let Some(ns) = adj.get(v) {
                            next.extend(ns.iter().copied());
                        }
                    }
                    if step >= min {
                        results.extend(next.iter().copied());
                    }
                    if next.is_empty() {
                        break;
                    }
                    current = next;
                }
            }
            None => {
                // Independent finite WALK oracle: any suffix after the first `min`
                // hops can be shortened to a simple path of at most |V|-1 edges.
                let vertices: HashSet<_> = adj
                    .keys()
                    .copied()
                    .chain(adj.values().flat_map(|ns| ns.iter().copied()))
                    .chain(sources.iter().copied())
                    .collect();
                return oracle_reach(adj, sources, min, Some(min + vertices.len()));
            }
        }
        results
    }

    fn oracle_k_hop(adj: &HashMap<VertexId, HashSet<VertexId>>, start: &[VertexId], k: usize) -> HashSet<VertexId> {
        // k_hop == Reach(start, {R}, min=1, max=Bounded(k)) with per-step masking; reuse
        // oracle_reach's bounded arm's shape but mask like the real k_hop does, to exercise
        // the masked-BFS termination property distinctly from Reach's WALK semantics.
        let start_set: HashSet<VertexId> = start.iter().copied().collect();
        let mut visited = start_set.clone();
        let mut frontier = start_set.clone();
        for _ in 0..k {
            let mut next = HashSet::new();
            for v in &frontier {
                if let Some(ns) = adj.get(v) {
                    next.extend(ns.iter().copied());
                }
            }
            next.retain(|v| !visited.contains(v));
            if next.is_empty() {
                break;
            }
            visited.extend(next.iter().copied());
            frontier = next;
        }
        visited.retain(|v| !start_set.contains(v));
        visited
    }

    // ---- basic building blocks ----

    #[test]
    fn expand_frontier_forward_matches_neighbours_out_union() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(4);
        let mut rel = StructuralRelation::new(&ctx).unwrap();
        rel.add_edge(&verts, ids[0], ids[1]).unwrap();
        rel.add_edge(&verts, ids[0], ids[2]).unwrap();
        rel.add_edge(&verts, ids[1], ids[3]).unwrap();

        let frontier: HashSet<VertexId> = [ids[0], ids[1]].into_iter().collect();
        let out = expand_frontier(&rel, &verts, &frontier, Direction::Forward).unwrap();
        let expected: HashSet<VertexId> = [ids[1], ids[2], ids[3]].into_iter().collect();
        assert_eq!(out, expected);
    }

    #[test]
    fn k_hop_excludes_seeds_and_masks_revisits() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(4);
        let mut rel = StructuralRelation::new(&ctx).unwrap();
        // Cycle: 0 -> 1 -> 2 -> 0, plus 2 -> 3.
        rel.add_edge(&verts, ids[0], ids[1]).unwrap();
        rel.add_edge(&verts, ids[1], ids[2]).unwrap();
        rel.add_edge(&verts, ids[2], ids[0]).unwrap();
        rel.add_edge(&verts, ids[2], ids[3]).unwrap();

        let reached = k_hop(&rel, &verts, &[ids[0]], 5, Direction::Forward).unwrap();
        // Despite the cycle and k=5 (> graph diameter), masking must terminate and must not
        // include the seed itself.
        let expected: HashSet<VertexId> = [ids[1], ids[2], ids[3]].into_iter().collect();
        assert_eq!(reached, expected);
    }

    #[test]
    fn reach_dedup_per_endpoint_two_different_length_walks() {
        // a -> b directly (length 1), and a -> c -> d -> b (length 3): b is reachable at two
        // different walk lengths. Reach(min=1, max=Bounded(3)) must report b exactly once.
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(4);
        let (a, b, c, d) = (ids[0], ids[1], ids[2], ids[3]);
        let mut rel = StructuralRelation::new(&ctx).unwrap();
        rel.add_edge(&verts, a, b).unwrap();
        rel.add_edge(&verts, a, c).unwrap();
        rel.add_edge(&verts, c, d).unwrap();
        rel.add_edge(&verts, d, b).unwrap();

        let relations: [&dyn StructuralExpand; 1] = [&rel];
        let result = reach(&relations, &verts, &[a], 1, MaxHops::Bounded(3), Direction::Forward).unwrap();

        // b is reachable via a length-1 walk AND a length-3 walk -- must appear once.
        assert!(result.contains(&b));
        assert_eq!(result, [b, c, d].into_iter().collect::<HashSet<_>>());
        // A HashSet cannot structurally hold b twice; this also cross-checks membership
        // count via the length directly (the only way b could appear "twice" is as two
        // separate entries, which the type itself forbids).
        assert_eq!(result.iter().filter(|&&v| v == b).count(), 1);
    }

    #[test]
    fn reach_min_zero_includes_source_at_length_zero() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(2);
        let mut rel = StructuralRelation::new(&ctx).unwrap();
        rel.add_edge(&verts, ids[0], ids[1]).unwrap();
        let relations: [&dyn StructuralExpand; 1] = [&rel];

        let result = reach(&relations, &verts, &[ids[0]], 0, MaxHops::Bounded(1), Direction::Forward).unwrap();
        assert!(result.contains(&ids[0]), "length-0 walk to self included when min=0");
        assert!(result.contains(&ids[1]));
    }

    #[test]
    fn reach_multi_relation_union() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(3);
        let mut r1 = StructuralRelation::new(&ctx).unwrap();
        let mut r2 = StructuralRelation::new(&ctx).unwrap();
        r1.add_edge(&verts, ids[0], ids[1]).unwrap();
        r2.add_edge(&verts, ids[0], ids[2]).unwrap();

        let relations: [&dyn StructuralExpand; 2] = [&r1, &r2];
        let result = reach(&relations, &verts, &[ids[0]], 1, MaxHops::Bounded(1), Direction::Forward).unwrap();
        assert_eq!(result, [ids[1], ids[2]].into_iter().collect::<HashSet<_>>());
    }

    #[test]
    fn two_hop_via_mxm_composes_two_edges() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(4);
        let mut rel = StructuralRelation::new(&ctx).unwrap();
        rel.add_edge(&verts, ids[0], ids[1]).unwrap();
        rel.add_edge(&verts, ids[1], ids[2]).unwrap();
        rel.add_edge(&verts, ids[2], ids[3]).unwrap();

        let result = two_hop_via_mxm(&rel, &verts, &ids).unwrap();
        // 0 ->1 ->2 : two-hop 0 -> 2. 1 -> 2 -> 3 : two-hop 1 -> 3.
        let mut zero_hops = result.get(&ids[0]).cloned().unwrap_or_default();
        zero_hops.sort();
        assert_eq!(zero_hops, vec![ids[2]]);
        let mut one_hops = result.get(&ids[1]).cloned().unwrap_or_default();
        one_hops.sort();
        assert_eq!(one_hops, vec![ids[3]]);
        assert!(!result.contains_key(&ids[2]), "2 -> 3 -> (nothing): no 2-hop from 2");
    }

    #[test]
    fn two_hop_via_mxm_restricted_domain_hides_paths_through_excluded_vertices() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(3);
        let mut rel = StructuralRelation::new(&ctx).unwrap();
        rel.add_edge(&verts, ids[0], ids[1]).unwrap();
        rel.add_edge(&verts, ids[1], ids[2]).unwrap();

        // Domain excludes the intermediate vertex (ids[1]) -- the 2-hop path is invisible.
        let domain = [ids[0], ids[2]];
        let result = two_hop_via_mxm(&rel, &verts, &domain).unwrap();
        assert!(!result.contains_key(&ids[0]));
    }

    // ---- oracle differential tests: >= 50 seeds, independent HashMap/HashSet reference ----

    const ORACLE_SEEDS: u64 = 60;
    const ORACLE_VERTICES: usize = 10;
    const ORACLE_EDGE_OPS: usize = 25;

    fn build_random_graph(seed: u64) -> (Context, VertexSlotAllocator, Vec<VertexId>, StructuralRelation, HashMap<VertexId, HashSet<VertexId>>) {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(ORACLE_VERTICES);
        let mut rel = StructuralRelation::new(&ctx).unwrap();
        let mut adj: HashMap<VertexId, HashSet<VertexId>> = HashMap::new();
        let mut rng = Lcg(0xB0A7_0000_0000_0001u64.wrapping_add(seed));

        for _ in 0..ORACLE_EDGE_OPS {
            let s = ids[rng.next_below(ORACLE_VERTICES)];
            let t = ids[rng.next_below(ORACLE_VERTICES)];
            rel.add_edge(&verts, s, t).unwrap();
            adj.entry(s).or_default().insert(t);
        }
        (ctx, verts, ids, rel, adj)
    }

    #[test]
    fn oracle_k_hop_matches_reference_across_60_seeds() {
        for seed in 0..ORACLE_SEEDS {
            let (_ctx, verts, ids, rel, adj) = build_random_graph(seed);
            let mut rng = Lcg(0xF00D_0000_0000_0001u64.wrapping_add(seed));
            let source = ids[rng.next_below(ORACLE_VERTICES)];
            for k in 1..=4usize {
                let actual = k_hop(&rel, &verts, &[source], k, Direction::Forward).unwrap();
                let expected = oracle_k_hop(&adj, &[source], k);
                assert_eq!(actual, expected, "seed {seed}, k={k}: k_hop disagreement");
            }
        }
    }

    #[test]
    fn oracle_reach_bounded_matches_reference_across_60_seeds() {
        for seed in 0..ORACLE_SEEDS {
            let (_ctx, verts, ids, rel, adj) = build_random_graph(seed);
            let mut rng = Lcg(0xCAFE_0000_0000_0001u64.wrapping_add(seed));
            let source = ids[rng.next_below(ORACLE_VERTICES)];
            let relations: [&dyn StructuralExpand; 1] = [&rel];
            for (min, max) in [(0usize, 1usize), (1, 3), (2, 5), (0, 6)] {
                let actual = reach(&relations, &verts, &[source], min, MaxHops::Bounded(max), Direction::Forward).unwrap();
                let expected = oracle_reach(&adj, &[source], min, Some(max));
                assert_eq!(actual, expected, "seed {seed}, min={min}, max={max}: bounded reach disagreement");
            }
        }
    }

    #[test]
    fn unbounded_reach_preserves_walks_past_minimum() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(9);
        let mut rel = StructuralRelation::new(&ctx).unwrap();
        // Self-loop, two-cycle, and a DAG with both short and long walks to 4.
        for (s, t) in [(0, 0), (1, 2), (2, 1), (3, 4), (3, 5), (5, 6), (6, 4), (4, 7)] {
            rel.add_edge(&verts, ids[s], ids[t]).unwrap();
        }
        let relations: [&dyn StructuralExpand; 1] = [&rel];
        let cases: &[(usize, usize, &[usize])] = &[
            (0, 0, &[0]), (0, 1, &[0]), (0, 257, &[0]),
            (1, 0, &[1, 2]), (1, 1, &[1, 2]), (1, 9, &[1, 2]),
            (3, 0, &[3, 4, 5, 6, 7]), (3, 2, &[4, 6, 7]),
            (3, 3, &[4, 7]), (3, 4, &[7]), (3, 5, &[]),
            (8, 0, &[8]), (8, 1, &[]),
        ];
        for &(source, min, expected) in cases {
            let actual = reach(&relations, &verts, &[ids[source]], min, MaxHops::Unbounded, Direction::Forward).unwrap();
            let expected: HashSet<_> = expected.iter().map(|&i| ids[i]).collect();
            assert_eq!(actual, expected, "source={source}, min={min}");
        }
        let actual = reach(&relations, &verts, &[ids[0], ids[3]], 4, MaxHops::Unbounded, Direction::Forward).unwrap();
        assert_eq!(actual, HashSet::from([ids[0], ids[7]]));
    }

    #[test]
    fn oracle_reach_unbounded_matches_reference_across_60_seeds() {
        for seed in 0..ORACLE_SEEDS {
            let (_ctx, verts, ids, rel, adj) = build_random_graph(seed);
            let mut rng = Lcg(0x1DEA_0000_0000_0001u64.wrapping_add(seed));
            let source = ids[rng.next_below(ORACLE_VERTICES)];
            let relations: [&dyn StructuralExpand; 1] = [&rel];
            for min in [0usize, 1, 2, 12] {
                let actual = reach(&relations, &verts, &[source], min, MaxHops::Unbounded, Direction::Forward).unwrap();
                let expected = oracle_reach(&adj, &[source], min, None);
                assert_eq!(actual, expected, "seed {seed}, min={min}: unbounded reach disagreement");
            }
        }
    }

    #[test]
    fn oracle_reach_multi_relation_union_matches_reference_across_50_seeds() {
        for seed in 0..50u64 {
            let (ctx, verts, ids, rel1, adj1) = build_random_graph(seed);
            // A second, independently-seeded relation over the same vertex pool.
            let mut rel2 = StructuralRelation::new(&ctx).unwrap();
            let mut adj2: HashMap<VertexId, HashSet<VertexId>> = HashMap::new();
            let mut rng = Lcg(0xB0B0_0000_0000_0001u64.wrapping_add(seed));
            for _ in 0..ORACLE_EDGE_OPS {
                let s = ids[rng.next_below(ORACLE_VERTICES)];
                let t = ids[rng.next_below(ORACLE_VERTICES)];
                rel2.add_edge(&verts, s, t).unwrap();
                adj2.entry(s).or_default().insert(t);
            }

            let mut union_adj: HashMap<VertexId, HashSet<VertexId>> = adj1.clone();
            for (s, ts) in &adj2 {
                union_adj.entry(*s).or_default().extend(ts.iter().copied());
            }

            let mut rng2 = Lcg(0x5A1D_0000_0000_0001u64.wrapping_add(seed));
            let source = ids[rng2.next_below(ORACLE_VERTICES)];
            let relations: [&dyn StructuralExpand; 2] = [&rel1, &rel2];

            let actual = reach(&relations, &verts, &[source], 1, MaxHops::Bounded(3), Direction::Forward).unwrap();
            let expected = oracle_reach(&union_adj, &[source], 1, Some(3));
            assert_eq!(actual, expected, "seed {seed}: multi-relation union reach disagreement");
        }
    }

    #[test]
    fn oracle_identified_relation_expand_matches_reference() {
        // IdentifiedRelation implements StructuralExpand via its side tables (no matrix
        // involved at all, per T-021's own report) -- exercise it too, not just Structural.
        for seed in 0..50u64 {
            let ctx = Context::new();
            let (verts, ids) = alloc_vertices(ORACLE_VERTICES);
            let mut edges = EdgeSlotAllocator::new();
            let mut rel = IdentifiedRelation::new(&ctx).unwrap();
            let mut adj: HashMap<VertexId, HashSet<VertexId>> = HashMap::new();
            let mut rng = Lcg(0xED9E_0000_0000_0001u64.wrapping_add(seed));

            for _ in 0..ORACLE_EDGE_OPS {
                let s = ids[rng.next_below(ORACLE_VERTICES)];
                let t = ids[rng.next_below(ORACLE_VERTICES)];
                rel.add_edge(&verts, &mut edges, s, t).unwrap();
                adj.entry(s).or_default().insert(t);
            }

            let mut rng2 = Lcg(0x9E7E_0000_0000_0001u64.wrapping_add(seed));
            let source = ids[rng2.next_below(ORACLE_VERTICES)];
            let relations: [&dyn StructuralExpand; 1] = [&rel];
            let actual = reach(&relations, &verts, &[source], 1, MaxHops::Bounded(3), Direction::Forward).unwrap();
            let expected = oracle_reach(&adj, &[source], 1, Some(3));
            assert_eq!(actual, expected, "seed {seed}: IdentifiedRelation reach disagreement");
        }
    }
}
