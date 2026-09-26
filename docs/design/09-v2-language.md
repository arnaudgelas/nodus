# 09 — v2 query language (D-31)

**Status: v2 design sketch, not built, no compatibility claim.** This is the one item left
in Part II that is genuinely a documentation task rather than code: `docs/PLAN.md`'s D-31
says the v2 language is "a documented GQL-flavoured subset + hyperedge pattern extension,"
and nothing in the plan asks for it to be implemented before v2. Writing a parser or
executor for this now — under any "v1 swarm" framing — would be building ahead of what any
phase of the plan actually funds; this document exists so that decision doesn't get made by
default while the idea is fresh, not to justify starting the implementation.

**The one thing this document is *not* free to invent:** execution semantics. Every
construct below is defined by pointing at an operator the v0/v1 engine already implements
(`docs/design/04-query-and-operators.md`, and the real `nodus-algo` builder — `crates/
nodus-algo/src/{query,plan,join,comembership}.rs`, D-27/D-28). The language is surface syntax
over an execution model that already exists and is already tested; it does not get to redefine
reachability, co-membership, or the type rule.

## 1. Why GQL, and why "flavoured, not compliant"

ISO/IEC 39075 GQL is the natural starting point: it already has `MATCH` patterns, `WHERE`
filters, `RETURN` projections, and — most usefully for this project — a standardized set of
path modes (`WALK`, `TRAIL`, `SIMPLE`, `ACYCLIC`) that D-29'' already committed to (WALK is
nodus's default reachability semantics, matching GQL's own default). Borrowing GQL's surface
gets nodus a query syntax practitioners can guess at without documentation, for the 80% that
maps directly onto set-expansion/reachability.

**No compatibility claim, stated plainly:** nodus is not, and does not aim to become, a
conformant GQL implementation. Three things make full conformance the wrong goal:

