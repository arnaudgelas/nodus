//! Parser of the staged-pipeline grammar (`WITH` pipelines, repeated `MATCH`, general
//! `UNION`). A child module of [`super`] so it reuses the lexer cursor and the pattern,
//! literal and `CALL` parsers without widening their visibility.
//!
//! ```text
//! query   := branch { UNION [ALL | DISTINCT] branch }
//! branch  := clause { clause } RETURN item {, item} [LIMIT n]
//! clause  := [OPTIONAL] MATCH patterns [WHERE pred {AND pred}]
//!          | WITH [DISTINCT] item {, item} [LIMIT n] [WHERE pred {AND pred}]
//! item    := var | var.col | COUNT(var) | SUM|AVG|MIN|MAX(var[.col])   [AS alias]
//! pred    := (var.col | alias) (= | <> | < | <= | > | >= | IS [NOT] NULL) literal
//! ```
//!
//! Every branch is parsed twice: by the classic single-query parser (so everything that
//! parsed before keeps its meaning, including the `WITH v.col MATCH (v)` bridge) and by
//! the staged parser. The binder picks, see [`crate::pipeline`].

use crate::ast::*;
use crate::error::{syntax, GqlError, Result};
use crate::lexer::{lex, Token};
use crate::pipeline::{Branch, Clause, Expr, Item, Part, StagedPred, StagedQuery, UnionKind, With};

use super::Parser;

/// Parse `src` with the staged grammar.
pub(crate) fn parse_staged(src: &str) -> Result<StagedQuery> {
    let mut p = Parser { toks: lex(src)?, i: 0, residual: Vec::new(), depth: 0 };
    let q = p.staged_query()?;
    if p.peek() != &Token::Eof {
        return syntax(p.pos(), format!("unexpected trailing {:?}", p.peek()));
    }
    Ok(q)
}

/// The refusal for `EXISTS { .. }` in a staged `WHERE`.
const EXISTS_IN_PIPELINE: &str = "EXISTS { pattern } is not supported in a WITH pipeline";

/// The error that got furthest into the text (the more informative one).
pub(crate) fn furthest(classic: GqlError, staged: GqlError) -> GqlError {
    match (&classic, &staged) {
        (GqlError::Syntax { pos: a, .. }, GqlError::Syntax { pos: b, .. }) if a > b => classic,
        // The classic reading got past the grammar and was refused for a stated reason; the
        // staged parser merely did not recognise the text.
        (GqlError::Unsupported(_), GqlError::Syntax { .. }) => classic,
        // The staged grammar has no pattern predicates; the classic reason is the real one.
        (GqlError::Unsupported(_), GqlError::Unsupported(m)) if m == EXISTS_IN_PIPELINE => classic,
        _ => staged,
    }
}

impl Parser {
    fn at_branch_end(&self) -> bool {
        self.peek() == &Token::Eof || self.is_kw("UNION")
    }

    fn staged_query(&mut self) -> Result<StagedQuery> {
        let mut branches = vec![self.branch()?];
        let mut kind: Option<UnionKind> = None;
        while self.is_kw("UNION") {
            self.bump();
            let k = if self.eat_kw("ALL") {
                UnionKind::All
            } else {
                self.eat_kw("DISTINCT");
                UnionKind::Distinct
            };
            if kind.is_some_and(|prev| prev != k) {
                return Err(GqlError::Unsupported("UNION and UNION ALL cannot be mixed in one query".into()));
            }
            kind = Some(k);
            branches.push(self.branch()?);
        }
        if branches.len() > 1 && branches.iter().any(|b| b.classic.as_ref().is_some_and(|q| q.shape.is_some())) {
            return Err(GqlError::Unsupported(
                "result shaping (ORDER BY, SKIP, DISTINCT, aliases, expressions) inside a UNION branch is not supported; \
                 a UNION result is a de-duplicated, sorted set"
                    .into(),
            ));
        }
        Ok(StagedQuery { branches, kind: kind.unwrap_or(UnionKind::Distinct) })
    }

    fn branch(&mut self) -> Result<Branch> {
        let start = self.i;
        let classic = match self.single() {
            Ok(q) if self.at_branch_end() => Ok(q),
            Ok(_) => syntax(self.pos(), "expected UNION or end of query"),
            Err(e) => Err(e),
        };
        let classic_end = self.i;
        self.i = start;
        let staged = match self.part() {
            Ok(p) if self.at_branch_end() => Ok(p),
            Ok(_) => syntax(self.pos(), "expected UNION or end of query"),
            Err(e) => Err(e),
        };
        match (classic, staged) {
            (Ok(q), Ok(p)) => Ok(Branch { classic: Some(q), staged: Ok(p) }),
            (Ok(q), Err(e)) => {
                self.i = classic_end;
                Ok(Branch { classic: Some(q), staged: Err(e) })
            }
            (Err(_), Ok(p)) => Ok(Branch { classic: None, staged: Ok(p) }),
            (Err(c), Err(s)) => Err(furthest(c, s)),
        }
    }

