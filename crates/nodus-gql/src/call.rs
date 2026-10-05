//! `CALL kernel(relation, ..)`: the facade's GraphBLAS-backed analytics kernels by name
//! (GQ-22 / GQ-24). The language sees only vertex ids and plain values; the view the kernels
//! run on is the facade's opaque `LiveView`. A kernel that needs a seed (`bfs`) takes it from
//! a preceding `MATCH`, which is how a relational predicate picks the start of a graph kernel:
//!
//! ```text
//! MATCH (a:Person) WHERE a.age = 30 CALL bfs(knows, a)
//! ```

use nodus::{PageRankOptions, Snapshot, Value, VertexId, WeightSide};

use crate::ast::*;
use crate::binder::{bind_err, lower, unsupported, Cell, Compiled, Output};
use crate::call_hyper::{self, HyperCall};
use crate::error::{GqlError, Result};

#[derive(Debug, Clone)]
enum Kernel {
    TriangleCount,
    DegreeStats,
    DegreeSummary,
    ConnectedComponents,
    PageRank(PageRankOptions),
    Bfs,
    /// Weighted shortest paths over a numeric vertex property column.
    Sssp { column: String, side: WeightSide },
    /// A hypergraph kernel (see `call_hyper`); `relation` names a hyper-relation.
    Hyper(HyperCall),
}

/// A bound kernel call.
#[derive(Debug, Clone)]
pub struct CallProgram {
    kernel: Kernel,
    relation: String,
    seed: Option<Box<Compiled>>,
}

fn name_arg(a: &CallArg, what: &str) -> Result<String> {
    match a {
        CallArg::Name(n) | CallArg::Lit(Literal::Str(n)) => Ok(n.clone()),
        other => bind_err(format!("{what}: expected a relation name, found {other:?}")),
    }
}

fn num_arg(a: &CallArg) -> Result<f64> {
    match a {
        CallArg::Lit(Literal::Int(n)) => Ok(*n as f64),
        CallArg::Lit(Literal::Float(x)) => Ok(*x),
        other => bind_err(format!("expected a number, found {other:?}")),
    }
}

/// The seed sub-query of a seeded kernel: the preceding `MATCH` returning `var`.
fn seed_query(q: &Query, kernel: &str, var: &str) -> Result<Box<Compiled>> {
    if q.patterns.is_empty() {
        return bind_err(format!("{kernel} needs a preceding MATCH binding its seed variable"));
    }
    if q.shape.is_some() {
        // The seed sub-query would drop the expression conjuncts / shaping and widen the seed set.
        return unsupported(format!("{kernel}: expression WHERE conditions or result shaping on the seed MATCH"));
    }
    let sub = Query {
        patterns: q.patterns.clone(),
        predicates: q.predicates.clone(),
        optionals: Vec::new(),
        returns: vec![ReturnItem::Var(var.to_string())],
        limit: None,
        call: None,
        unions: Vec::new(),
        shape: None,
        exists: q.exists.clone(),
    };
    Ok(Box::new(lower(&sub)?))
}

pub(crate) fn lower_call(q: &Query, c: &Call) -> Result<Compiled> {
    if !q.unions.is_empty() {
        return unsupported("UNION with CALL");
    }
    let Some(first) = c.args.first() else {
        return bind_err(format!("{}: missing the relation argument", c.name));
    };
    let relation = name_arg(first, &c.name)?;
    let arity = |n: usize| -> Result<()> {
        if c.args.len() == n {
            Ok(())
        } else {
            bind_err(format!("{}: expected {n} argument(s), found {}", c.name, c.args.len()))
        }
    };
    let (kernel, seed) = match c.name.as_str() {
        "triangle_count" => {
            arity(1)?;
            (Kernel::TriangleCount, None)
        }
        "degree_stats" => {
            arity(1)?;
            (Kernel::DegreeStats, None)
        }
        "degree_summary" => {
            arity(1)?;
            (Kernel::DegreeSummary, None)
        }
        "connected_components" => {
            arity(1)?;
            (Kernel::ConnectedComponents, None)
        }
        "pagerank" => {
            let mut o = PageRankOptions::default();
            if c.args.len() > 4 {
                return bind_err("pagerank(relation [, damping [, tolerance [, max_iterations]]])");
            }
            if let Some(a) = c.args.get(1) {
                o.damping = num_arg(a)?;
                if !(0.0..=1.0).contains(&o.damping) {
                    return bind_err(format!("pagerank: damping must be in [0, 1], found {}", o.damping));
                }
            }
            if let Some(a) = c.args.get(2) {
                o.tolerance = num_arg(a)?;
                if !(o.tolerance > 0.0 && o.tolerance.is_finite()) {
                    return bind_err(format!("pagerank: tolerance must be positive, found {}", o.tolerance));
                }
            }
            if let Some(a) = c.args.get(3) {
                match a {
                    CallArg::Lit(Literal::Int(n)) if (1..=i64::from(u32::MAX)).contains(n) => o.max_iterations = *n as u32,
                    other => return bind_err(format!("pagerank: max_iterations must be a positive integer, found {other:?}")),
                }
            }
            (Kernel::PageRank(o), None)
        }
        "bfs" => {
            arity(2)?;
            let CallArg::Name(var) = &c.args[1] else {
                return bind_err("bfs(relation, seed_variable): the seed is a variable bound by the MATCH");
            };
            (Kernel::Bfs, Some(seed_query(q, "bfs", var)?))
        }
        "sssp" => {
            if !(3..=4).contains(&c.args.len()) {
                return bind_err("sssp(relation, weight_column, seed_variable [, 'target'|'source'])");
            }
            let column = match &c.args[1] {
                CallArg::Name(n) | CallArg::Lit(Literal::Str(n)) => n.clone(),
                other => return bind_err(format!("sssp: expected a weight column name, found {other:?}")),
            };
            let CallArg::Name(var) = &c.args[2] else {
                return bind_err("sssp(relation, weight_column, seed_variable): the seed is a variable bound by the MATCH");
            };
            let side = match c.args.get(3) {
                None => WeightSide::Target,
                Some(CallArg::Name(x) | CallArg::Lit(Literal::Str(x))) if x.eq_ignore_ascii_case("target") => WeightSide::Target,
                Some(CallArg::Name(x) | CallArg::Lit(Literal::Str(x))) if x.eq_ignore_ascii_case("source") => WeightSide::Source,
                Some(other) => return bind_err(format!("sssp: the weight side is `target` or `source`, found {other:?}")),
            };
            (Kernel::Sssp { column, side }, Some(seed_query(q, "sssp", var)?))
        }
        n if call_hyper::is_hyper_kernel(n) => (Kernel::Hyper(call_hyper::bind(n, &c.args)?), None),
        other => {
            return unsupported(format!(
                "unknown kernel `{other}` (triangle_count, degree_stats, degree_summary, connected_components, \
                 pagerank, bfs, sssp, hyperdegree, hyperedge_size, hyperdegree_summary, s_components, \
                 hyper_clustering, hyper_clustering_mean)"
            ))
        }
    };
    if seed.is_none() && !q.patterns.is_empty() {
        return unsupported(format!("{} takes no seed: use it without a MATCH", c.name));
    }
    Ok(Compiled::from_call(CallProgram { kernel, relation, seed }))
}

