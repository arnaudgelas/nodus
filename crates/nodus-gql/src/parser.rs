//! Recursive-descent parser for the grammar in `docs/design/09-v2-language.md` §2, plus the
//! documented extensions (see the crate docs).

use crate::ast::*;
use crate::error::{syntax, GqlError, Result};
use crate::expr::{self, BinOp, Expr};
use crate::lexer::{lex, Token};
use crate::shape::{self, Return};

mod staged;
pub(crate) use staged::{furthest, parse_staged};

struct Parser {
    toks: Vec<(Token, usize)>,
    i: usize,
    /// `WHERE` conjuncts that are not engine predicates (see [`crate::shape`]).
    residual: Vec<Expr>,
}

/// Parse query text into an AST.
pub fn parse(src: &str) -> Result<Query> {
    let mut p = Parser { toks: lex(src)?, i: 0, residual: Vec::new() };
    let q = p.query()?;
    if p.peek() != &Token::Eof {
        return syntax(p.pos(), format!("unexpected trailing {:?}", p.peek()));
    }
    Ok(q)
}

/// Parse the read prefix of a write statement (`MATCH .. [WHERE ..] {OPTIONAL MATCH ..}`, no
/// `RETURN`) from an already-lexed token slice that ends in [`Token::Eof`]. Used by
/// [`crate::write`]; the returned query has empty `returns`.
pub(crate) fn parse_match_prefix(toks: Vec<(Token, usize)>) -> Result<Query> {
    let mut p = Parser { toks, i: 0, residual: Vec::new() };
    let mut q = Query {
        patterns: Vec::new(),
        predicates: Vec::new(),
        optionals: Vec::new(),
        returns: Vec::new(),
        limit: None,
        call: None,
        unions: Vec::new(),
        shape: None,
    };
    p.expect_kw("MATCH")?;
    let (patterns, predicates) = p.match_part()?;
    q.patterns = patterns;
    q.predicates = predicates;
    while p.eat_kw("OPTIONAL") {
        p.expect_kw("MATCH")?;
        let patterns = p.patterns()?;
        let predicates = p.where_clause()?;
        q.optionals.push(OptionalClause { patterns, predicates });
    }
    if p.peek() != &Token::Eof {
        return syntax(p.pos(), format!("unexpected {:?} before the write clause", p.peek()));
    }
    // A conjunct that is not an engine predicate (`var.col <op> literal`, `IS [NOT] NULL`) would
    // be silently dropped here, and a write must never run over more rows than written.
    if !p.residual.is_empty() {
        return Err(GqlError::Unsupported(
            "only `var.col <op> literal` and `IS [NOT] NULL` conditions are supported in the WHERE of a write \
             statement's MATCH"
                .into(),
        ));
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
            shape: None,
        };
        if !self.is_kw("CALL") {
            self.expect_kw("MATCH")?;
            let (patterns, predicates) = self.match_part()?;
            q.patterns = patterns;
            q.predicates = predicates;
            while self.is_kw("OPTIONAL") {
                self.bump();
                self.expect_kw("MATCH")?;
                let patterns = self.patterns()?;
                let before = self.residual.len();
                let predicates = self.where_clause()?;
                if self.residual.len() != before {
                    return Err(GqlError::Unsupported(
                        "OPTIONAL MATCH ... WHERE accepts only `var.col <op> literal` and `var.col IS [NOT] NULL`; \
                         put expression conditions in the first WHERE"
                            .into(),
                    ));
                }
                q.optionals.push(OptionalClause { patterns, predicates });
            }
        }
        if self.is_kw("CALL") {
            if !self.residual.is_empty() {
                return Err(GqlError::Unsupported("an expression WHERE before CALL".into()));
            }
            q.call = Some(self.call()?);
            return Ok(q);
        }
        self.expect_kw("RETURN")?;
        let mut i = self.i;
        let filters = std::mem::take(&mut self.residual);
        match shape::parse_return(&self.toks, &mut i, filters)? {
            Return::Plain { returns, limit } => {
                q.returns = returns;
                q.limit = limit;
            }
            Return::Shaped(sh) => q.shape = Some(sh),
        }
        self.i = i;
        Ok(q)
    }

    fn patterns(&mut self) -> Result<Vec<Pattern>> {
        let mut patterns = vec![self.pattern()?];
        while self.eat(&Token::Comma) {
            patterns.push(self.pattern()?);
        }
        Ok(patterns)
    }

    /// `WHERE expr`: each top-level `AND` conjunct of the form `var.col <op> literal` or
    /// `var.col IS [NOT] NULL` is an engine [`Predicate`]; the rest are residual expressions.
    fn where_clause(&mut self) -> Result<Vec<Predicate>> {
        let mut predicates = Vec::new();
        if self.is_kw("WHERE") {
            let pos = self.pos();
            self.bump();
            let mut i = self.i;
            let e = expr::parse(&self.toks, &mut i)?;
            self.i = i;
            for c in e.conjuncts() {
                match engine_predicate(&c, pos) {
                    Some(p) => predicates.push(p),
                    None => self.residual.push(c),
                }
            }
        }
        Ok(predicates)
    }

    /// `patterns [WHERE ..] { WITH v.col, .. MATCH (v).. [WHERE ..] }`. A `WITH` is the D-28
    /// `Gather` -> `Collect` bridge: the stages are merged into one pattern with a
    /// [`Hop::Bridge`] where the stages meet.
    fn match_part(&mut self) -> Result<(Vec<Pattern>, Vec<Predicate>)> {
        let mut patterns = self.patterns()?;
        let mut predicates = self.where_clause()?;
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
                Some(Hop::Edge { node, .. }) => node,
                Some(Hop::Hyper { node: Some(n), .. }) => n,
                _ => &patterns[0].start,
            };
            if tail.var.as_deref() != Some(var.as_str()) {
                return syntax(wpos, format!("WITH must carry the preceding pattern's terminal variable, not `{var}`"));
            }
            self.expect_kw("MATCH")?;
            let mut next = self.patterns()?;
            let more = self.where_clause()?;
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
        }
        Ok((patterns, predicates))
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

    fn node(&mut self) -> Result<NodePattern> {
        let pos = self.pos();
        self.expect(Token::LParen, "'(' starting a node pattern")?;
        let var = if matches!(self.peek(), Token::Ident(_)) { Some(self.ident("variable")?) } else { None };
        let label = if self.eat(&Token::Colon) { Some(self.ident("label")?) } else { None };
        self.expect(Token::RParen, "')'")?;
        Ok(NodePattern { var, label, pos })
    }

    fn pattern(&mut self) -> Result<Pattern> {
        let path = self.path_binding()?;
        let start = self.node()?;
        let mut hops = Vec::new();
        loop {
            match self.peek() {
                Token::Dash => {
                    self.bump();
                    let (edge_var, relations, var_len) = self.edge_spec()?;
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
                    hops.push(Hop::Edge { dir: HopDir::Out, edge_var, relations, var_len, node });
                }
                Token::LArrow => {
                    self.bump();
                    let (edge_var, relations, var_len) = self.edge_spec()?;
                    self.expect(Token::Dash, "'-' closing a reverse hop")?;
                    let node = self.node()?;
                    hops.push(Hop::Edge { dir: HopDir::In, edge_var, relations, var_len, node });
                }
                Token::HyperOpen => hops.push(self.hyper_hop()?),
                _ => break,
            }
        }
        Ok(Pattern { start, hops, path })
    }

    #[allow(clippy::type_complexity)]
    fn edge_spec(&mut self) -> Result<(Option<String>, Vec<String>, Option<VarLen>)> {
        self.expect(Token::LBracket, "'[' starting an edge spec")?;
        let edge_var = if matches!(self.peek(), Token::Ident(_)) { Some(self.ident("edge variable")?) } else { None };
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
        Ok((edge_var, relations, var_len))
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
}

