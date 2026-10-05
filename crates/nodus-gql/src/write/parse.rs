//! Parser of data-modification statements. The read prefix is handed to the read parser; the
//! write clauses are parsed here from the same token stream (the lexer is shared).

use nodus::Value;

use super::ast::*;
use crate::ast::HopDir;
use crate::error::{syntax, GqlError, Result};
use crate::lexer::{lex, Token};
use crate::parser::parse_match_prefix;

const WRITE_KWS: [&str; 6] = ["INSERT", "MERGE", "SET", "REMOVE", "DELETE", "DETACH"];

fn is_write_kw(t: &Token) -> bool {
    matches!(t, Token::Ident(s) if WRITE_KWS.iter().any(|k| s.eq_ignore_ascii_case(k)))
}

/// Parse a data-modification statement.
pub fn parse_write(src: &str) -> Result<WriteStatement> {
    let toks = lex(src)?;
    // The first write keyword at nesting depth 0 that is not a property access (`a.set`).
    let mut depth = 0i32;
    let mut first = None;
    for (i, (t, _)) in toks.iter().enumerate() {
        match t {
            Token::LParen | Token::LBracket | Token::LBrace | Token::HyperOpen => depth += 1,
            Token::RParen | Token::RBracket | Token::RBrace | Token::HyperClose => depth -= 1,
            _ if depth == 0 && is_write_kw(t) && !(i > 0 && toks[i - 1].0 == Token::Dot) => {
                first = Some(i);
                break;
            }
            _ => {}
        }
    }
    let Some(idx) = first else {
        let hint = if matches!(&toks[0].0, Token::Ident(s) if s.eq_ignore_ascii_case("MATCH")) {
            " (a read-only query: use `nodus_gql::execute`)"
        } else {
            ""
        };
        return syntax(0, format!("expected a write clause (INSERT, MERGE, SET, REMOVE or DELETE){hint}"));
    };
    let prefix = if idx == 0 {
        None
    } else {
        let mut head: Vec<_> = toks[..idx].to_vec();
        head.push((Token::Eof, toks[idx].1));
        Some(parse_match_prefix(head)?)
    };
    let mut p = Wp { toks: toks[idx..].to_vec(), i: 0 };
    let mut clauses = Vec::new();
    while is_write_kw(p.peek()) {
        clauses.push(p.clause()?);
    }
    let mut returns = Vec::new();
    if p.eat_kw("RETURN") {
        loop {
            returns.push(p.return_item()?);
            if !p.eat(&Token::Comma) {
                break;
            }
        }
    }
    if p.peek() != &Token::Eof {
        return syntax(p.pos(), format!("unexpected {:?} (expected a write clause, RETURN or the end)", p.peek()));
    }
    Ok(WriteStatement { prefix, clauses, returns })
}

struct Wp {
    toks: Vec<(Token, usize)>,
    i: usize,
}

impl Wp {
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
    fn ident(&mut self, what: &str) -> Result<String> {
        match self.peek().clone() {
            Token::Ident(s) => {
                self.bump();
                Ok(s)
            }
            t => syntax(self.pos(), format!("expected {what}, found {t:?}")),
        }
    }

    fn clause(&mut self) -> Result<WriteClause> {
        if self.eat_kw("INSERT") {
            let mut ps = vec![self.pattern()?];
            while self.eat(&Token::Comma) {
                ps.push(self.pattern()?);
            }
            Ok(WriteClause::Insert(ps))
        } else if self.eat_kw("MERGE") {
            let p = self.pattern()?;
            if self.is_kw("ON") {
                return Err(GqlError::Unsupported(
                    "MERGE .. ON CREATE / ON MATCH is not supported: follow the MERGE with a SET clause (it runs for \
                     matched and created rows alike)"
                        .into(),
                ));
            }
            if self.peek() == &Token::Comma {
                return Err(GqlError::Unsupported("MERGE takes exactly one pattern".into()));
            }
            Ok(WriteClause::Merge(p))
        } else if self.eat_kw("SET") {
            let mut items = vec![self.set_item()?];
            while self.eat(&Token::Comma) {
                items.push(self.set_item()?);
            }
            Ok(WriteClause::Set(items))
        } else if self.eat_kw("REMOVE") {
            let mut items = vec![self.remove_item()?];
            while self.eat(&Token::Comma) {
                items.push(self.remove_item()?);
            }
            Ok(WriteClause::Remove(items))
        } else {
            let detach = self.eat_kw("DETACH");
            if !self.eat_kw("DELETE") {
                return syntax(self.pos(), "expected DELETE after DETACH");
            }
            let mut targets = vec![self.delete_target()?];
            while self.eat(&Token::Comma) {
                targets.push(self.delete_target()?);
            }
            Ok(WriteClause::Delete { detach, targets })
        }
    }