fn int(n: u64) -> Cell {
    Cell::Value(Value::I64(n as i64))
}
fn float(x: f64) -> Cell {
    Cell::Value(Value::F64(x))
}
fn table(columns: &[&str], rows: Vec<Vec<Cell>>) -> Output {
    Output::Table { columns: columns.iter().map(|c| (*c).to_string()).collect(), rows }
}

fn kernel_name(k: &Kernel) -> &'static str {
    match k {
        Kernel::Sssp { .. } => "sssp",
        _ => "bfs",
    }
}

pub(crate) fn run(c: &CallProgram, snap: &Snapshot) -> Result<Output> {
    // Resolve the seed first so a bad MATCH fails before the (expensive) view is built.
    let seed: Option<VertexId> = match &c.seed {
        None => None,
        Some(s) => match s.run(snap)? {
            Output::Vertices(v) if v.len() == 1 => Some(v[0]),
            Output::Vertices(v) => {
                return Err(GqlError::Eval(format!(
                    "{} needs exactly one seed vertex, the MATCH produced {}",
                    kernel_name(&c.kernel),
                    v.len()
                )))
            }
            other => {
                return Err(GqlError::Eval(format!("{} seed must be a vertex, got {other:?}", kernel_name(&c.kernel))))
            }
        },
    };
    if let Kernel::Hyper(h) = &c.kernel {
        return call_hyper::run(h, &c.relation, snap);
    }
    let view = snap.live_view(&c.relation)?;
    Ok(match &c.kernel {
        Kernel::TriangleCount => table(&["triangles"], vec![vec![int(view.triangle_count()?)]]),
        Kernel::DegreeStats => {
            let d = view.degree_stats()?;
            let rows = d
                .out_degree
                .iter()
                .zip(&d.in_degree)
                .map(|((v, o), (_, n))| vec![Cell::Vertex(*v), int(*o), int(*n)])
                .collect();
            table(&["vertex", "out_degree", "in_degree"], rows)
        }
        Kernel::DegreeSummary => {
            let d = view.degree_stats()?;
            table(
                &["out_min", "out_max", "out_mean", "in_min", "in_max", "in_mean"],
                vec![vec![
                    int(d.out.min),
                    int(d.out.max),
                    float(d.out.mean),
                    int(d.in_.min),
                    int(d.in_.max),
                    float(d.in_.mean),
                ]],
            )
        }
        Kernel::ConnectedComponents => {
            let rows = view.connected_components()?.into_iter().map(|(v, r)| vec![Cell::Vertex(v), Cell::Vertex(r)]);
            table(&["vertex", "component"], rows.collect())
        }
        Kernel::PageRank(o) => {
            let r = view.pagerank(*o)?;
            table(&["vertex", "rank"], r.ranks.into_iter().map(|(v, x)| vec![Cell::Vertex(v), float(x)]).collect())
        }
        Kernel::Bfs => {
            let seed = seed.expect("bfs has a seed");
            let r = view.bfs(seed)?;
            table(&["vertex", "level"], r.level.into_iter().map(|(v, l)| vec![Cell::Vertex(v), int(l)]).collect())
        }
        Kernel::Sssp { column, side } => {
            let seed = seed.expect("sssp has a seed");
            let weights = snap.edge_weights(&view, column, *side)?;
            let r = view.sssp(&weights, seed)?;
            table(&["vertex", "distance"], r.distance.into_iter().map(|(v, d)| vec![Cell::Vertex(v), float(d)]).collect())
        }
        Kernel::Hyper(_) => unreachable!("handled before the binary view is built"),
    })
}