impl Parser {
    /// `var = [ANY SHORTEST | ALL SHORTEST | ANY k | SHORTEST k] [WALK | TRAIL | ACYCLIC | SIMPLE]`
    /// in front of a pattern (`None` when the pattern starts at its first node).
    fn path_binding(&mut self) -> Result<Option<PathBinding>> {
        let pos = self.pos();
        if let Token::Ident(v) = self.peek().clone() {
            if self.peek_at(1) != &Token::Eq {
                let modes = ["ANY", "ALL", "SHORTEST", "WALK", "TRAIL", "ACYCLIC", "SIMPLE"];
                if modes.iter().any(|m| v.eq_ignore_ascii_case(m)) {
                    return syntax(
                        pos,
                        format!("path mode `{v}` needs a path variable: write `p = {v} (a)-[:r*]->(b)`"),
                    );
                }
                return Ok(None);
            }
            self.bump();
            self.bump();
            let selector = if self.eat_kw("ANY") {
                if self.eat_kw("SHORTEST") {
                    PathSelector::AnyShortest
                } else {
                    PathSelector::Any(self.positive("a path count after ANY")?)
                }
            } else if self.eat_kw("ALL") {
                self.expect_kw("SHORTEST")?;
                PathSelector::AllShortest
            } else if self.eat_kw("SHORTEST") {
                let k = self.positive("a path count after SHORTEST")?;
                if self.is_kw("GROUP") || self.is_kw("GROUPS") {
                    return Err(GqlError::Unsupported("SHORTEST k GROUP is not supported (use SHORTEST k)".into()));
                }
                PathSelector::Shortest(k)
            } else {
                PathSelector::All
            };
            let restrictor = if self.eat_kw("WALK") {
                PathRestrictor::Walk
            } else if self.eat_kw("TRAIL") {
                PathRestrictor::Trail
            } else if self.eat_kw("ACYCLIC") {
                PathRestrictor::Acyclic
            } else if self.eat_kw("SIMPLE") {
                PathRestrictor::Simple
            } else {
                PathRestrictor::Walk
            };
            return Ok(Some(PathBinding { var: v, selector, restrictor, pos }));
        }
        Ok(None)
    }

