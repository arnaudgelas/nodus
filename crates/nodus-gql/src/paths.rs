//! Path modes and path values: `p = [selector] [restrictor] (a)-[:r*]->(b)`.
//!
//! Everything else in this crate has *set* semantics (a variable-length hop yields the set of
//! endpoints, D-29''). A path variable asks for the paths themselves, so this module is a
//! separate evaluator over the facade's snapshot read API ([`Snapshot::neighbours_out`],
//! [`Snapshot::neighbours_in`], [`Snapshot::edges_between`], and the engine for the per-node
//! candidate sets). It never touches engine internals and exposes no GraphBLAS type.
//!
//! # Grammar
//!
//! ```text
//! MATCH p = [ANY SHORTEST | ALL SHORTEST | ANY k | SHORTEST k] [WALK | TRAIL | ACYCLIC | SIMPLE]
//!       (a:Label)-[:r1|r2*1..3]->(m)<-[:s]-(b)
//! WHERE a.name = 'alice'
//! RETURN p, length(p), nodes(p), edges(p), a, b.name, COUNT(p)
//! ```
//!
//! # Semantics
//!
//! * A *path* is an ordered vertex list and an ordered edge list ([`Path`], [`PathEdge`]). The
//!   edges of a structural relation have no [`EdgeId`] (`id == None`; parallel edges collapse);
//!   an identified relation yields one path per parallel edge, carrying its id.
//! * **Restrictors** admit paths: `WALK` (default; anything), `TRAIL` (no repeated edge),
//!   `ACYCLIC` (no repeated vertex), `SIMPLE` (no repeated vertex, except first == last). Edge
//!   identity is `(relation, src, dst, id)`, so traversing the same edge forwards and backwards
//!   counts as a repeat.
//! * **Selectors** choose among the admitted paths of one *partition* (same start and end
//!   vertex): `ANY SHORTEST` one shortest path, `ALL SHORTEST` every shortest path, `SHORTEST k`
//!   the `k` shortest, `ANY k` any `k`. Both "any" forms are deterministic here: ties are broken
//!   by the canonical order of [`Path`] (length, then vertex ids, then edge keys), so `ANY k`
//!   returns the same paths as `SHORTEST k` (a legal choice of "any `k`"). A selector composes
//!   with a restrictor (`ANY SHORTEST TRAIL`: the shortest *trail*, which may be longer than
//!   the shortest walk). `SHORTEST k GROUP` is [`GqlError::Unsupported`].
//! * `WALK` with a selector is pruned (per start, per `(vertex, automaton state)` only the
//!   first `k` shortest prefixes are kept), so it terminates on cyclic graphs. Any other mode
//!   enumerates exhaustively level by level and selects afterwards.
//! * A `WALK` with no selector and an unbounded hop (`*`, `*2..`) is infinite on a cyclic graph
//!   and is refused statically; bound it, or add a selector or another restrictor.
//! * Several decompositions of one path onto the pattern (two variable-length hops) produce
//!   one row per distinct binding of the returned node variables; the path itself is unique.
//! * Rows are de-duplicated (set semantics, as everywhere in this crate) and ordered by the
//!   canonical path order; `COUNT(x)` counts distinct values of `x` per group of the other
//!   returned items.
//!
//! # Budgets
//!
//! Path sets explode combinatorially, so every query is capped by a [`PathBudget`]: at most
//! [`PATH_RESULT_BUDGET`] admitted matches and [`PATH_WORK_BUDGET`] explored prefixes by default.
//! Exceeding either is a typed [`GqlError::Eval`] naming the budget, never a silent truncation
//! and never an out-of-memory. [`Compiled::with_path_budget`](crate::Compiled::with_path_budget)
//! overrides them.
//!
//! # Not supported (all [`GqlError::Unsupported`] or [`GqlError::Bind`] with a reason)
//!
//! Edge variables inside a path pattern (use `edges(p)`), repeated node variables, hyperedge
//! hops and `WITH` bridges, a path pattern joined with other patterns, `UNION` / `OPTIONAL
//! MATCH` with a path pattern, `SUM`/`AVG`/`MIN`/`MAX`, predicates on path functions
//! (`WHERE length(p) > 2`), undirected edges, `SHORTEST k GROUP`.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use nodus::{EdgeId, RelationKind, Snapshot, Value, VertexId};

