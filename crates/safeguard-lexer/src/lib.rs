//! Lexical tokeniser for the Safeguard finite-state-machine language.
//!
//! The lexer is built on [`logos`], which compiles each token's pattern
//! into a DFA at macro-expansion time. That matters here for two reasons:
//!
//! 1. **No runtime allocation per token.** Each `next()` call is a state
//!    transition over the input slice, not a regex `match`. The whole
//!    autopilot example tokenises in microseconds.
//! 2. **Deterministic priority resolution.** `#[token("…")]` literals
//!    beat `#[regex("…")]` patterns at equal length, so `state` always
//!    lexes as a keyword and `state_x` always lexes as an identifier.
//!    No ad-hoc keyword table walked after the regex match.
//!
//! The lexer is intentionally pure: it produces a token stream and a
//! parallel list of errors. The parser (Step 3) layers semantics on top
//! and the compiler driver (Step 9) is the only thing that decides what
//! to print to a user.
//!
//! # Error recovery
//!
//! On an unrecognised character, the lexer records a [`LexError`] and
//! moves on to the next token rather than stopping. This is required by
//! the project-level rule "never stop at the first error" — a single bad
//! Unicode character must not mask twenty downstream syntax errors.
//!
//! # Example
//!
//! ```
//! use safeguard_lexer::{tokenize, Token};
//!
//! let (tokens, errors) = tokenize("state Red { }");
//! assert!(errors.is_empty());
//! assert_eq!(tokens[0].token, Token::State);
//! assert_eq!(tokens[1].token, Token::Ident("Red".into()));
//! ```

use core::fmt;
use core::ops::Range;

use logos::Logos;
use thiserror::Error;

/// Byte-range span into the original source string.
///
/// We use `Range<usize>` directly (rather than a newtype) so the value is
/// drop-in compatible with `codespan_reporting::diagnostic::Label`, which
/// takes the same representation.
pub type Span = Range<usize>;

/// A single Safeguard token.
///
/// Variant names are the canonical reference for the syntax: a reviewer
/// reading this enum learns the whole token grammar of the language.
/// Per-variant `///` docs would be noise, so the type carries one big
/// doc comment and the variants themselves are deliberately
/// self-descriptive.
#[allow(missing_docs)]
#[derive(Debug, Clone, PartialEq, Logos)]
// Whitespace and `// …` line comments are skipped at the lexer level so
// downstream stages never see trivia.
#[logos(skip r"[ \t\r\n\f]+")]
#[logos(skip r"//[^\n]*")]
pub enum Token {
    // ─── Keywords ───────────────────────────────────────────────────
    #[token("sensor")]
    Sensor,
    #[token("actuator")]
    Actuator,
    #[token("state_machine")]
    StateMachine,
    #[token("state")]
    State,
    #[token("initial")]
    Initial,
    #[token("requires")]
    Requires,
    #[token("on")]
    On,
    #[token("where")]
    Where,
    #[token("entry")]
    Entry,
    #[token("exit")]
    Exit,
    #[token("do")]
    Do,
    #[token("global")]
    Global,
    #[token("unhandled")]
    Unhandled,
    #[token("true")]
    True,
    #[token("false")]
    False,

    // ─── Punctuation ────────────────────────────────────────────────
    #[token(":")]
    Colon,
    #[token(",")]
    Comma,
    #[token("(")]
    LParen,
    #[token(")")]
    RParen,
    #[token("{")]
    LBrace,
    #[token("}")]
    RBrace,
    #[token("->")]
    Arrow,
    #[token("..")]
    DotDot,

    // ─── Logical operators ──────────────────────────────────────────
    #[token("&&")]
    AndAnd,
    #[token("||")]
    OrOr,
    #[token("!")]
    Bang,

    // ─── Comparison operators ───────────────────────────────────────
    //
    // Order matters at the source level but not at the table level: logos
    // matches longest-first, so `<=` always beats `<`. The two-char ops
    // are listed first only for human readability.
    #[token("==")]
    EqEq,
    #[token("!=")]
    Neq,
    #[token("<=")]
    Le,
    #[token(">=")]
    Ge,
    #[token("<")]
    Lt,
    #[token(">")]
    Gt,

