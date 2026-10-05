//! `CALL kernel(relation, ..)`: the facade's GraphBLAS-backed analytics kernels by name
//! (GQ-22 / GQ-24). The language sees only vertex ids and plain values; the view the kernels
//! run on is the facade's opaque `LiveView`. A kernel that needs a seed (`bfs`) takes it from
//! a preceding `MATCH`, which is how a relational predicate picks the start of a graph kernel:
//!
//! ```text
//! MATCH (a:Person) WHERE a.age = 30 CALL bfs(knows, a)
//! ```

use nodus::{PageRankOptions, Snapshot, Value, VertexId};

use crate::ast::*;
use crate::binder::{bind_err, lower, unsupported, Cell, Compiled, Output};
use crate::error::{GqlError, Result};

#[derive(Debug, Clone)]
enum Kernel {
    TriangleCount,
    DegreeStats,
    DegreeSummary,
    ConnectedComponents,
    PageRank(PageRankOptions),
    Bfs,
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
            }
            if let Some(a) = c.args.get(2) {
                o.tolerance = num_arg(a)?;
            }
            if let Some(a) = c.args.get(3) {
                o.max_iterations = num_arg(a)? as u32;
            }
            (Kernel::PageRank(o), None)
        }
        "bfs" => {
            arity(2)?;
            let CallArg::Name(var) = &c.args[1] else {
                return bind_err("bfs(relation, seed_variable): the seed is a variable bound by the MATCH");
            };
            if q.patterns.is_empty() {
                return bind_err("bfs needs a preceding MATCH binding its seed variable");
            }
            let sub = Query {
                patterns: q.patterns.clone(),
                predicates: q.predicates.clone(),
                optionals: Vec::new(),
                returns: vec![ReturnItem::Var(var.clone())],
                limit: None,
                call: None,
                unions: Vec::new(),
                exists: q.exists.clone(),
            };
            (Kernel::Bfs, Some(Box::new(lower(&sub)?)))
        }
        other => {
            return unsupported(format!(
                "unknown kernel `{other}` (triangle_count, degree_stats, degree_summary, connected_components, \
                 pagerank, bfs)"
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

pub(crate) fn run(c: &CallProgram, snap: &Snapshot) -> Result<Output> {
    // Resolve the seed first so a bad MATCH fails before the (expensive) view is built.
    let seed: Option<VertexId> = match &c.seed {
        None => None,
        Some(s) => match s.run(snap)? {
            Output::Vertices(v) if v.len() == 1 => Some(v[0]),
            Output::Vertices(v) => {
                return Err(GqlError::Eval(format!("bfs needs exactly one seed vertex, the MATCH produced {}", v.len())))
            }
            other => return Err(GqlError::Eval(format!("bfs seed must be a vertex, got {other:?}"))),
        },
    };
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
    })
}
