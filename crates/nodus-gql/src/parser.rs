//! Recursive-descent parser for the grammar in `docs/design/09-v2-language.md` §2, plus the
//! documented extensions (see the crate docs).

use crate::ast::*;
use crate::error::{syntax, GqlError, Result};
use crate::lexer::{lex, Token};

pub(crate) struct Parser {
    pub(crate) toks: Vec<(Token, usize)>,
    pub(crate) i: usize,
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
    pub(crate) fn peek(&self) -> &Token {
        &self.toks[self.i].0
    }
    pub(crate) fn peek_at(&self, n: usize) -> &Token {
        &self.toks[(self.i + n).min(self.toks.len() - 1)].0
    }
    pub(crate) fn pos(&self) -> usize {
        self.toks[self.i].1
    }
    pub(crate) fn bump(&mut self) -> Token {
        let t = self.toks[self.i].0.clone();
        if self.i + 1 < self.toks.len() {
            self.i += 1;
        }
        t
    }
    pub(crate) fn eat(&mut self, t: &Token) -> bool {
        if self.peek() == t {
            self.bump();
            true
        } else {
            false
        }
    }
    pub(crate) fn expect(&mut self, t: Token, what: &str) -> Result<()> {
        if self.eat(&t) {
            Ok(())
        } else {
            syntax(self.pos(), format!("expected {what}, found {:?}", self.peek()))
        }
    }
    pub(crate) fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Token::Ident(s) if s.eq_ignore_ascii_case(kw))
    }
    pub(crate) fn eat_kw(&mut self, kw: &str) -> bool {
        if self.is_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }
    pub(crate) fn expect_kw(&mut self, kw: &str) -> Result<()> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            syntax(self.pos(), format!("expected keyword {kw}, found {:?}", self.peek()))
        }
    }
    pub(crate) fn ident(&mut self, what: &str) -> Result<String> {
        match self.peek().clone() {
            Token::Ident(s) => {
                self.bump();
                Ok(s)
            }
            t => syntax(self.pos(), format!("expected {what}, found {t:?}")),
        }
    }
    pub(crate) fn uint(&mut self, what: &str) -> Result<usize> {
        match self.peek().clone() {
            Token::Int(n) if n >= 0 => {
                self.bump();
                Ok(n as usize)
            }
            t => syntax(self.pos(), format!("expected {what}, found {t:?}")),
        }
    }

    fn query(&mut self) -> Result<Query> {
        let mut q = self.single()?;
        while self.eat_kw("UNION") {
            q.unions.push(self.single()?);
        }
        Ok(q)
    }

    fn single(&mut self) -> Result<Query> {
        let mut q = Query {
            patterns: Vec::new(),
            predicates: Vec::new(),
            optionals: Vec::new(),
            returns: Vec::new(),
            limit: None,
            call: None,
            unions: Vec::new(),
            exists: Vec::new(),
        };
        if !self.is_kw("CALL") {
            self.expect_kw("MATCH")?;
            let (patterns, predicates, exists) = self.match_part()?;
            q.patterns = patterns;
            q.predicates = predicates;
            q.exists = exists;
            while self.is_kw("OPTIONAL") {
                self.bump();
                self.expect_kw("MATCH")?;
                let patterns = self.patterns()?;
                let predicates = self.where_clause()?;
                q.optionals.push(OptionalClause { patterns, predicates });
            }
        }
        if self.is_kw("CALL") {
            q.call = Some(self.call()?);
            return Ok(q);
        }
        self.expect_kw("RETURN")?;
        q.returns.push(self.return_item()?);
        while self.eat(&Token::Comma) {
            q.returns.push(self.return_item()?);
        }
        q.limit = if self.eat_kw("LIMIT") { Some(self.uint("a row count")?) } else { None };
        Ok(q)
    }

    pub(crate) fn patterns(&mut self) -> Result<Vec<Pattern>> {
        let mut patterns = vec![self.pattern()?];
        while self.eat(&Token::Comma) {
            patterns.push(self.pattern()?);
        }
        Ok(patterns)
    }

    /// The `WHERE` of an `OPTIONAL MATCH`: plain predicates only (a pattern predicate there is
    /// refused with a reason).
    fn where_clause(&mut self) -> Result<Vec<Predicate>> {
        let (preds, exists) = self.where_ext()?;
        if let Some(e) = exists.first() {
            return Err(GqlError::Unsupported(format!(
                "a pattern predicate (byte {}) in the WHERE of an OPTIONAL MATCH: put EXISTS in the WHERE of the main MATCH",
                e.pos
            )));
        }
        Ok(preds)
    }

    /// `patterns [WHERE ..] { WITH v.col, .. MATCH (v).. [WHERE ..] }`. A `WITH` is the D-28
    /// `Gather` -> `Collect` bridge: the stages are merged into one pattern with a
    /// [`Hop::Bridge`] where the stages meet.
    fn match_part(&mut self) -> Result<(Vec<Pattern>, Vec<Predicate>, Vec<ExistsPred>)> {
        let mut patterns = self.patterns()?;
        let (mut predicates, mut exists) = self.where_ext()?;
        while self.is_kw("WITH") {
            let wpos = self.pos();
            self.bump();
            let mut var: Option<String> = None;
            let mut columns = Vec::new();
            loop {
                let v = self.ident("variable")?;
                self.expect(Token::Dot, "'.' (WITH takes var.column items)")?;
                columns.push(self.ident("column name")?);
                if var.get_or_insert_with(|| v.clone()) != &v {
                    return Err(GqlError::Unsupported("WITH carries one variable".into()));
                }
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
            let var = var.expect("at least one WITH item");
            if patterns.len() != 1 {
                return Err(GqlError::Unsupported(
                    "WITH needs a single preceding pattern (the bridge continues one chain)".into(),
                ));
            }
            let tail = match patterns[0].hops.last() {
                Some(Hop::Edge { node, .. } | Hop::Ext { node, .. } | Hop::Group { node, .. }) => node,
                Some(Hop::Hyper { node: Some(n), .. }) => n,
                _ => &patterns[0].start,
            };
            if tail.var.as_deref() != Some(var.as_str()) {
                return syntax(wpos, format!("WITH must carry the preceding pattern's terminal variable, not `{var}`"));
            }
            self.expect_kw("MATCH")?;
            let mut next = self.patterns()?;
            let (more, more_exists) = self.where_ext()?;
            let first = next.remove(0);
            if first.start.var.as_deref() != Some(var.as_str()) || first.start.label.is_some() {
                return syntax(
                    first.start.pos,
                    format!("the MATCH after WITH must start at the carried variable `({var})`, without a label"),
                );
            }
            patterns[0].hops.push(Hop::Bridge { columns });
            patterns[0].hops.extend(first.hops);
            patterns.extend(next);
            predicates.extend(more);
            exists.extend(more_exists);
        }
        Ok((patterns, predicates, exists))
    }

    fn call(&mut self) -> Result<Call> {
        let pos = self.pos();
        self.expect_kw("CALL")?;
        let name = self.ident("kernel name")?.to_ascii_lowercase();
        self.expect(Token::LParen, "'('")?;
        let mut args = Vec::new();
        if self.peek() != &Token::RParen {
            loop {
                args.push(match self.peek() {
                    Token::Ident(s) if !s.eq_ignore_ascii_case("true") && !s.eq_ignore_ascii_case("false") => {
                        CallArg::Name(self.ident("argument")?)
                    }
                    _ => CallArg::Lit(self.literal()?),
                });
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
        }
        self.expect(Token::RParen, "')'")?;
        Ok(Call { name, args, pos })
    }

    pub(crate) fn node(&mut self) -> Result<NodePattern> {
        let pos = self.pos();
        self.expect(Token::LParen, "'(' starting a node pattern")?;
        let var = if matches!(self.peek(), Token::Ident(_)) { Some(self.ident("variable")?) } else { None };
        let (mut label, mut label_expr) = (None, None);
        if self.eat(&Token::Colon) {
            match self.label_expr()? {
                LabelExpr::Name(n) => label = Some(n),
                e => label_expr = Some(e),
            }
        }
        self.expect(Token::RParen, "')'")?;
        Ok(NodePattern { var, label, label_expr, pos })
    }

    pub(crate) fn pattern(&mut self) -> Result<Pattern> {
        let start = self.node()?;
        let mut hops = Vec::new();
        loop {
            match self.peek() {
                Token::Dash | Token::LArrow => hops.push(self.edge_hop()?),
                Token::LParen if self.peek_at(1) == &Token::LParen => hops.push(self.group_hop()?),
                Token::HyperOpen => hops.push(self.hyper_hop()?),
                _ => break,
            }
        }
        Ok(Pattern { start, hops })
    }

    fn role_group(&mut self) -> Result<Vec<RoleBinding>> {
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
        Ok(roles)
    }

    fn hyper_hop(&mut self) -> Result<Hop> {
        let pos = self.pos();
        self.expect(Token::HyperOpen, "'=['")?;
        let edge_var = if matches!(self.peek(), Token::Ident(_)) { Some(self.ident("edge variable")?) } else { None };
        self.expect(Token::Colon, "':' before the hyper-relation name")?;
        let hyper = self.ident("hyper-relation name")?;
        let roles = self.role_group()?;
        let mut alternatives = Vec::new();
        while self.eat_kw("OR") {
            alternatives.push(self.role_group()?);
        }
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
        Ok(Hop::Hyper { edge_var, hyper, roles, alternatives, matrix, node, pos })
    }

    pub(crate) fn literal(&mut self) -> Result<Literal> {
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

    pub(crate) fn predicate(&mut self) -> Result<Predicate> {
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
                self.bump();
                let o = match op.as_str() {
                    "<" => OrdOp::Lt,
                    "<=" => OrdOp::Le,
                    ">" => OrdOp::Gt,
                    _ => OrdOp::Ge,
                };
                Cmp::Ord(o, self.literal()?)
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
            t => {
                return syntax(self.pos(), format!("expected =, <>, <, <=, >, >=, or IS [NOT] NULL, found {t:?}"))
            }
        };
        Ok(Predicate { var, column, cmp, pos })
    }

    fn return_item(&mut self) -> Result<ReturnItem> {
        if self.is_kw("COUNT") && self.peek_at(1) == &Token::LParen {
            self.bump();
            self.bump();
            let v = self.ident("variable")?;
            self.expect(Token::RParen, "')'")?;
            return Ok(ReturnItem::Count(v));
        }
        for (kw, f) in [("SUM", AggFn::Sum), ("AVG", AggFn::Avg), ("MIN", AggFn::Min), ("MAX", AggFn::Max)] {
            if self.is_kw(kw) && self.peek_at(1) == &Token::LParen {
                self.bump();
                self.bump();
                let v = self.ident("variable")?;
                self.expect(Token::Dot, "'.' (aggregates take var.column)")?;
                let c = self.ident("column name")?;
                self.expect(Token::RParen, "')'")?;
                return Ok(ReturnItem::Agg(f, v, c));
            }
        }
        let v = self.ident("variable")?;
        if self.eat(&Token::Dot) {
            Ok(ReturnItem::Prop(v, self.ident("column or role name")?))
        } else {
            Ok(ReturnItem::Var(v))
        }
    }
}