use crate::ast::{
    Hop, HopDir, NodePattern, PathFn, PathRestrictor, PathSelector, Predicate, Query, ReturnItem,
};
use crate::binder::{bind_err, node_chain, run_chain, unsupported, Cell, Output};
use crate::error::{GqlError, Result};

/// Default cap on admitted matches (paths) of one query.
pub const PATH_RESULT_BUDGET: usize = 100_000;
/// Default cap on explored path prefixes of one query.
pub const PATH_WORK_BUDGET: usize = 2_000_000;

/// Result-size and work caps of a path query; exceeding either is a [`GqlError::Eval`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathBudget {
    /// Most admitted matches (before de-duplication of projected rows).
    pub max_results: usize,
    /// Most path prefixes created while searching.
    pub max_work: usize,
}

impl Default for PathBudget {
    fn default() -> Self {
        PathBudget { max_results: PATH_RESULT_BUDGET, max_work: PATH_WORK_BUDGET }
    }
}

/// One traversed edge of a [`Path`]. `src -> dst` is the stored direction; `forward` says
/// whether the path walked it that way (`false` for a `<-[:r]-` hop).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PathEdge {
    /// The relation.
    pub relation: String,
    /// Stored source vertex.
    pub src: VertexId,
    /// Stored target vertex.
    pub dst: VertexId,
    /// The edge id (identified relations only).
    pub id: Option<EdgeId>,
    /// Whether the path traversed the edge from `src` to `dst`.
    pub forward: bool,
}

impl PathEdge {
    fn identity(&self) -> (&str, VertexId, VertexId, Option<EdgeId>) {
        (&self.relation, self.src, self.dst, self.id)
    }
}

/// A path value: `vertices.len() == edges.len() + 1`, `edges[i]` joins `vertices[i]` and
/// `vertices[i + 1]`. Ordered canonically: by length, then vertex ids, then edges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    /// The vertices, in path order.
    pub vertices: Vec<VertexId>,
    /// The edges, in path order.
    pub edges: Vec<PathEdge>,
}

impl Path {
    /// The number of edges.
    pub fn length(&self) -> usize {
        self.edges.len()
    }
    /// The first vertex.
    pub fn start(&self) -> VertexId {
        self.vertices[0]
    }
    /// The last vertex.
    pub fn end(&self) -> VertexId {
        *self.vertices.last().expect("a path has a vertex")
    }
}

impl Ord for Path {
    fn cmp(&self, o: &Self) -> Ordering {
        (self.edges.len(), &self.vertices, &self.edges).cmp(&(o.edges.len(), &o.vertices, &o.edges))
    }
}
impl PartialOrd for Path {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

#[derive(Debug, Clone)]
struct Seg {
    rels: Vec<String>,
    forward: bool,
    lo: usize,
    hi: Option<usize>,
}

#[derive(Debug, Clone)]
struct NodeSpec {
    var: Option<String>,
    labels: Vec<String>,
    preds: Vec<Predicate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subject {
    Path,
    Node(usize),
}

#[derive(Debug, Clone)]
enum Ret {
    Subject(Subject),
    Prop(usize, String),
    Func(PathFn),
    Count(Subject),
}

/// A bound path query.
#[derive(Debug, Clone)]
pub struct PathProgram {
    path_var: String,
    selector: PathSelector,
    restrictor: PathRestrictor,
    segs: Vec<Seg>,
    nodes: Vec<NodeSpec>,
    ret: Vec<Ret>,
    columns: Vec<String>,
    limit: Option<usize>,
    budget: PathBudget,
}

impl PathProgram {
    pub(crate) fn set_budget(&mut self, b: PathBudget) {
        self.budget = b;
    }

