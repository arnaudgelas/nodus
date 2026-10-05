//! The additive ordered predicates (`Lt/Le/Gt/Ge`): the compiled fast path must agree with
//! `Predicate::matches` on every input, and `matches` with an independent reading of the
//! rule (numbers as numbers, strings bytewise, null and mixed kinds never match).

use nodus_algo::ir::Value;
use nodus_algo::{CompiledPredicate, Predicate};

fn values() -> Vec<Option<Value>> {
    vec![
        None,
        Some(Value::Null),
        Some(Value::I64(-3)),
        Some(Value::I64(0)),
        Some(Value::I64(7)),
        Some(Value::F64(-3.0)),
        Some(Value::F64(6.5)),
        Some(Value::F64(7.0)),
        Some(Value::F64(f64::NAN)),
        Some(Value::String("a".into())),
        Some(Value::String("b".into())),
        Some(Value::Bool(false)),
        Some(Value::Bool(true)),
        Some(Value::Timestamp(5)),
        Some(Value::Timestamp(9)),
        Some(Value::Bytes(vec![1])),
    ]
}

fn numeric(v: &Value) -> Option<f64> {
    match v {
        Value::I64(x) => Some(*x as f64),
        Value::F64(x) => Some(*x),
        _ => None,
    }
}

/// Independent reading of the rule, per target kind.
fn expected(op: &str, v: Option<&Value>, t: &Value) -> bool {
    let Some(v) = v else { return false };
    let ord = if let (Some(a), Some(b)) = (numeric(v), numeric(t)) {
        a.partial_cmp(&b)
    } else {
        match (v, t) {
            (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
            (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
            (Value::Timestamp(a), Value::Timestamp(b)) => Some(a.cmp(b)),
            _ => None,
        }
    };
    let Some(o) = ord else { return false };
    match op {
        "lt" => o.is_lt(),
        "le" => o.is_le(),
        "gt" => o.is_gt(),
        _ => o.is_ge(),
    }
}

#[test]
fn ordered_predicates_agree_with_the_rule_and_with_their_compiled_form() {
    let targets = [
        Value::I64(0),
        Value::I64(7),
        Value::F64(6.5),
        Value::F64(f64::NAN),
        Value::String("a".into()),
        Value::Bool(false),
        Value::Timestamp(5),
        Value::Bytes(vec![1]),
        Value::Null,
    ];
    for t in &targets {
        let preds: [(&str, Predicate); 4] = [
            ("lt", Predicate::Lt(t.clone())),
            ("le", Predicate::Le(t.clone())),
            ("gt", Predicate::Gt(t.clone())),
            ("ge", Predicate::Ge(t.clone())),
        ];
        for (op, p) in &preds {
            let c = CompiledPredicate::compile(p);
            for v in values() {
                let want = expected(op, v.as_ref(), t);
                assert_eq!(p.matches(v.as_ref()), want, "{op} {v:?} vs {t:?}");
                assert_eq!(c.matches(v.as_ref()), want, "compiled {op} {v:?} vs {t:?}");
            }
        }
    }
}