    fn labels(&mut self) -> Result<Vec<String>> {
        let mut labels = Vec::new();
        while self.eat(&Token::Colon) {
            labels.push(self.ident("label")?);
        }
        Ok(labels)
    }

    fn value(&mut self) -> Result<ValueExpr> {
        if self.is_kw("NULL") {
            self.bump();
            return Ok(ValueExpr::Lit(Value::Null));
        }
        if matches!(self.peek(), Token::Ident(s) if !s.eq_ignore_ascii_case("true") && !s.eq_ignore_ascii_case("false")) {
            let v = self.ident("variable")?;
            self.expect(Token::Dot, "'.' (a property reference is var.column)")?;
            return Ok(ValueExpr::Prop(v, self.ident("column name")?));
        }
        let neg = self.eat(&Token::Dash);
        let pos = self.pos();
        match self.bump() {
            Token::Int(n) => Ok(ValueExpr::Lit(Value::I64(if neg { -n } else { n }))),
            Token::Float(x) => Ok(ValueExpr::Lit(Value::F64(if neg { -x } else { x }))),
            Token::Str(s) if !neg => Ok(ValueExpr::Lit(Value::String(s))),
            Token::Ident(s) if !neg && s.eq_ignore_ascii_case("true") => Ok(ValueExpr::Lit(Value::Bool(true))),
            Token::Ident(s) if !neg && s.eq_ignore_ascii_case("false") => Ok(ValueExpr::Lit(Value::Bool(false))),
            t => syntax(pos, format!("expected a literal, NULL or var.column, found {t:?}")),
        }
    }

