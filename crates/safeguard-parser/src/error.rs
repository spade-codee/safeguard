//! Parser diagnostics.
//!
//! Every variant carries a [`Span`] so the CLI driver (Step 9) can render
//! a `codespan_reporting` diagnostic that underlines the precise byte
//! range. The conversion to `codespan_reporting::diagnostic::Diagnostic`
//! is *not* done in this crate — that would couple the parser to the
//! choice of renderer.

use safeguard_lexer::{LexError, Span};
use thiserror::Error;

/// A single diagnostic produced by the parser pipeline.
///
/// The pipeline includes the lexer, so `LexError` is folded into this
/// enum via `From`. Callers only have to handle one error type.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ParseError {
    /// A lex-stage error (an unknown character, an overflowing literal).
    #[error("{0}")]
    Lex(#[from] LexError),

    /// A token of the wrong kind appeared where another was required.
    #[error("expected {expected}, found {found}")]
    UnexpectedToken {
        /// Human-readable description of what the parser expected.
        expected: String,
        /// Human-readable description of what it actually saw.
        found: String,
        /// Byte-range span of the offending token.
        span: Span,
    },

    /// The token stream ended while the parser still expected something.
    #[error("expected {expected}, found end of file")]
    UnexpectedEof {
        /// Human-readable description of what the parser expected.
        expected: String,
        /// One-byte span at the end of source, for diagnostic anchoring.
        span: Span,
    },

    /// An expression has too many operators and parentheses.
    #[error("expression is too complex: at most {limit} operators and parentheses are allowed")]
    ExpressionTooComplex {
        /// The limit that was exceeded.
        limit: usize,
        /// Span of the token that exceeded it.
        span: Span,
    },

    /// A numeric literal was malformed in a way the lexer couldn't catch
    /// (currently unused; reserved for future expansion).
    #[error("invalid numeric literal: {reason}")]
    InvalidLiteral {
        /// Why the literal is invalid.
        reason: String,
        /// Span of the literal.
        span: Span,
    },
}

impl ParseError {
    /// The span associated with this error.
    pub fn span(&self) -> &Span {
        match self {
            ParseError::Lex(e) => e.span(),
            ParseError::UnexpectedToken { span, .. } => span,
            ParseError::UnexpectedEof { span, .. } => span,
            ParseError::ExpressionTooComplex { span, .. } => span,
            ParseError::InvalidLiteral { span, .. } => span,
        }
    }
}