    pub(crate) fn explain(&self) -> String {
        let hops: Vec<String> = self
            .segs
            .iter()
            .map(|s| {
                let hi = s.hi.map_or("inf".to_string(), |h| h.to_string());
                format!("{}{}*{}..{hi}", if s.forward { "->" } else { "<-" }, s.rels.join("|"), s.lo)
            })
            .collect();
        let strategy = if self.restrictor == PathRestrictor::Walk && self.selector != PathSelector::All {
            "pruned level-order search (first k prefixes per vertex/state)"
        } else {
            "exhaustive level-order enumeration, selection per (start, end) partition"
        };
        format!(
            "path query `{}`: {:?} {:?} over [{}]; {strategy}; budget {} results / {} prefixes",
            self.path_var,
            self.selector,
            self.restrictor,
            hops.join(" "),
            self.budget.max_results,
            self.budget.max_work
        )
    }
}

// ------------------------------------------------------------------------------ binding

fn node_spec(n: &NodePattern, preds: &[Predicate]) -> NodeSpec {
    NodeSpec {
        var: n.var.clone(),
        labels: n.label.iter().cloned().collect(),
        preds: n.var.as_ref().map_or_else(Vec::new, |v| preds.iter().filter(|p| &p.var == v).cloned().collect()),
    }
}

/// Bind a query that declares a path variable.
pub(crate) fn lower_paths(q: &Query) -> Result<PathProgram> {
    if crate::ext::uses_ext(q) {
        return unsupported(
            "undirected / wildcard edges, label expressions, quantified groups and EXISTS cannot be combined with a \
             path variable",
        );
    }
    if !q.unions.is_empty() {
        return unsupported("UNION with a path pattern");
    }
    if !q.optionals.is_empty() {
        return unsupported("OPTIONAL MATCH with a path pattern");
    }
    if q.patterns.len() != 1 {
        return unsupported(
            "a path pattern cannot be joined with other patterns: a path query is exactly one `p = (..)..` pattern",
        );
    }
    let pat = &q.patterns[0];
    let Some(binding) = &pat.path else {
        return unsupported("a path query needs a path variable on its pattern");
    };
    let mut segs = Vec::new();
    let mut nodes = vec![node_spec(&pat.start, &q.predicates)];
    for hop in &pat.hops {
        match hop {
            Hop::Edge { dir, edge_var, relations, var_len, node } => {
                if let Some(e) = edge_var {
                    return unsupported(format!(
                        "edge variable `{e}` inside a path pattern: the edges of `{}` are available as edges({})",
                        binding.var, binding.var
                    ));
                }
                let (lo, hi) = match var_len {
                    None => (1, Some(1)),
                    Some(v) if v.exact => (v.min.unwrap_or(1), v.max),
                    Some(v) => (v.min.unwrap_or(1), v.max),
                };
                if let Some(h) = hi {
                    if h < lo {
                        return bind_err(format!("variable-length bound {lo}..{h} is empty"));
                    }
                }
                let mut rels: Vec<String> = Vec::new();
                for r in relations {
                    if !rels.contains(r) {
                        rels.push(r.clone());
                    }
                }
                segs.push(Seg { rels, forward: *dir == HopDir::Out, lo, hi });
                nodes.push(node_spec(node, &q.predicates));
            }
            Hop::Bridge { .. } => return unsupported("WITH bridge inside a path pattern"),
            Hop::Hyper { .. } => return unsupported("hyperedge hop inside a path pattern"),
            Hop::Ext { .. } | Hop::Group { .. } => {
                return unsupported("undirected / wildcard edges and quantified groups inside a path pattern")
            }
        }
    }
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for v in nodes.iter().filter_map(|n| n.var.as_deref()) {
        if v == binding.var {
            return bind_err(format!("`{v}` names both the path and a node of the pattern"));
        }
        if !seen.insert(v) {
            return unsupported(format!(
                "node variable `{v}` appears twice in a path pattern (a closed path is expressed with SIMPLE or a \
                 cycle-free pattern, not a repeated variable)"
            ));
        }
    }
    for p in &q.predicates {
        if p.var == binding.var {
            return bind_err(format!("predicate on the path variable `{}`: paths have no property store", p.var));
        }
        if !seen.contains(p.var.as_str()) {
            return bind_err(format!("predicate on unbound variable `{}`", p.var));
        }
    }
    if binding.restrictor == PathRestrictor::Walk
        && binding.selector == PathSelector::All
        && segs.iter().any(|s| s.hi.is_none())
    {
        return unsupported(
            "an unbounded WALK without a selector is infinite on a cyclic graph: bound the hop (`*1..n`), add a \
             selector (ANY SHORTEST, ALL SHORTEST, SHORTEST k, ANY k) or a restrictor (TRAIL, ACYCLIC, SIMPLE)",
        );
    }
    let node_index = |v: &str| nodes.iter().position(|n| n.var.as_deref() == Some(v));
    let subject = |v: &str| -> Result<Subject> {
        if v == binding.var {
            Ok(Subject::Path)
        } else if let Some(i) = node_index(v) {
            Ok(Subject::Node(i))
        } else {
            bind_err(format!("RETURN of unbound variable `{v}`"))
        }
    };
    let mut ret = Vec::new();
    let mut columns = Vec::new();
    for r in &q.returns {
        match r {
            ReturnItem::Var(v) => {
                ret.push(Ret::Subject(subject(v)?));
                columns.push(v.clone());
            }
            ReturnItem::Prop(v, c) => match subject(v)? {
                Subject::Path => {
                    return bind_err(format!("`{v}` is a path: paths have no property store (use nodes({v}))"))
                }
                Subject::Node(i) => {
                    ret.push(Ret::Prop(i, c.clone()));
                    columns.push(format!("{v}.{c}"));
                }
            },
            ReturnItem::PathFn(f, v) => {
                if subject(v)? != Subject::Path {
                    return bind_err(format!("{f:?}({v}): `{v}` is not a path variable"));
                }
                ret.push(Ret::Func(*f));
                columns.push(format!("{}({v})", format!("{f:?}").to_ascii_lowercase()));
            }
            ReturnItem::Count(v) => {
                ret.push(Ret::Count(subject(v)?));
                columns.push(format!("COUNT({v})"));
            }
            ReturnItem::Agg(f, ..) => {
                return unsupported(format!("{f:?} over a path pattern (only COUNT is supported with a path variable)"))
            }
        }
    }
    Ok(PathProgram {
        path_var: binding.var.clone(),
        selector: binding.selector,
        restrictor: binding.restrictor,
        segs,
        nodes,
        ret,
        columns,
        limit: q.limit,
        budget: PathBudget::default(),
    })
}

// ----------------------------------------------------------------------------- evaluation

/// Automaton state: segment index (`segs.len()` = accepting), edges taken inside it (capped at
/// `lo` for an unbounded segment, where more is equivalent), and the path positions of the
/// pattern nodes completed so far.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct St {
    seg: usize,
    cnt: usize,
    splits: Vec<usize>,
}

struct Prefix {
    path: Path,
    states: BTreeSet<St>,
}

struct Match {
    path: Path,
    /// Every decomposition of the path onto the pattern: node positions (`segs.len() + 1`).
    splits: Vec<Vec<usize>>,
}

type Succ = Rc<Vec<(PathEdge, VertexId)>>;

struct Ctx<'s> {
    snap: &'s Snapshot,
    prog: &'s PathProgram,
    cands: Vec<Option<BTreeSet<VertexId>>>,
    identified: BTreeMap<String, bool>,
    succ: RefCell<HashMap<(usize, VertexId), Succ>>,
}