    fn part(&mut self) -> Result<Part> {
        let mut clauses = Vec::new();
        loop {
            let pos = self.pos();
            if self.is_kw("OPTIONAL") {
                self.bump();
                self.expect_kw("MATCH")?;
                let patterns = self.patterns()?;
                let predicates = self.staged_where()?;
                clauses.push(Clause::Match { optional: true, patterns, predicates, pos });
            } else if self.is_kw("MATCH") {
                self.bump();
                let patterns = self.patterns()?;
                let predicates = self.staged_where()?;
                clauses.push(Clause::Match { optional: false, patterns, predicates, pos });
            } else if self.is_kw("WITH") {
                clauses.push(Clause::With(self.with_clause()?));
            } else {
                break;
            }
        }
        if !matches!(clauses.first(), Some(Clause::Match { .. })) {
            return syntax(self.pos(), format!("expected MATCH, found {:?}", self.peek()));
        }
        self.expect_kw("RETURN")?;
        let returns = self.items()?;
        let limit = if self.eat_kw("LIMIT") { Some(self.uint("a row count")?) } else { None };
        Ok(Part { clauses, returns, limit })
    }

    fn with_clause(&mut self) -> Result<With> {
        let pos = self.pos();
        self.expect_kw("WITH")?;
        let distinct = self.eat_kw("DISTINCT");
        if self.peek() == &Token::Star {
            return Err(GqlError::Unsupported("`WITH *` is not supported: list the carried variables".into()));
        }
        let items = self.items()?;
        let limit = if self.eat_kw("LIMIT") { Some(self.uint("a row count")?) } else { None };
        let predicates = self.staged_where()?;
        Ok(With { items, distinct, limit, predicates, pos })
    }

    fn items(&mut self) -> Result<Vec<Item>> {
        let mut items = vec![self.item()?];
        while self.eat(&Token::Comma) {
            items.push(self.item()?);
        }
        Ok(items)
    }

    fn item(&mut self) -> Result<Item> {
        let pos = self.pos();
        let expr = if self.is_kw("COUNT") && self.peek_at(1) == &Token::LParen {
            self.bump();
            self.bump();
            if self.peek() == &Token::Star {
                return Err(GqlError::Unsupported(
                    "COUNT(*) is not supported: set semantics count distinct bindings of a variable, write COUNT(var)"
                        .into(),
                ));
            }
            self.eat_kw("DISTINCT");
            let v = self.ident("variable")?;
            self.expect(Token::RParen, "')'")?;
            Expr::Count(v)
        } else {
            let mut agg = None;
            for (kw, f) in [("SUM", AggFn::Sum), ("AVG", AggFn::Avg), ("MIN", AggFn::Min), ("MAX", AggFn::Max)] {
                if self.is_kw(kw) && self.peek_at(1) == &Token::LParen {
                    agg = Some(f);
                }
            }
            if let Some(f) = agg {
                self.bump();
                self.bump();
                let v = self.ident("variable")?;
                let c = if self.eat(&Token::Dot) { Some(self.ident("column name")?) } else { None };
                self.expect(Token::RParen, "')'")?;
                Expr::Agg(f, v, c)
            } else {
                let v = self.ident("variable")?;
                if self.eat(&Token::Dot) {
                    Expr::Prop(v, self.ident("column name")?)
                } else {
                    Expr::Var(v)
                }
            }
        };
        let alias = if self.eat_kw("AS") { Some(self.ident("alias")?) } else { None };
        Ok(Item { expr, alias, pos })
    }

    fn staged_where(&mut self) -> Result<Vec<StagedPred>> {
        let mut preds = Vec::new();
        if self.eat_kw("WHERE") {
            if crate::expr::exists_at(&self.toks, self.i) {
                return Err(GqlError::Unsupported(EXISTS_IN_PIPELINE.into()));
            }
            preds.push(self.staged_pred()?);
            while self.eat_kw("AND") {
                preds.push(self.staged_pred()?);
            }
        }
        Ok(preds)
    }

    fn staged_pred(&mut self) -> Result<StagedPred> {
        let pos = self.pos();
        let var = self.ident("variable")?;
        let column = if self.eat(&Token::Dot) { Some(self.ident("column name")?) } else { None };
        let rhs_literal = |p: &mut Parser| -> Result<Literal> {
            if let Token::Ident(s) = p.peek() {
                const KEYWORDS: [&str; 7] = ["true", "false", "RETURN", "WITH", "MATCH", "OPTIONAL", "UNION"];
                if !KEYWORDS.iter().any(|k| s.eq_ignore_ascii_case(k)) {
                    return Err(GqlError::Unsupported(format!(
                        "comparison against the variable `{s}`: the right-hand side of a predicate must be a literal"
                    )));
                }
            }
            p.literal()
        };
        let cmp = match self.peek().clone() {
            Token::Eq => {
                self.bump();
                Cmp::Eq(rhs_literal(self)?)
            }
            Token::Ne => {
                self.bump();
                Cmp::Ne(rhs_literal(self)?)
            }
            Token::Ordered(op) => {
                self.bump();
                let o = match op.as_str() {
                    "<" => OrdOp::Lt,
                    "<=" => OrdOp::Le,
                    ">" => OrdOp::Gt,
                    _ => OrdOp::Ge,
                };
                Cmp::Ord(o, rhs_literal(self)?)
            }
            Token::Ident(s) if s.eq_ignore_ascii_case("IS") => {
                self.bump();
                if self.eat_kw("NOT") {
                    self.expect_kw("NULL")?;
                    Cmp::IsNotNull
                } else {
                    self.expect_kw("NULL")?;
                    Cmp::IsNull
                }
            }
            t => return syntax(self.pos(), format!("expected =, <>, <, <=, >, >=, or IS [NOT] NULL, found {t:?}")),
        };
        Ok(StagedPred { var, column, cmp, pos })
    }
}
