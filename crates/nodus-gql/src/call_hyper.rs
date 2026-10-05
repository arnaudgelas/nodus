//! The hypergraph kernels behind `CALL`: hyperdegree, hyperedge size, s-components (vertex
//! side and hyperedge side, the latter being the connected components of the s-line graph) and
//! 2-section clustering, over the facade's [`nodus::LiveView`] of a hyper-relation incidence.
//!
//! ```text
//! CALL hyperdegree(meeting)                       -- (vertex, hyperdegree)
//! CALL hyperedge_size(meeting)                    -- (hyperedge, size)
//! CALL hyperdegree_summary(meeting)               -- vertex and hyperedge distribution summary
//! CALL s_components(meeting, 2, vertices)         -- (vertex, component)
//! CALL s_components(meeting, 2, hyperedges)       -- (hyperedge, component): s-line graph
//! CALL hyper_clustering(meeting)                  -- (vertex, coefficient)
//! CALL hyper_clustering_mean(meeting)             -- the mean over eligible vertices
//! ```
//!
//! Every form takes the hyper-relation first, then its kernel arguments, then optionally role
//! names (bare or quoted) selecting which roles' incidence forms the view (default: every role
//! of the hyper-relation, in declaration order). `s_components`, `hyper_clustering` and
//! `hyper_clustering_mean` also accept one integer literal after their fixed arguments, the
//! cardinality budget (default [`nodus::analytics::DEFAULT_BUDGET`]); a refusal is the
//! engine's guard error, not a silent truncation. Hyper kernels take no `MATCH` seed.

use nodus::analytics::DEFAULT_BUDGET;
use nodus::{SComponents, Side, Snapshot, Value};

use crate::ast::{CallArg, Literal};
use crate::binder::{bind_err, Cell, Output};
use crate::error::Result;

/// Which hypergraph kernel, with its validated arguments.
#[derive(Debug, Clone)]
pub(crate) enum HyperKind {
    Degree,
    EdgeSize,
    DegreeSummary,
    SComponents { s: u64, side: Side, budget: u64 },
    Clustering { budget: u64 },
    ClusteringMean { budget: u64 },
}

/// A bound hypergraph kernel call.
#[derive(Debug, Clone)]
pub(crate) struct HyperCall {
    kind: HyperKind,
    /// Explicit roles; empty means every role of the hyper-relation.
    roles: Vec<String>,
}

/// Whether `name` is one of the hypergraph kernels.
pub(crate) fn is_hyper_kernel(name: &str) -> bool {
    matches!(
        name,
        "hyperdegree"
            | "hyperedge_size"
            | "hyperdegree_summary"
            | "s_components"
            | "hyper_clustering"
            | "hyper_clustering_mean"
    )
}

/// Split the arguments after the fixed ones into role names and at most one budget.
fn tail(name: &str, rest: &[CallArg], budget_allowed: bool) -> Result<(Vec<String>, Option<u64>)> {
    let (mut roles, mut budget) = (Vec::new(), None);
    for a in rest {
        match a {
            CallArg::Name(r) | CallArg::Lit(Literal::Str(r)) => roles.push(r.clone()),
            CallArg::Lit(Literal::Int(n)) if budget_allowed => {
                if budget.is_some() {
                    return bind_err(format!("{name}: more than one budget"));
                }
                if *n < 1 {
                    return bind_err(format!("{name}: the budget must be a positive integer, found {n}"));
                }
                budget = Some(*n as u64);
            }
            other => {
                return bind_err(format!(
                    "{name}: expected a role name{}, found {other:?}",
                    if budget_allowed { " or an integer budget" } else { "" }
                ))
            }
        }
    }
    Ok((roles, budget))
}