    // ─── Literals ───────────────────────────────────────────────────
    //
    // Float requires a digit on *both* sides of the dot, so `200..` lexes
    // cleanly as `Int(200)` + `DotDot` — that disambiguation is what
    // makes range syntax `0.0..200.0` work without parser look-ahead.
    //
    // The callbacks return `Option<…>` so a malformed payload (e.g. an
    // overflowing integer like `99999999999999999999`) fails the match
    // and is reported as a `LexError`, rather than silently truncating.
    #[regex(r"[0-9]+\.[0-9]+", |lex| lex.slice().parse::<f64>().ok())]
    Float(f64),

    #[regex(r"[0-9]+", |lex| lex.slice().parse::<i64>().ok())]
    Int(i64),

    // String literal with `\"` and `\\` escapes preserved verbatim — the
    // codegen layer reinterprets them when emitting C string literals.
    #[regex(r#""([^"\\]|\\.)*""#, |lex| {
        let s = lex.slice();
        Some(s[1..s.len() - 1].to_string())
    })]
    StringLit(String),

    // Identifiers and primitive type names share the same lexical class;
    // the parser interprets them in context.
    #[regex(r"[a-zA-Z_][a-zA-Z0-9_]*", |lex| lex.slice().to_string())]
    Ident(String),
}

impl Token {
    /// Short, human-readable description used in parser diagnostics.
    ///
    /// The string is chosen to read naturally inside a sentence like
    /// "expected `state`, found {token}".
    pub fn describe(&self) -> String {
        match self {
            Token::Sensor => "`sensor`".into(),
            Token::Actuator => "`actuator`".into(),
            Token::StateMachine => "`state_machine`".into(),
            Token::State => "`state`".into(),
            Token::Initial => "`initial`".into(),
            Token::Requires => "`requires`".into(),
            Token::On => "`on`".into(),
            Token::Where => "`where`".into(),
            Token::Entry => "`entry`".into(),
            Token::Exit => "`exit`".into(),
            Token::Do => "`do`".into(),
            Token::Global => "`global`".into(),
            Token::Unhandled => "`unhandled`".into(),
            Token::True => "`true`".into(),
            Token::False => "`false`".into(),
            Token::Colon => "`:`".into(),
            Token::Comma => "`,`".into(),
            Token::LParen => "`(`".into(),
            Token::RParen => "`)`".into(),
            Token::LBrace => "`{`".into(),
            Token::RBrace => "`}`".into(),
            Token::Arrow => "`->`".into(),
            Token::DotDot => "`..`".into(),
            Token::AndAnd => "`&&`".into(),
            Token::OrOr => "`||`".into(),
            Token::Bang => "`!`".into(),
            Token::EqEq => "`==`".into(),
            Token::Neq => "`!=`".into(),
            Token::Le => "`<=`".into(),
            Token::Ge => "`>=`".into(),
            Token::Lt => "`<`".into(),
            Token::Gt => "`>`".into(),
            Token::Float(v) => format!("float `{v}`"),
            Token::Int(v) => format!("integer `{v}`"),
            Token::StringLit(s) => format!("string \"{s}\""),
            Token::Ident(s) => format!("identifier `{s}`"),
        }
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}

/// A token together with its byte-range span in the source string.
#[derive(Debug, Clone, PartialEq)]
pub struct SpannedToken {
    /// The token itself.
    pub token: Token,
    /// Byte-range span of the matched lexeme in the original source.
    pub span: Span,
}

/// Errors produced by the lexer.
///
/// Each variant carries the span of the offending input so a
/// `codespan_reporting` diagnostic can underline exactly the right
/// characters.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum LexError {
    /// A byte (or sequence of bytes) that matched no token pattern.
    ///
    /// The slice is captured verbatim so a diagnostic can quote it.
    #[error("unexpected input `{slice}` at bytes {}..{}", span.start, span.end)]
    UnexpectedInput {
        /// The offending source slice, copied verbatim.
        slice: String,
        /// Span of the offending slice.
        span: Span,
    },
}

impl LexError {
    /// Span of this error, for diagnostic rendering.
    pub fn span(&self) -> &Span {
        match self {
            LexError::UnexpectedInput { span, .. } => span,
        }
    }
}

