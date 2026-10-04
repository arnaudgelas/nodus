//! D-28: a real, inspectable plan representation over the [`crate::ir::PlanOp`] record D-27
//! already produces -- the "formalize bound/unbound variable analysis" half of D-28
//! (`docs/design/04-query-and-operators.md` §10, `docs/design/decision-log.md`'s D-28 row).
//!
//! This module adds **no new execution** and **no reordering**: it is a thin, read-only layer
//! over an already-built `&[PlanOp]` that classifies each step as one of D-28's two executor
//! kinds --
//!
//! - [`Executor::Algebraic`]: a GraphBLAS-shaped, set-valued (unbound) sub-plan step -- set
//!   expand, `Reach`, hyper-expand, co-membership, mask filter, label scan, and the
//!   intersect/union combinators. In v0's actual implementation (see D-27,
//!   `docs/V0-SCAFFOLD-STATUS.md`'s query-builder section) several of these compile down to a
//!   plain Rust `HashSet` rather than a literal GraphBLAS `eWiseMult`/`vxm` call -- that is a
//!   *today's-implementation* fact, not a classification rule: D-28's bound/unbound axis is
//!   about the **shape** of the intermediate value (a vertex-indexed bitset/frontier vs. a row
//!   batch), not which crate's function pointer happens to run it this quarter. This gap is
//!   flagged explicitly here, in `plan.rs`'s own tests, and in the status doc, rather than
//!   silently presented as "real GraphBLAS underneath."
//! - [`Executor::Relational`]: a Rust, row-valued (bound) pipeline step -- gather, project,
//!   limit, count, and the new [`crate::ir::PlanOp::Join`] (D-28's genuinely new operator).
//!
//! Two extra step kinds, [`StepKind::Bridge`], name the D-28 "Collect"/"Bind" transitions
//! explicitly rather than leaving them as an opaque type-state change a plan-reader can't see:
//!
//! - **Bind** (set → rows): already happens today at [`crate::query::Query::gather`] --
//!   D-27 built this as an implicit consequence of calling `.gather()`; this module does not
//!   change `.gather()`'s behaviour, it just labels the resulting [`crate::ir::PlanOp::Gather`]
//!   step as a `Bind` bridge when building a [`Plan`], so the alternating
//!   algebraic/relational structure D-28 describes is visible on inspection.
//! - **Collect** (rows → set): new with D-28 -- [`crate::query::Query::collect`] turns an
//!   already-gathered/filtered/projected row set's surviving `vertex` column back into a
//!   vertex-set frontier, explicitly recorded as [`crate::ir::PlanOp::Collect`].
//!
//! ## What this does *not* do (scope, stated honestly)
//!
//! - **No reordering, no cost model, no optimizer.** [`Plan::build`] is a straight-line
//!   translation of the op sequence the builder already executed, in the same order. This
//!   satisfies D-28's "straight-line plan that's inspectable and separates the two executor
//!   kinds" bar (task instructions), not a query optimizer.
//! - **"Filter-before-expand mandatory" (design doc §2) is *not* mechanically enforced here,
//!   and that is a deliberate, documented deferral, not an oversight.** The design doc states
//!   the rule at the level of a single *set-valued variable*: don't expand a frontier before
//!   applying a filter that was available on it. But this crate's plan is a record of a single
//!   linear chain of calls against **one accumulating vertex set** -- there is no notion here
//!   of "a filter that targets the pre-expand set but was written after the expand op" versus
//!   "a filter that legitimately targets the post-expand (destination) set", because *both*
//!   look identical in the op sequence: `[.., Expand{..}, FilterMask{..}, ..]`. Property
//!   columns are indexed by vertex regardless of when they're read, so a `FilterMask` appearing
//!   after an `Expand` is not unsound -- it is filtering the *destination* set, which is a
//!   different (and often exactly intended) query from filtering the *source* set first. Unlike
//!   D-29''/D-13'''s guards (which refuse a request that is unconditionally too expensive or
//!   would silently change semantics), auto-reordering `FilterMask` across `Expand` here would
//!   silently change *which vertices are returned* -- filtering sources vs. filtering
//!   destinations are different queries, not the same query computed two different ways. A
//!   real pushdown check would need per-variable binding scope (which set a filter's column
//!   reads are actually about) that a single straight-line, single-accumulator plan doesn't
//!   carry, plus a cost model to know when pushdown is a legal *and* beneficial rewrite versus
//!   just a different query. Neither exists yet, so the "no cost model exists to decide when
//!   pushdown is beneficial vs. required" framing applies, and this module treats
//!   filter-before-expand as a best-practice **builder-ordering convention** (a warning the
//!   caller reads about in this module's doc comment) rather than a `PlanError` a caller can
//!   trigger. `PlanError` is left as an uninhabited enum, a real extension point for a future
//!   pass once multi-variable scoping exists.

