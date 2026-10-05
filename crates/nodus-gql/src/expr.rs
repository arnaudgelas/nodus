//! Scalar expressions: arithmetic, string concatenation, comparison, boolean logic and a
//! small set of built-in functions, for `RETURN`, `WHERE` and `ORDER BY` (the *shaping* lane;
//! see [`crate::shape`]).
//!
//! # Grammar (lowest to highest precedence)
//!
//! ```text
//! expr  := xor { OR xor }
//! xor   := and { XOR and }
//! and   := not { AND not }
//! not   := NOT not | cmp
//! cmp   := add [ (= | <> | != | < | <= | > | >=) add | IS [NOT] NULL ]   (not chainable)
//! add   := mul { (+ | - | '||') mul }
//! mul   := unary { (* | / | %) unary }
//! unary := - unary | + unary | primary
//! primary := literal | NULL | ( expr ) | var | var.col | fn(expr, ..) | AGG(var) | AGG(var.col)
//! ```
//!
//! # Semantics
//!
//! * Values are the engine's: integer, float, string, boolean, timestamp, bytes, plus vertices
//!   and edges (identities) and null. Evaluation is **three-valued**: `NULL` propagates through
//!   arithmetic, comparison and concatenation; `AND`/`OR` follow Kleene logic and short-circuit
//!   (`false AND x` and `true OR x` never evaluate `x`); a `WHERE` keeps a row only when its
//!   expression is exactly `true`.
//! * `=`/`<>` of two values of different kinds is `false`/`true` (a type mismatch is "not
//!   equal", like the engine's `Eq`); `<`, `<=`, `>`, `>=` of an incomparable pair (mixed kinds,
//!   NaN, bytes, vertices) is `NULL`. Integers and floats compare as numbers.
//! * Arithmetic is checked: integer overflow, division or remainder by zero and a non-finite
//!   float result are [`GqlError::Eval`], never a wrap or a silent `inf`. Integer `/` truncates
//!   toward zero; `%` takes the sign of the dividend. `+` and `||` concatenate two strings;
//!   mixing kinds is an `Eval` error (use `tostring`).
//! * Built-ins: `size`/`length`/`char_length` (characters of a string), `abs`, `lower`,
//!   `upper`, `trim`, `substring(s, start [, len])` (0-based, in characters), `coalesce`,
//!   `floor`, `ceil`, `round` (half away from zero), `tostring`, `tointeger`, `tofloat`. An
//!   unknown function or a wrong argument count is a [`GqlError::Bind`] at compile time.
//! * Type errors that depend on data (`p.age + 'x'`) surface as `Eval` when a row reaches
//!   them; a `NULL` operand makes the result `NULL` before any kind check.
//! * Write `a < -1` with a space: `<-` lexes as the reverse-hop arrow (the parser repairs the
//!   common case `a.x <-1`, treating it as `a.x < -1`).

use std::cmp::Ordering;
use std::fmt;

use nodus::Value;

use crate::ast::{AggFn, Literal};
use crate::binder::Cell;
use crate::error::{syntax, GqlError, Result};
use crate::lexer::Token;
use crate::value::compare;

/// A binary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BinOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Mod,
    /// `||`
    Concat,
    /// `=`
    Eq,
    /// `<>` / `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `AND`
    And,
    /// `OR`
    Or,
    /// `XOR`
    Xor,
}

impl BinOp {
    fn text(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Mod => "%",
            BinOp::Concat => "||",
            BinOp::Eq => "=",
            BinOp::Ne => "<>",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "AND",
            BinOp::Or => "OR",
            BinOp::Xor => "XOR",
        }
    }
}

/// An aggregate function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AggKind {
    /// `COUNT(var)`
    Count,
    /// `SUM(var.col)`
    Sum,
    /// `AVG(var.col)`
    Avg,
    /// `MIN(var.col)`
    Min,
    /// `MAX(var.col)`
    Max,
}

impl AggKind {
    /// The `ast` aggregate this maps to (`None` for `COUNT`).
    pub(crate) fn agg_fn(self) -> Option<AggFn> {
        match self {
            AggKind::Count => None,
            AggKind::Sum => Some(AggFn::Sum),
            AggKind::Avg => Some(AggFn::Avg),
            AggKind::Min => Some(AggFn::Min),
            AggKind::Max => Some(AggFn::Max),
        }
    }
    fn text(self) -> &'static str {
        match self {
            AggKind::Count => "COUNT",
            AggKind::Sum => "SUM",
            AggKind::Avg => "AVG",
            AggKind::Min => "MIN",
            AggKind::Max => "MAX",
        }
    }
}