/// Tokenise a Safeguard source string.
///
/// Returns both the successful tokens and the list of errors. The lexer
/// continues past errors so the parser can still produce useful
/// diagnostics on the rest of the file — a property explicitly required
/// by the project's "never stop at the first error" rule.
pub fn tokenize(source: &str) -> (Vec<SpannedToken>, Vec<LexError>) {
    let mut tokens = Vec::new();
    let mut errors = Vec::new();

    for (result, span) in Token::lexer(source).spanned() {
        match result {
            Ok(token) => tokens.push(SpannedToken { token, span }),
            Err(()) => {
                let slice = source.get(span.clone()).unwrap_or("").to_string();
                errors.push(LexError::UnexpectedInput { slice, span });
            }
        }
    }

    (tokens, errors)
}

// ─── Tests ──────────────────────────────────────────────────────────
//
// Unit tests live in this file. Cross-crate integration tests against the
// example .sg files live in `tests/examples.rs` so they exercise the
// crate from the outside, the way a downstream consumer would.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Helper: tokenise and assert no lex errors.
    fn lex_ok(source: &str) -> Vec<Token> {
        let (toks, errs) = tokenize(source);
        assert!(errs.is_empty(), "unexpected lex errors: {errs:?}");
        toks.into_iter().map(|t| t.token).collect()
    }

    #[test]
    fn every_keyword_lexes() {
        let source = "sensor actuator state_machine state initial requires on where entry exit do global unhandled true false";
        let toks = lex_ok(source);
        assert_eq!(
            toks,
            vec![
                Token::Sensor,
                Token::Actuator,
                Token::StateMachine,
                Token::State,
                Token::Initial,
                Token::Requires,
                Token::On,
                Token::Where,
                Token::Entry,
                Token::Exit,
                Token::Do,
                Token::Global,
                Token::Unhandled,
                Token::True,
                Token::False,
            ]
        );
    }

    #[test]
    fn punctuation_lexes() {
        let toks = lex_ok(": , ( ) { } -> ..");
        assert_eq!(
            toks,
            vec![
                Token::Colon,
                Token::Comma,
                Token::LParen,
                Token::RParen,
                Token::LBrace,
                Token::RBrace,
                Token::Arrow,
                Token::DotDot,
            ]
        );
    }

    #[test]
    fn comparison_and_logical_operators_lex() {
        // The critical disambiguation here is `<=` vs `<` and `>=` vs `>`.
        let toks = lex_ok("== != <= >= < > && || !");
        assert_eq!(
            toks,
            vec![
                Token::EqEq,
                Token::Neq,
                Token::Le,
                Token::Ge,
                Token::Lt,
                Token::Gt,
                Token::AndAnd,
                Token::OrOr,
                Token::Bang,
            ]
        );
    }

    #[test]
    fn integer_literal() {
        assert_eq!(
            lex_ok("0 42 500 9999"),
            vec![
                Token::Int(0),
                Token::Int(42),
                Token::Int(500),
                Token::Int(9999)
            ]
        );
    }

    #[test]
    fn float_literal() {
        // Avoiding `3.14` as a literal because the `clippy::approx_constant`
        // lint flags it as a near-miss of `f64::consts::PI`. `1.5` makes
        // the same point about float parsing without the false positive.
        assert_eq!(
            lex_ok("0.0 1.5 200.0"),
            vec![Token::Float(0.0), Token::Float(1.5), Token::Float(200.0)]
        );
    }

    /// This is the case the spec calls out explicitly: the range syntax
    /// in `speed: 0.0..200.0 speed_kph` must produce three tokens, not
    /// one weird float-with-extra-dots.
    #[test]
    fn float_range_disambiguates_correctly() {
        let toks = lex_ok("0.0..200.0");
        assert_eq!(
            toks,
            vec![Token::Float(0.0), Token::DotDot, Token::Float(200.0)]
        );
    }

    /// The integer-range form (`0..200`) is what SG004 catches when the
    /// sensor type is a float. The lexer should still produce three clean
    /// tokens so the parser can produce a precise diagnostic.
    #[test]
    fn integer_range_lexes_too() {
        let toks = lex_ok("0..200");
        assert_eq!(toks, vec![Token::Int(0), Token::DotDot, Token::Int(200)]);
    }

    #[test]
    fn string_literal() {
        let toks = lex_ok(r#""Emergency brake during lane change""#);
        assert_eq!(
            toks,
            vec![Token::StringLit(
                "Emergency brake during lane change".into()
            )]
        );
    }

    #[test]
    fn string_with_url_does_not_start_a_comment() {
        // The `//` inside the string must not be interpreted as a comment.
        let toks = lex_ok(r#""http://example.com""#);
        assert_eq!(toks, vec![Token::StringLit("http://example.com".into())]);
    }

    #[test]
    fn identifier_with_underscores_and_digits() {
        let toks = lex_ok("blinker_on speed_kph state2 _internal");
        assert_eq!(
            toks,
            vec![
                Token::Ident("blinker_on".into()),
                Token::Ident("speed_kph".into()),
                Token::Ident("state2".into()),
                Token::Ident("_internal".into()),
            ]
        );
    }

    /// `state_machine` is a single keyword, but `stateful` is just an
    /// identifier — logos' longest-match resolution must produce the
    /// right token in each case.
    #[test]
    fn keyword_prefix_does_not_capture_longer_identifier() {
        let toks = lex_ok("state stateful state_machine");
        assert_eq!(
            toks,
            vec![
                Token::State,
                Token::Ident("stateful".into()),
                Token::StateMachine,
            ]
        );
    }

    #[test]
    fn line_comments_are_skipped() {
        let toks = lex_ok("// this is a comment\nstate Red");
        assert_eq!(toks, vec![Token::State, Token::Ident("Red".into())]);
    }

    #[test]
    fn whitespace_is_skipped() {
        let toks = lex_ok("  state\t\n  Red\r\n  ");
        assert_eq!(toks, vec![Token::State, Token::Ident("Red".into())]);
    }

    #[test]
    fn spans_are_accurate() {
        let (toks, errs) = tokenize("state Red");
        assert!(errs.is_empty());
        assert_eq!(toks[0].span, 0..5); // "state"
        assert_eq!(toks[1].span, 6..9); // "Red"
    }

    #[test]
    fn unexpected_char_is_reported_and_recovery_continues() {
        // `@` is not a Safeguard token. The lexer must report it once
        // and keep producing valid tokens afterwards.
        let (toks, errs) = tokenize("state @ Red");
        assert_eq!(toks.len(), 2);
        assert_eq!(toks[0].token, Token::State);
        assert_eq!(toks[1].token, Token::Ident("Red".into()));
        assert_eq!(errs.len(), 1);
        match &errs[0] {
            LexError::UnexpectedInput { slice, span } => {
                assert_eq!(slice, "@");
                assert_eq!(span, &(6..7));
            }
        }
    }

    #[test]
    fn empty_input_produces_no_tokens_no_errors() {
        let (toks, errs) = tokenize("");
        assert!(toks.is_empty());
        assert!(errs.is_empty());
    }

    #[test]
    fn only_whitespace_and_comments_produces_no_tokens() {
        let (toks, errs) = tokenize("   \n // just a comment \n  ");
        assert!(toks.is_empty());
        assert!(errs.is_empty());
    }

    #[test]
    fn small_state_machine_lexes_end_to_end() {
        let source = "state_machine Tiny { initial state A { on T -> A } }";
        let toks = lex_ok(source);
        assert_eq!(
            toks,
            vec![
                Token::StateMachine,
                Token::Ident("Tiny".into()),
                Token::LBrace,
                Token::Initial,
                Token::State,
                Token::Ident("A".into()),
                Token::LBrace,
                Token::On,
                Token::Ident("T".into()),
                Token::Arrow,
                Token::Ident("A".into()),
                Token::RBrace,
                Token::RBrace,
            ]
        );
    }

    #[test]
    fn describe_renders_reasonable_strings() {
        assert_eq!(Token::State.describe(), "`state`");
        assert_eq!(Token::Ident("Red".into()).describe(), "identifier `Red`");
        assert_eq!(Token::Int(42).describe(), "integer `42`");
        assert_eq!(Token::Float(1.5).describe(), "float `1.5`");
    }

    /// A pathological input the fuzzer would eventually find on its own:
    /// the lexer must not panic on overflowing integer literals, and the
    /// failure must surface as a `LexError` rather than a silent wrap.
    #[test]
    fn integer_overflow_is_an_error_not_a_panic() {
        let (toks, errs) = tokenize("99999999999999999999999999");
        assert!(
            toks.is_empty(),
            "no token should be produced for an overflowing int"
        );
        assert_eq!(errs.len(), 1);
    }
}