fn over(what: &str, n: usize) -> GqlError {
    GqlError::Eval(format!(
        "path query exceeds its {what} budget of {n}: add a bound (`*1..k`), a selector (ANY SHORTEST, SHORTEST k, ..), a \
         label or a WHERE, or raise the budget with Compiled::with_path_budget"
    ))
}

impl<'s> Ctx<'s> {
    fn new(snap: &'s Snapshot, prog: &'s PathProgram) -> Result<Self> {
        let mut identified = BTreeMap::new();
        for s in &prog.segs {
            for r in &s.rels {
                match snap.relation_kind(r) {
                    Some(RelationKind::Structural) => identified.insert(r.clone(), false),
                    Some(RelationKind::Identified) => identified.insert(r.clone(), true),
                    Some(RelationKind::Hyper) => {
                        return bind_err(format!("`{r}` is a hyper-relation: use a hyperedge pattern, not a path hop"))
                    }
                    None => return bind_err(format!("unknown relation `{r}`")),
                };
            }
        }
        let mut cands = Vec::new();
        for (i, n) in prog.nodes.iter().enumerate() {
            if n.labels.is_empty() && n.preds.is_empty() {
                cands.push(None);
                continue;
            }
            let preds: Vec<&Predicate> = n.preds.iter().collect();
            let name = n.var.clone().unwrap_or_else(|| format!("_node{i}"));
            let chain = node_chain(&name, &n.labels, &preds);
            cands.push(Some(run_chain(snap, &chain)?.into_iter().collect()));
        }
        Ok(Ctx { snap, prog, cands, identified, succ: RefCell::new(HashMap::new()) })
    }