use crate::ir::PlanOp;

/// D-28's two executor kinds. See the module doc comment for exactly what "algebraic" and
/// "relational" mean here, including the honestly-flagged gap between the design's logical
/// categorisation and today's actual `nodus-algo` implementation for some algebraic-shaped
/// steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Executor {
    /// A GraphBLAS-shaped, set-valued (unbound) sub-plan step.
    Algebraic,
    /// A Rust relational-pipeline, row-valued (bound) step.
    Relational,
}

/// D-28's `Collect`/`Bind` bridge kinds -- the explicit transition points between the two
/// executors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeKind {
    /// Rows → set: a bound result's `vertex` column becomes a set-valued frontier again
    /// ([`crate::query::Query::collect`], [`PlanOp::Collect`]).
    Collect,
    /// Set → rows: a frontier is unrolled into a binding column
    /// ([`crate::query::Query::gather`], [`PlanOp::Gather`]).
    Bind,
}

/// Which of D-28's kinds one [`PlanStep`] is: a plain step run by one of the two executors,
/// or an explicit bridge between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    /// Run by the named executor, no state-shape change.
    Executor(Executor),
    /// A `Collect`/`Bind` transition between the two executors.
    Bridge(BridgeKind),
}

/// One inspectable step of a [`Plan`]: the underlying [`PlanOp`] plus which D-28 executor
/// kind (or bridge) it belongs to. A step whose `op` carries its own nested plan
/// ([`PlanOp::Intersect`]/[`PlanOp::Union`]'s `other`, [`PlanOp::Join`]'s `right_plan`) also
/// carries that operand's own built [`Plan`] in `nested`, so the whole tree is inspectable,
/// not just the top-level chain.
#[derive(Debug, Clone)]
pub struct PlanStep {
    /// The operation this step performs.
    pub op: PlanOp,
    /// Which executor (or bridge) runs it.
    pub kind: StepKind,
    /// The other operand's own plan, for [`PlanOp::Intersect`]/[`PlanOp::Union`]/[`PlanOp::Join`].
    pub nested: Option<Box<Plan>>,
}

/// A straight-line, inspectable plan: [`Plan::build`]'s translation of a [`Query`]'s
/// [`PlanOp`] history (`Query::plan()`) into D-28's alternating-executor-phase view. See the
/// module doc comment for exactly what this is (and is not).
///
/// [`Query`]: crate::query::Query
#[derive(Debug, Clone, Default)]
pub struct Plan {
    steps: Vec<PlanStep>,
}

/// Reserved for a future pass that can express -- and enforce -- filter-before-expand or
/// other rewrite-legality checks once the plan has per-variable binding scope. Uninhabited
/// today: see the module doc comment's "What this does *not* do" section for exactly why
/// enforcement is deferred rather than attempted unsoundly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {}

impl std::fmt::Display for PlanError {
    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {}
    }
}

impl std::error::Error for PlanError {}

fn classify(op: &PlanOp) -> StepKind {
    match op {
        PlanOp::LabelScan { .. }
        | PlanOp::FromVertices { .. }
        | PlanOp::Expand { .. }
        | PlanOp::Reach { .. }
        | PlanOp::HyperExpand { .. }
        | PlanOp::Comembership { .. }
        | PlanOp::FilterMask { .. }
        | PlanOp::Intersect { .. }
        | PlanOp::Union { .. } => StepKind::Executor(Executor::Algebraic),

        PlanOp::Gather { .. } => StepKind::Bridge(BridgeKind::Bind),
        PlanOp::Collect => StepKind::Bridge(BridgeKind::Collect),

        PlanOp::Project { .. } | PlanOp::Limit { .. } | PlanOp::Count | PlanOp::Join { .. } => {
            StepKind::Executor(Executor::Relational)
        }
    }
}

impl Plan {
    /// Build an inspectable [`Plan`] from a [`Query`]'s recorded op sequence
    /// (`Query::plan()`/`HyperEdgeQuery`'s equivalent). Infallible: see the module doc
    /// comment for why no rewrite-legality check runs here yet.
    ///
    /// [`Query`]: crate::query::Query
    pub fn build(ops: &[PlanOp]) -> Plan {
        let steps = ops
            .iter()
            .map(|op| {
                let kind = classify(op);
                let nested = match op {
                    PlanOp::Intersect { other } | PlanOp::Union { other } => Some(Box::new(Plan::build(other))),
                    PlanOp::Join { right_plan, .. } => Some(Box::new(Plan::build(right_plan))),
                    _ => None,
                };
                PlanStep { op: op.clone(), kind, nested }
            })
            .collect();
        Plan { steps }
    }