/// A built-in scalar function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Func {
    /// `size` / `length` / `char_length`: characters of a string.
    Size,
    /// `abs`
    Abs,
    /// `lower`
    Lower,
    /// `upper`
    Upper,
    /// `trim`
    Trim,
    /// `substring(s, start [, len])`
    Substring,
    /// `coalesce(a, b, ..)`
    Coalesce,
    /// `floor`
    Floor,
    /// `ceil`
    Ceil,
    /// `round`
    Round,
    /// `tostring`
    ToString,
    /// `tointeger`
    ToInteger,
    /// `tofloat`
    ToFloat,
}

/// Name, function, minimum and maximum argument count.
const FUNCS: &[(&str, Func, usize, usize)] = &[
    ("size", Func::Size, 1, 1),
    ("length", Func::Size, 1, 1),
    ("char_length", Func::Size, 1, 1),
    ("abs", Func::Abs, 1, 1),
    ("lower", Func::Lower, 1, 1),
    ("upper", Func::Upper, 1, 1),
    ("trim", Func::Trim, 1, 1),
    ("substring", Func::Substring, 2, 3),
    ("coalesce", Func::Coalesce, 1, usize::MAX),
    ("floor", Func::Floor, 1, 1),
    ("ceil", Func::Ceil, 1, 1),
    ("round", Func::Round, 1, 1),
    ("tostring", Func::ToString, 1, 1),
    ("tointeger", Func::ToInteger, 1, 1),
    ("tofloat", Func::ToFloat, 1, 1),
];

impl Func {
    fn name(self) -> &'static str {
        FUNCS.iter().find(|f| f.1 == self).map_or("?", |f| f.0)
    }
}

/// A scalar expression.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Expr {
    /// `NULL`
    Null,
    /// A literal.
    Lit(Literal),
    /// A variable: a vertex or edge identity (or null for an unmatched `OPTIONAL MATCH`).
    Var(String),
    /// `var.column`
    Prop(String, String),
    /// Unary minus.
    Neg(Box<Expr>),
    /// `NOT e`
    Not(Box<Expr>),
    /// `e IS NULL` (`false`) / `e IS NOT NULL` (`true`).
    IsNull(Box<Expr>, bool),
    /// A binary operation.
    Bin(BinOp, Box<Expr>, Box<Expr>),
    /// A built-in function call.
    Func(Func, Vec<Expr>),
    /// An aggregate: only valid as a whole `RETURN` item.
    Agg(AggKind, String, Option<String>),
    /// Internal: the `n`-th output column of a grouped query (used to evaluate `ORDER BY`
    /// over aggregated rows). The parser never produces it.
    Col(usize),
}

impl Expr {
    /// Every variable the expression mentions, in order of first appearance.
    pub fn vars(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.collect_vars(&mut out);
        out
    }

    fn collect_vars(&self, out: &mut Vec<String>) {
        let mut push = |v: &String| {
            if !out.contains(v) {
                out.push(v.clone());
            }
        };
        match self {
            Expr::Var(v) | Expr::Prop(v, _) | Expr::Agg(_, v, _) => push(v),
            Expr::Neg(e) | Expr::Not(e) | Expr::IsNull(e, _) => e.collect_vars(out),
            Expr::Bin(_, a, b) => {
                a.collect_vars(out);
                b.collect_vars(out);
            }
            Expr::Func(_, args) => args.iter().for_each(|a| a.collect_vars(out)),
            Expr::Null | Expr::Lit(_) | Expr::Col(_) => {}
        }
    }

    /// Whether an aggregate occurs anywhere in the expression.
    pub fn has_agg(&self) -> bool {
        match self {
            Expr::Agg(..) => true,
            Expr::Neg(e) | Expr::Not(e) | Expr::IsNull(e, _) => e.has_agg(),
            Expr::Bin(_, a, b) => a.has_agg() || b.has_agg(),
            Expr::Func(_, args) => args.iter().any(Expr::has_agg),
            Expr::Null | Expr::Lit(_) | Expr::Var(_) | Expr::Prop(..) | Expr::Col(_) => false,
        }
    }

    /// Rebuild the expression bottom-up: `f` may replace any node (returning `Some`), in which
    /// case that replacement is final and its children are not visited.
    pub(crate) fn rewrite(&self, f: &mut dyn FnMut(&Expr) -> Result<Option<Expr>>) -> Result<Expr> {
        if let Some(r) = f(self)? {
            return Ok(r);
        }
        let b = |e: &Expr, f: &mut dyn FnMut(&Expr) -> Result<Option<Expr>>| e.rewrite(f).map(Box::new);
        Ok(match self {
            Expr::Neg(e) => Expr::Neg(b(e, f)?),
            Expr::Not(e) => Expr::Not(b(e, f)?),
            Expr::IsNull(e, n) => Expr::IsNull(b(e, f)?, *n),
            Expr::Bin(op, x, y) => Expr::Bin(*op, b(x, f)?, b(y, f)?),
            Expr::Func(func, args) => {
                Expr::Func(*func, args.iter().map(|a| a.rewrite(f)).collect::<Result<Vec<_>>>()?)
            }
            other => other.clone(),
        })
    }

