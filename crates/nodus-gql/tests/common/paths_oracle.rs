//! A naive exhaustive path enumerator, independent of `nodus_gql::paths`: recursive depth-first
//! generation of *every* walk that matches a pattern (up to an explicit length cap), restrictors
//! applied afterwards to the finished path, selectors applied afterwards per (start, end)
//! partition. No pruning, no automaton, no shared code with the engine or the evaluator.
#![allow(dead_code)]

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct OEdge {
    pub rel: &'static str,
    pub src: usize,
    pub dst: usize,
    /// Index among the identified edges of the relation, if the relation is identified.
    pub id: Option<usize>,
    pub fwd: bool,
}

#[derive(Clone, Debug)]
pub struct OSeg {
    pub rels: Vec<&'static str>,
    pub fwd: bool,
    pub lo: usize,
    pub hi: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restr {
    Walk,
    Trail,
    Acyclic,
    Simple,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sel {
    All,
    AnyShortest,
    AllShortest,
    Any(usize),
    Shortest(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OPath {
    pub vertices: Vec<usize>,
    pub edges: Vec<OEdge>,
    /// Every decomposition: path positions of the pattern nodes.
    pub splits: Vec<Vec<usize>>,
}

impl OPath {
    fn key(&self) -> (usize, &Vec<usize>, &Vec<OEdge>) {
        (self.edges.len(), &self.vertices, &self.edges)
    }
    /// Canonical text form, identical to what the tests print for engine paths.
    pub fn show(&self) -> String {
        show_path(&self.vertices, &self.edges)
    }
}

pub fn show_path(vs: &[usize], es: &[OEdge]) -> String {
    let e: Vec<String> = es
        .iter()
        .map(|e| {
            format!(
                "{}:{}>{}#{}{}",
                e.rel,
                e.src,
                e.dst,
                e.id.map_or("-".into(), |i| i.to_string()),
                if e.fwd { "f" } else { "r" }
            )
        })
        .collect();
    format!("{vs:?} {e:?}")
}

pub struct Graph {
    pub n: usize,
    /// `(relation, src, dst, identified edge index)`.
    pub edges: Vec<(&'static str, usize, usize, Option<usize>)>,
}

pub struct Spec<'a> {
    pub segs: Vec<OSeg>,
    /// Node filters, `segs.len() + 1` of them.
    pub node_ok: Vec<Box<dyn Fn(usize) -> bool + 'a>>,
    pub restrictor: Restr,
    pub selector: Sel,
    /// Longest path generated; the test picks it large enough for the answer to be exact.
    pub max_len: usize,
}

type ByPath = BTreeMap<(Vec<usize>, Vec<OEdge>), Vec<Vec<usize>>>;
type Raw = (Vec<usize>, Vec<OEdge>, Vec<usize>);

impl Graph {
    fn step(&self, rels: &[&str], fwd: bool, v: usize) -> Vec<(OEdge, usize)> {
        let mut out = Vec::new();
        for &(rel, s, d, id) in &self.edges {
            if !rels.contains(&rel) {
                continue;
            }
            if fwd && s == v {
                out.push((OEdge { rel, src: s, dst: d, id, fwd: true }, d));
            }
            if !fwd && d == v {
                out.push((OEdge { rel, src: s, dst: d, id, fwd: false }, s));
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn gen(
        &self,
        spec: &Spec<'_>,
        seg: usize,
        taken: usize,
        v: usize,
        vs: &mut Vec<usize>,
        es: &mut Vec<OEdge>,
        splits: &mut Vec<usize>,
        out: &mut Vec<Raw>,
    ) {
        if seg == spec.segs.len() {
            out.push((vs.clone(), es.clone(), splits.clone()));
            return;
        }
        let s = &spec.segs[seg];
        // Option 1: this segment is complete here.
        if taken >= s.lo && (spec.node_ok[seg + 1])(v) {
            splits.push(vs.len() - 1);
            self.gen(spec, seg + 1, 0, v, vs, es, splits, out);
            splits.pop();
        }
        // Option 2: take one more edge in this segment.
        if s.hi.is_none_or(|h| taken < h) && es.len() < spec.max_len {
            for (e, w) in self.step(&s.rels, s.fwd, v) {
                vs.push(w);
                es.push(e);
                self.gen(spec, seg, taken + 1, w, vs, es, splits, out);
                es.pop();
                vs.pop();
            }
        }
    }

    /// All matches, selected and canonically ordered (length, vertices, edges).
    pub fn paths(&self, spec: &Spec<'_>) -> Vec<OPath> {
        let mut raw = Vec::new();
        for s in 0..self.n {
            if !(spec.node_ok[0])(s) {
                continue;
            }
            let (mut vs, mut es, mut sp) = (vec![s], Vec::new(), vec![0]);
            self.gen(spec, 0, 0, s, &mut vs, &mut es, &mut sp, &mut raw);
        }
        let mut by_path: ByPath = BTreeMap::new();
        for (vs, es, sp) in raw {
            if !admitted(spec.restrictor, &vs, &es) {
                continue;
            }
            by_path.entry((vs, es)).or_default().push(sp);
        }
        let mut all: Vec<OPath> = by_path
            .into_iter()
            .map(|((vertices, edges), mut splits)| {
                splits.sort();
                splits.dedup();
                OPath { vertices, edges, splits }
            })
            .collect();
        all.sort_by(|a, b| a.key().cmp(&b.key()));
        if spec.selector == Sel::All {
            return all;
        }
        let mut parts: BTreeMap<(usize, usize), Vec<OPath>> = BTreeMap::new();
        for p in all {
            parts.entry((p.vertices[0], *p.vertices.last().unwrap())).or_default().push(p);
        }
        let mut out = Vec::new();
        for (_, ps) in parts {
            let shortest = ps[0].edges.len();
            let keep = match spec.selector {
                Sel::AnyShortest => 1,
                Sel::AllShortest => ps.iter().filter(|p| p.edges.len() == shortest).count(),
                Sel::Any(k) | Sel::Shortest(k) => k,
                Sel::All => unreachable!(),
            };
            out.extend(ps.into_iter().take(keep));
        }
        out.sort_by(|a, b| a.key().cmp(&b.key()));
        out
    }
}

fn admitted(r: Restr, vs: &[usize], es: &[OEdge]) -> bool {
    match r {
        Restr::Walk => true,
        Restr::Trail => {
            let ids: Vec<_> = es.iter().map(|e| (e.rel, e.src, e.dst, e.id)).collect();
            (0..ids.len()).all(|i| !ids[i + 1..].contains(&ids[i]))
        }
        Restr::Acyclic => (0..vs.len()).all(|i| !vs[i + 1..].contains(&vs[i])),
        Restr::Simple => {
            let n = vs.len();
            (0..n).all(|i| (i + 1..n).all(|j| vs[i] != vs[j] || (i == 0 && j == n - 1)))
        }
    }
}
