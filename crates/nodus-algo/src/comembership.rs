//! Execution for the hyper-expand and co-membership operators (D-13'', `docs/design/
//! 04-query-and-operators.md` §3/§4), over a [`Snapshot`]'s [`PublishedHyperRelation`]s.
//!
//! Both operators are frontier generalisations of the same one-vertex definition the design
//! doc gives (`hyper_expand(v) = mxv(H_to, vxm(v, H_from))`, `co_members(v,T,r1,r2) =
//! mxv(H_{r2}, vxm(v, H_{r1}))`) to a *set* of vertices, exactly the same move
//! `nodus-core::traversal::reach`/`k_hop` already make for binary relations (union the
//! per-vertex expansion over the frontier -- see that module's doc comment, item 2, for why
//! that is a real equivalence for this structural semiring and not an approximation).
//!
//! The frontier form of both operators is implemented purely through
//! [`PublishedHyperRelation::incident`]/[`PublishedHyperRelation::members`] -- no new
//! GraphBLAS call site, matching this task's "compiles down to existing methods" instruction.
//! The guarded matrix form of co-membership is the one place this crate makes its own
//! `mxm`/`transpose` calls directly (mirroring `nodus-core::traversal::two_hop_via_mxm`'s
//! precedent of building a real `Matrix<bool>` from a published relation's public accessors
//! when the operation genuinely needs two-matrix algebra that no existing method exposes).
//! Those calls run under the database-wide guard's shared `read()` lock, taken through
//! [`Snapshot::guard`] -- the same discipline every other read path in the workspace follows.
//! They did not until §32: `role_matrix_owned` took the guard for itself and then returned,
//! leaving the `transpose`/`mxm`/`vxm` that followed unguarded. That was an inconsistency,
//! not a deliberate exception.

use std::collections::{HashMap, HashSet};

use graphblas::{ops, Context, Matrix, Vector};

use nodus_core::hyper_relation::PublishedHyperRelation;
use nodus_core::id::VertexId;
use nodus_core::snapshot::Snapshot;

use crate::error::{QueryError, Result};

fn lookup_hyper<'s>(snapshot: &'s Snapshot, hyper: &str) -> Result<&'s PublishedHyperRelation> {
    snapshot.hyper(hyper).ok_or_else(|| QueryError::UnknownHyperRelation(hyper.to_string()))
}

fn check_role(hyper_name: &str, hyper: &PublishedHyperRelation, role: &str) -> Result<()> {
    if hyper.roles().any(|r| r == role) {
        Ok(())
    } else {
        Err(QueryError::UnknownRole { hyper: hyper_name.to_string(), role: role.to_string() })
    }
}

/// `mxv(H_{T,to}, vxm(v, H_{T,from}))` for every `v` in `frontier`, unioned. Used by both
/// `.hyper_expand` and the frontier form of `.comembership` (they are the same algebraic
/// shape; see the module doc comment).
pub fn hyper_expand_set(
    snapshot: &Snapshot,
    hyper_name: &str,
    from_role: &str,
    to_role: &str,
    frontier: &HashSet<VertexId>,
) -> Result<HashSet<VertexId>> {
    let hyper = lookup_hyper(snapshot, hyper_name)?;
    check_role(hyper_name, hyper, from_role)?;
    check_role(hyper_name, hyper, to_role)?;
    let verts = snapshot.vertex_allocator();
    let edges = snapshot.edge_allocator();

    let mut incident_edges = HashSet::new();
    for &v in frontier {
        incident_edges.extend(hyper.incident(verts, edges, v, from_role)?);
    }
    let mut next = HashSet::new();
    for e in incident_edges {
        next.extend(hyper.members(verts, edges, e, to_role)?);
    }
    Ok(next)
}