    /// Split a top-level `AND` chain into its conjuncts.
    pub(crate) fn conjuncts(self) -> Vec<Expr> {
        match self {
            Expr::Bin(BinOp::And, a, b) => {
                let mut v = a.conjuncts();
                v.extend(b.conjuncts());
                v
            }
            other => vec![other],
        }
    }
}

fn neg(e: Expr) -> Expr {
    match e {
        Expr::Lit(Literal::Int(n)) if n.checked_neg().is_some() => Expr::Lit(Literal::Int(-n)),
        Expr::Lit(Literal::Float(x)) => Expr::Lit(Literal::Float(-x)),
        other => Expr::Neg(Box::new(other)),
    }
}

impl fmt::Display for Expr {
    /// The canonical text used as a default column name: variables and `var.col` as written,
    /// aggregates upper-cased (`COUNT(p)`, `SUM(p.age)`), functions lower-cased, binary
    /// operands that are themselves binary parenthesised.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let operand = |e: &Expr, f: &mut fmt::Formatter<'_>| -> fmt::Result {
            if matches!(e, Expr::Bin(..)) {
                write!(f, "({e})")
            } else {
                write!(f, "{e}")
            }
        };
        match self {
            Expr::Null => write!(f, "NULL"),
            Expr::Lit(Literal::Bool(b)) => write!(f, "{b}"),
            Expr::Lit(Literal::Int(n)) => write!(f, "{n}"),
            Expr::Lit(Literal::Float(x)) => write!(f, "{x:?}"),
            Expr::Lit(Literal::Str(s)) => write!(f, "'{}'", s.replace('\'', "''")),
            Expr::Var(v) => write!(f, "{v}"),
            Expr::Prop(v, c) => write!(f, "{v}.{c}"),
            Expr::Neg(e) => {
                write!(f, "-")?;
                operand(e, f)
            }
            Expr::Not(e) => {
                write!(f, "NOT ")?;
                operand(e, f)
            }
            Expr::IsNull(e, n) => {
                operand(e, f)?;
                write!(f, " IS {}NULL", if *n { "NOT " } else { "" })
            }
            Expr::Bin(op, a, b) => {
                operand(a, f)?;
                write!(f, " {} ", op.text())?;
                operand(b, f)
            }
            Expr::Func(func, args) => {
                write!(f, "{}(", func.name())?;
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{a}")?;
                }
                write!(f, ")")
            }
            Expr::Agg(k, v, None) => write!(f, "{}({v})", k.text()),
            Expr::Agg(k, v, Some(c)) => write!(f, "{}({v}.{c})", k.text()),
            Expr::Col(i) => write!(f, "#{i}"),
        }
    }
}

// --------------------------------------------------------------------------------------
// Parsing
// --------------------------------------------------------------------------------------

/// Words that cannot start an operand: they delimit clauses, so reaching one where an
/// expression is required is a syntax error rather than an unbound variable.
const RESERVED: &[&str] = &[
    "AS", "ORDER", "BY", "SKIP", "OFFSET", "LIMIT", "ASC", "ASCENDING", "DESC", "DESCENDING", "NULLS", "DISTINCT",
    "UNION", "OPTIONAL", "MATCH", "RETURN", "WHERE", "WITH", "CALL", "AND", "OR", "XOR", "NOT", "IS", "FIRST", "LAST",
];

/// Most operators / nestings one expression may contain. Expression trees are evaluated and
/// dropped recursively, so an unbounded `a AND b AND ..` chain or `((((..` would overflow the
/// stack; past this budget the parser refuses with a positioned syntax error instead.
const MAX_EXPR_OPS: usize = 1024;

struct P<'a> {
    toks: &'a [(Token, usize)],
    i: usize,
    budget: usize,
    /// Depth of `or()` nesting (1 is the top level of the expression).
    nest: usize,
    /// Stop a top-level `AND` chain before a `[NOT] EXISTS { .. }` conjunct ([`parse_where`]).
    stop_exists: bool,
    /// A top-level `OR` / `XOR` was consumed.
    top_or: bool,
}

/// What [`parse_where`] saw besides the expression.
pub(crate) struct WhereInfo {
    /// The expression has a top-level `OR` / `XOR` (so it cannot be one conjunct among others
    /// without parentheses).
    pub(crate) top_or: bool,
}

/// Parse one expression starting at token `*i`; on success `*i` is the first token after it.
pub(crate) fn parse(toks: &[(Token, usize)], i: &mut usize) -> Result<Expr> {
    let mut p = P { toks, i: *i, budget: MAX_EXPR_OPS, nest: 0, stop_exists: false, top_or: false };
    let e = p.or()?;
    *i = p.i;
    Ok(e)
}