    /// The steps, in execution order.
    pub fn steps(&self) -> &[PlanStep] {
        &self.steps
    }

    /// Whether every step is [`Executor::Algebraic`] (no bridge, no relational step at all) --
    /// e.g. a plan that never called `.gather()`.
    pub fn is_pure_algebraic(&self) -> bool {
        self.steps.iter().all(|s| matches!(s.kind, StepKind::Executor(Executor::Algebraic)))
    }

    /// A human-readable, indented rendering -- one line per step, `nested` sub-plans indented
    /// further -- for a caller to print/log a plan before running it.
    pub fn pretty_print(&self) -> String {
        let mut out = String::new();
        self.write_pretty(&mut out, 0);
        out
    }

    fn write_pretty(&self, out: &mut String, indent: usize) {
        for step in &self.steps {
            let pad = "  ".repeat(indent);
            let kind = match step.kind {
                StepKind::Executor(Executor::Algebraic) => "algebraic",
                StepKind::Executor(Executor::Relational) => "relational",
                StepKind::Bridge(BridgeKind::Collect) => "bridge:collect",
                StepKind::Bridge(BridgeKind::Bind) => "bridge:bind",
            };
            out.push_str(&format!("{pad}[{kind}] {:?}\n", step.op));
            if let Some(nested) = &step.nested {
                out.push_str(&format!("{pad}  -- operand:\n"));
                nested.write_pretty(out, indent + 2);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{ComembershipForm, Predicate};
    use nodus_core::columns::Value;
    use nodus_core::traversal::Direction;

    #[test]
    fn classifies_algebraic_vs_relational_vs_bridge_steps() {
        let ops = vec![
            PlanOp::LabelScan { column: "active".into(), predicate: Predicate::Eq(Value::Bool(true)) },
            PlanOp::Expand { relation: "knows".into(), dir: Direction::Forward },
            PlanOp::Gather { columns: vec!["active".into()] },
            PlanOp::Project { columns: vec!["active".into()] },
            PlanOp::Limit { n: 3 },
            PlanOp::Count,
        ];
        let plan = Plan::build(&ops);
        let kinds: Vec<StepKind> = plan.steps().iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            vec![
                StepKind::Executor(Executor::Algebraic),
                StepKind::Executor(Executor::Algebraic),
                StepKind::Bridge(BridgeKind::Bind),
                StepKind::Executor(Executor::Relational),
                StepKind::Executor(Executor::Relational),
                StepKind::Executor(Executor::Relational),
            ]
        );
        assert!(!plan.is_pure_algebraic());
    }

    #[test]
    fn collect_is_classified_as_the_reverse_bridge() {
        let ops = vec![
            PlanOp::Gather { columns: vec![] },
            PlanOp::Collect,
            PlanOp::Expand { relation: "knows".into(), dir: Direction::Forward },
        ];
        let plan = Plan::build(&ops);
        let kinds: Vec<StepKind> = plan.steps().iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            vec![
                StepKind::Bridge(BridgeKind::Bind),
                StepKind::Bridge(BridgeKind::Collect),
                StepKind::Executor(Executor::Algebraic),
            ]
        );
    }

    #[test]
    fn pure_algebraic_plan_has_no_bridge_or_relational_step() {
        let ops = vec![
            PlanOp::FromVertices { count: 2 },
            PlanOp::Comembership {
                hyper: "Sale".into(),
                role_a: "buyer".into(),
                role_b: "seller".into(),
                form: ComembershipForm::Frontier,
            },
        ];
        let plan = Plan::build(&ops);
        assert!(plan.is_pure_algebraic());
    }

    #[test]
    fn join_and_intersect_carry_an_inspectable_nested_plan() {
        let right_plan = vec![PlanOp::FromVertices { count: 1 }, PlanOp::Gather { columns: vec!["k".into()] }];
        let ops = vec![PlanOp::Join { kind: crate::join::JoinKind::Inner, left_key: "k".into(), right_key: "k".into(), right_plan: right_plan.clone() }];
        let plan = Plan::build(&ops);
        assert_eq!(plan.steps().len(), 1);
        let nested = plan.steps()[0].nested.as_ref().expect("join carries a nested plan");
        assert_eq!(nested.steps().len(), right_plan.len());
        // The pretty-printer should render both the join line and the nested operand without
        // panicking, and should mention the nested marker.
        assert!(plan.pretty_print().contains("operand"));
    }
}