    fn admits(&self, node: usize, v: VertexId) -> bool {
        self.cands[node].as_ref().is_none_or(|s| s.contains(&v))
    }

    /// The edges leaving `v` through segment `seg`, with the vertex reached.
    fn edges(&self, seg: usize, v: VertexId) -> Result<Succ> {
        if let Some(s) = self.succ.borrow().get(&(seg, v)) {
            return Ok(Rc::clone(s));
        }
        let sg = &self.prog.segs[seg];
        let mut out = Vec::new();
        for rel in &sg.rels {
            let ident = self.identified[rel];
            let ns = if sg.forward { self.snap.neighbours_out(rel, v)? } else { self.snap.neighbours_in(rel, v)? };
            for n in ns {
                let (src, dst) = if sg.forward { (v, n) } else { (n, v) };
                let ids: Vec<Option<EdgeId>> =
                    if ident { self.snap.edges_between(rel, src, dst)?.into_iter().map(Some).collect() } else { vec![None] };
                for id in ids {
                    out.push((PathEdge { relation: rel.clone(), src, dst, id, forward: sg.forward }, n));
                }
            }
        }
        let rc = Rc::new(out);
        self.succ.borrow_mut().insert((seg, v), Rc::clone(&rc));
        Ok(rc)
    }

    /// Complete segments that can end at `w` (position `pos`): add the successor states.
    fn close(&self, mut set: BTreeSet<St>, w: VertexId, pos: usize) -> BTreeSet<St> {
        let m = self.prog.segs.len();
        let mut work: Vec<St> = set.iter().cloned().collect();
        while let Some(st) = work.pop() {
            if st.seg >= m {
                continue;
            }
            if st.cnt >= self.prog.segs[st.seg].lo && self.admits(st.seg + 1, w) {
                let mut splits = st.splits.clone();
                splits.push(pos);
                let n = St { seg: st.seg + 1, cnt: 0, splits };
                if set.insert(n.clone()) {
                    work.push(n);
                }
            }
        }
        set
    }

    fn accepting(&self, p: &Prefix) -> Vec<Vec<usize>> {
        let m = self.prog.segs.len();
        p.states.iter().filter(|s| s.seg == m).map(|s| s.splits.clone()).collect()
    }

    fn expand(&self, pf: &Prefix, start: VertexId) -> Result<Vec<Prefix>> {
        let u = pf.path.end();
        if self.prog.restrictor == PathRestrictor::Simple && pf.path.length() > 0 && u == start {
            return Ok(Vec::new());
        }
        let m = self.prog.segs.len();
        let mut by_edge: BTreeMap<PathEdge, (VertexId, BTreeSet<St>)> = BTreeMap::new();
        for st in &pf.states {
            if st.seg >= m {
                continue;
            }
            let seg = &self.prog.segs[st.seg];
            if seg.hi.is_some_and(|h| st.cnt >= h) {
                continue;
            }
            let cnt = match seg.hi {
                None => (st.cnt + 1).min(seg.lo),
                Some(_) => st.cnt + 1,
            };
            for (e, w) in self.edges(st.seg, u)?.iter() {
                by_edge
                    .entry(e.clone())
                    .or_insert_with(|| (*w, BTreeSet::new()))
                    .1
                    .insert(St { seg: st.seg, cnt, splits: st.splits.clone() });
            }
        }
        let mut out = Vec::new();
        for (e, (w, states)) in by_edge {
            let ok = match self.prog.restrictor {
                PathRestrictor::Walk => true,
                PathRestrictor::Trail => !pf.path.edges.iter().any(|x| x.identity() == e.identity()),
                PathRestrictor::Acyclic => !pf.path.vertices.contains(&w),
                PathRestrictor::Simple => w == start || !pf.path.vertices.contains(&w),
            };
            if !ok {
                continue;
            }
            let mut path = pf.path.clone();
            path.vertices.push(w);
            path.edges.push(e);
            let pos = path.length();
            out.push(Prefix { path, states: self.close(states, w, pos) });
        }
        Ok(out)
    }
}