/// Bind `name(args)` where `name` satisfies [`is_hyper_kernel`]; `args[0]` is the relation.
pub(crate) fn bind(name: &str, args: &[CallArg]) -> Result<HyperCall> {
    let rest = &args[1..];
    let (kind, roles) = match name {
        "hyperdegree" | "hyperedge_size" | "hyperdegree_summary" => {
            let (roles, _) = tail(name, rest, false)?;
            let kind = match name {
                "hyperdegree" => HyperKind::Degree,
                "hyperedge_size" => HyperKind::EdgeSize,
                _ => HyperKind::DegreeSummary,
            };
            (kind, roles)
        }
        "hyper_clustering" | "hyper_clustering_mean" => {
            let (roles, budget) = tail(name, rest, true)?;
            let budget = budget.unwrap_or(DEFAULT_BUDGET);
            let kind = if name == "hyper_clustering" {
                HyperKind::Clustering { budget }
            } else {
                HyperKind::ClusteringMean { budget }
            };
            (kind, roles)
        }
        "s_components" => {
            if rest.len() < 2 {
                return bind_err("s_components(hyper, s, vertices|hyperedges [, budget] [, role ..])");
            }
            let s = match &rest[0] {
                CallArg::Lit(Literal::Int(n)) if *n >= 1 => *n as u64,
                other => return bind_err(format!("s_components: s must be an integer >= 1, found {other:?}")),
            };
            let side = match &rest[1] {
                CallArg::Name(x) | CallArg::Lit(Literal::Str(x)) if x.eq_ignore_ascii_case("vertices") => {
                    Side::Vertices
                }
                CallArg::Name(x) | CallArg::Lit(Literal::Str(x)) if x.eq_ignore_ascii_case("hyperedges") => {
                    Side::Hyperedges
                }
                other => {
                    return bind_err(format!("s_components: the side is `vertices` or `hyperedges`, found {other:?}"))
                }
            };
            let (roles, budget) = tail(name, &rest[2..], true)?;
            (HyperKind::SComponents { s, side, budget: budget.unwrap_or(DEFAULT_BUDGET) }, roles)
        }
        other => unreachable!("not a hyper kernel: {other}"),
    };
    Ok(HyperCall { kind, roles })
}

fn int(n: u64) -> Cell {
    Cell::Value(Value::I64(n as i64))
}
fn float(x: f64) -> Cell {
    Cell::Value(Value::F64(x))
}

/// Run a bound hypergraph kernel over `hyper`.
pub(crate) fn run(c: &HyperCall, hyper: &str, snap: &Snapshot) -> Result<Output> {
    let roles = if c.roles.is_empty() { snap.roles(hyper)? } else { c.roles.clone() };
    let role_refs: Vec<&str> = roles.iter().map(String::as_str).collect();
    let view = snap.hyper_live_view(hyper, &role_refs)?;
    let table = |columns: &[&str], rows: Vec<Vec<Cell>>| Output::Table {
        columns: columns.iter().map(|c| (*c).to_string()).collect(),
        rows,
    };
    Ok(match &c.kind {
        HyperKind::Degree => table(
            &["vertex", "hyperdegree"],
            view.hyperdegree()?.vertex_degree.into_iter().map(|(v, d)| vec![Cell::Vertex(v), int(d)]).collect(),
        ),
        HyperKind::EdgeSize => table(
            &["hyperedge", "size"],
            view.hyperdegree()?.edge_size.into_iter().map(|(e, n)| vec![Cell::Edge(e), int(n)]).collect(),
        ),
        HyperKind::DegreeSummary => {
            let d = view.hyperdegree()?;
            table(
                &["vertex_min", "vertex_max", "vertex_mean", "edge_min", "edge_max", "edge_mean"],
                vec![vec![
                    int(d.vertex.min),
                    int(d.vertex.max),
                    float(d.vertex.mean),
                    int(d.edge.min),
                    int(d.edge.max),
                    float(d.edge.mean),
                ]],
            )
        }
        HyperKind::SComponents { s, side, budget } => match view.s_components(*s, *side, *budget)? {
            SComponents::Vertices(v) => table(
                &["vertex", "component"],
                v.into_iter().map(|(a, r)| vec![Cell::Vertex(a), Cell::Vertex(r)]).collect(),
            ),
            SComponents::Hyperedges(e) => table(
                &["hyperedge", "component"],
                e.into_iter().map(|(a, r)| vec![Cell::Edge(a), Cell::Edge(r)]).collect(),
            ),
        },
        HyperKind::Clustering { budget } => table(
            &["vertex", "coefficient"],
            view.hyper_clustering(*budget)?
                .coefficient
                .into_iter()
                .map(|(v, x)| vec![Cell::Vertex(v), float(x)])
                .collect(),
        ),
        HyperKind::ClusteringMean { budget } => {
            let m = view.hyper_clustering(*budget)?.mean_over_eligible;
            table(&["mean_coefficient"], vec![vec![m.map_or(Cell::Null, float)]])
        }
    })
}
