//! Recursive-descent parser for the grammar in `docs/design/09-v2-language.md` §2, plus the
//! documented extensions (see the crate docs).

use crate::ast::*;
use crate::error::{syntax, GqlError, Result};
use crate::lexer::{lex, Token};

struct Parser {
    toks: Vec<(Token, usize)>,
    i: usize,
}

/// Parse query text into an AST.
pub fn parse(src: &str) -> Result<Query> {
    let mut p = Parser { toks: lex(src)?, i: 0 };
    let q = p.query()?;
    if p.peek() != &Token::Eof {
        return syntax(p.pos(), format!("unexpected trailing {:?}", p.peek()));
    }
    Ok(q)
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.toks[self.i].0
    }
    fn peek_at(&self, n: usize) -> &Token {
        &self.toks[(self.i + n).min(self.toks.len() - 1)].0
    }
    fn pos(&self) -> usize {
        self.toks[self.i].1
    }
    fn bump(&mut self) -> Token {
        let t = self.toks[self.i].0.clone();
        if self.i + 1 < self.toks.len() {
            self.i += 1;
        }
        t
    }
    fn eat(&mut self, t: &Token) -> bool {
        if self.peek() == t {
            self.bump();
            true
        } else {
            false
        }
    }
    fn expect(&mut self, t: Token, what: &str) -> Result<()> {
        if self.eat(&t) {
            Ok(())
        } else {
            syntax(self.pos(), format!("expected {what}, found {:?}", self.peek()))
        }
    }
    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Token::Ident(s) if s.eq_ignore_ascii_case(kw))
    }
    fn is_kw_at(&self, n: usize, kw: &str) -> bool {
        matches!(self.peek_at(n), Token::Ident(s) if s.eq_ignore_ascii_case(kw))
    }
    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.is_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn expect_kw(&mut self, kw: &str) -> Result<()> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            syntax(self.pos(), format!("expected keyword {kw}, found {:?}", self.peek()))
        }
    }
    fn ident(&mut self, what: &str) -> Result<String> {
        match self.peek().clone() {
            Token::Ident(s) => {
                self.bump();
                Ok(s)
            }
            t => syntax(self.pos(), format!("expected {what}, found {t:?}")),
        }
    }
    fn uint(&mut self, what: &str) -> Result<usize> {
        match self.peek().clone() {
            Token::Int(n) if n >= 0 => {
                self.bump();
                Ok(n as usize)
            }
            t => syntax(self.pos(), format!("expected {what}, found {t:?}")),
        }
    }

    fn query(&mut self) -> Result<Query> {
        self.expect_kw("MATCH")?;
        let mut patterns = vec![self.pattern()?];
        while self.eat(&Token::Comma) {
            patterns.push(self.pattern()?);
        }
        let mut predicates = Vec::new();
        if self.eat_kw("WHERE") {
            predicates.push(self.predicate()?);
            while self.eat_kw("AND") {
                predicates.push(self.predicate()?);
            }
        }
        self.expect_kw("RETURN")?;
        let mut returns = vec![self.return_item()?];
        while self.eat(&Token::Comma) {
            returns.push(self.return_item()?);
        }
        let limit = if self.eat_kw("LIMIT") { Some(self.uint("a row count")?) } else { None };
        Ok(Query { patterns, predicates, returns, limit })
    }

    fn node(&mut self) -> Result<NodePattern> {
        let pos = self.pos();
        self.expect(Token::LParen, "'(' starting a node pattern")?;
        let var = if matches!(self.peek(), Token::Ident(_)) { Some(self.ident("variable")?) } else { None };
        let label = if self.eat(&Token::Colon) { Some(self.ident("label")?) } else { None };
        self.expect(Token::RParen, "')'")?;
        Ok(NodePattern { var, label, pos })
    }

    fn pattern(&mut self) -> Result<Pattern> {
        let start = self.node()?;
        let mut hops = Vec::new();
        loop {
            match self.peek() {
                Token::Dash => {
                    self.bump();
                    let (relations, var_len) = self.edge_spec()?;
                    match self.peek() {
                        Token::Arrow => {
                            self.bump();
                        }
                        Token::Dash => {
                            return Err(GqlError::Unsupported(
                                "undirected edges `-[..]-` are not supported: every relation is directed (use -> or <-)"
                                    .into(),
                            ))
                        }
                        t => return syntax(self.pos(), format!("expected '->', found {t:?}")),
                    }
                    let node = self.node()?;
                    hops.push(Hop::Edge { dir: HopDir::Out, relations, var_len, node });
                }
                Token::LArrow => {
                    self.bump();
                    let (relations, var_len) = self.edge_spec()?;
                    self.expect(Token::Dash, "'-' closing a reverse hop")?;
                    let node = self.node()?;
                    hops.push(Hop::Edge { dir: HopDir::In, relations, var_len, node });
                }
                Token::HyperOpen => hops.push(self.hyper_hop()?),
                _ => break,
            }
        }
        Ok(Pattern { start, hops })
    }

    fn edge_spec(&mut self) -> Result<(Vec<String>, Option<VarLen>)> {
        self.expect(Token::LBracket, "'[' starting an edge spec")?;
        self.expect(Token::Colon, "':' before the relation name")?;
        let mut relations = vec![self.ident("relation name")?];
        while self.eat(&Token::Pipe) {
            relations.push(self.ident("relation name")?);
        }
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
        Ok((relations, var_len))
    }

    fn hyper_hop(&mut self) -> Result<Hop> {
        let pos = self.pos();
        self.expect(Token::HyperOpen, "'=['")?;
        let edge_var = if matches!(self.peek(), Token::Ident(_)) { Some(self.ident("edge variable")?) } else { None };
        self.expect(Token::Colon, "':' before the hyper-relation name")?;
        let hyper = self.ident("hyper-relation name")?;
        self.expect(Token::LBrace, "'{' starting role bindings")?;
        let mut roles = Vec::new();
        loop {
            let role = self.ident("role name")?;
            self.expect(Token::Colon, "':' after the role name")?;
            let var = if self.eat(&Token::Question) { None } else { Some(self.ident("variable or '?'")?) };
            roles.push(RoleBinding { role, var });
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(Token::RBrace, "'}'")?;
        let matrix = if self.eat_kw("USING") {
            self.expect_kw("MATRIX")?;
            if self.eat_kw("BUDGET") {
                Some(Some(self.uint("a budget")? as u64))
            } else {
                Some(None)
            }
        } else {
            None
        };
        self.expect(Token::HyperClose, "']='")?;
        let node = if self.peek() == &Token::LParen { Some(self.node()?) } else { None };
        Ok(Hop::Hyper { edge_var, hyper, roles, matrix, node, pos })
    }

    fn literal(&mut self) -> Result<Literal> {
        let neg = self.eat(&Token::Dash);
        let pos = self.pos();
        match self.bump() {
            Token::Int(n) => Ok(Literal::Int(if neg { -n } else { n })),
            Token::Float(x) => Ok(Literal::Float(if neg { -x } else { x })),
            Token::Str(s) if !neg => Ok(Literal::Str(s)),
            Token::Ident(s) if !neg && s.eq_ignore_ascii_case("true") => Ok(Literal::Bool(true)),
            Token::Ident(s) if !neg && s.eq_ignore_ascii_case("false") => Ok(Literal::Bool(false)),
            t => syntax(pos, format!("expected a literal, found {t:?}")),
        }
    }

    fn predicate(&mut self) -> Result<Predicate> {
        let pos = self.pos();
        let var = self.ident("variable")?;
        self.expect(Token::Dot, "'.' (predicates are var.column)")?;
        let column = self.ident("column name")?;
        let cmp = match self.peek().clone() {
            Token::Eq => {
                self.bump();
                Cmp::Eq(self.literal()?)
            }
            Token::Ne => {
                self.bump();
                Cmp::Ne(self.literal()?)
            }
            Token::Ordered(op) => {
                return Err(GqlError::Unsupported(format!(
                    "ordered comparison `{op}`: the engine's Predicate has exactly Eq, Ne, IsNull, IsNotNull \
                     (docs/golden-queries.md section 4, gap 1)"
                )))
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
            t => return syntax(self.pos(), format!("expected =, <>, or IS [NOT] NULL, found {t:?}")),
        };
        Ok(Predicate { var, column, cmp, pos })
    }

    fn return_item(&mut self) -> Result<ReturnItem> {
        if self.is_kw("COUNT") && self.peek_at(1) == &Token::LParen {
            let _ = self.is_kw_at(0, "COUNT");
            self.bump();
            self.bump();
            let v = self.ident("variable")?;
            self.expect(Token::RParen, "')'")?;
            return Ok(ReturnItem::Count(v));
        }
        let v = self.ident("variable")?;
        if self.eat(&Token::Dot) {
            Ok(ReturnItem::Prop(v, self.ident("column or role name")?))
        } else {
            Ok(ReturnItem::Var(v))
        }
    }
}