/// `(vertex, sorted (segment, count) pairs)`: two prefixes with the same key have the same
/// continuations, so for `WALK` only the best few of each key need to be kept.
type StateKey = (VertexId, Vec<(usize, usize)>);

fn state_key(p: &Prefix) -> StateKey {
    let set: BTreeSet<(usize, usize)> = p.states.iter().map(|s| (s.seg, s.cnt)).collect();
    (p.path.end(), set.into_iter().collect())
}

fn search_from(ctx: &Ctx<'_>, start: VertexId, work: &mut usize, total: &mut usize, out: &mut Vec<Match>) -> Result<()> {
    let prog = ctx.prog;
    if !ctx.admits(0, start) {
        return Ok(());
    }
    let selector = prog.selector;
    let pruned = prog.restrictor == PathRestrictor::Walk && selector != PathSelector::All;
    let quota = match selector {
        PathSelector::Any(k) | PathSelector::Shortest(k) => k,
        _ => 1,
    };
    let init = Prefix {
        path: Path { vertices: vec![start], edges: Vec::new() },
        states: ctx.close(BTreeSet::from([St { seg: 0, cnt: 0, splits: vec![0] }]), start, 0),
    };
    let mut seen: HashMap<StateKey, (usize, usize)> = HashMap::new(); // key -> (first level, kept)
    seen.insert(state_key(&init), (0, 1));
    let mut found: HashMap<VertexId, (usize, usize)> = HashMap::new(); // end -> (first level, count)
    let mut local: Vec<Match> = Vec::new();
    let mut level = vec![init];
    let mut depth = 0usize;
    while !level.is_empty() {
        for pf in &level {
            let splits = ctx.accepting(pf);
            if splits.is_empty() {
                continue;
            }
            if pruned {
                let f = found.entry(pf.path.end()).or_insert((depth, 0));
                let admit = match selector {
                    PathSelector::AllShortest => f.0 == depth,
                    _ => f.1 < quota,
                };
                if !admit {
                    continue;
                }
                f.1 += 1;
            }
            *total += 1;
            if *total > prog.budget.max_results {
                return Err(over("result", prog.budget.max_results));
            }
            local.push(Match { path: pf.path.clone(), splits });
        }
        let mut next = Vec::new();
        for pf in &level {
            next.extend(ctx.expand(pf, start)?);
            if *work + next.len() > prog.budget.max_work {
                return Err(over("work", prog.budget.max_work));
            }
        }
        *work += next.len();
        next.sort_by(|a, b| a.path.cmp(&b.path));
        depth += 1;
        if pruned {
            next.retain(|p| {
                let e = seen.entry(state_key(p)).or_insert((depth, 0));
                match selector {
                    PathSelector::AllShortest => e.0 == depth,
                    _ => {
                        if e.1 < quota {
                            e.1 += 1;
                            true
                        } else {
                            false
                        }
                    }
                }
            });
        }
        level = next;
    }
    if !pruned && selector != PathSelector::All {
        let mut parts: BTreeMap<VertexId, Vec<Match>> = BTreeMap::new();
        for m in local.drain(..) {
            parts.entry(m.path.end()).or_default().push(m);
        }
        for (_, mut ms) in parts {
            ms.sort_by(|a, b| a.path.cmp(&b.path));
            let shortest = ms[0].path.length();
            let keep = match selector {
                PathSelector::AnyShortest => 1,
                PathSelector::AllShortest => ms.iter().take_while(|m| m.path.length() == shortest).count(),
                PathSelector::Any(k) | PathSelector::Shortest(k) => k,
                PathSelector::All => ms.len(),
            };
            ms.truncate(keep);
            out.extend(ms);
        }
    } else {
        out.extend(local);
    }
    Ok(())
}