    fn positive(&mut self, what: &str) -> Result<usize> {
        let pos = self.pos();
        let n = self.uint(what)?;
        if n == 0 {
            return syntax(pos, format!("{what} must be at least 1"));
        }
        Ok(n)
    }
}

/// The engine's predicate forms, recognised in an expression conjunct.
fn engine_predicate(e: &Expr, pos: usize) -> Option<Predicate> {
    let lit = |e: &Expr| match e {
        Expr::Lit(l) => Some(l.clone()),
        _ => None,
    };
    let (var, column, cmp) = match e {
        Expr::IsNull(inner, negated) => match &**inner {
            Expr::Prop(v, c) => (v, c, if *negated { Cmp::IsNotNull } else { Cmp::IsNull }),
            _ => return None,
        },
        Expr::Bin(op, l, r) => {
            let Expr::Prop(v, c) = &**l else { return None };
            let l = lit(r)?;
            let cmp = match op {
                BinOp::Eq => Cmp::Eq(l),
                BinOp::Ne => Cmp::Ne(l),
                BinOp::Lt => Cmp::Ord(OrdOp::Lt, l),
                BinOp::Le => Cmp::Ord(OrdOp::Le, l),
                BinOp::Gt => Cmp::Ord(OrdOp::Gt, l),
                BinOp::Ge => Cmp::Ord(OrdOp::Ge, l),
                _ => return None,
            };
            (v, c, cmp)
        }
        _ => return None,
    };
    Some(Predicate { var: var.clone(), column: column.clone(), cmp, pos })
}