- GQL has no concept of a **role-typed hyperedge** (§2 below is a real extension, not
  something squeezed into GQL's grammar).
- GQL's binding-table semantics assume unbounded joins across bound variables; D-27
  deliberately excludes joins from the everyday query surface (they exist only via `nodus-
  algo`'s explicit `hash_join`, D-28) — a conformant implementation would have to support
  join-heavy multi-pattern `MATCH` clauses nodus has no execution plan for.
- nodus's set-valued execution model (`docs/design/04-query-and-operators.md` §2: a
  variable is set-valued until gathered, filtered per-row, or joined) doesn't correspond
  1:1 to GQL's per-row binding-table model; a syntax that *looked* GQL-conformant would
  silently misrepresent what actually executes.

## 2. Surface grammar (illustrative, not a formal spec)

```
Query        ::= MatchClause WhereClause? ReturnClause
MatchClause  ::= "MATCH" Pattern ("," Pattern)*
Pattern      ::= NodePattern (Hop | HyperHop)*
NodePattern  ::= "(" Variable? LabelSpec? ")"
Hop          ::= "-" EdgeSpec "->" NodePattern         -- binary edge, Direction::Out
              |  "<-" EdgeSpec "-" NodePattern          -- binary edge, Direction::In
EdgeSpec     ::= "[" ":" RelationName VarLenSpec? "]"
VarLenSpec   ::= "*" IntLiteral? ".." IntLiteral?        -- Reach(min, max), D-29''
HyperHop     ::= "=[" ":" HyperTypeName "{" RoleBinding ("," RoleBinding)* "}" "]="
RoleBinding  ::= RoleName ":" Variable
WhereClause  ::= "WHERE" Predicate ("AND" Predicate)*
Predicate    ::= Variable "." ColumnName Op Literal
ReturnClause ::= "RETURN" ReturnItem ("," ReturnItem)*
ReturnItem   ::= Variable ("." ColumnName)? | "COUNT(" Variable ")"
```

This is deliberately small — it covers exactly the operator set D-27 already built (label
scan via `LabelSpec`, expand via `Hop`, `Reach` via `VarLenSpec`, hyper-expand and role
intersection via `HyperHop`, mask filter via `WHERE`, gather/project/count via `RETURN`) and
nothing else. No subqueries, no `OPTIONAL MATCH`, no aggregation beyond `COUNT`, no `CREATE`/
`DELETE` (queries are read-only; mutation stays on the Rust/Python builder API). Extending
this grammar should mean extending the builder first (D-27/D-28), not the other way around —
the language must never promise something the engine can't do.

## 3. The hyperedge pattern extension (`HyperHop`)

This is the one construct with no GQL precedent, because GQL has no hyperedge concept. The
design goal, matching D-11/D-27: a hyperedge type declares roles, and a query should be able
to state "these variables play these roles in the same hyperedge instance" directly, without
the user manually composing `vxm`/intersection calls.

```
MATCH (a), (b)
     =[:Sale {buyer: a, seller: b}]=
RETURN a, b
```

**Compiles to** (D-27's actual API, `crates/nodus-algo/src/query.rs`):

```rust
let buyers  = Query::from_vertices(&snapshot, [a]).unwrap();
let sellers = Query::from_vertices(&snapshot, [b]).unwrap();
let qualifying = HyperEdgeQuery::from_role(&snapshot, "Sale", "buyer", a)
    .unwrap()
    .and_role("seller", b)
    .unwrap();
```

i.e. the canonical "Alice as buyer AND Bob as seller" golden query
(`crates/nodus-algo/tests/golden_queries.rs`) *is* the hyperedge pattern extension's worked
example — the syntax above is not a new capability, it is a name for a capability the engine
has had since D-27.

**A hyperedge pattern with three or more roles** conjoins the same way `HyperEdgeQuery::
and_role` chains (`=[:Meeting {organizer: a, attendee: b, attendee: c}]=`) — each additional
role binding is another `and_role` call, per §5 of `docs/design/04-query-and-operators.md`'s
generalisation ("a conjunction of role constraints on one hyperedge type is a chain of
`eWiseMult`").

**A hyperedge pattern with an unbound role** (`=[:Sale {buyer: a, seller: ?}]=`, no variable
on `seller`) is `incident`/`members` (D-13'' `incident(v,T,r)`), not `HyperEdgeQuery` — the
grammar needs to disambiguate these two cases at parse time (fully-bound roles →
`HyperEdgeQuery`; one bound role → `incident`/`members`), which is a real grammar/compiler
design question this sketch flags rather than resolves.

## 4. What variable-length hops mean here (D-29'' inherited, not redefined)

`(a)-[:Knows*1..3]->(b)` compiles directly to
`Query::reach(&["Knows"], 1, MaxHops::Bounded(3), Direction::Out)`
(`crates/nodus-algo/src/query.rs`). This inherits D-29'' exactly: WALK semantics, cycles
legal, endpoints deduplicated per vertex, not per path — the language does not, and must
not, promise path enumeration (that stays v2-of-v2 / genuinely future work, per D-29'''s own
"paths are not enumerated" line). `*1..` (open-ended) compiles to
`MaxHops::Unbounded`, using the visited-mask closure.

## 5. What this deliberately excludes

- **Joins are not exposed in `MATCH`.** Two independent `MATCH` clauses joined on a shared
  variable would require exactly the query-planning D-28 already flagged as unenforceable
  without real multi-variable binding scope (`docs/V0-SCAFFOLD-STATUS.md`'s D-28 section).
  Until that exists, a query needing a join should say so structurally (two named
  sub-results, explicitly joined) rather than pretend `MATCH (a)... , (b)...` silently joins
  them the way GQL's binding table would.
- **No write operations.** `CREATE`/`SET`/`DELETE` are out of scope for a query language
  layered over a read-only builder; mutation is the Rust/Python `Database::commit` API,
  unchanged.
- **No cost-based query planning.** The grammar compiles to a straight-line D-28 `Plan`
  (`crates/nodus-algo/src/plan.rs`) in source order — no reordering, no join-order
  selection. This matches D-28's own current scope exactly, not a new limitation invented
  here.

## 6. Status and next step, stated honestly

Nothing in this document has been built, and per D-31 nothing should be until v2 is
actually funded. The concrete, useful next step if v2 work is ever taken up: a parser from
this grammar sketch into `nodus-algo`'s existing `PlanOp`/`Query` builder calls — a
translation layer, not a new execution engine, since every construct above already has a
tested implementation to compile down to.