fn cell_for(ctx: &Ctx<'_>, m: &Match, split: &[usize], r: &Ret) -> Result<Cell> {
    let at = |i: usize| m.path.vertices[split[i]];
    Ok(match r {
        Ret::Subject(Subject::Path) | Ret::Count(Subject::Path) => Cell::Path(m.path.clone()),
        Ret::Subject(Subject::Node(i)) | Ret::Count(Subject::Node(i)) => Cell::Vertex(at(*i)),
        Ret::Prop(i, c) => match ctx.snap.get_property(at(*i), c)? {
            Some(Value::Null) | None => Cell::Null,
            Some(x) => Cell::Value(x),
        },
        Ret::Func(PathFn::Length) => Cell::Value(Value::I64(m.path.length() as i64)),
        Ret::Func(PathFn::Nodes) => Cell::List(m.path.vertices.iter().map(|v| Cell::Vertex(*v)).collect()),
        Ret::Func(PathFn::Edges) => Cell::List(m.path.edges.iter().map(|e| Cell::Step(e.clone())).collect()),
    })
}

/// Run a bound path query against `snap`.
pub(crate) fn run(prog: &PathProgram, snap: &Snapshot) -> Result<Output> {
    let ctx = Ctx::new(snap, prog)?;
    let starts: Vec<VertexId> = match &ctx.cands[0] {
        Some(s) => s.iter().copied().collect(),
        None => snap.vertices(),
    };
    let (mut work, mut total) = (0usize, 0usize);
    let mut matches = Vec::new();
    for s in starts {
        search_from(&ctx, s, &mut work, &mut total, &mut matches)?;
    }
    matches.sort_by(|a, b| a.path.cmp(&b.path));

    let has_count = prog.ret.iter().any(|r| matches!(r, Ret::Count(_)));
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    if !has_count {
        let mut seen: HashSet<String> = HashSet::new();
        'rows: for m in &matches {
            for split in &m.splits {
                let cells = prog.ret.iter().map(|r| cell_for(&ctx, m, split, r)).collect::<Result<Vec<_>>>()?;
                if seen.insert(format!("{cells:?}")) {
                    rows.push(cells);
                    if prog.limit.is_some_and(|n| rows.len() >= n) {
                        break 'rows;
                    }
                }
            }
        }
    } else {
        // Group by the non-COUNT items; COUNT(x) is the number of distinct x per group.
        struct Group {
            key: Vec<Option<Cell>>,
            counted: Vec<BTreeSet<String>>,
        }
        let mut groups: BTreeMap<String, Group> = BTreeMap::new();
        for m in &matches {
            for split in &m.splits {
                let mut key: Vec<Option<Cell>> = Vec::new();
                let mut counted: Vec<Option<String>> = Vec::new();
                for r in &prog.ret {
                    let c = cell_for(&ctx, m, split, r)?;
                    if matches!(r, Ret::Count(_)) {
                        key.push(None);
                        counted.push(Some(format!("{c:?}")));
                    } else {
                        key.push(Some(c));
                        counted.push(None);
                    }
                }
                let id = format!("{:?}", key.iter().flatten().collect::<Vec<_>>());
                let g = groups.entry(id).or_insert_with(|| Group {
                    key,
                    counted: vec![BTreeSet::new(); prog.ret.len()],
                });
                for (i, c) in counted.into_iter().enumerate() {
                    if let Some(c) = c {
                        g.counted[i].insert(c);
                    }
                }
            }
        }
        if groups.is_empty() && prog.ret.iter().all(|r| matches!(r, Ret::Count(_))) {
            rows.push(vec![Cell::Value(Value::I64(0)); prog.ret.len()]);
        }
        for g in groups.into_values() {
            let row = g
                .key
                .into_iter()
                .enumerate()
                .map(|(i, c)| c.unwrap_or_else(|| Cell::Value(Value::I64(g.counted[i].len() as i64))))
                .collect();
            rows.push(row);
        }
        if let Some(n) = prog.limit {
            rows.truncate(n);
        }
    }
    Ok(Output::Table { columns: prog.columns.clone(), rows })
}