/// The guarded matrix form of co-membership (D-13'' §4): `H_{r1} . H_{r2}ᵀ` (structural
/// `mxm`), refused if the estimated `Σ_e |e|_r1 * |e|_r2` exceeds `budget`. Computed for
/// every vertex in `frontier` at once (one shared `mxm`, one row-extraction `vxm` per
/// frontier vertex) rather than one `mxm` per vertex, since the matrix itself doesn't depend
/// on which vertex is asking.
pub fn comembership_matrix_set(
    snapshot: &Snapshot,
    hyper_name: &str,
    role_a: &str,
    role_b: &str,
    frontier: &HashSet<VertexId>,
    budget: u64,
) -> Result<HashSet<VertexId>> {
    let hyper = lookup_hyper(snapshot, hyper_name)?;
    check_role(hyper_name, hyper, role_a)?;
    check_role(hyper_name, hyper, role_b)?;
    let verts = snapshot.vertex_allocator();

    let ctx = Context::new();
    let guard = std::sync::Arc::clone(snapshot.guard());
    // Owned copies of each role matrix as it stands newest-wins across its levels (D-15'/
    // D-16' Stage 2: a role may hold several levels; `role_matrix_owned` merges them, or dups
    // the one level, under the shared guard). Read side only -- the copies are query operands.
    let matrix_a = hyper.role_matrix_owned(&ctx, role_a)?.expect("role checked above");
    let matrix_b = hyper.role_matrix_owned(&ctx, role_b)?.expect("role checked above");

    // Cardinality guard: Σ_e |e|_a * |e|_b, computed from each role matrix's per-column nnz
    // (the number of members playing that role in each hyperedge) via extract_tuples -- the
    // same tuple-extraction `two_hop_via_mxm` and `rebuild_role_dropping` already use, not a
    // new access pattern.
    let (_, cols_a, _) = matrix_a.extract_tuples()?;
    let (_, cols_b, _) = matrix_b.extract_tuples()?;
    let mut count_a: HashMap<u64, u64> = HashMap::new();
    for c in cols_a {
        *count_a.entry(c).or_insert(0) += 1;
    }
    let mut count_b: HashMap<u64, u64> = HashMap::new();
    for c in cols_b {
        *count_b.entry(c).or_insert(0) += 1;
    }
    let mut estimate: u128 = 0;
    for (edge, &na) in &count_a {
        if let Some(&nb) = count_b.get(edge) {
            estimate += u128::from(na) * u128::from(nb);
        }
    }
    if estimate > u128::from(budget) {
        return Err(QueryError::CardinalityGuardExceeded { estimate, budget });
    }

    let vertex_capacity = hyper.vertex_capacity();
    let edge_capacity = hyper.edge_capacity();

    let semiring = ops::Semiring::lor_land_bool(&ctx);
    let co_matrix = {
        let _read = guard.read().expect("database guard poisoned");
        let mut b_transposed = Matrix::<bool>::new(&ctx, edge_capacity, vertex_capacity)?;
        ops::transpose(&mut b_transposed, None, None, &matrix_b, None)?;
        b_transposed.wait()?;

        let mut co_matrix = Matrix::<bool>::new(&ctx, vertex_capacity, vertex_capacity)?;
        ops::mxm(&mut co_matrix, None, None, semiring, &matrix_a, &b_transposed, None)?;
        co_matrix.wait()?;
        co_matrix
    };

    let mut result = HashSet::new();
    for &v in frontier {
        let v_idx = verts.resolve(v)?.index();
        if v_idx >= vertex_capacity {
            continue;
        }
        // One bounded stretch per frontier vertex, exactly as `LiveView::with_guard` does:
        // the lock is released between vertices so a commit is never blocked for the whole
        // scan.
        let _read = guard.read().expect("database guard poisoned");
        let mut u = Vector::<bool>::new(&ctx, vertex_capacity)?;
        u.set_element(v_idx, true)?;
        u.wait()?;
        let mut w = Vector::<bool>::new(&ctx, vertex_capacity)?;
        ops::vxm(&mut w, None, None, semiring, &u, &co_matrix, None)?;
        w.wait()?;
        let (idx, _) = w.extract_tuples()?;
        result.extend(idx.into_iter().map(|i| verts.id_from_index(i)));
    }
    Ok(result)
}
