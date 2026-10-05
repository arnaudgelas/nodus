//! Parser extensions for the pattern lane: label expressions, undirected / wildcard /
//! relation-expression edges, quantified path patterns and `EXISTS { .. }` pattern
//! predicates. These are further `impl Parser` methods; the core grammar lives in
//! [`crate::parser`].

use crate::ast::*;
use crate::error::{syntax, GqlError, Result};
use crate::lexer::Token;
use crate::parser::Parser;

impl Parser {
    /// `or := and { '|' and }`, `and := unary { '&' unary }`, `unary := '!' unary | '(' or ')' | name`.
    pub(crate) fn label_expr(&mut self) -> Result<LabelExpr> {
        let mut alts = vec![self.label_and()?];
        while self.eat(&Token::Pipe) {
            alts.push(self.label_and()?);
        }
        Ok(if alts.len() == 1 { alts.remove(0) } else { LabelExpr::Or(alts) })
    }

    fn label_and(&mut self) -> Result<LabelExpr> {
        let mut parts = vec![self.label_unary()?];
        while self.eat(&Token::Amp) {
            parts.push(self.label_unary()?);
        }
        Ok(if parts.len() == 1 { parts.remove(0) } else { LabelExpr::And(parts) })
    }

    fn label_unary(&mut self) -> Result<LabelExpr> {
        if self.eat(&Token::Bang) {
            return Ok(LabelExpr::Not(Box::new(self.label_unary()?)));
        }
        if self.eat(&Token::LParen) {
            let e = self.label_expr()?;
            self.expect(Token::RParen, "')' closing a label expression")?;
            return Ok(e);
        }
        Ok(LabelExpr::Name(self.ident("label or relation name")?))
    }

    /// `[var] [:expr] [*range]` between brackets, brackets included. An empty `[]` is the
    /// relation wildcard.
    #[allow(clippy::type_complexity)]
    fn edge_spec_ext(&mut self) -> Result<(Option<String>, Option<LabelExpr>, Option<VarLen>)> {
        self.expect(Token::LBracket, "'[' starting an edge spec")?;
        let edge_var = if matches!(self.peek(), Token::Ident(_)) { Some(self.ident("edge variable")?) } else { None };
        let rels = if self.eat(&Token::Colon) { Some(self.label_expr()?) } else { None };
        let var_len = if self.eat(&Token::Star) {
            let min = if matches!(self.peek(), Token::Int(_)) { Some(self.uint("a bound")?) } else { None };
            if self.eat(&Token::DotDot) {
                let max = if matches!(self.peek(), Token::Int(_)) { Some(self.uint("a bound")?) } else { None };
                Some(VarLen { min, max, exact: false })
            } else {
                match min {
                    Some(n) => Some(VarLen { min: Some(n), max: Some(n), exact: true }),
                    None => Some(VarLen { min: None, max: None, exact: false }),
                }
            }
        } else {
            None
        };
        self.expect(Token::RBracket, "']'")?;
        Ok((edge_var, rels, var_len))
    }

    /// One edge hop and the node it reaches: `-[..]->`, `<-[..]-`, `-[..]-`, `<-[..]->` and the
    /// bracketless wildcard shorthands `-->`, `<--`, `--`, `<-->`.
    pub(crate) fn edge_hop(&mut self) -> Result<Hop> {
        let left = self.peek() == &Token::LArrow;
        self.bump();
        let (edge_var, rels, var_len) =
            if self.peek() == &Token::LBracket { self.edge_spec_ext()? } else { (None, None, None) };
        let dir = match (left, self.peek()) {
            (false, Token::Arrow) => ExtDir::Out,
            (false, Token::Dash) => ExtDir::Both,
            (true, Token::Dash) => ExtDir::In,
            (true, Token::Arrow) => ExtDir::Both,
            (false, t) => return syntax(self.pos(), format!("expected '->' or '-' closing the edge, found {t:?}")),
            (true, t) => return syntax(self.pos(), format!("expected '-' or '->' closing the edge, found {t:?}")),
        };
        self.bump();
        let node = self.node()?;
        let plain = rels.as_ref().and_then(plain_names);
        match (dir, plain) {
            (ExtDir::Out | ExtDir::In, Some(relations)) => Ok(Hop::Edge {
                dir: if dir == ExtDir::Out { HopDir::Out } else { HopDir::In },
                edge_var,
                relations,
                var_len,
                node,
            }),
            _ => Ok(Hop::Ext { edge: ExtEdge { dir, edge_var, rels, var_len }, node }),
        }
    }