/// Like [`parse`], for a `WHERE`: the top-level `AND` chain stops before a `[NOT] EXISTS { .. }`
/// conjunct, which the caller parses as a pattern predicate. An `OR` / `XOR` at the top level
/// next to such a conjunct is refused rather than mis-associated.
pub(crate) fn parse_where(toks: &[(Token, usize)], i: &mut usize) -> Result<(Expr, WhereInfo)> {
    let mut p = P { toks, i: *i, budget: MAX_EXPR_OPS, nest: 0, stop_exists: true, top_or: false };
    let e = p.or()?;
    *i = p.i;
    Ok((e, WhereInfo { top_or: p.top_or }))
}

/// Whether tokens at `i` start `[NOT] EXISTS {`.
pub(crate) fn exists_at(toks: &[(Token, usize)], i: usize) -> bool {
    let kw = |k: usize, w: &str| matches!(toks.get(k), Some((Token::Ident(s), _)) if s.eq_ignore_ascii_case(w));
    let brace = |k: usize| matches!(toks.get(k), Some((Token::LBrace, _)));
    (kw(i, "EXISTS") && brace(i + 1)) || (kw(i, "NOT") && kw(i + 1, "EXISTS") && brace(i + 2))
}

impl P<'_> {
    fn peek(&self) -> &Token {
        &self.toks[self.i.min(self.toks.len() - 1)].0
    }
    fn pos(&self) -> usize {
        self.toks[self.i.min(self.toks.len() - 1)].1
    }
    fn bump(&mut self) {
        if self.i + 1 < self.toks.len() {
            self.i += 1;
        }
    }
    fn eat(&mut self, t: &Token) -> bool {
        if self.peek() == t {
            self.bump();
            true
        } else {
            false
        }
    }
    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Token::Ident(s) if s.eq_ignore_ascii_case(kw))
    }
    fn eat_kw(&mut self, kw: &str) -> bool {
        let hit = self.is_kw(kw);
        if hit {
            self.bump();
        }
        hit
    }
    fn expect(&mut self, t: Token, what: &str) -> Result<()> {
        if self.eat(&t) {
            Ok(())
        } else {
            syntax(self.pos(), format!("expected {what}, found {:?}", self.peek()))
        }
    }

    /// Spend one unit of the operator/nesting budget.
    fn tick(&mut self) -> Result<()> {
        if self.budget == 0 {
            return syntax(self.pos(), format!("expression too large or too deeply nested (limit {MAX_EXPR_OPS} operators)"));
        }
        self.budget -= 1;
        Ok(())
    }

    fn or(&mut self) -> Result<Expr> {
        self.tick()?;
        self.nest += 1;
        let r = self.or_chain();
        self.nest -= 1;
        r
    }
    fn or_chain(&mut self) -> Result<Expr> {
        let mut e = self.xor()?;
        while self.eat_kw("OR") {
            self.top_or |= self.nest == 1;
            self.tick()?;
            e = Expr::Bin(BinOp::Or, Box::new(e), Box::new(self.xor()?));
        }
        Ok(e)
    }
    fn xor(&mut self) -> Result<Expr> {
        let mut e = self.and()?;
        while self.eat_kw("XOR") {
            self.top_or |= self.nest == 1;
            self.tick()?;
            e = Expr::Bin(BinOp::Xor, Box::new(e), Box::new(self.and()?));
        }
        Ok(e)
    }
    fn and(&mut self) -> Result<Expr> {
        let mut e = self.not()?;
        while self.is_kw("AND") {
            if self.stop_exists && self.nest == 1 && exists_at(self.toks, self.i + 1) {
                if self.top_or {
                    return Err(GqlError::Unsupported(
                        "EXISTS { pattern } next to a top-level OR / XOR: parenthesise the OR".into(),
                    ));
                }
                break;
            }
            self.bump();
            self.tick()?;
            e = Expr::Bin(BinOp::And, Box::new(e), Box::new(self.not()?));
        }
        Ok(e)
    }
    fn not(&mut self) -> Result<Expr> {
        if self.is_kw("EXISTS") && exists_at(self.toks, self.i) {
            return Err(GqlError::Unsupported(
                "EXISTS { pattern } is supported only as a top-level AND conjunct of a WHERE (not under OR, NOT, \
                 parentheses or in an expression)"
                    .into(),
            ));
        }
        if self.eat_kw("NOT") {
            self.tick()?;
            return Ok(Expr::Not(Box::new(self.not()?)));
        }
        self.cmp()
    }
    fn cmp(&mut self) -> Result<Expr> {
        let left = self.add(false)?;
        let (op, rhs_neg) = match self.peek().clone() {
            Token::Eq => (BinOp::Eq, false),
            Token::Ne => (BinOp::Ne, false),
            Token::Ordered(s) => (
                match s.as_str() {
                    "<" => BinOp::Lt,
                    "<=" => BinOp::Le,
                    ">" => BinOp::Gt,
                    _ => BinOp::Ge,
                },
                false,
            ),
            // `a <-1` lexes `<-`: read it as `a < -1`.
            Token::LArrow => (BinOp::Lt, true),
            Token::Ident(s) if s.eq_ignore_ascii_case("IS") => {
                self.bump();
                let not = self.eat_kw("NOT");
                if !self.eat_kw("NULL") {
                    return syntax(self.pos(), format!("expected NULL after IS [NOT], found {:?}", self.peek()));
                }
                return Ok(Expr::IsNull(Box::new(left), not));
            }
            _ => return Ok(left),
        };
        self.bump();
        let right = self.add(rhs_neg)?;
        Ok(Expr::Bin(op, Box::new(left), Box::new(right)))
    }
    fn add(&mut self, pending_neg: bool) -> Result<Expr> {
        let mut e = self.mul(pending_neg)?;
        loop {
            let op = match self.peek() {
                Token::Plus => BinOp::Add,
                Token::Dash => BinOp::Sub,
                // `||` is two adjacent pipes (the lexer has no such token: `|` separates
                // relation names inside `[..]`, where `||` never occurs).
                Token::Pipe
                    if matches!(self.toks.get(self.i + 1), Some((Token::Pipe, p)) if *p == self.pos() + 1) =>
                {
                    self.bump();
                    BinOp::Concat
                }
                _ => return Ok(e),
            };
            self.bump();
            self.tick()?;
            e = Expr::Bin(op, Box::new(e), Box::new(self.mul(false)?));
        }
    }
    fn mul(&mut self, pending_neg: bool) -> Result<Expr> {
        let mut e = self.unary(pending_neg)?;
        loop {
            let op = match self.peek() {
                Token::Star => BinOp::Mul,
                Token::Slash => BinOp::Div,
                Token::Percent => BinOp::Mod,
                _ => return Ok(e),
            };
            self.bump();
            self.tick()?;
            e = Expr::Bin(op, Box::new(e), Box::new(self.unary(false)?));
        }
    }
    fn unary(&mut self, pending_neg: bool) -> Result<Expr> {
        self.tick()?;
        if pending_neg || self.eat(&Token::Dash) {
            return Ok(neg(self.unary(false)?));
        }
        if self.eat(&Token::Plus) {
            return self.unary(false);
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Expr> {
        let pos = self.pos();
        match self.peek().clone() {
            Token::Int(n) => {
                self.bump();
                Ok(Expr::Lit(Literal::Int(n)))
            }
            Token::Float(x) => {
                self.bump();
                Ok(Expr::Lit(Literal::Float(x)))
            }
            Token::Str(s) => {
                self.bump();
                Ok(Expr::Lit(Literal::Str(s)))
            }
            Token::LParen => {
                self.bump();
                let e = self.or()?;
                self.expect(Token::RParen, "')'")?;
                Ok(e)
            }
            Token::Ident(name) => {
                if name.eq_ignore_ascii_case("true") {
                    self.bump();
                    return Ok(Expr::Lit(Literal::Bool(true)));
                }
                if name.eq_ignore_ascii_case("false") {
                    self.bump();
                    return Ok(Expr::Lit(Literal::Bool(false)));
                }
                if name.eq_ignore_ascii_case("null") {
                    self.bump();
                    return Ok(Expr::Null);
                }
                if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(&name)) {
                    return syntax(pos, format!("expected an expression, found keyword {name}"));
                }
                self.bump();
                if self.peek() == &Token::LParen {
                    return self.call(&name, pos);
                }
                if self.eat(&Token::Dot) {
                    match self.peek().clone() {
                        Token::Ident(c) => {
                            self.bump();
                            Ok(Expr::Prop(name, c))
                        }
                        t => syntax(self.pos(), format!("expected a column name after '.', found {t:?}")),
                    }
                } else {
                    Ok(Expr::Var(name))
                }
            }
            t => syntax(pos, format!("expected an expression, found {t:?}")),
        }
    }

    fn call(&mut self, name: &str, pos: usize) -> Result<Expr> {
        let lname = name.to_ascii_lowercase();
        self.expect(Token::LParen, "'('")?;
        let agg = match lname.as_str() {
            "count" => Some(AggKind::Count),
            "sum" => Some(AggKind::Sum),
            "avg" => Some(AggKind::Avg),
            "min" => Some(AggKind::Min),
            "max" => Some(AggKind::Max),
            _ => None,
        };
        if let Some(kind) = agg {
            if self.is_kw("DISTINCT") {
                return Err(GqlError::Unsupported(format!(
                    "{}(DISTINCT ..) is not supported: aggregates already range over distinct bindings (set semantics)",
                    kind.text()
                )));
            }
            if self.peek() == &Token::Star {
                return Err(GqlError::Unsupported("COUNT(*) is not supported: count a variable, e.g. COUNT(p)".into()));
            }
            let var = match self.peek().clone() {
                Token::Ident(v) => {
                    self.bump();
                    v
                }
                t => return syntax(self.pos(), format!("expected a variable, found {t:?}")),
            };
            let col = if self.eat(&Token::Dot) {
                match self.peek().clone() {
                    Token::Ident(c) => {
                        self.bump();
                        Some(c)
                    }
                    t => return syntax(self.pos(), format!("expected a column name, found {t:?}")),
                }
            } else {
                None
            };
            match (kind, &col) {
                (AggKind::Count, Some(_)) => {
                    return Err(GqlError::Unsupported(
                        "COUNT(var.col) is not supported: use COUNT(var) (it counts distinct bindings)".into(),
                    ))
                }
                (k, None) if k != AggKind::Count => {
                    return syntax(self.pos(), format!("{} takes var.column", k.text()));
                }
                _ => {}
            }
            self.expect(Token::RParen, "')'")?;
            return Ok(Expr::Agg(kind, var, col));
        }
        let mut args = Vec::new();
        if self.peek() != &Token::RParen {
            loop {
                args.push(self.or()?);
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
        }
        self.expect(Token::RParen, "')'")?;
        let Some(&(_, func, lo, hi)) = FUNCS.iter().find(|f| f.0 == lname) else {
            return Err(GqlError::Bind(format!(
                "unknown function `{name}` at byte {pos} (known: {})",
                FUNCS.iter().map(|f| f.0).collect::<Vec<_>>().join(", ")
            )));
        };
        if args.len() < lo || args.len() > hi {
            let want = if hi == usize::MAX {
                format!("at least {lo}")
            } else if lo == hi {
                lo.to_string()
            } else {
                format!("{lo} to {hi}")
            };
            return Err(GqlError::Bind(format!("`{lname}` takes {want} argument(s), got {} (byte {pos})", args.len())));
        }
        Ok(Expr::Func(func, args))
    }
}

// --------------------------------------------------------------------------------------
// Evaluation
// --------------------------------------------------------------------------------------

/// What an expression is evaluated against: one binding row.
pub(crate) trait Scope {
    /// The identity (or null) of a variable.
    fn var(&self, name: &str) -> Result<Cell>;
    /// A property of a variable's vertex.
    fn prop(&self, var: &str, col: &str) -> Result<Cell>;
    /// The `i`-th output column (grouped `ORDER BY`).
    fn col(&self, i: usize) -> Result<Cell>;
}

fn is_null(c: &Cell) -> bool {
    matches!(c, Cell::Null | Cell::Value(Value::Null))
}

fn kind(c: &Cell) -> &'static str {
    match c {
        Cell::Null | Cell::Value(Value::Null) => "null",
        Cell::Vertex(_) => "vertex",
        Cell::Edge(_) => "edge",
        Cell::Value(Value::Bool(_)) => "boolean",
        Cell::Value(Value::I64(_)) => "integer",
        Cell::Value(Value::F64(_)) => "float",
        Cell::Value(Value::String(_)) => "string",
        Cell::Value(Value::Bytes(_)) => "bytes",
        Cell::Value(Value::Timestamp(_)) => "timestamp",
        Cell::Path(_) => "path",
        Cell::List(_) => "list",
        Cell::Step(_) => "path step",
    }
}

