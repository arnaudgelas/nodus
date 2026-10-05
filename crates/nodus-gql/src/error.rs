//! Errors of the text language.

use std::fmt;

/// Everything that can go wrong between query text and a result.
#[derive(Debug)]
#[non_exhaustive]
pub enum GqlError {
    /// The text is not in the grammar. `pos` is a byte offset into the query text.
    Syntax {
        /// Byte offset of the offending token.
        pos: usize,
        /// What was wrong.
        message: String,
    },
    /// Well-formed, but names a construct the engine deliberately cannot execute (joins,
    /// ordered predicates, undirected edges, ...). The message says why.
    Unsupported(String),
    /// Well-formed and supported in principle, but ill-scoped (unbound variable, a variable
    /// bound twice, a `RETURN` of a variable the plan cannot project).
    Bind(String),
    /// Evaluation of a bound query failed for a reason the engine did not raise: a type
    /// mismatch in an aggregate, a join result over its row budget, a kernel seed that is not
    /// exactly one vertex.
    Eval(String),
    /// The engine refused the lowered query (unknown relation, guard exceeded, ...).
    Engine(nodus::Error),
}

impl fmt::Display for GqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GqlError::Syntax { pos, message } => write!(f, "syntax error at byte {pos}: {message}"),
            GqlError::Unsupported(m) => write!(f, "unsupported: {m}"),
            GqlError::Bind(m) => write!(f, "binding error: {m}"),
            GqlError::Eval(m) => write!(f, "evaluation error: {m}"),
            GqlError::Engine(e) => write!(f, "engine error: {e}"),
        }
    }
}

impl std::error::Error for GqlError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            GqlError::Engine(e) => Some(e),
            _ => None,
        }
    }
}

impl From<nodus::Error> for GqlError {
    fn from(e: nodus::Error) -> Self {
        GqlError::Engine(e)
    }
}

/// Result alias.
pub type Result<T> = std::result::Result<T, GqlError>;

pub(crate) fn syntax<T>(pos: usize, message: impl Into<String>) -> Result<T> {
    Err(GqlError::Syntax { pos, message: message.into() })
}
