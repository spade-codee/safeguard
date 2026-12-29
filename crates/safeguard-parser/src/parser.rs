//! Recursive-descent parser for Safeguard.
//!
//! The parser is intentionally hand-rolled — see the crate-level rationale
//! in `lib.rs`. Each grammar rule is a method on `Parser`, named after
//! the non-terminal it parses (`parse_state_machine`, `parse_event_handler`,
//! and so on). A reviewer can read the grammar comment in `lib.rs` and
//! the method bodies side-by-side.
//!
//! # Error recovery
//!
//! On error the parser logs to `self.errors`, then **synchronises** to the
//! next top-level keyword (`sensor`, `actuator`, `state_machine`) before
//! attempting to parse again. This guarantees we report multiple syntax
//! errors per run, which is required by the project's "never bail on the
//! first error" rule.

use safeguard_lexer::{Span, SpannedToken, Token};

use crate::ast::*;
use crate::error::ParseError;

/// Most operators and parentheses allowed in one expression.
///
/// Each one can add a level to the tree, and the parser and every later pass
/// walk that tree recursively. Without a limit, a small hostile or generated
/// file overflows the stack and aborts the compiler.
const MAX_EXPR_SIZE: usize = 256;

/// Internal parser state.
///
/// The parser is single-pass and linear; `pos` is the index of the next
/// token to consume.
pub(crate) struct Parser<'a> {
    tokens: &'a [SpannedToken],
    pos: usize,
    eof_span: Span,
    /// Operators and parentheses seen in the current expression.
    expr_size: usize,
    /// Errors accumulated during parsing. Not exposed directly — callers
    /// receive them via the public `parse` API.
    pub(crate) errors: Vec<ParseError>,
}

impl<'a> Parser<'a> {
    pub(crate) fn new(tokens: &'a [SpannedToken], source_len: usize) -> Self {
        // EOF span is a zero-width slice at the end of the source so a
        // "found end of file" diagnostic still anchors at the right line.
        let eof_span = source_len..source_len;
        Self {
            tokens,
            pos: 0,
            eof_span,
            expr_size: 0,
            errors: Vec::new(),
        }
    }

