//! Recursive-descent parser for the grammar in `docs/design/09-v2-language.md` §2, plus the
//! documented extensions (see the crate docs).

use crate::ast::*;
use crate::error::{syntax, GqlError, Result};
use crate::expr::{self, BinOp, Expr};
use crate::lexer::{lex, Token};
use crate::shape::{self, Return};

mod staged;
pub(crate) use staged::{furthest, parse_staged};

pub(crate) struct Parser {
    pub(crate) toks: Vec<(Token, usize)>,
    pub(crate) i: usize,
    /// `WHERE` conjuncts that are not engine predicates (see [`crate::shape`]).
    pub(crate) residual: Vec<Expr>,
    /// Nesting depth of the recursive pattern-lane constructs (groups, label expressions,
    /// pattern predicates); bounded by [`MAX_NEST`].
    pub(crate) depth: usize,
}

/// Deepest nesting of groups, label expressions and pattern predicates the parser accepts; past
/// it the parser refuses with a positioned error instead of recursing (stack safety).
pub(crate) const MAX_NEST: usize = 32;

/// Most `EXISTS { .. }` conjuncts one `WHERE` may hold (each is planned as its own clause).
const MAX_EXISTS: usize = 64;

/// Parse query text into an AST.
pub fn parse(src: &str) -> Result<Query> {
    let mut p = Parser { toks: lex(src)?, i: 0, residual: Vec::new(), depth: 0 };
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
    let mut p = Parser { toks, i: 0, residual: Vec::new(), depth: 0 };
    let mut q = Query {
        patterns: Vec::new(),
        predicates: Vec::new(),
        optionals: Vec::new(),
        returns: Vec::new(),
        limit: None,
        call: None,
        unions: Vec::new(),
        shape: None,
        exists: Vec::new(),
    };
    p.expect_kw("MATCH")?;
    let (patterns, predicates, exists) = p.match_part()?;
    q.patterns = patterns;
    q.predicates = predicates;
    q.exists = exists;
    while p.eat_kw("OPTIONAL") {
        p.expect_kw("MATCH")?;
        let patterns = p.patterns()?;
        let predicates = p.where_clause()?;
        q.optionals.push(OptionalClause { patterns, predicates });
    }
    if p.peek() != &Token::Eof {
        return syntax(p.pos(), format!("unexpected {:?} before the write clause", p.peek()));
    }
    if crate::ext::uses_ext(&q) {
        return Err(GqlError::Unsupported(
            "undirected / wildcard edges, label expressions, quantified groups and EXISTS are not supported in the \
             MATCH prefix of a write statement"
                .into(),
        ));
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
            shape: None,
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

    pub(crate) fn patterns(&mut self) -> Result<Vec<Pattern>> {
        let mut patterns = vec![self.pattern()?];
        while self.eat(&Token::Comma) {
            patterns.push(self.pattern()?);
        }
        Ok(patterns)
    }

    /// The `WHERE` of an `OPTIONAL MATCH`: engine predicates only (a pattern predicate there is
    /// refused with a reason; residual conjuncts are checked by the caller).
    fn where_clause(&mut self) -> Result<Vec<Predicate>> {
        let (preds, exists) = self.where_items(true)?;
        if let Some(e) = exists.first() {
            return Err(GqlError::Unsupported(format!(
                "a pattern predicate (byte {}) in the WHERE of an OPTIONAL MATCH: put EXISTS in the WHERE of the main MATCH",
                e.pos
            )));
        }
        Ok(preds)
    }

    /// `WHERE expr`: each top-level `AND` conjunct of the form `var.col <op> literal` or
    /// `var.col IS [NOT] NULL` is an engine [`Predicate`]; a `[NOT] EXISTS { pattern }` conjunct
    /// is a pattern predicate; the rest are residual expressions (see [`crate::shape`]) when
    /// `outer`, and refused otherwise (inside a pattern predicate or a quantified group).
    pub(crate) fn where_items(&mut self, outer: bool) -> Result<(Vec<Predicate>, Vec<ExistsPred>)> {
        let (mut predicates, mut exists) = (Vec::new(), Vec::new());
        if !self.is_kw("WHERE") {
            return Ok((predicates, exists));
        }
        let pos = self.pos();
        self.bump();
        let mut top_or = false;
        loop {
            if expr::exists_at(&self.toks, self.i) {
                if exists.len() >= MAX_EXISTS {
                    return syntax(self.pos(), format!("more than {MAX_EXISTS} EXISTS conjuncts in one WHERE"));
                }
                exists.push(self.exists_pred()?);
                if self.is_kw("OR") || self.is_kw("XOR") {
                    return Err(GqlError::Unsupported(
                        "EXISTS { pattern } next to a top-level OR / XOR: parenthesise the OR".into(),
                    ));
                }
            } else {
                let mut i = self.i;
                let (e, info) = expr::parse_where(&self.toks, &mut i)?;
                self.i = i;
                top_or |= info.top_or;
                for c in e.conjuncts() {
                    match engine_predicate(&c, pos) {
                        Some(p) => predicates.push(p),
                        None if outer => self.residual.push(c),
                        None => {
                            return Err(GqlError::Unsupported(
                                "inside EXISTS { .. } and quantified groups, WHERE accepts only `var.col <op> literal` \
                                 and `var.col IS [NOT] NULL` conditions"
                                    .into(),
                            ))
                        }
                    }
                }
            }
            if !self.eat_kw("AND") {
                break;
            }
        }
        if top_or && !exists.is_empty() {
            return Err(GqlError::Unsupported(
                "EXISTS { pattern } next to a top-level OR / XOR: parenthesise the OR".into(),
            ));
        }
        Ok((predicates, exists))
    }

    /// `patterns [WHERE ..] { WITH v.col, .. MATCH (v).. [WHERE ..] }`. A `WITH` is the D-28
    /// `Gather` -> `Collect` bridge: the stages are merged into one pattern with a
    /// [`Hop::Bridge`] where the stages meet.
    fn match_part(&mut self) -> Result<(Vec<Pattern>, Vec<Predicate>, Vec<ExistsPred>)> {
        let mut patterns = self.patterns()?;
        let (mut predicates, mut exists) = self.where_items(true)?;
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
            let (more, more_exists) = self.where_items(true)?;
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
        let path = self.path_binding()?;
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
        Ok(Pattern { start, hops, path })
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