fn eval_err<T>(m: impl Into<String>) -> Result<T> {
    Err(GqlError::Eval(m.into()))
}

fn int(n: i64) -> Cell {
    Cell::Value(Value::I64(n))
}
fn flt(x: f64) -> Result<Cell> {
    if x.is_finite() {
        Ok(Cell::Value(Value::F64(x)))
    } else {
        eval_err("float result is not finite")
    }
}
fn boolean(b: bool) -> Cell {
    Cell::Value(Value::Bool(b))
}
fn string(s: String) -> Cell {
    Cell::Value(Value::String(s))
}

/// Three-valued truth of a cell: `None` is unknown (null).
fn tri(c: &Cell, what: &str) -> Result<Option<bool>> {
    match c {
        Cell::Null | Cell::Value(Value::Null) => Ok(None),
        Cell::Value(Value::Bool(b)) => Ok(Some(*b)),
        other => eval_err(format!("{what} needs a boolean, found a {}", kind(other))),
    }
}

/// `WHERE` truth: only an exact `true` keeps a row.
pub(crate) fn is_true(c: &Cell) -> Result<bool> {
    Ok(tri(c, "a condition")? == Some(true))
}

/// Evaluate `e` in `sc`.
pub(crate) fn eval(e: &Expr, sc: &dyn Scope) -> Result<Cell> {
    match e {
        Expr::Null => Ok(Cell::Null),
        Expr::Lit(l) => Ok(Cell::Value(crate::binder::literal_value(l))),
        Expr::Var(v) => sc.var(v),
        Expr::Prop(v, c) => sc.prop(v, c),
        Expr::Col(i) => sc.col(*i),
        Expr::Agg(..) => eval_err("an aggregate cannot be evaluated per row"),
        Expr::Neg(x) => match eval(x, sc)? {
            c if is_null(&c) => Ok(Cell::Null),
            Cell::Value(Value::I64(n)) => n.checked_neg().map(int).map_or_else(|| eval_err("integer overflow"), Ok),
            Cell::Value(Value::F64(x)) => flt(-x),
            other => eval_err(format!("cannot negate a {}", kind(&other))),
        },
        Expr::Not(x) => Ok(tri(&eval(x, sc)?, "NOT")?.map_or(Cell::Null, |b| boolean(!b))),
        Expr::IsNull(x, negated) => Ok(boolean(is_null(&eval(x, sc)?) != *negated)),
        Expr::Bin(BinOp::And, a, b) => {
            let l = tri(&eval(a, sc)?, "AND")?;
            if l == Some(false) {
                return Ok(boolean(false));
            }
            let r = tri(&eval(b, sc)?, "AND")?;
            Ok(match (l, r) {
                (_, Some(false)) => boolean(false),
                (Some(true), Some(true)) => boolean(true),
                _ => Cell::Null,
            })
        }
        Expr::Bin(BinOp::Or, a, b) => {
            let l = tri(&eval(a, sc)?, "OR")?;
            if l == Some(true) {
                return Ok(boolean(true));
            }
            let r = tri(&eval(b, sc)?, "OR")?;
            Ok(match (l, r) {
                (_, Some(true)) => boolean(true),
                (Some(false), Some(false)) => boolean(false),
                _ => Cell::Null,
            })
        }
        Expr::Bin(BinOp::Xor, a, b) => {
            let (l, r) = (tri(&eval(a, sc)?, "XOR")?, tri(&eval(b, sc)?, "XOR")?);
            Ok(match (l, r) {
                (Some(x), Some(y)) => boolean(x != y),
                _ => Cell::Null,
            })
        }
        Expr::Bin(op, a, b) => binary(*op, eval(a, sc)?, eval(b, sc)?),
        Expr::Func(f, args) => func(*f, args, sc),
    }
}