    /// `((a)-[:r]->(b) [WHERE ..]) [quantifier] (node)`.
    pub(crate) fn group_hop(&mut self) -> Result<Hop> {
        let pos = self.pos();
        self.expect(Token::LParen, "'('")?;
        let inner = self.pattern()?;
        let mut predicates = Vec::new();
        if self.eat_kw("WHERE") {
            predicates.push(self.predicate()?);
            while self.eat_kw("AND") {
                predicates.push(self.predicate()?);
            }
        }
        self.expect(Token::RParen, "')' closing the parenthesised path pattern")?;
        let (min, max) = match self.peek() {
            Token::LBrace => {
                self.bump();
                let min = if matches!(self.peek(), Token::Int(_)) { Some(self.uint("a lower bound")?) } else { None };
                let (min, max) = if self.eat(&Token::Comma) {
                    let max =
                        if matches!(self.peek(), Token::Int(_)) { Some(self.uint("an upper bound")?) } else { None };
                    if min.is_none() && max.is_none() {
                        return syntax(self.pos(), "empty quantifier `{,}`: write {n}, {n,}, {n,m}, {,m}, *, + or ?");
                    }
                    (min.unwrap_or(0), max)
                } else {
                    match min {
                        Some(n) => (n, Some(n)),
                        None => return syntax(self.pos(), "expected a repetition count in the quantifier"),
                    }
                };
                self.expect(Token::RBrace, "'}' closing the quantifier")?;
                (min, max)
            }
            Token::Star => {
                self.bump();
                (0, None)
            }
            Token::Plus => {
                self.bump();
                (1, None)
            }
            Token::Question => {
                self.bump();
                (0, Some(1))
            }
            _ => (1, Some(1)),
        };
        if self.peek() != &Token::LParen {
            return syntax(
                self.pos(),
                "a parenthesised path pattern must be followed by the node it reaches, e.g. `((a)-[:r]->(b)){1,3} (y)`",
            );
        }
        let node = self.node()?;
        Ok(Hop::Group { inner, min, max, predicates, node, pos })
    }

    /// `[WHERE item {AND item}]` where an item is `var.col <op> lit` or `[NOT] EXISTS { .. }`.
    pub(crate) fn where_ext(&mut self) -> Result<(Vec<Predicate>, Vec<ExistsPred>)> {
        let (mut preds, mut exists) = (Vec::new(), Vec::new());
        if self.eat_kw("WHERE") {
            loop {
                let is_exists = self.is_kw("EXISTS") && self.peek_at(1) == &Token::LBrace;
                let is_not_exists = self.is_kw("NOT")
                    && matches!(self.peek_at(1), Token::Ident(s) if s.eq_ignore_ascii_case("EXISTS"))
                    && self.peek_at(2) == &Token::LBrace;
                if is_exists || is_not_exists {
                    exists.push(self.exists_pred()?);
                } else if self.is_kw("NOT") {
                    return Err(GqlError::Unsupported(
                        "NOT applies to EXISTS { pattern } only (there is no general boolean negation of a predicate; \
                         use <> or IS NOT NULL)"
                            .into(),
                    ));
                } else {
                    preds.push(self.predicate()?);
                }
                if !self.eat_kw("AND") {
                    break;
                }
            }
        }
        Ok((preds, exists))
    }

    fn exists_pred(&mut self) -> Result<ExistsPred> {
        let pos = self.pos();
        let negated = self.eat_kw("NOT");
        self.expect_kw("EXISTS")?;
        self.expect(Token::LBrace, "'{'")?;
        self.eat_kw("MATCH");
        let patterns = self.patterns()?;
        let (predicates, nested) = self.where_ext()?;
        self.expect(Token::RBrace, "'}' closing EXISTS")?;
        Ok(ExistsPred { negated, patterns, predicates, nested, pos })
    }
}

/// The relation names of an expression that is a plain `a` or `a|b|..` (the classic form).
fn plain_names(e: &LabelExpr) -> Option<Vec<String>> {
    match e {
        LabelExpr::Name(n) => Some(vec![n.clone()]),
        LabelExpr::Or(v) => v.iter().map(|x| if let LabelExpr::Name(n) = x { Some(n.clone()) } else { None }).collect(),
        _ => None,
    }
}
