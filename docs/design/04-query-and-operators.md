# 04 — Query surface and operators

## 1. v0 surface (D-27) — Decided

A **typed Rust builder** over a small logical IR; Python mirrors it one-to-one. No text
language in v0 (the v2 language is a documented GQL-flavoured subset with a hyperedge
pattern extension, D-31, and makes no compatibility claim).

| Operator | Kind | Implementation |
|---|---|---|
| label scan | source | label vector (D-09) |
| index lookup | source | equality index if built (D-22), else predicate mask |
| mask filter | set | `eWiseMult` with a predicate mask (D-21) |
| set expand | set | `vxm` / `mxv` over a relation, structural semiring |
| reachability `*min..max` | set | D-29'' below |
| hyper-expand | set | `mxv(H_{T,to}, vxm(v, H_{T,from}))` |
| co-membership | set / matrix | D-13'' below |
| `ExpandRows` | binding | Rust row slicing on `TopologyRead` |
| gather | terminal | ids → column gathers → typed rows (T-026) |
| project · limit · count | terminal | Rust |

Excluded from v0: joins, aggregation beyond count, path enumeration, text language.

## 2. Set semantics and the type rule

A variable is **set-valued** (a sparse `GrB_Vector<BOOL>` over slots) until it is
gathered, per-row filtered, or (v1) joined. Set operators compose by masked algebra:
`filter-before-expand` is mandatory, and a mask on the output is preferred to a
post-filter.

Type rule (from D-06): relation matrices are read only through **structural /
positional semirings** (`ANY_PAIR`, `LOR_LAND`, `MIN_FIRSTI`, …). A value semiring
requires an explicit typed weight matrix `W_{R,prop}`; the builder refuses to combine an
`A_R` payload with an arithmetic semiring.

## 3. Reachability (D-29'') — Decided

```
Reach(S, R, min, max) = { v : ∃ walk s ⇝ v of length ℓ ∈ [min, max], s ∈ S, edges ∈ R }
```

- `R` is a set of relations; the frontier moves over their **structural union**.
- Bounded `max`: `max` iterations of masked-OR `vxm`; each iteration's frontier is
  bounded by |V| entries. Endpoints are accumulated for every ℓ ≥ min.
- Unbounded `max`: the **visited-mask closure** — the frontier is masked by ¬visited, so
  it terminates in ≤ |V| iterations.
- Path mode is **WALK** (ISO GQL's default): cycles are legal and change nothing about
  termination. For bounded lengths the endpoint set differs from TRAIL/SIMPLE; for
  unbounded lengths they coincide. Both facts are stated to users.
- Results are **deduplicated per endpoint**; paths are not enumerated (v2). Shortest
  paths use positional-semiring parent vectors.

## 4. Co-membership (D-13'') — Decided

Two vertices co-occur in a hyperedge of type `T` when one plays `r₁` and the other `r₂`.

| Form | Expression | Cost | When |
|---|---|---|---|
| **frontier (default)** | `co_members(v,T,r₁,r₂) = mxv(H_{T,r₂}, vxm(v, H_{T,r₁}))` | O(Σ\|e\|) over touched hyperedges; result is a vector | always allowed |
| matrix | `H_{T,r₁} · H_{T,r₂}ᵀ` (masked `mxm`) | dense blocks per hyperedge, Σ_e \|e\|² | only with a mask **or** a passing cardinality guard |

Cardinality guard: refuse the matrix form if `Σ_e |e|² > budget` (default 10⁸ entries)
and return the estimate so the caller can add a mask or switch to frontier form. This
answers the OOM objection (review 4, C-9) without forbidding the operator; line graphs
`Hᵀ H` and s-components (T-071) go through the same guard.

## 5. Role intersection without joins

The canonical example that motivates roles (golden query, T-086''):

```
hyperedges of type Sale with Alice as buyer AND Bob as seller
  = eWiseMult( vxm(alice, H_{Sale,buyer}), vxm(bob, H_{Sale,seller}) )
```

Each `vxm` yields the set of hyperedge columns where the vertex plays the role; the
intersection is a set operation over edge slots. Any number of role constraints
compose this way. Generalising: a conjunction of role constraints on one hyperedge type
is a chain of `eWiseMult`; a disjunction is `eWiseAdd`.

## 6. `ExpandRows` and the small-frontier path (T-027, T-029)

For binding-preserving 1–2-hop patterns (`(a)-[R]->(b)` where both `a` and `b` are
returned), the set algebra loses the pairing. `ExpandRows` unrolls `(row, nbr)` pairs
directly from `TopologyRead::rows(slot)` — a Rust slice per morsel, no FFI per row.
Above a **measured crossover** in |I| it switches to `GrB_extract A(I,:)` so OpenMP
pays. Small frontiers (a handful of slots) skip vector construction entirely and read
the arrays (T-027).

## 7. Gather (T-026)

```
result vector ──(container view: indices)──► slots ──(shift+gen)──► ids
      ──(batched column gathers, one per projected property)──► typed row batch
```

Multi-edge expansion (if `Identified` survives S-05) happens here via the side tables.
Gather time is reported separately from matrix time in every benchmark; the engine's
value is k-hop, reachability, co-membership and analytics, and the plan does not
pretend otherwise for gather-bound point queries.

## 8. Analytics (T-070 – T-072)

- LAGraph algorithms (BFS, SSSP on weight matrices, CC, PageRank, TC, degree stats) run
  on a **live-induced view** — a compacted structural copy of live slots — and results
  are remapped to ids. Targets: ε-equal to LAGraph and within 2× of LAGraph on the same
  view.
- Hypergraph-native: hyperdegree, s-components via guarded `H Hᵀ`, clustering
  coefficient.
- Analytics may use the full OpenMP budget of their `GxB_Context`.

## 9. Golden queries (T-086'')

Twenty builder queries over LDBC SNB SF0.1–1 and the DBLP co-authorship hypergraph
(HIF), each with a reference answer from the naive oracle graph (T-080). v5 adds the
role-intersection query (§5) and a co-membership guard test (a hyperedge large enough to
trip the budget must be refused with an estimate). Every golden query also records its
`mxm`/masked/LAGraph vs `vxm` time split — the same measurement that drives Phase P exit
criterion 4.

## 10. v1: two executors, one plan (D-28) — v1 design

```
             logical plan (bound/unbound variable analysis)
                 │                             │
     Rust relational pipeline           GraphBLAS algebraic sub-plans
     morsel-driven, vectorised          set expand · Reach · hyper-expand
     ExpandRows · hash joins · gather   co-membership · masked mxm · analytics
                 │                             │
                 └──── Collect / Bind bridges ──┘
```

- `Collect`: rows → set (a bound variable's column becomes a mask/frontier).
- `Bind`: set → rows (a frontier is unrolled into a binding column).
- Variables stay set-valued as long as possible; the planner inserts bridges only where
  a per-row filter, join, or return forces it.
- The planner needs statistics (degree distributions, label cardinalities) and a
  golden-semantics suite; both are WS6 items in Part II.