/// Order of two non-null cells of comparable kinds; `None` when incomparable.
fn cmp_cells(a: &Cell, b: &Cell) -> Option<Ordering> {
    match (a, b) {
        (Cell::Value(x), Cell::Value(y)) => compare(x, y),
        (Cell::Vertex(x), Cell::Vertex(y)) => Some(x.cmp(y)),
        (Cell::Edge(x), Cell::Edge(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

fn binary(op: BinOp, a: Cell, b: Cell) -> Result<Cell> {
    if is_null(&a) || is_null(&b) {
        return Ok(Cell::Null);
    }
    match op {
        BinOp::Eq | BinOp::Ne => {
            let eq = match cmp_cells(&a, &b) {
                Some(o) => o == Ordering::Equal,
                None => matches!((&a, &b), (Cell::Value(x), Cell::Value(y)) if x == y),
            };
            Ok(boolean(eq == (op == BinOp::Eq)))
        }
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => Ok(match cmp_cells(&a, &b) {
            None => Cell::Null,
            Some(o) => boolean(match op {
                BinOp::Lt => o == Ordering::Less,
                BinOp::Le => o != Ordering::Greater,
                BinOp::Gt => o == Ordering::Greater,
                _ => o != Ordering::Less,
            }),
        }),
        BinOp::Concat => match (&a, &b) {
            (Cell::Value(Value::String(x)), Cell::Value(Value::String(y))) => Ok(string(format!("{x}{y}"))),
            _ => eval_err(format!("`||` needs two strings, found {} and {} (use tostring)", kind(&a), kind(&b))),
        },
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => arith(op, &a, &b),
        BinOp::And | BinOp::Or | BinOp::Xor => unreachable!("handled by eval"),
    }
}

fn arith(op: BinOp, a: &Cell, b: &Cell) -> Result<Cell> {
    let bad = || eval_err(format!("cannot apply `{}` to a {} and a {}", op.text(), kind(a), kind(b)));
    match (a, b) {
        (Cell::Value(Value::String(x)), Cell::Value(Value::String(y))) if op == BinOp::Add => {
            Ok(string(format!("{x}{y}")))
        }
        (Cell::Value(Value::I64(x)), Cell::Value(Value::I64(y))) => {
            let r = match op {
                BinOp::Add => x.checked_add(*y),
                BinOp::Sub => x.checked_sub(*y),
                BinOp::Mul => x.checked_mul(*y),
                BinOp::Div | BinOp::Mod => {
                    if *y == 0 {
                        return eval_err("division by zero");
                    }
                    if op == BinOp::Div {
                        x.checked_div(*y)
                    } else {
                        x.checked_rem(*y)
                    }
                }
                _ => unreachable!(),
            };
            r.map(int).map_or_else(|| eval_err("integer overflow"), Ok)
        }
        (Cell::Value(x @ (Value::I64(_) | Value::F64(_))), Cell::Value(y @ (Value::I64(_) | Value::F64(_)))) => {
            let f = |v: &Value| match v {
                Value::I64(n) => *n as f64,
                Value::F64(x) => *x,
                _ => unreachable!(),
            };
            let (x, y) = (f(x), f(y));
            if matches!(op, BinOp::Div | BinOp::Mod) && y == 0.0 {
                return eval_err("division by zero");
            }
            flt(match op {
                BinOp::Add => x + y,
                BinOp::Sub => x - y,
                BinOp::Mul => x * y,
                BinOp::Div => x / y,
                _ => x % y,
            })
        }
        _ => bad(),
    }
}

fn want_str(f: Func, c: &Cell) -> Result<&str> {
    match c {
        Cell::Value(Value::String(s)) => Ok(s),
        other => eval_err(format!("{}() needs a string, found a {}", f.name(), kind(other))),
    }
}

fn want_int(f: Func, c: &Cell) -> Result<i64> {
    match c {
        Cell::Value(Value::I64(n)) => Ok(*n),
        other => eval_err(format!("{}() needs an integer, found a {}", f.name(), kind(other))),
    }
}

fn func(f: Func, args: &[Expr], sc: &dyn Scope) -> Result<Cell> {
    if f == Func::Coalesce {
        for a in args {
            let c = eval(a, sc)?;
            if !is_null(&c) {
                return Ok(c);
            }
        }
        return Ok(Cell::Null);
    }
    let vals = args.iter().map(|a| eval(a, sc)).collect::<Result<Vec<_>>>()?;
    if vals.iter().any(is_null) {
        return Ok(Cell::Null);
    }
    let a = &vals[0];
    match f {
        Func::Size => Ok(int(want_str(f, a)?.chars().count() as i64)),
        Func::Lower => Ok(string(want_str(f, a)?.to_lowercase())),
        Func::Upper => Ok(string(want_str(f, a)?.to_uppercase())),
        Func::Trim => Ok(string(want_str(f, a)?.trim().to_string())),
        Func::Abs => match a {
            Cell::Value(Value::I64(n)) => n.checked_abs().map(int).map_or_else(|| eval_err("integer overflow"), Ok),
            Cell::Value(Value::F64(x)) => flt(x.abs()),
            other => eval_err(format!("abs() needs a number, found a {}", kind(other))),
        },
        Func::Floor | Func::Ceil | Func::Round => match a {
            Cell::Value(Value::I64(n)) => Ok(Cell::Value(Value::F64(*n as f64))),
            Cell::Value(Value::F64(x)) => flt(match f {
                Func::Floor => x.floor(),
                Func::Ceil => x.ceil(),
                _ => x.round(),
            }),
            other => eval_err(format!("{}() needs a number, found a {}", f.name(), kind(other))),
        },
        Func::Substring => {
            let s = want_str(f, a)?;
            let start = want_int(f, &vals[1])?;
            let len = vals.get(2).map(|l| want_int(f, l)).transpose()?;
            if start < 0 || len.is_some_and(|l| l < 0) {
                return eval_err("substring() needs a non-negative start and length");
            }
            let it = s.chars().skip(start as usize);
            Ok(string(match len {
                Some(l) => it.take(l as usize).collect(),
                None => it.collect(),
            }))
        }
        Func::ToString => match a {
            Cell::Value(Value::String(s)) => Ok(string(s.clone())),
            Cell::Value(Value::I64(n)) => Ok(string(n.to_string())),
            Cell::Value(Value::F64(x)) => Ok(string(format!("{x:?}"))),
            Cell::Value(Value::Bool(b)) => Ok(string(b.to_string())),
            Cell::Value(Value::Timestamp(t)) => Ok(string(t.to_string())),
            other => eval_err(format!("tostring() cannot convert a {}", kind(other))),
        },
        Func::ToInteger => match a {
            Cell::Value(Value::I64(n)) => Ok(int(*n)),
            Cell::Value(Value::F64(x)) if x.is_finite() && x.abs() < 9.2e18 => Ok(int(x.trunc() as i64)),
            Cell::Value(Value::F64(_)) => eval_err("tointeger() of a float out of range"),
            Cell::Value(Value::String(s)) => Ok(s.trim().parse::<i64>().map_or(Cell::Null, int)),
            other => eval_err(format!("tointeger() cannot convert a {}", kind(other))),
        },
        Func::ToFloat => match a {
            Cell::Value(Value::I64(n)) => flt(*n as f64),
            Cell::Value(Value::F64(x)) => flt(*x),
            Cell::Value(Value::String(s)) => Ok(match s.trim().parse::<f64>() {
                Ok(x) if x.is_finite() => Cell::Value(Value::F64(x)),
                _ => Cell::Null,
            }),
            other => eval_err(format!("tofloat() cannot convert a {}", kind(other))),
        },
        Func::Coalesce => unreachable!("handled above"),
    }
}