    fn prop_map(&mut self) -> Result<Vec<(String, ValueExpr)>> {
        self.expect(Token::LBrace, "'{'")?;
        let mut props = Vec::new();
        if self.peek() != &Token::RBrace {
            loop {
                let k = self.ident("property name")?;
                self.expect(Token::Colon, "':' after the property name")?;
                props.push((k, self.value()?));
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
        }
        self.expect(Token::RBrace, "'}'")?;
        Ok(props)
    }

    fn node(&mut self) -> Result<InsNode> {
        self.expect(Token::LParen, "'(' starting a node")?;
        let var = if matches!(self.peek(), Token::Ident(_)) { Some(self.ident("variable")?) } else { None };
        let labels = self.labels()?;
        let props = if self.peek() == &Token::LBrace { self.prop_map()? } else { Vec::new() };
        self.expect(Token::RParen, "')'")?;
        Ok(InsNode { var, labels, props })
    }

    /// `[var:rel]`
    fn edge_spec(&mut self) -> Result<(Option<String>, String)> {
        self.expect(Token::LBracket, "'[' starting an edge spec")?;
        let var = if matches!(self.peek(), Token::Ident(_)) { Some(self.ident("edge variable")?) } else { None };
        self.expect(Token::Colon, "':' before the relation name")?;
        let rel = self.ident("relation name")?;
        match self.peek() {
            Token::Pipe | Token::Star => {
                return Err(GqlError::Unsupported(
                    "an inserted or deleted edge names exactly one relation (no `|`, no `*` length)".into(),
                ))
            }
            Token::LBrace => {
                return Err(GqlError::Unsupported(
                    "edges carry no properties in the engine: `{..}` on an edge is not supported".into(),
                ))
            }
            _ => {}
        }
        self.expect(Token::RBracket, "']'")?;
        Ok((var, rel))
    }

    fn pattern(&mut self) -> Result<InsPattern> {
        if self.peek() == &Token::HyperOpen {
            self.bump();
            let var = if matches!(self.peek(), Token::Ident(_)) { Some(self.ident("hyperedge variable")?) } else { None };
            self.expect(Token::Colon, "':' before the hyper-relation name")?;
            let hyper = self.ident("hyper-relation name")?;
            self.expect(Token::LBrace, "'{' starting role bindings")?;
            let mut roles = Vec::new();
            loop {
                let role = self.ident("role name")?;
                self.expect(Token::Colon, "':' after the role name")?;
                if self.peek() == &Token::Question {
                    return Err(GqlError::Unsupported("`?` (unbound role) has no meaning in a write".into()));
                }
                roles.push((role, self.ident("variable")?));
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
            self.expect(Token::RBrace, "'}'")?;
            if self.is_kw("OR") {
                return Err(GqlError::Unsupported("`OR` alternatives are a read-side construct".into()));
            }
            self.expect(Token::HyperClose, "']='")?;
            return Ok(InsPattern::Hyper { var, hyper, roles });
        }
        let start = self.node()?;
        let mut hops = Vec::new();
        loop {
            match self.peek() {
                Token::Dash => {
                    self.bump();
                    let (var, relation) = self.edge_spec()?;
                    match self.peek() {
                        Token::Arrow => {
                            self.bump();
                        }
                        Token::Dash => {
                            return Err(GqlError::Unsupported(
                                "undirected edges `-[..]-` are not supported: every relation is directed".into(),
                            ))
                        }
                        t => return syntax(self.pos(), format!("expected '->', found {t:?}")),
                    }
                    hops.push(InsHop { dir: HopDir::Out, var, relation, node: self.node()? });
                }
                Token::LArrow => {
                    self.bump();
                    let (var, relation) = self.edge_spec()?;
                    self.expect(Token::Dash, "'-' closing a reverse hop")?;
                    hops.push(InsHop { dir: HopDir::In, var, relation, node: self.node()? });
                }
                _ => break,
            }
        }
        Ok(InsPattern::Path { start, hops })
    }

    fn set_item(&mut self) -> Result<SetItem> {
        let var = self.ident("variable")?;
        match self.peek() {
            Token::Dot => {
                self.bump();
                let column = self.ident("column name")?;
                self.expect(Token::Eq, "'=' (SET v.col = value)")?;
                Ok(SetItem::Prop { var, column, value: self.value()? })
            }
            Token::Colon => Ok(SetItem::Labels { var, labels: self.labels()? }),
            Token::PlusEq => {
                self.bump();
                Ok(SetItem::Merge { var, props: self.prop_map()? })
            }
            Token::Eq => Err(GqlError::Unsupported(
                "`SET v = {..}` (replace every property) is not supported: use `SET v += {..}` or REMOVE".into(),
            )),
            t => syntax(self.pos(), format!("expected '.', ':' or '+=' after the variable, found {t:?}")),
        }
    }

    fn remove_item(&mut self) -> Result<RemoveItem> {
        let var = self.ident("variable")?;
        match self.peek() {
            Token::Dot => {
                self.bump();
                Ok(RemoveItem::Prop { var, column: self.ident("column name")? })
            }
            Token::Colon => Ok(RemoveItem::Labels { var, labels: self.labels()? }),
            t => syntax(self.pos(), format!("expected '.' or ':' after the variable, found {t:?}")),
        }
    }

    fn delete_target(&mut self) -> Result<DeleteTarget> {
        if self.peek() != &Token::LParen {
            return Ok(DeleteTarget::Var(self.ident("variable")?));
        }
        let left = self.bare_node()?;
        let (dir, relation) = match self.peek() {
            Token::Dash => {
                self.bump();
                let (v, r) = self.edge_spec()?;
                if v.is_some() {
                    return syntax(self.pos(), "an edge variable is not allowed in a DELETE pattern (delete the variable instead)");
                }
                self.expect(Token::Arrow, "'->'")?;
                (HopDir::Out, r)
            }
            Token::LArrow => {
                self.bump();
                let (v, r) = self.edge_spec()?;
                if v.is_some() {
                    return syntax(self.pos(), "an edge variable is not allowed in a DELETE pattern (delete the variable instead)");
                }
                self.expect(Token::Dash, "'-'")?;
                (HopDir::In, r)
            }
            t => return syntax(self.pos(), format!("expected an edge hop `-[:rel]->` after the node, found {t:?}")),
        };
        let right = self.bare_node()?;
        Ok(DeleteTarget::Edge { left, dir, relation, right })
    }

    fn bare_node(&mut self) -> Result<String> {
        self.expect(Token::LParen, "'('")?;
        let v = self.ident("variable (a DELETE pattern names bound variables only)")?;
        self.expect(Token::RParen, "')'")?;
        Ok(v)
    }

    fn return_item(&mut self) -> Result<WriteReturn> {
        if self.peek_at(1) == &Token::LParen {
            return Err(GqlError::Unsupported("aggregates are not supported in the RETURN of a write statement".into()));
        }
        let v = self.ident("variable")?;
        if self.eat(&Token::Dot) {
            Ok(WriteReturn::Prop(v, self.ident("column name")?))
        } else {
            Ok(WriteReturn::Var(v))
        }
    }
}
