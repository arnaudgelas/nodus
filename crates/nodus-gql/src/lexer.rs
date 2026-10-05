//! Hand-written lexer. Keywords are not reserved at this level: they are identifiers the
//! parser matches case-insensitively in keyword position.

use crate::error::{syntax, Result};

/// A lexical token.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Token {
    /// Identifier or keyword.
    Ident(String),
    /// Integer literal (non-negative; a leading `-` is a separate token).
    Int(i64),
    /// Float literal.
    Float(f64),
    /// String literal (single or double quoted).
    Str(String),
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// `[`
    LBracket,
    /// `]`
    RBracket,
    /// `{`
    LBrace,
    /// `}`
    RBrace,
    /// `:`
    Colon,
    /// `,`
    Comma,
    /// `.`
    Dot,
    /// `..`
    DotDot,
    /// `-`
    Dash,
    /// `->`
    Arrow,
    /// `<-`
    LArrow,
    /// `=[` (opens a hyperedge hop)
    HyperOpen,
    /// `]=` (closes a hyperedge hop)
    HyperClose,
    /// `=`
    Eq,
    /// `<>` or `!=`
    Ne,
    /// `<`, `>`, `<=`, `>=` (lexed only so the parser can refuse them with a real reason)
    Ordered(String),
    /// `*`
    Star,
    /// `?`
    Question,
    /// `|`
    Pipe,
    /// `+` (expressions; quantifier `+`)
    Plus,
    /// `/` (expressions only)
    Slash,
    /// `%` (expressions only)
    Percent,
    /// `+=` (property-map merge in `SET`)
    PlusEq,
    /// `&`
    Amp,
    /// `!` (not followed by `=`)
    Bang,
    /// End of input.
    Eof,
}

/// Tokenise `src`; each token carries its byte offset.
pub fn lex(src: &str) -> Result<Vec<(Token, usize)>> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let start = i;
        let next = b.get(i + 1).copied();
        match c {
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
                continue;
            }
            b'(' => out.push((Token::LParen, start)),
            b')' => out.push((Token::RParen, start)),
            b'{' => out.push((Token::LBrace, start)),
            b'}' => out.push((Token::RBrace, start)),
            b':' => out.push((Token::Colon, start)),
            b',' => out.push((Token::Comma, start)),
            b'*' => out.push((Token::Star, start)),
            b'?' => out.push((Token::Question, start)),
            b'|' => out.push((Token::Pipe, start)),
            b'+' if next == Some(b'=') => {
                out.push((Token::PlusEq, start));
                i += 1;
            }
            b'+' => out.push((Token::Plus, start)),
            b'/' => out.push((Token::Slash, start)),
            b'%' => out.push((Token::Percent, start)),
            b'&' => out.push((Token::Amp, start)),
            b'!' if next != Some(b'=') => out.push((Token::Bang, start)),
            b'[' => out.push((Token::LBracket, start)),
            b']' if next == Some(b'=') => {
                out.push((Token::HyperClose, start));
                i += 1;
            }
            b']' => out.push((Token::RBracket, start)),
            b'=' if next == Some(b'[') => {
                out.push((Token::HyperOpen, start));
                i += 1;
            }
            b'=' => out.push((Token::Eq, start)),
            b'!' if next == Some(b'=') => {
                out.push((Token::Ne, start));
                i += 1;
            }
            b'<' if next == Some(b'-') => {
                out.push((Token::LArrow, start));
                i += 1;
            }
            b'<' if next == Some(b'>') => {
                out.push((Token::Ne, start));
                i += 1;
            }
            b'<' | b'>' => {
                if next == Some(b'=') {
                    out.push((Token::Ordered(format!("{}=", c as char)), start));
                    i += 1;
                } else {
                    out.push((Token::Ordered((c as char).to_string()), start));
                }
            }
            b'-' if next == Some(b'>') => {
                out.push((Token::Arrow, start));
                i += 1;
            }
            b'-' => out.push((Token::Dash, start)),
            b'.' if next == Some(b'.') => {
                out.push((Token::DotDot, start));
                i += 1;
            }
            b'.' => out.push((Token::Dot, start)),
            b'\'' | b'"' => {
                let quote = c;
                let mut s = String::new();
                i += 1;
                loop {
                    match b.get(i) {
                        None => return syntax(start, "unterminated string literal"),
                        Some(&q) if q == quote => {
                            if b.get(i + 1) == Some(&quote) {
                                s.push(quote as char);
                                i += 2;
                                continue;
                            }
                            break;
                        }
                        Some(_) => {
                            let ch = src[i..].chars().next().expect("in bounds");
                            s.push(ch);
                            i += ch.len_utf8();
                        }
                    }
                }
                out.push((Token::Str(s), start));
            }
            b'0'..=b'9' => {
                let mut j = i;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                let is_float = b.get(j) == Some(&b'.') && b.get(j + 1).is_some_and(u8::is_ascii_digit);
                if is_float {
                    j += 1;
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    match src[i..j].parse::<f64>() {
                        Ok(v) => out.push((Token::Float(v), start)),
                        Err(_) => return syntax(start, "bad float literal"),
                    }
                } else {
                    match src[i..j].parse::<i64>() {
                        Ok(v) => out.push((Token::Int(v), start)),
                        Err(_) => return syntax(start, "integer literal out of range"),
                    }
                }
                i = j;
                continue;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let mut j = i;
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                    j += 1;
                }
                out.push((Token::Ident(src[i..j].to_string()), start));
                i = j;
                continue;
            }
            _ => return syntax(start, format!("unexpected character {:?}", src[i..].chars().next().unwrap_or('?'))),
        }
        i += 1;
    }
    out.push((Token::Eof, src.len()));
    Ok(out)
}