    // ────────────────────────────────────────────────────────────────
    // Token-stream primitives
    // ────────────────────────────────────────────────────────────────

    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos).map(|t| &t.token)
    }

    fn peek_span(&self) -> Span {
        self.tokens
            .get(self.pos)
            .map(|t| t.span.clone())
            .unwrap_or_else(|| self.eof_span.clone())
    }

    fn advance(&mut self) -> Option<&'a SpannedToken> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    /// True iff the next token equals `expected` ignoring payload fields.
    fn at(&self, expected: &Token) -> bool {
        match (self.peek(), expected) {
            (Some(Token::Ident(_)), Token::Ident(_)) => true,
            (Some(Token::Int(_)), Token::Int(_)) => true,
            (Some(Token::Float(_)), Token::Float(_)) => true,
            (Some(Token::StringLit(_)), Token::StringLit(_)) => true,
            (Some(t), e) => t == e,
            _ => false,
        }
    }

    /// If the next token is exactly `expected`, consume and return it.
    /// Otherwise emit an `UnexpectedToken` / `UnexpectedEof` error and
    /// return `None`. The parser keeps going so we collect errors.
    fn expect(&mut self, expected: &Token, what: &str) -> Option<&'a SpannedToken> {
        if self.at(expected) {
            self.advance()
        } else {
            self.error_here(what);
            None
        }
    }

    fn error_here(&mut self, expected: &str) {
        match self.tokens.get(self.pos) {
            Some(t) => self.errors.push(ParseError::UnexpectedToken {
                expected: expected.to_string(),
                found: t.token.describe(),
                span: t.span.clone(),
            }),
            None => self.errors.push(ParseError::UnexpectedEof {
                expected: expected.to_string(),
                span: self.eof_span.clone(),
            }),
        }
    }

    /// Skip tokens until the next plausible top-level keyword. Used to
    /// recover after a syntax error so subsequent items still parse.
    fn synchronize_top_level(&mut self) {
        while let Some(tok) = self.peek() {
            if matches!(tok, Token::Sensor | Token::Actuator | Token::StateMachine) {
                return;
            }
            self.pos += 1;
        }
    }

    /// Skip tokens until we hit a matched `}` at the current brace depth.
    /// Used to recover inside a block when its body is malformed.
    fn skip_to_close_brace(&mut self) {
        let mut depth = 1_i32;
        while let Some(tok) = self.peek() {
            match tok {
                Token::LBrace => {
                    depth += 1;
                    self.pos += 1;
                }
                Token::RBrace => {
                    depth -= 1;
                    self.pos += 1;
                    if depth == 0 {
                        return;
                    }
                }
                _ => self.pos += 1,
            }
        }
    }

    // ────────────────────────────────────────────────────────────────
    // Top-level
    // ────────────────────────────────────────────────────────────────

    pub(crate) fn parse_program(&mut self) -> Program {
        let mut program = Program::default();
        while let Some(tok) = self.peek() {
            let start_pos = self.pos;
            match tok {
                Token::Sensor => match self.parse_sensor_decl() {
                    Some(s) => program.sensors.push(s),
                    None => self.synchronize_top_level(),
                },
                Token::Actuator => match self.parse_actuator_decl() {
                    Some(a) => program.actuators.push(a),
                    None => self.synchronize_top_level(),
                },
                Token::StateMachine => match self.parse_state_machine() {
                    Some(m) => program.machines.push(m),
                    None => self.synchronize_top_level(),
                },
                _ => {
                    self.error_here("`sensor`, `actuator`, or `state_machine`");
                    self.synchronize_top_level();
                }
            }
            // Guard against any sub-parser that fails without advancing —
            // this would otherwise produce an infinite loop. Defensive,
            // but cheap, and a one-liner.
            if self.pos == start_pos {
                self.pos += 1;
            }
        }
        program
    }

    // ────────────────────────────────────────────────────────────────
    // Declarations
    // ────────────────────────────────────────────────────────────────

    fn parse_sensor_decl(&mut self) -> Option<SensorDecl> {
        let start = self.peek_span().start;
        self.expect(&Token::Sensor, "`sensor`")?;
        let name = self.expect_ident("sensor name")?;
        self.expect(&Token::Colon, "`:` after sensor name")?;
        let ty = self.expect_ident("type name")?;
        let span = start..ty.span.end;
        Some(SensorDecl { name, ty, span })
    }

    fn parse_actuator_decl(&mut self) -> Option<ActuatorDecl> {
        let start = self.peek_span().start;
        self.expect(&Token::Actuator, "`actuator`")?;
        let name = self.expect_ident("actuator name")?;
        self.expect(&Token::LParen, "`(` after actuator name")?;

        let mut params = Vec::new();
        if !self.at(&Token::RParen) {
            loop {
                let p = self.parse_param()?;
                params.push(p);
                if self.at(&Token::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        let close = self.expect(&Token::RParen, "`)` to close actuator parameters")?;
        let span = start..close.span.end;
        Some(ActuatorDecl { name, params, span })
    }

    fn parse_param(&mut self) -> Option<Param> {
        let name = self.expect_param_name("parameter name")?;
        self.expect(&Token::Colon, "`:` between parameter name and type")?;
        let ty = self.expect_ident("parameter type")?;
        let span = name.span.start..ty.span.end;
        Some(Param { name, ty, span })
    }

    /// Parameter names allow the soft keyword `on` — the language spec's
    /// own example uses `actuator set_blinker(on: bool)`, so the lexer's
    /// keyword priority has to be relaxed in this one context. Any other
    /// keyword in this position is still a parse error.
    fn expect_param_name(&mut self, what: &str) -> Option<Spanned<String>> {
        match self.tokens.get(self.pos) {
            Some(SpannedToken {
                token: Token::Ident(name),
                span,
            }) => {
                let s = Spanned::new(name.clone(), span.clone());
                self.pos += 1;
                Some(s)
            }
            Some(SpannedToken {
                token: Token::On,
                span,
            }) => {
                let s = Spanned::new("on".to_string(), span.clone());
                self.pos += 1;
                Some(s)
            }
            _ => {
                self.error_here(what);
                None
            }
        }
    }

    // ────────────────────────────────────────────────────────────────
    // State machines
    // ────────────────────────────────────────────────────────────────

    fn parse_state_machine(&mut self) -> Option<StateMachine> {
        let start = self.peek_span().start;
        self.expect(&Token::StateMachine, "`state_machine`")?;
        let name = self.expect_ident("state-machine name")?;
        self.expect(&Token::LBrace, "`{` to open state-machine body")?;

        let mut states = Vec::new();
        let mut globals = Vec::new();
        while !self.at(&Token::RBrace) && self.peek().is_some() {
            match self.peek() {
                Some(Token::Initial) | Some(Token::State) => match self.parse_state() {
                    Some(s) => states.push(s),
                    None => self.skip_to_close_brace(),
                },
                Some(Token::Global) => match self.parse_global_block() {
                    Some(gs) => globals.extend(gs),
                    None => self.skip_to_close_brace(),
                },
                _ => {
                    self.error_here("`state`, `initial state`, or `global`");
                    // Recover: skip one token and try again.
                    self.advance();
                }
            }
        }
        let close = self.expect(&Token::RBrace, "`}` to close state-machine body")?;
        let span = start..close.span.end;
        Some(StateMachine {
            name,
            states,
            globals,
            span,
        })
    }

    fn parse_state(&mut self) -> Option<State> {
        let start = self.peek_span().start;
        let mut initial_kw_span: Option<Span> = None;
        if self.at(&Token::Initial) {
            initial_kw_span = Some(self.peek_span());
            self.advance();
        }
        self.expect(&Token::State, "`state`")?;
        let name = self.expect_ident("state name")?;
        self.expect(&Token::LBrace, "`{` to open state body")?;

        let mut requires_clauses = Vec::new();
        let mut handlers = Vec::new();
        let mut entry_actions = Vec::new();
        let mut exit_actions = Vec::new();

        while !self.at(&Token::RBrace) && self.peek().is_some() {
            match self.peek() {
                Some(Token::Requires) => match self.parse_requires_block() {
                    Some(rs) => requires_clauses.extend(rs),
                    None => self.skip_to_close_brace(),
                },
                Some(Token::On) => match self.parse_event_handler() {
                    Some(h) => handlers.push(h),
                    None => {
                        // Re-sync at the next state-item start.
                        self.recover_to_next_state_item();
                    }
                },
                Some(Token::Entry) => match self.parse_action_block(&Token::Entry, "`entry`") {
                    Some(acts) => entry_actions = acts,
                    None => self.skip_to_close_brace(),
                },
                Some(Token::Exit) => match self.parse_action_block(&Token::Exit, "`exit`") {
                    Some(acts) => exit_actions = acts,
                    None => self.skip_to_close_brace(),
                },
                _ => {
                    self.error_here("`requires`, `on`, `entry`, `exit`, or `}`");
                    self.advance();
                }
            }
        }
        let close = self.expect(&Token::RBrace, "`}` to close state body")?;
        let span = start..close.span.end;
        Some(State {
            name,
            is_initial: initial_kw_span.is_some(),
            initial_kw_span,
            requires: requires_clauses,
            handlers,
            entry_actions,
            exit_actions,
            span,
        })
    }

    fn recover_to_next_state_item(&mut self) {
        while let Some(tok) = self.peek() {
            if matches!(
                tok,
                Token::On | Token::Entry | Token::Exit | Token::Requires | Token::RBrace
            ) {
                return;
            }
            self.pos += 1;
        }
    }

    fn parse_global_block(&mut self) -> Option<Vec<EventHandler>> {
        self.expect(&Token::Global, "`global`")?;
        self.expect(&Token::LBrace, "`{` to open global handler block")?;
        let mut handlers = Vec::new();
        while !self.at(&Token::RBrace) && self.peek().is_some() {
            match self.parse_event_handler() {
                Some(h) => handlers.push(h),
                None => {
                    // Recover at the next `on` or the closing brace.
                    while let Some(tok) = self.peek() {
                        if matches!(tok, Token::On | Token::RBrace) {
                            break;
                        }
                        self.pos += 1;
                    }
                }
            }
        }
        self.expect(&Token::RBrace, "`}` to close global block")?;
        Some(handlers)
    }

    // ────────────────────────────────────────────────────────────────
    // Requires
    // ────────────────────────────────────────────────────────────────

    fn parse_requires_block(&mut self) -> Option<Vec<RequiresClause>> {
        self.expect(&Token::Requires, "`requires`")?;
        self.expect(&Token::LBrace, "`{` to open requires block")?;
        let mut clauses = Vec::new();
        while !self.at(&Token::RBrace) && self.peek().is_some() {
            match self.parse_requires_clause() {
                Some(c) => clauses.push(c),
                None => {
                    // Recover at the next ident-then-colon, or close brace.
                    self.advance();
                }
            }
        }
        self.expect(&Token::RBrace, "`}` to close requires block")?;
        Some(clauses)
    }

    fn parse_requires_clause(&mut self) -> Option<RequiresClause> {
        let sensor = self.expect_ident("sensor name in `requires` clause")?;
        let start = sensor.span.start;
        self.expect(&Token::Colon, "`:` after sensor name")?;
        let (constraint, end) = match self.peek() {
            Some(Token::True) => {
                let s = self.peek_span();
                self.advance();
                (
                    RequiresConstraint::Bool(Spanned::new(true, s.clone())),
                    s.end,
                )
            }
            Some(Token::False) => {
                let s = self.peek_span();
                self.advance();
                (
                    RequiresConstraint::Bool(Spanned::new(false, s.clone())),
                    s.end,
                )
            }
            Some(Token::Int(_)) | Some(Token::Float(_)) => {
                let lo = self.parse_num_lit("range lower bound")?;
                self.expect(&Token::DotDot, "`..` between range bounds")?;
                let hi = self.parse_num_lit("range upper bound")?;
                let ty = self.expect_ident("type after range")?;
                let end = ty.span.end;
                (
                    RequiresConstraint::Range {
                        lo,
                        hi,
                        type_name: ty,
                    },
                    end,
                )
            }
            _ => {
                self.error_here("`true`, `false`, or a numeric range");
                return None;
            }
        };
        Some(RequiresClause {
            sensor,
            constraint,
            span: start..end,
        })
    }

    fn parse_num_lit(&mut self, what: &str) -> Option<Spanned<NumLit>> {
        match self.tokens.get(self.pos) {
            Some(SpannedToken {
                token: Token::Int(v),
                span,
            }) => {
                let s = span.clone();
                self.pos += 1;
                Some(Spanned::new(NumLit::Int(*v), s))
            }
            Some(SpannedToken {
                token: Token::Float(v),
                span,
            }) => {
                let s = span.clone();
                self.pos += 1;
                Some(Spanned::new(NumLit::Float(*v), s))
            }
            _ => {
                self.error_here(what);
                None
            }
        }
    }

    // ────────────────────────────────────────────────────────────────
    // Event handlers, entry/exit blocks, action statements
    // ────────────────────────────────────────────────────────────────

    fn parse_event_handler(&mut self) -> Option<EventHandler> {
        let start = self.peek_span().start;
        self.expect(&Token::On, "`on`")?;
        let event = self.expect_ident("event name")?;

        let mut event_params = Vec::new();
        if self.at(&Token::LParen) {
            self.advance();
            if !self.at(&Token::RParen) {
                loop {
                    let p = self.parse_event_param()?;
                    event_params.push(p);
                    if self.at(&Token::Comma) {
                        self.advance();
                    } else {
                        break;
                    }
                }
            }
            self.expect(&Token::RParen, "`)` to close event parameters")?;
        }

        // Optional top-level guard.
        let guard = if self.at(&Token::Where) {
            self.advance();
            Some(self.parse_expr()?)
        } else {
            None
        };

        self.expect(&Token::Arrow, "`->` after event name")?;

        // Target: state name OR `unhandled`.
        let target = if self.at(&Token::Unhandled) {
            let s = self.peek_span();
            self.advance();
            TransitionTarget::Unhandled(s)
        } else {
            let n = self.expect_ident("transition target (state name or `unhandled`)")?;
            TransitionTarget::State(n)
        };

        // Optional `{ actions }` body.
        let mut actions = Vec::new();
        let mut end = match &target {
            TransitionTarget::Unhandled(s) => s.end,
            TransitionTarget::State(n) => n.span.end,
        };
        if self.at(&Token::LBrace) {
            self.advance();
            while !self.at(&Token::RBrace) && self.peek().is_some() {
                match self.parse_action_stmt() {
                    Some(a) => actions.push(a),
                    None => break,
                }
            }
            let close = self.expect(&Token::RBrace, "`}` to close handler actions")?;
            end = close.span.end;
        }

        Some(EventHandler {
            event,
            event_params,
            guard,
            target,
            actions,
            span: start..end,
        })
    }

    fn parse_event_param(&mut self) -> Option<EventParam> {
        let name = self.expect_param_name("event parameter name")?;
        self.expect(&Token::Colon, "`:` after parameter name")?;
        let ty = self.expect_ident("event parameter type")?;
        let mut end = ty.span.end;
        let guard = if self.at(&Token::Where) {
            self.advance();
            let g = self.parse_expr()?;
            end = g.span().end;
            Some(g)
        } else {
            None
        };
        let span = name.span.start..end;
        Some(EventParam {
            name,
            ty,
            guard,
            span,
        })
    }

    fn parse_action_block(&mut self, kw: &Token, what: &str) -> Option<Vec<ActionStmt>> {
        self.expect(kw, what)?;
        self.expect(&Token::LBrace, "`{` to open action block")?;
        let mut out = Vec::new();
        while !self.at(&Token::RBrace) && self.peek().is_some() {
            match self.parse_action_stmt() {
                Some(a) => out.push(a),
                None => break,
            }
        }
        self.expect(&Token::RBrace, "`}` to close action block")?;
        Some(out)
    }

    fn parse_action_stmt(&mut self) -> Option<ActionStmt> {
        let start = self.peek_span().start;
        self.expect(&Token::Do, "`do`")?;
        let actuator = self.expect_ident("actuator name")?;
        self.expect(&Token::LParen, "`(` after actuator name")?;
        let mut args = Vec::new();
        if !self.at(&Token::RParen) {
            loop {
                let e = self.parse_expr()?;
                args.push(e);
                if self.at(&Token::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        let close = self.expect(&Token::RParen, "`)` to close actuator arguments")?;
        let span = start..close.span.end;
        Some(ActionStmt {
            actuator,
            args,
            span,
        })
    }

    // ────────────────────────────────────────────────────────────────
    // Expressions — precedence-climbing recursive descent
    // ────────────────────────────────────────────────────────────────
    //
    // Precedence (loose → tight): `||`, `&&`, `==`/`!=`,
    // `<`/`<=`/`>`/`>=`, unary `!`, primary.

    fn parse_expr(&mut self) -> Option<Expr> {
        self.expr_size = 0;
        self.parse_or()
    }

    /// Consume an operator or opening parenthesis, counting it towards
    /// [`MAX_EXPR_SIZE`].
    fn advance_in_expr(&mut self) -> Option<()> {
        self.expr_size += 1;
        if self.expr_size > MAX_EXPR_SIZE {
            self.errors.push(ParseError::ExpressionTooComplex {
                limit: MAX_EXPR_SIZE,
                span: self.peek_span(),
            });
            return None;
        }
        self.advance();
        Some(())
    }

    fn parse_or(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_and()?;
        while self.at(&Token::OrOr) {
            self.advance_in_expr()?;
            let rhs = self.parse_and()?;
            let span = lhs.span().start..rhs.span().end;
            lhs = Expr::Binary {
                op: BinaryOp::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_and(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_eq()?;
        while self.at(&Token::AndAnd) {
            self.advance_in_expr()?;
            let rhs = self.parse_eq()?;
            let span = lhs.span().start..rhs.span().end;
            lhs = Expr::Binary {
                op: BinaryOp::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_eq(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_cmp()?;
        loop {
            let op = match self.peek() {
                Some(Token::EqEq) => BinaryOp::Eq,
                Some(Token::Neq) => BinaryOp::Neq,
                _ => break,
            };
            self.advance_in_expr()?;
            let rhs = self.parse_cmp()?;
            let span = lhs.span().start..rhs.span().end;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_cmp(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(Token::Lt) => BinaryOp::Lt,
                Some(Token::Le) => BinaryOp::Le,
                Some(Token::Gt) => BinaryOp::Gt,
                Some(Token::Ge) => BinaryOp::Ge,
                _ => break,
            };
            self.advance_in_expr()?;
            let rhs = self.parse_unary()?;
            let span = lhs.span().start..rhs.span().end;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<Expr> {
        if self.at(&Token::Bang) {
            let start = self.peek_span().start;
            self.advance_in_expr()?;
            let inner = self.parse_unary()?;
            let span = start..inner.span().end;
            return Some(Expr::Unary {
                op: UnaryOp::Not,
                expr: Box::new(inner),
                span,
            });
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<Expr> {
        let tok = self.tokens.get(self.pos)?;
        let span = tok.span.clone();
        match &tok.token {
            Token::True => {
                self.pos += 1;
                Some(Expr::Lit(Spanned::new(Lit::Bool(true), span)))
            }
            Token::False => {
                self.pos += 1;
                Some(Expr::Lit(Spanned::new(Lit::Bool(false), span)))
            }
            Token::Int(v) => {
                let v = *v;
                self.pos += 1;
                Some(Expr::Lit(Spanned::new(Lit::Int(v), span)))
            }
            Token::Float(v) => {
                let v = *v;
                self.pos += 1;
                Some(Expr::Lit(Spanned::new(Lit::Float(v), span)))
            }
            Token::StringLit(s) => {
                let s = s.clone();
                self.pos += 1;
                Some(Expr::Lit(Spanned::new(Lit::Str(s), span)))
            }
            Token::Ident(name) => {
                let name = name.clone();
                self.pos += 1;
                Some(Expr::Ident(Spanned::new(name, span)))
            }
            Token::LParen => {
                self.advance_in_expr()?;
                let inner = self.parse_or()?;
                self.expect(&Token::RParen, "`)` to close parenthesised expression")?;
                Some(inner)
            }
            _ => {
                self.error_here("an expression");
                None
            }
        }
    }

    // ────────────────────────────────────────────────────────────────
    // Helpers
    // ────────────────────────────────────────────────────────────────

    /// Consume the next token if it's an `Ident`, returning its name with
    /// span. Otherwise emit an `UnexpectedToken` error and return `None`.
    fn expect_ident(&mut self, what: &str) -> Option<Spanned<String>> {
        match self.tokens.get(self.pos) {
            Some(SpannedToken {
                token: Token::Ident(name),
                span,
            }) => {
                let s = Spanned::new(name.clone(), span.clone());
                self.pos += 1;
                Some(s)
            }
            _ => {
                self.error_here(what);
                None
            }
        }
    }
}
